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

use std::collections::HashMap;
use std::io::{BufReader, BufWriter};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use battleground_proto::{
    Card, CardId, ClientMsg, DaemonMsg, PROTOCOL_VERSION, SessionId, SessionInfo, read_frame,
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
    /// Clients that asked for change events.
    subscribers: Vec<(u64, mpsc::Sender<DaemonMsg>)>,
}

impl Registry {
    pub fn broadcast(&mut self, msg: DaemonMsg) {
        self.subscribers.retain(|(_, tx)| tx.send(msg.clone()).is_ok());
    }

    pub fn session_changed(&mut self, id: SessionId) {
        if let Some(info) = self.sessions.get(&id).map(|h| h.info.lock().unwrap().clone()) {
            self.broadcast(DaemonMsg::SessionChanged(info));
        }
    }

    pub fn session_removed(&mut self, id: SessionId) {
        self.sessions.remove(&id);
        // Cards pinned to it go too.
        let before = self.cards.len();
        self.cards.retain(|c| c.session != Some(id));
        self.broadcast(DaemonMsg::SessionRemoved { id });
        if self.cards.len() != before {
            self.cards_changed();
        }
    }

    fn cards_changed(&mut self) {
        let cards = self.cards.clone();
        self.broadcast(DaemonMsg::Cards(cards));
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

    let shared: Shared = Arc::new(Mutex::new(Registry {
        sessions: HashMap::new(),
        cards: Vec::new(),
        next_card: 1,
        subscribers: Vec::new(),
    }));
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
                match session::spawn(id, spec, shared.clone()) {
                    Ok(handle) => {
                        let mut reg = shared.lock().unwrap();
                        reg.sessions.insert(id, handle);
                        let _ = out_tx.send(DaemonMsg::Created { id });
                        reg.session_changed(id);
                    }
                    Err(e) => err(format!("create: {e:#}")),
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
                if let Some(h) = shared.lock().unwrap().sessions.get(&id) {
                    h.info.lock().unwrap().meta = meta;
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
                reg.cards.push(Card { id, text, color, session, author, meta });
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
            ClientMsg::SetCardMeta { id, meta } => {
                if let Some(c) = shared.lock().unwrap().cards.iter_mut().find(|c| c.id == id) {
                    c.meta = meta;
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
