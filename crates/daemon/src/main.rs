//! battleground-daemon: owns PTYs and keeps each session's screen state
//! (in a libghostty-vt terminal) so sessions outlive the app, like tmux.
//!
//!   battleground-daemon serve   run the daemon (listens on a unix socket)
//!   battleground-daemon proxy   bridge stdin/stdout to the daemon socket,
//!                               starting the daemon if needed. This is what
//!                               the app runs, locally or via `ssh host ...`.
//!   battleground-daemon list    print sessions (debugging)

mod attention;
mod session;
mod store;

use std::collections::HashMap;
use std::io::{BufReader, BufWriter};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use battleground_proto::{
    AgentState, Address, Card, CardId, ClientMsg, DaemonMsg, Delivery, Mail, MailId, PROTOCOL_VERSION, SessionId, SessionInfo, read_frame, Signal,
    socket_path, state_dir, write_frame,
};

use session::{SessionCmd, SessionHandle};

pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } == 0;
    if !ok {
        return "unknown".into();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

fn main() -> Result<()> {
    let cmd = std::env::args().nth(1).unwrap_or_default();
    match cmd.as_str() {
        "serve" => serve(),
        "proxy" => proxy(),
        "list" => list(),
        "stop" => stop(),
        _ => {
            eprintln!("usage: battleground-daemon serve|proxy|list|stop");
            std::process::exit(2);
        }
    }
}

// ----- serve -----

pub struct Registry {
    pub sessions: HashMap<SessionId, SessionHandle>,
    pub cards: Vec<Card>,
    next_card: CardId,
    pub mail: Vec<Mail>,
    next_mail: MailId,
    store: Option<store::Store>,
    /// What was last saved per session, to skip writes when nothing kept changed.
    saved: HashMap<SessionId, String>,
    /// Clients that asked for change events.
    subscribers: Vec<(u64, mpsc::Sender<DaemonMsg>)>,
}

impl Registry {
    pub fn broadcast(&mut self, msg: DaemonMsg) {
        self.subscribers.retain(|(_, tx)| tx.send(msg.clone()).is_ok());
    }

    /// To every subscriber but `client` (which already got the reply).
    pub fn broadcast_except(&mut self, client: u64, msg: DaemonMsg) {
        self.subscribers.retain(|(c, tx)| *c == client || tx.send(msg.clone()).is_ok());
    }

    pub fn session_changed(&mut self, id: SessionId) {
        if let Some(info) = self.sessions.get(&id).map(|h| h.info.lock().unwrap().clone()) {
            self.persist(&info);
            self.broadcast(DaemonMsg::SessionChanged(info));
        }
    }

    fn persist(&mut self, i: &SessionInfo) {
        let Some(store) = &self.store else { return };
        let key = format!("{:?}", (&i.name, &i.role, &i.tags, i.parent, &i.meta, &i.pwd, i.cols, i.rows));
        if self.saved.get(&i.id) != Some(&key) {
            store.save_session(i);
            self.saved.insert(i.id, key);
        }
    }

    pub fn session_exited(&mut self, id: SessionId) {
        if let Some(store) = &self.store {
            store.set_exited(id, Some(now_ms()));
        }
    }

    fn persist_id(&mut self, id: SessionId) {
        if let Some(info) = self.sessions.get(&id).map(|h| h.info.lock().unwrap().clone()) {
            self.persist(&info);
        }
    }

    fn save_cards(&mut self) {
        if let Some(store) = &mut self.store {
            store.save_cards(&self.cards);
        }
    }

    fn save_mail_to(&self, id: SessionId) {
        if let Some(store) = &self.store {
            for m in self.mail.iter().filter(|m| m.to == id) {
                store.save_mail(m);
            }
        }
    }

    fn bump(&self, counter: &str, next: u64) {
        if let Some(store) = &self.store {
            store.set_counter(counter, next);
        }
    }

    pub fn session_removed(&mut self, id: SessionId) {
        self.sessions.remove(&id);
        self.saved.remove(&id);
        if let Some(store) = &self.store {
            store.remove_session(id);
            store.remove_mail_to(id);
        }
        self.mail.retain(|m| m.to != id);
        // Cards pinned to it go too.
        let before = self.cards.len();
        self.cards.retain(|c| c.session != Some(id));
        self.broadcast(DaemonMsg::SessionRemoved { id });
        if self.cards.len() != before {
            self.cards_changed();
        }
    }

    fn cards_changed(&mut self) {
        self.save_cards();
        let cards = self.cards.clone();
        self.broadcast(DaemonMsg::Cards(cards));
    }

    /// Recount a session's unread mail and tell subscribers.
    pub fn mail_changed(&mut self, id: SessionId) {
        let unread = self.mail.iter().filter(|m| m.to == id && !m.read).count() as u32;
        if let Some(h) = self.sessions.get(&id) {
            h.info.lock().unwrap().unread = unread;
        }
        self.save_mail_to(id);
        self.session_changed(id);
    }

    pub fn mark_read(&mut self, mail: MailId) {
        if let Some(m) = self.mail.iter_mut().find(|m| m.id == mail) {
            m.read = true;
            let to = m.to;
            self.mail_changed(to);
        }
    }

    fn recipients(&self, from: Option<SessionId>, to: &Address) -> Vec<SessionId> {
        let mut out: Vec<SessionId> = self
            .list()
            .into_iter()
            .filter(|s| s.alive)
            .filter(|s| match to {
                Address::Session(id) => s.id == *id,
                Address::Name(n) => &s.name == n,
                Address::Role(r) => s.role.as_deref() == Some(r.as_str()) && Some(s.id) != from,
                Address::Tag(t) => s.tags.contains(t) && Some(s.id) != from,
                Address::All => Some(s.id) != from,
            })
            .map(|s| s.id)
            .collect();
        out.sort();
        out
    }

    fn list(&self) -> Vec<SessionInfo> {
        let mut list: Vec<SessionInfo> =
            self.sessions.values().map(|h| h.info.lock().unwrap().clone()).collect();
        list.sort_by_key(|s| s.id);
        list
    }
}

pub type Shared = Arc<Mutex<Registry>>;

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
static NEXT_CLIENT: AtomicU64 = AtomicU64::new(1);

fn serve() -> Result<()> {
    // Survive the terminal or ssh session that started us going away.
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    let path = socket_path();
    std::fs::create_dir_all(path.parent().unwrap())?;
    if UnixStream::connect(&path).is_ok() {
        bail!("a daemon is already listening on {}", path.display());
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).with_context(|| format!("bind {}", path.display()))?;
    // Only this user may connect.
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    eprintln!("battleground-daemon listening on {}", path.display());
    std::fs::write(pid_path(&path), std::process::id().to_string())?;

    let shared = restore(&path);
    // Heartbeat: a session that ended after the last one went down with the
    // daemon (reboot, crash) and is started again; earlier ones just ended.
    let beat = shared.clone();
    std::thread::spawn(move || loop {
        beat.lock().unwrap().bump("alive_ms", now_ms());
        std::thread::sleep(Duration::from_secs(15));
    });
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(s) => s,
            Err(e) => {
                eprintln!("accept: {e}");
                continue;
            }
        };
        let shared = shared.clone();
        std::thread::spawn(move || {
            if let Err(e) = handle_client(stream, shared) {
                eprintln!("client: {e:#}");
            }
        });
    }
    Ok(())
}

fn handle_client(stream: UnixStream, shared: Shared) -> Result<()> {
    let client_id = NEXT_CLIENT.fetch_add(1, Ordering::Relaxed);
    let (out_tx, out_rx) = mpsc::channel::<DaemonMsg>();

    // Writer thread: everything going to this client is serialized here,
    // so session threads never block on a slow client socket.
    let write_stream = stream.try_clone()?;
    std::thread::spawn(move || {
        let mut w = BufWriter::new(write_stream);
        while let Ok(msg) = out_rx.recv() {
            if write_frame(&mut w, &msg).is_err() {
                break;
            }
        }
    });

    let mut r = BufReader::new(stream);
    let mut attached: Vec<SessionId> = Vec::new();
    let result = loop {
        let msg: ClientMsg = match read_frame(&mut r) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break Ok(()),
            Err(e) => break Err(e.into()),
        };
        let send_to = |id: SessionId, cmd: SessionCmd| -> bool {
            match shared.lock().unwrap().sessions.get(&id) {
                Some(h) => h.tx.send(cmd).is_ok(),
                None => false,
            }
        };
        let err = |message: String| {
            let _ = out_tx.send(DaemonMsg::Error { message });
        };
        match msg {
            ClientMsg::Hello { version } => {
                if version != PROTOCOL_VERSION {
                    err(format!("protocol mismatch: daemon {PROTOCOL_VERSION}, client {version}"));
                }
                let _ = out_tx.send(DaemonMsg::Hello { version: PROTOCOL_VERSION, hostname: hostname() });
            }
            ClientMsg::List => {
                let list = shared.lock().unwrap().list();
                let _ = out_tx.send(DaemonMsg::Sessions(list));
            }
            ClientMsg::Create(spec) => {
                let id = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
                {
                    let reg = shared.lock().unwrap();
                    reg.bump("session", id + 1);
                    if let Some(store) = &reg.store {
                        store.add_session(id, &spec);
                    }
                }
                match session::spawn(id, spec, shared.clone()) {
                    Ok(handle) => {
                        let mut reg = shared.lock().unwrap();
                        reg.sessions.insert(id, handle);
                        let _ = out_tx.send(DaemonMsg::Created { id });
                        reg.session_changed(id);
                    }
                    Err(e) => {
                        if let Some(store) = &shared.lock().unwrap().store {
                            store.remove_session(id);
                        }
                        err(format!("create: {e:#}"))
                    }
                }
            }
            ClientMsg::Attach { id } => {
                if send_to(id, SessionCmd::Attach { client: client_id, tx: out_tx.clone() }) {
                    attached.push(id);
                } else {
                    err(format!("no session {id}"));
                }
            }
            ClientMsg::Detach { id } => {
                send_to(id, SessionCmd::Detach { client: client_id });
                attached.retain(|&a| a != id);
            }
            ClientMsg::Input { id, data } => {
                if !send_to(id, SessionCmd::Input(data)) {
                    err(format!("no session {id}"));
                }
            }
            ClientMsg::Resize { id, cols, rows, cell_width, cell_height } => {
                send_to(id, SessionCmd::Resize { cols, rows, cell_width, cell_height });
            }
            ClientMsg::SetMeta { id, meta } => {
                // Layout only; not broadcast (it would echo every drag back to the app).
                let mut reg = shared.lock().unwrap();
                if let Some(h) = reg.sessions.get(&id) {
                    h.info.lock().unwrap().meta = meta;
                    reg.persist_id(id);
                }
            }
            ClientMsg::Update { id, name, role, add_tags, remove_tags } => {
                let mut reg = shared.lock().unwrap();
                let Some(h) = reg.sessions.get(&id) else {
                    err(format!("no session {id}"));
                    continue;
                };
                {
                    let mut i = h.info.lock().unwrap();
                    if let Some(name) = name {
                        i.name = name;
                    }
                    if let Some(role) = role {
                        i.role = role.filter(|r| !r.is_empty());
                    }
                    i.tags.retain(|t| !remove_tags.contains(t));
                    for t in add_tags {
                        if !i.tags.contains(&t) {
                            i.tags.push(t);
                        }
                    }
                }
                reg.session_changed(id);
            }
            ClientMsg::Kill { id } => {
                if !send_to(id, SessionCmd::Kill) {
                    err(format!("no session {id}"));
                }
            }
            ClientMsg::SetStatus { id, state, kind, message } => {
                if !send_to(id, SessionCmd::SetStatus { state, kind, message }) {
                    err(format!("no session {id}"));
                }
            }
            ClientMsg::MarkSeen { id } => {
                send_to(id, SessionCmd::MarkSeen);
            }
            ClientMsg::SendMail { from, to, body, delivery } => {
                let mut reg = shared.lock().unwrap();
                let recipients = reg.recipients(from, &to);
                if recipients.is_empty() {
                    err(format!("no recipients for {to:?}"));
                    continue;
                }
                let from_name = match from.and_then(|f| reg.sessions.get(&f)) {
                    Some(h) => {
                        let i = h.info.lock().unwrap();
                        if !i.name.is_empty() { i.name.clone() } else { format!("session {}", i.id) }
                    }
                    None => "user".into(),
                };
                let address = match &to {
                    Address::Session(id) => id.to_string(),
                    Address::Name(n) => n.clone(),
                    Address::Role(r) => format!("role:{r}"),
                    Address::Tag(t) => format!("tag:{t}"),
                    Address::All => "all".into(),
                };
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
                let mut sent = Vec::new();
                for to in recipients {
                    let id = reg.next_mail;
                    reg.next_mail += 1;
                    reg.bump("mail", reg.next_mail);
                    let m = Mail { id, from, from_name: from_name.clone(), to, address: address.clone(), body: body.clone(), sent_ms: now, delivery, read: false };
                    if let Some(h) = reg.sessions.get(&to) {
                        let attention = h.info.lock().unwrap().attention.clone();
                        let hooked_and_busy = attention.state == AgentState::Working && attention.signal == Some(Signal::Hook);
                        let inject = match delivery {
                            Delivery::Inject => Some((Some(id), format!("[mail from {from_name}] {body}"))),
                            Delivery::Auto if !hooked_and_busy => Some((
                                None,
                                format!("{} {from_name}. Run `bgr mail read` and act on it.", battleground_proto::MAIL_NUDGE),
                            )),
                            _ => None,
                        };
                        if let Some((mail, text)) = inject {
                            let _ = h.tx.send(SessionCmd::Inject { mail, text });
                        }
                    }
                    reg.mail.push(m.clone());
                    sent.push(m);
                    reg.mail_changed(to);
                }
                let _ = out_tx.send(DaemonMsg::MailSent(sent.clone()));
                reg.broadcast_except(client_id, DaemonMsg::MailSent(sent));
            }
            ClientMsg::ReadMail { id, all, mark_read } => {
                let mut reg = shared.lock().unwrap();
                let mut out = Vec::new();
                for m in reg.mail.iter_mut().filter(|m| m.to == id && (all || !m.read)) {
                    out.push(m.clone());
                    if mark_read {
                        m.read = true;
                    }
                }
                if mark_read && !out.is_empty() {
                    reg.mail_changed(id);
                }
                let _ = out_tx.send(DaemonMsg::Mail(out));
            }
            ClientMsg::Subscribe => {
                let mut reg = shared.lock().unwrap();
                reg.subscribers.push((client_id, out_tx.clone()));
                let _ = out_tx.send(DaemonMsg::Cards(reg.cards.clone()));
            }
            ClientMsg::ReadScreen { id, scrollback } => {
                if !send_to(id, SessionCmd::ReadScreen { scrollback, reply: out_tx.clone() }) {
                    err(format!("no session {id}"));
                }
            }
            ClientMsg::ListCards => {
                let cards = shared.lock().unwrap().cards.clone();
                let _ = out_tx.send(DaemonMsg::Cards(cards));
            }
            ClientMsg::AddCard { text, color, session, author, meta } => {
                let mut reg = shared.lock().unwrap();
                if let Some(s) = session
                    && !reg.sessions.contains_key(&s)
                {
                    err(format!("no session {s}"));
                    continue;
                }
                let id = reg.next_card;
                reg.next_card += 1;
                reg.bump("card", reg.next_card);
                reg.cards.push(Card { id, text, color, session, author, meta, archived: false });
                let _ = out_tx.send(DaemonMsg::CardCreated { id });
                reg.cards_changed();
            }
            ClientMsg::RemoveCard { id } => {
                let mut reg = shared.lock().unwrap();
                let before = reg.cards.len();
                reg.cards.retain(|c| c.id != id);
                if reg.cards.len() == before {
                    err(format!("no card {id}"));
                } else {
                    reg.cards_changed();
                }
            }
            ClientMsg::SetCardText { id, text } => {
                let mut reg = shared.lock().unwrap();
                match reg.cards.iter_mut().find(|c| c.id == id) {
                    Some(c) => {
                        c.text = text;
                        reg.cards_changed();
                    }
                    None => err(format!("no card {id}")),
                }
            }
            ClientMsg::ArchiveCard { id, archived } => {
                let mut reg = shared.lock().unwrap();
                match reg.cards.iter_mut().find(|c| c.id == id) {
                    Some(c) => {
                        c.archived = archived;
                        reg.cards_changed();
                    }
                    None => err(format!("no card {id}")),
                }
            }
            ClientMsg::SetCardMeta { id, meta } => {
                let mut reg = shared.lock().unwrap();
                if let Some(c) = reg.cards.iter_mut().find(|c| c.id == id) {
                    c.meta = meta;
                    reg.save_cards();
                }
            }
            ClientMsg::SetRestore { id, argv, cwd } => {
                let reg = shared.lock().unwrap();
                match (&reg.store, reg.sessions.contains_key(&id)) {
                    (_, false) => err(format!("no session {id}")),
                    (Some(store), true) => store.set_restore(id, &argv, cwd.as_deref()),
                    (None, true) => {}
                }
            }
            ClientMsg::Ping { nonce } => {
                let _ = out_tx.send(DaemonMsg::Pong { nonce });
            }
        }
    };
    let mut reg = shared.lock().unwrap();
    for id in attached {
        if let Some(h) = reg.sessions.get(&id) {
            let _ = h.tx.send(SessionCmd::Detach { client: client_id });
        }
    }
    reg.subscribers.retain(|(c, _)| *c != client_id);
    result
}

/// The registry, with everything saved next to `sock` loaded and the saved
/// sessions started again (same ids, so cards, mail and layout still match).
fn restore(sock: &std::path::Path) -> Shared {
    let store = match store::Store::open(&sock.with_extension("db")) {
        Ok(s) => Some(s),
        Err(e) => {
            eprintln!("not saving state: {e:#}");
            None
        }
    };
    let (cards, mail, saved) = match &store {
        Some(s) => (s.cards().unwrap_or_default(), s.mail().unwrap_or_default(), s.sessions().unwrap_or_default()),
        None => Default::default(),
    };
    let next = |name: &str, max: u64| store.as_ref().map_or(1, |s| s.counter(name)).max(max + 1);
    let next_card = next("card", cards.iter().map(|c| c.id).max().unwrap_or(0));
    let next_mail = next("mail", mail.iter().map(|m| m.id).max().unwrap_or(0));
    NEXT_SESSION.store(next("session", saved.iter().map(|s| s.id).max().unwrap_or(0)), Ordering::Relaxed);
    let shared: Shared = Arc::new(Mutex::new(Registry {
        sessions: HashMap::new(),
        cards,
        next_card,
        mail,
        next_mail,
        store,
        saved: HashMap::new(),
        subscribers: Vec::new(),
    }));
    let alive_ms = store_counter(&shared, "alive_ms");
    for s in saved {
        if s.exited_ms.is_some_and(|t| t < alive_ms) {
            // It ended on its own while the daemon kept running.
            if let Some(store) = &shared.lock().unwrap().store {
                store.remove_session(s.id);
                store.remove_mail_to(s.id);
            }
            continue;
        }
        let mut spec = s.spec;
        if let Some((argv, cwd)) = s.restore {
            // Through a login shell, like the app starts agents, so PATH is the user's.
            spec.args = ["-c".to_string(), r#"exec "${SHELL:-/bin/sh}" -lc 'exec "$@"' bg-restore "$@""#.into(), "sh".into()]
                .into_iter()
                .chain(argv)
                .collect();
            spec.program = "/bin/sh".into();
            spec.cwd = cwd.or(spec.cwd);
        }
        spec.cwd = spec.cwd.filter(|d| std::path::Path::new(d).is_dir());
        let command = format!("{} {}", spec.program, spec.args.join(" "));
        match session::spawn(s.id, spec, shared.clone()) {
            Ok(handle) => {
                eprintln!("restored session {}: {command}", s.id);
                let mut reg = shared.lock().unwrap();
                if let Some(store) = &reg.store {
                    store.set_exited(s.id, None);
                }
                reg.sessions.insert(s.id, handle);
            }
            Err(e) => eprintln!("could not restore session {}: {e:#}", s.id),
        }
    }
    let mut reg = shared.lock().unwrap();
    let ids: Vec<SessionId> = reg.sessions.keys().copied().collect();
    for id in ids {
        reg.mail_changed(id);
    }
    drop(reg);
    shared
}

fn store_counter(shared: &Shared, name: &str) -> u64 {
    shared.lock().unwrap().store.as_ref().map_or(0, |s| s.counter(name))
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

// ----- proxy -----

/// Connect to the daemon, starting it in the background if it isn't running.
fn connect_or_start() -> Result<UnixStream> {
    let path = socket_path();
    if let Ok(s) = UnixStream::connect(&path) {
        return Ok(s);
    }
    std::fs::create_dir_all(state_dir())?;
    let log = std::fs::OpenOptions::new().create(true).append(true).open(state_dir().join("daemon.log"))?;
    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("serve")
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    // New session: no controlling terminal, not in ssh's process group.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut cmd, || {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().context("start daemon")?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(s) = UnixStream::connect(&path) {
            return Ok(s);
        }
        if Instant::now() > deadline {
            bail!("daemon did not start; see {}", state_dir().join("daemon.log").display());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn proxy() -> Result<()> {
    let sock = connect_or_start()?;
    let mut sock_r = sock.try_clone()?;
    let mut sock_w = sock;
    // Raw fds: Rust's stdout is line-buffered, which would hold binary frames back.
    use std::os::fd::AsFd;
    let mut stdin = std::fs::File::from(std::io::stdin().as_fd().try_clone_to_owned()?);
    let mut stdout = std::fs::File::from(std::io::stdout().as_fd().try_clone_to_owned()?);
    let up = std::thread::spawn(move || {
        let _ = std::io::copy(&mut stdin, &mut sock_w);
        let _ = sock_w.shutdown(std::net::Shutdown::Write);
    });
    let _ = std::io::copy(&mut sock_r, &mut stdout);
    drop(up);
    Ok(())
}

fn pid_path(sock: &std::path::Path) -> PathBuf {
    sock.with_extension("pid")
}

/// Stop the daemon. All its sessions end.
fn stop() -> Result<()> {
    let pid_file = pid_path(&socket_path());
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .context("no daemon pid file; is it running?")?
        .trim()
        .parse()?;
    if unsafe { libc::kill(pid, libc::SIGTERM) } != 0 {
        bail!("could not signal pid {pid}");
    }
    let _ = std::fs::remove_file(&pid_file);
    let _ = std::fs::remove_file(socket_path());
    println!("stopped daemon (pid {pid})");
    Ok(())
}

fn list() -> Result<()> {
    let sock = connect_or_start()?;
    let mut w = BufWriter::new(sock.try_clone()?);
    let mut r = BufReader::new(sock);
    write_frame(&mut w, &ClientMsg::List)?;
    match read_frame::<DaemonMsg>(&mut r)? {
        DaemonMsg::Sessions(list) => {
            for s in list {
                println!(
                    "{:>4}  {}x{}  {}  {:<14} {:<20} {}",
                    s.id,
                    s.cols,
                    s.rows,
                    if s.alive { "alive " } else { "exited" },
                    s.role.as_deref().unwrap_or("-"),
                    s.command,
                    s.title
                );
            }
        }
        other => println!("{other:?}"),
    }
    Ok(())
}
