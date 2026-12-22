//! battleground-hc: Battleground's daemon protocol on stdin/stdout, served by
//! herdr-core (`hc`) instead of battleground-daemon.
//!
//! It is a host command like `battleground-daemon proxy`, so the app, `bgr`
//! and the hooks work unchanged:
//!
//!   host "hc"  command="battleground-hc"                             this machine's core
//!   host "box" command="battleground-hc --via ssh box hc connect"    another machine's
//!
//! hc owns the terminals: it keeps them across its own restarts, and with
//! `keep` starts a shell in their folder again after a crash. What hc doesn't
//! have lives in it as data. Name, role, tags, layout, hook status and the
//! restore command are labels (`bg.*`). Cards and mail are hc documents
//! (`bg-cards`, `bg-mail`), written with version checks, so every connection
//! sees the same thing.
//!
//! Two connections to hc: framed (calls, plus one channel per attached
//! terminal), and plain for the event stream once the client subscribes.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use anyhow::{Context as _, Result, anyhow, bail};
use battleground_proto::{
    Address, AgentState, Attention, Card, CardId, ClientMsg, CreateSpec, DaemonMsg, Delivery, MAIL_NUDGE, Mail, MailId,
    PROTOCOL_VERSION, SessionId, SessionInfo, Signal, read_frame, write_frame,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

// Frame kinds (hc schema/README.md).
const DATA: u8 = 0;
const CREDIT: u8 = 1;
const CLOSE: u8 = 2;
const RESIZE: u8 = 3;
const FACTS: u8 = 5;

const CARDS_DOC: &str = "bg-cards";
const MAIL_DOC: &str = "bg-mail";
/// Read mail kept per recipient (a document holds at most 1 MiB).
const KEEP_READ_MAIL: usize = 50;
/// Size for a terminal nobody has sized yet.
const DEFAULT_SIZE: (u16, u16) = (100, 30);

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (via, remote) = match args.split_first() {
        Some((flag, rest)) if flag == "--via" && !rest.is_empty() => (rest.to_vec(), true),
        None => (local_connect(), false),
        _ => {
            eprintln!("usage: battleground-hc [--via <command that runs `hc connect` somewhere>]");
            std::process::exit(2);
        }
    };

    let (out, out_rx) = mpsc::channel::<DaemonMsg>();
    let writer = std::thread::spawn(move || {
        let mut w = BufWriter::new(std::io::stdout().lock());
        while let Ok(msg) = out_rx.recv() {
            if write_frame(&mut w, &msg).is_err() {
                break;
            }
        }
    });

    let hc = Hc::open(&via, out.clone())?;
    let bridge = Arc::new(Bridge { hc, out, via, remote, state: Mutex::new(State::default()) });

    let mut r = BufReader::new(std::io::stdin().lock());
    while let Ok(msg) = read_frame::<ClientMsg>(&mut r) {
        if let Err(e) = bridge.handle(msg) {
            bridge.send(DaemonMsg::Error { message: format!("{e:#}") });
        }
    }
    // The client is gone. Exiting closes our hc connections, which detaches
    // and unsubscribes (threads still holding the bridge would keep us alive).
    drop((bridge, writer));
    std::process::exit(0)
}

/// `herdr-core connect` (or `hc connect`) on this machine.
fn local_connect() -> Vec<String> {
    let bin = std::env::var("BG_HC").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| {
        let on_path =
            |name: &str| std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()));
        if on_path("herdr-core") { "herdr-core".into() } else { "hc".into() }
    });
    vec![bin, "connect".into()]
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn addr(id: SessionId) -> String {
    format!("t{id}")
}

/// `t7` → 7. Terminals on machines the core added (`box/t7`) aren't listed:
/// in Battleground a host is one core.
fn parse_addr(a: &str) -> Option<SessionId> {
    a.strip_prefix('t')?.parse().ok()
}

fn hostname() -> String {
    Command::new("hostname")
        .arg("-s")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "hc".into())
}

/// One shell word.
fn sh_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c)) {
        s.into()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

// ----- the hc connection -----

#[derive(Debug)]
struct HcErr {
    kind: String,
    message: String,
}

impl std::fmt::Display for HcErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.kind)
    }
}

impl std::error::Error for HcErr {}

type Reply = std::result::Result<Value, HcErr>;
type Pending = Arc<Mutex<HashMap<u64, mpsc::Sender<Reply>>>>;
type Writer = Arc<Mutex<BufWriter<ChildStdin>>>;

#[derive(Default)]
struct Streams {
    /// Attach channel → session (None: only for typing, output dropped).
    by_channel: HashMap<u32, Option<SessionId>>,
    /// Bytes that arrived before the attach reply was handled.
    early: HashMap<u32, Vec<Vec<u8>>>,
}

struct Hc {
    w: Writer,
    pending: Pending,
    next_id: AtomicU64,
    streams: Arc<Mutex<Streams>>,
    _child: Child,
}

/// Run a transport command and say hello on it. The command's environment
/// loses the launching terminal's variables, so a core it starts is clean.
fn spawn_connect(cmd: &[String], hello: Value) -> Result<(Child, ChildStdin, BufReader<ChildStdout>)> {
    let (prog, args) = cmd.split_first().context("empty hc command")?;
    let mut c = Command::new(prog);
    c.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
    for (k, _) in std::env::vars_os() {
        if k.to_str().is_some_and(|k| {
            battleground_proto::is_outer_terminal_var(k)
                || k == battleground_proto::ENV_SESSION_ID
                || k == battleground_proto::ENV_SOCKET
        }) {
            c.env_remove(k);
        }
    }
    // Inside an hc terminal: the core that terminal belongs to.
    if let Some(s) = std::env::var_os("HC_TERMINAL_SOCKET").filter(|s| !s.is_empty()) {
        c.env("HC_SOCKET", s);
    }
    let mut child = c.spawn().with_context(|| format!("run {cmd:?} (is herdr-core installed?)"))?;
    let mut w = child.stdin.take().unwrap();
    let mut r = BufReader::new(child.stdout.take().unwrap());
    writeln!(w, "{}", json!({"jsonrpc": "2.0", "id": 0, "method": "hello", "params": hello}))?;
    w.flush()?;
    let mut line = String::new();
    r.read_line(&mut line).context("hc hello")?;
    let reply: Value = serde_json::from_str(&line).with_context(|| format!("hc hello: {line:?}"))?;
    if let Some(e) = reply.get("error") {
        bail!("hc hello: {e}");
    }
    Ok((child, w, r))
}

fn frame(channel: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(9 + payload.len());
    f.extend_from_slice(&channel.to_le_bytes());
    f.push(kind);
    f.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    f.extend_from_slice(payload);
    f
}

fn write_to(w: &Writer, bytes: &[u8]) -> std::io::Result<()> {
    let mut w = w.lock().unwrap();
    w.write_all(bytes)?;
    w.flush()
}

fn rpc_error(v: &Value) -> HcErr {
    HcErr {
        kind: v.pointer("/data/kind").and_then(Value::as_str).unwrap_or("error").into(),
        message: v.get("message").and_then(Value::as_str).unwrap_or("?").into(),
    }
}

impl Hc {
    fn open(cmd: &[String], out: mpsc::Sender<DaemonMsg>) -> Result<Self> {
        let (child, w, mut r) = spawn_connect(cmd, json!({"framed": true, "generation": 1}))?;
        let hc = Self {
            w: Arc::new(Mutex::new(BufWriter::new(w))),
            pending: Arc::default(),
            next_id: AtomicU64::new(1),
            streams: Arc::default(),
            _child: child,
        };
        let (pending, streams, w) = (hc.pending.clone(), hc.streams.clone(), hc.w.clone());
        std::thread::spawn(move || {
            loop {
                let mut head = [0u8; 9];
                if r.read_exact(&mut head).is_err() {
                    break;
                }
                let channel = u32::from_le_bytes(head[0..4].try_into().unwrap());
                let kind = head[4];
                let len = u32::from_le_bytes(head[5..9].try_into().unwrap()) as usize;
                let mut payload = vec![0u8; len];
                if r.read_exact(&mut payload).is_err() {
                    break;
                }
                match (channel, kind) {
                    (0, DATA) => {
                        let Ok(v) = serde_json::from_slice::<Value>(&payload) else { continue };
                        let Some(id) = v.get("id").and_then(Value::as_u64) else { continue };
                        if let Some(tx) = pending.lock().unwrap().remove(&id) {
                            let _ = tx.send(match v.get("error") {
                                Some(e) => Err(rpc_error(e)),
                                None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                            });
                        }
                    }
                    (ch, DATA) => {
                        let n = payload.len() as u32;
                        {
                            let mut st = streams.lock().unwrap();
                            match st.by_channel.get(&ch) {
                                Some(Some(id)) => {
                                    let _ = out.send(DaemonMsg::Output { id: *id, data: payload });
                                }
                                Some(None) => {}
                                None => st.early.entry(ch).or_default().push(payload),
                            }
                        }
                        // Handed on (the client's queue is unbounded): give the credit back.
                        let _ = write_to(&w, &frame(ch, CREDIT, &n.to_le_bytes()));
                    }
                    (ch, CLOSE) => {
                        let mut st = streams.lock().unwrap();
                        st.by_channel.remove(&ch);
                        st.early.remove(&ch);
                    }
                    _ => {}
                }
            }
            // hc went away: end the client's connection too, so it reconnects.
            pending.lock().unwrap().clear();
            eprintln!("battleground-hc: lost the hc connection");
            std::process::exit(1);
        });
        Ok(hc)
    }

    fn call(&self, method: &str, params: Value) -> Reply {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let gone = |m: String| HcErr { kind: "unavailable".into(), message: m };
        write_to(&self.w, &frame(0, DATA, msg.to_string().as_bytes())).map_err(|e| gone(e.to_string()))?;
        rx.recv().map_err(|_| gone("hc connection closed".into()))?
    }

    fn frame(&self, channel: u32, kind: u8, payload: &[u8]) {
        let _ = write_to(&self.w, &frame(channel, kind, payload));
    }
}

// ----- documents -----

#[derive(Serialize, Deserialize, Default, Clone)]
struct CardsDoc {
    next: CardId,
    cards: Vec<Card>,
}

#[derive(Serialize, Deserialize, Default, Clone)]
struct MailDoc {
    next: MailId,
    mail: Vec<Mail>,
}

// ----- the bridge -----

#[derive(Default)]
struct State {
    /// Live terminals, kept current from events once subscribed.
    terms: HashMap<SessionId, Value>,
    mail: Vec<Mail>,
    /// Mail ids up to here have been announced to the client (MailSent).
    mail_told: MailId,
    /// Sessions the client attached to (attached again after a restart).
    attached: HashSet<SessionId>,
    channels: HashMap<SessionId, u32>,
    cells: HashMap<SessionId, (u16, u16)>,
    /// Last size sent per session (saved as the `bg.size` label).
    sizes: HashMap<SessionId, (u16, u16)>,
    subscribed: bool,
}

struct Bridge {
    hc: Hc,
    out: mpsc::Sender<DaemonMsg>,
    via: Vec<String>,
    /// Reached through `--via`: this machine's paths mean nothing there.
    remote: bool,
    state: Mutex<State>,
}

/// A session's state from its record: the newest of what its hooks said
/// (`bg.state` label) and what the program said itself (OSC 7501), else the
/// window title.
fn attention(rec: &Value) -> Attention {
    let labels = &rec["labels"];
    let label = |k: &str| labels.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
    // Hook reports belong to the program that made them: a shell hc started
    // in its place (after a crash or restart) hasn't said anything yet.
    let same_program = rec["pid"].as_u64().is_some_and(|pid| label("bg.pid").and_then(|p| p.parse().ok()) == Some(pid));
    let hook = label("bg.state").filter(|_| same_program).and_then(|s| s.parse::<AgentState>().ok()).map(|state| {
        let since = label("bg.since").and_then(|s| s.parse().ok()).unwrap_or(0);
        (state, label("bg.kind").map(String::from), label("bg.msg").map(String::from), since, Signal::Hook)
    });
    let native = rec.get("status").filter(|s| s.is_object()).and_then(|s| {
        let word = s.get("state")?.as_str()?;
        let (state, kind) = match word {
            "working" => (AgentState::Working, None),
            "blocked" => (AgentState::Blocked, None),
            "error" => (AgentState::Blocked, Some("error".to_string())),
            "done" => (AgentState::Done, None),
            "idle" => (AgentState::Idle, None),
            _ => return None,
        };
        let kind = s.get("kind").and_then(Value::as_str).map(String::from).or(kind);
        let msg = s.get("msg").and_then(Value::as_str).filter(|m| !m.is_empty()).map(String::from);
        let since = rec.get("status_ms").and_then(Value::as_u64).unwrap_or(0);
        Some((state, kind, msg, since, Signal::ProgramStatus))
    });
    let title = rec.get("title").and_then(Value::as_str).unwrap_or("");
    let from_title = match title.chars().next() {
        // Claude Code's title: a braille spinner while working, ✳ when idle.
        Some(c) if ('\u{2800}'..='\u{28ff}').contains(&c) => Some(AgentState::Working),
        Some('✳') => Some(AgentState::Idle),
        _ => None,
    }
    .map(|s| (s, None, None, 0, Signal::Title));
    let best = match (hook, native) {
        (Some(h), Some(n)) => Some(if n.3 > h.3 { n } else { h }),
        (h, n) => h.or(n),
    }
    .or(from_title);
    let Some((mut state, kind, message, since, signal)) = best else { return Attention::default() };
    let seen: u64 = label("bg.seen").and_then(|s| s.parse().ok()).unwrap_or(0);
    if state == AgentState::Done && seen >= since {
        state = AgentState::Idle;
    }
    Attention { state, kind, message, signal: Some(signal), since_ms: since }
}

fn info(id: SessionId, rec: &Value, mail: &[Mail]) -> SessionInfo {
    let labels = &rec["labels"];
    let label = |k: &str| labels.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
    let str_of = |k: &str| rec.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let argv: Vec<String> = rec["argv"].as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default();
    let pwd = rec.pointer("/foreground/cwd").and_then(Value::as_str).map(String::from).unwrap_or_else(|| str_of("cwd"));
    SessionInfo {
        id,
        name: label("bg.name").or_else(|| rec.get("name").and_then(Value::as_str).map(String::from)).unwrap_or_default(),
        role: label("bg.role"),
        tags: label("bg.tags").map(|t| t.split(',').map(String::from).collect()).unwrap_or_default(),
        parent: rec.get("parent").and_then(Value::as_str).and_then(parse_addr),
        command: argv.join(" "),
        title: str_of("title"),
        pwd,
        cols: rec["cols"].as_u64().unwrap_or(80) as u16,
        rows: rec["rows"].as_u64().unwrap_or(24) as u16,
        alive: rec["state"] == "live",
        meta: label("bg.meta").unwrap_or_default(),
        attention: attention(rec),
        unread: mail.iter().filter(|m| m.to == id && !m.read).count() as u32,
    }
}

fn live_local(rec: &Value) -> Option<SessionId> {
    if rec["state"] != "live" {
        return None;
    }
    parse_addr(rec["address"].as_str()?)
}

impl Bridge {
    fn send(&self, m: DaemonMsg) {
        let _ = self.out.send(m);
    }

    fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.hc.call(method, params).with_context(|| format!("hc {method}"))
    }

    fn label(&self, id: SessionId, labels: Value) -> Result<()> {
        self.call("terminal.label", json!({"terminal": addr(id), "labels": labels}))?;
        Ok(())
    }

    fn record(&self, id: SessionId) -> Result<Value> {
        self.call("terminal.get", json!({"terminal": addr(id)}))
    }

    /// Live terminals on this core.
    fn records(&self) -> Result<Vec<(SessionId, Value)>> {
        let r = self.call("terminal.list", json!({}))?;
        Ok(r["terminals"].as_array().into_iter().flatten().filter_map(|t| Some((live_local(t)?, t.clone()))).collect())
    }

    fn sessions(&self) -> Result<Vec<SessionInfo>> {
        let recs = self.records()?;
        let mail = self.doc::<MailDoc>(MAIL_DOC)?.0.mail;
        let list = recs.iter().map(|(id, r)| info(*id, r, &mail)).collect();
        self.state.lock().unwrap().mail = mail;
        Ok(list)
    }

    fn doc<T: DeserializeOwned + Default>(&self, name: &str) -> Result<(T, u64)> {
        let r = self.call("doc.get", json!({"name": name}))?;
        let version = r["version"].as_u64().unwrap_or(0);
        let value = match r.get("value") {
            None | Some(Value::Null) => T::default(),
            Some(v) => serde_json::from_value(v.clone()).with_context(|| format!("document {name}"))?,
        };
        Ok((value, version))
    }

    /// Read, change and write a document, again if someone else wrote it meanwhile.
    fn update_doc<T: DeserializeOwned + Serialize + Default, R>(
        &self,
        name: &str,
        mut change: impl FnMut(&mut T) -> Result<R>,
    ) -> Result<(R, T)> {
        for _ in 0..20 {
            let (mut value, version) = self.doc::<T>(name)?;
            let r = change(&mut value)?;
            match self.hc.call("doc.set", json!({"name": name, "value": value, "version": version})) {
                Ok(_) => return Ok((r, value)),
                Err(e) if e.kind == "conflict" => continue,
                Err(e) => return Err(anyhow!(e)).context("hc doc.set"),
            }
        }
        bail!("document {name}: too many conflicting writes")
    }

    fn update_cards(&self, change: impl FnMut(&mut CardsDoc) -> Result<()>) -> Result<()> {
        self.update_doc(CARDS_DOC, change).map(|_| ())
    }

    fn handle(self: &Arc<Self>, msg: ClientMsg) -> Result<()> {
        match msg {
            ClientMsg::Hello { version } => {
                if version != PROTOCOL_VERSION {
                    self.send(DaemonMsg::Error { message: format!("protocol mismatch: hc bridge {PROTOCOL_VERSION}, client {version}") });
                }
                self.send(DaemonMsg::Hello { version: PROTOCOL_VERSION, hostname: format!("{} (hc)", hostname()) });
            }
            ClientMsg::List => {
                let list = self.sessions()?;
                self.send(DaemonMsg::Sessions(list));
            }
            ClientMsg::Create(spec) => {
                let id = self.create(spec)?;
                self.send(DaemonMsg::Created { id });
            }
            ClientMsg::Attach { id } => self.attach(id)?,
            ClientMsg::Detach { id } => {
                let mut st = self.state.lock().unwrap();
                st.attached.remove(&id);
                if let Some(ch) = st.channels.remove(&id) {
                    self.hc.frame(ch, CLOSE, b"");
                }
            }
            ClientMsg::Input { id, data } => {
                let ch = self.state.lock().unwrap().channels.get(&id).copied();
                let ch = match ch {
                    Some(ch) => ch,
                    None => self.typing_channel(id)?,
                };
                self.hc.frame(ch, DATA, &data);
            }
            ClientMsg::Resize { id, cols, rows, cell_width, cell_height } => {
                let mut st = self.state.lock().unwrap();
                let Some(&ch) = st.channels.get(&id) else { return Ok(()) };
                let mut size = cols.to_le_bytes().to_vec();
                size.extend_from_slice(&rows.to_le_bytes());
                self.hc.frame(ch, RESIZE, &size);
                if cell_width > 0 && st.cells.insert(id, (cell_width, cell_height)) != Some((cell_width, cell_height)) {
                    self.hc.frame(ch, FACTS, json!({"cell": [cell_width, cell_height]}).to_string().as_bytes());
                }
                // Remembered for the next attach (see `attach`).
                if st.sizes.insert(id, (cols, rows)) != Some((cols, rows)) && st.terms.get(&id).is_some_and(ours) {
                    drop(st);
                    self.label(id, json!({"bg.size": format!("{cols},{rows}")}))?;
                }
            }
            // Layout only. hc reports it back as a labels event; the app
            // ignores meta on sessions it already shows.
            ClientMsg::SetMeta { id, meta } => self.label(id, json!({"bg.meta": meta}))?,
            ClientMsg::Update { id, name, role, add_tags, remove_tags } => {
                let rec = self.record(id)?;
                let mut labels = serde_json::Map::new();
                if let Some(name) = name {
                    labels.insert("bg.name".into(), json!(name));
                }
                if let Some(role) = role {
                    labels.insert("bg.role".into(), json!(role.unwrap_or_default()));
                }
                if !add_tags.is_empty() || !remove_tags.is_empty() {
                    let mut tags = info(id, &rec, &[]).tags;
                    tags.retain(|t| !remove_tags.contains(t));
                    for t in add_tags {
                        if !tags.contains(&t) {
                            tags.push(t);
                        }
                    }
                    labels.insert("bg.tags".into(), json!(tags.join(",")));
                }
                self.label(id, Value::Object(labels))?;
            }
            ClientMsg::Kill { id } => {
                self.call("terminal.kill", json!({"terminal": addr(id)}))?;
                // Our sessions go away when they end; hc would keep the record a day.
                let _ = self.hc.call("terminal.rm", json!({"terminal": addr(id)}));
            }
            ClientMsg::SetStatus { id, state, kind, message } => {
                let pid = self.record(id)?["pid"].to_string();
                let mut labels = match state {
                    AgentState::Unknown => json!({"bg.state": "", "bg.kind": "", "bg.msg": "", "bg.since": ""}),
                    s => json!({
                        "bg.state": format!("{s:?}").to_lowercase(),
                        "bg.kind": kind.unwrap_or_default(),
                        "bg.msg": message.unwrap_or_default(),
                        "bg.since": now_ms().to_string(),
                    }),
                };
                labels["bg.pid"] = json!(pid);
                self.label(id, labels)?;
            }
            ClientMsg::MarkSeen { id } => {
                let rec = self.record(id)?;
                if attention(&rec).state == AgentState::Done {
                    self.label(id, json!({"bg.seen": now_ms().to_string()}))?;
                }
            }
            ClientMsg::SendMail { from, to, body, delivery } => self.send_mail(from, to, body, delivery)?,
            ClientMsg::ReadMail { id, all, mark_read } => {
                let pick = |m: &Mail| m.to == id && (all || !m.read);
                let out = if mark_read {
                    let (out, doc) = self.update_doc::<MailDoc, _>(MAIL_DOC, |doc| {
                        let out: Vec<Mail> = doc.mail.iter().filter(|m| pick(m)).cloned().collect();
                        for m in doc.mail.iter_mut().filter(|m| pick(m)) {
                            m.read = true;
                        }
                        prune(&mut doc.mail);
                        Ok(out)
                    })?;
                    self.state.lock().unwrap().mail = doc.mail;
                    out
                } else {
                    self.doc::<MailDoc>(MAIL_DOC)?.0.mail.into_iter().filter(|m| pick(m)).collect()
                };
                self.send(DaemonMsg::Mail(out));
            }
            ClientMsg::Subscribe => {
                let first = !std::mem::replace(&mut self.state.lock().unwrap().subscribed, true);
                if first {
                    self.subscribe()?;
                }
                self.send(DaemonMsg::Cards(self.doc::<CardsDoc>(CARDS_DOC)?.0.cards));
            }
            ClientMsg::ReadScreen { id, scrollback } => {
                let lines = if scrollback { 100_000 } else { 0 };
                let r = self.call("terminal.read", json!({"terminal": addr(id), "lines": lines}))?;
                let text = r["text"].as_str().unwrap_or("").to_string();
                self.send(DaemonMsg::Screen { id, text });
            }
            ClientMsg::ListCards => self.send(DaemonMsg::Cards(self.doc::<CardsDoc>(CARDS_DOC)?.0.cards)),
            ClientMsg::AddCard { text, color, session, author, meta } => {
                if let Some(s) = session {
                    self.record(s).with_context(|| format!("no session {s}"))?;
                }
                let (id, _) = self.update_doc::<CardsDoc, _>(CARDS_DOC, |doc| {
                    let id = doc.next.max(1);
                    doc.next = id + 1;
                    doc.cards.push(Card { id, text: text.clone(), color, session, author, meta: meta.clone(), archived: false });
                    Ok(id)
                })?;
                self.send(DaemonMsg::CardCreated { id });
            }
            ClientMsg::RemoveCard { id } => self.update_cards(|doc| {
                let before = doc.cards.len();
                doc.cards.retain(|c| c.id != id);
                if doc.cards.len() == before { Err(anyhow!("no card {id}")) } else { Ok(()) }
            })?,
            ClientMsg::SetCardText { id, text } => self.update_cards(|doc| {
                doc.cards.iter_mut().find(|c| c.id == id).map(|c| c.text = text.clone()).ok_or_else(|| anyhow!("no card {id}"))
            })?,
            ClientMsg::ArchiveCard { id, archived } => self.update_cards(|doc| {
                doc.cards.iter_mut().find(|c| c.id == id).map(|c| c.archived = archived).ok_or_else(|| anyhow!("no card {id}"))
            })?,
            ClientMsg::SetCardMeta { id, meta } => self.update_cards(|doc| {
                if let Some(c) = doc.cards.iter_mut().find(|c| c.id == id) {
                    c.meta = meta.clone();
                }
                Ok(())
            })?,
            ClientMsg::SetRestore { id, argv, cwd } => {
                let argv = if argv.is_empty() { String::new() } else { serde_json::to_string(&argv)? };
                // The program it was set for: a different pid later means hc
                // replaced it with a fresh shell (see `restore`).
                let pid = self.record(id)?["pid"].to_string();
                self.label(id, json!({"bg.restore": argv, "bg.restore_cwd": cwd.unwrap_or_default(), "bg.restore_pid": pid}))?;
            }
            ClientMsg::Ping { nonce } => self.send(DaemonMsg::Pong { nonce }),
        }
        Ok(())
    }

    fn create(&self, spec: CreateSpec) -> Result<SessionId> {
        let mut env = serde_json::Map::new();
        for (k, v) in [
            ("TERM", "xterm-256color"),
            ("COLORTERM", "truecolor"),
            ("TERM_PROGRAM", "battleground"),
            // `bgr` in an hc terminal finds its session through HC_TERMINAL_ID;
            // blank these in case the core itself started inside Battleground.
            (battleground_proto::ENV_SESSION_ID, ""),
            (battleground_proto::ENV_SOCKET, ""),
        ] {
            env.insert(k.into(), json!(v));
        }
        if !self.remote
            && let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf()))
        {
            // `bgr` is built next to battleground-hc.
            let path = std::env::var("PATH").unwrap_or_default();
            env.insert("PATH".into(), json!(format!("{}:{path}", dir.display())));
        }
        for (k, v) in &spec.env {
            env.insert(k.clone(), json!(v));
        }
        let mut labels = serde_json::Map::new();
        let (cols, rows) = if spec.cols > 0 && spec.rows > 0 { (spec.cols, spec.rows) } else { DEFAULT_SIZE };
        // Marks terminals Battleground made, so it never cleans up others (e.g. Herdr's).
        labels.insert("bg".into(), json!("1"));
        labels.insert("bg.size".into(), json!(format!("{cols},{rows}")));
        for (k, v) in [("bg.name", spec.name.clone()), ("bg.role", spec.role.clone().unwrap_or_default()), ("bg.tags", spec.tags.join(",")), ("bg.meta", spec.meta.clone())] {
            if !v.is_empty() {
                labels.insert(k.into(), json!(v));
            }
        }
        let cwd = spec.cwd.clone().or_else(|| (!self.remote).then(|| std::env::var("HOME").ok()).flatten());
        let mut params = json!({
            "argv": std::iter::once(spec.program.clone()).chain(spec.args.iter().cloned()).collect::<Vec<_>>(),
            "cwd": cwd,
            "env": env,
            "labels": labels,
            // A shell comes back in the same folder if the program is lost (crash, reboot).
            "keep": true,
            // Agents talk with mail, not hc's notes; workers outlive their orchestrator.
            "no_notify": true,
            "outlive_parent": true,
        });
        match spec.parent {
            Some(p) => params["parent"] = json!(addr(p)),
            None => params["no_parent"] = json!(true),
        }
        // hc's own name too, when it fits its rules, so `hc send worker-3` works.
        let fits = !spec.name.is_empty()
            && spec.name.len() <= 32
            && spec.name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_.".contains(c))
            && parse_addr(&spec.name).is_none();
        let run = |params: &Value| self.hc.call("terminal.run", params.clone());
        let r = if fits {
            let mut named = params.clone();
            named["name"] = json!(spec.name);
            run(&named).or_else(|_| run(&params))
        } else {
            run(&params)
        }
        .map_err(|e| anyhow!("create: {e}"))?;
        parse_addr(r["address"].as_str().unwrap_or("")).ok_or_else(|| anyhow!("create: unexpected address {}", r["address"]))
    }

    /// Attach: an empty Snapshot at the terminal's size (the client starts a
    /// fresh terminal), then hc's first paint and live output as Output.
    fn attach(&self, id: SessionId) -> Result<()> {
        let rec = self.record(id)?;
        // The size the client last gave it (with no viewer, hc runs it at
        // its headless size, 200x120 by default).
        let wanted = rec.pointer("/labels/bg.size").and_then(Value::as_str).and_then(|s| {
            let (c, r) = s.split_once(',')?;
            Some((c.parse::<u16>().ok()?, r.parse::<u16>().ok()?))
        });
        let (cols, rows) = wanted.unwrap_or((rec["cols"].as_u64().unwrap_or(80) as u16, rec["rows"].as_u64().unwrap_or(24) as u16));
        let mut params = json!({"terminal": addr(id), "cols": cols, "rows": rows});
        if let Some((w, h)) = self.state.lock().unwrap().cells.get(&id) {
            params["display"] = json!({"cell": [w, h]});
        }
        let r = self.call("terminal.attach", params)?;
        let ch = r["channel"].as_u64().context("attach: no channel")? as u32;
        if wanted.is_some() {
            let mut size = cols.to_le_bytes().to_vec();
            size.extend_from_slice(&rows.to_le_bytes());
            self.hc.frame(ch, RESIZE, &size);
        }
        {
            let mut st = self.state.lock().unwrap();
            if let Some(old) = st.channels.insert(id, ch) {
                self.hc.frame(old, CLOSE, b"");
            }
            st.attached.insert(id);
            st.sizes.insert(id, (cols, rows));
        }
        // Not empty: the client reads an empty feed as "exited". hc's first paint follows.
        self.send(DaemonMsg::Snapshot { id, cols, rows, data: b"\x1b[0m".to_vec() });
        let mut streams = self.hc.streams.lock().unwrap();
        for data in streams.early.remove(&ch).unwrap_or_default() {
            self.send(DaemonMsg::Output { id, data });
        }
        streams.by_channel.insert(ch, Some(id));
        Ok(())
    }

    /// A channel to type into a session the client didn't attach to (`bgr type`).
    fn typing_channel(&self, id: SessionId) -> Result<u32> {
        let rec = self.record(id)?;
        let (cols, rows) = (rec["cols"].as_u64().unwrap_or(80), rec["rows"].as_u64().unwrap_or(24));
        let r = self.call("terminal.attach", json!({"terminal": addr(id), "cols": cols, "rows": rows}))?;
        let ch = r["channel"].as_u64().context("attach: no channel")? as u32;
        let mut streams = self.hc.streams.lock().unwrap();
        streams.early.remove(&ch);
        streams.by_channel.insert(ch, None);
        self.state.lock().unwrap().channels.insert(id, ch);
        Ok(ch)
    }

    fn send_mail(&self, from: Option<SessionId>, to: Address, body: String, delivery: Delivery) -> Result<()> {
        let recs = self.records()?;
        let infos: Vec<SessionInfo> = recs.iter().map(|(id, r)| info(*id, r, &[])).collect();
        let recipients: Vec<&SessionInfo> = infos
            .iter()
            .filter(|i| Some(i.id) != from || matches!(to, Address::Session(_)))
            .filter(|i| match &to {
                Address::Session(id) => i.id == *id,
                Address::Name(n) => &i.name == n,
                Address::Role(r) => i.role.as_deref() == Some(r.as_str()),
                Address::Tag(t) => i.tags.contains(t),
                Address::All => true,
            })
            .collect();
        if recipients.is_empty() {
            bail!("no recipients for {to:?}");
        }
        let from_name = match from.and_then(|f| infos.iter().find(|i| i.id == f)) {
            Some(i) if !i.name.is_empty() => i.name.clone(),
            Some(i) => format!("session {}", i.id),
            None => "user".into(),
        };
        let address = match &to {
            Address::Session(id) => id.to_string(),
            Address::Name(n) => n.clone(),
            Address::Role(r) => format!("role:{r}"),
            Address::Tag(t) => format!("tag:{t}"),
            Address::All => "all".into(),
        };
        let now = now_ms();
        // Hold the state lock across the write, so the event for our own
        // write can't announce these a second time.
        let mut st = self.state.lock().unwrap();
        let (sent, doc) = self.update_doc::<MailDoc, _>(MAIL_DOC, |doc| {
            let mut sent = Vec::new();
            for r in &recipients {
                let id = doc.next.max(1);
                doc.next = id + 1;
                let m = Mail { id, from, from_name: from_name.clone(), to: r.id, address: address.clone(), body: body.clone(), sent_ms: now, delivery, read: false };
                doc.mail.push(m.clone());
                sent.push(m);
            }
            prune(&mut doc.mail);
            Ok(sent)
        })?;
        st.mail_told = st.mail_told.max(sent.iter().map(|m| m.id).max().unwrap_or(0));
        st.mail = doc.mail;
        drop(st);
        for m in &sent {
            let Some(r) = recipients.iter().find(|r| r.id == m.to) else { continue };
            let hooked_and_busy = r.attention.state == AgentState::Working && r.attention.signal == Some(Signal::Hook);
            let text = match delivery {
                Delivery::Inject => Some(format!("[mail from {from_name}] {body}")),
                Delivery::Auto if !hooked_and_busy => Some(format!("{MAIL_NUDGE} {from_name}. Run `bgr mail read` and act on it.")),
                _ => None,
            };
            // hc holds typing while the program is blocked (not forced), so a
            // message can't answer a permission prompt.
            if let Some(text) = text
                && self.hc.call("terminal.send", json!({"terminal": addr(m.to), "text": text})).is_ok()
                && delivery == Delivery::Inject
            {
                let id = m.id;
                let _ = self.update_doc::<MailDoc, _>(MAIL_DOC, |doc| {
                    doc.mail.iter_mut().filter(|x| x.id == id).for_each(|x| x.read = true);
                    Ok(())
                });
            }
        }
        self.send(DaemonMsg::MailSent(sent));
        Ok(())
    }

    /// Follow hc's events on a second (plain) connection and pass them on as
    /// SessionChanged / SessionRemoved / Exited / Cards / MailSent.
    fn subscribe(self: &Arc<Self>) -> Result<()> {
        let (child, mut w, mut r) = spawn_connect(&self.via, json!({"generation": 1}))?;
        writeln!(w, "{}", json!({"jsonrpc": "2.0", "id": 1, "method": "events.subscribe", "params": {}}))?;
        w.flush()?;
        let mut line = String::new();
        r.read_line(&mut line).context("events.subscribe")?;
        let reply: Value = serde_json::from_str(&line).context("events.subscribe")?;
        let snapshot = reply.get("result").context("events.subscribe failed")?;
        {
            let mail = self.doc::<MailDoc>(MAIL_DOC)?.0.mail;
            let mut st = self.state.lock().unwrap();
            st.terms = terms_of(snapshot);
            st.mail_told = st.mail_told.max(mail.iter().map(|m| m.id).max().unwrap_or(0));
            st.mail = mail;
        }
        // Shells hc already restarted before we were listening.
        let me = self.clone();
        let terms: Vec<(SessionId, Value)> = self.state.lock().unwrap().terms.iter().map(|(k, v)| (*k, v.clone())).collect();
        std::thread::spawn(move || terms.into_iter().for_each(|(id, rec)| me.restore(id, &rec)));
        let me = self.clone();
        std::thread::spawn(move || {
            let _keep = (child, w);
            let mut line = String::new();
            loop {
                line.clear();
                match r.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                if let Err(e) = me.on_event(&v) {
                    eprintln!("battleground-hc: event: {e:#}");
                }
            }
            eprintln!("battleground-hc: lost the hc event stream");
            std::process::exit(1);
        });
        Ok(())
    }

    fn on_event(self: &Arc<Self>, v: &Value) -> Result<()> {
        if std::env::var_os("BG_HC_DEBUG").is_some() {
            eprintln!("hc event: {v}");
        }
        let params = &v["params"];
        match v["method"].as_str() {
            Some("event") => {}
            Some("missed") => {
                let fresh = terms_of(params);
                let mut st = self.state.lock().unwrap();
                let gone: Vec<SessionId> = st.terms.keys().filter(|id| !fresh.contains_key(id)).copied().collect();
                st.terms = fresh;
                for id in gone {
                    self.send(DaemonMsg::SessionRemoved { id });
                }
                for (id, rec) in &st.terms {
                    self.send(DaemonMsg::SessionChanged(info(*id, rec, &st.mail)));
                }
                drop(st);
                self.on_doc(CARDS_DOC)?;
                return self.on_doc(MAIL_DOC);
            }
            _ => return Ok(()),
        }
        let kind = params["type"].as_str().unwrap_or("");
        let data = &params["data"];
        if kind == "doc" {
            if params.get("machine").is_none() {
                self.on_doc(data["name"].as_str().unwrap_or(""))?;
            }
            return Ok(());
        }
        let Some(id) = params["terminal"].as_str().and_then(parse_addr) else { return Ok(()) };
        let mut st = self.state.lock().unwrap();
        match kind {
            "created" | "restarted" => {
                st.terms.insert(id, data.clone());
            }
            "removed" => {
                st.terms.remove(&id);
                st.channels.remove(&id);
                st.attached.remove(&id);
                self.send(DaemonMsg::SessionRemoved { id });
                return Ok(());
            }
            "finished" => {
                let ours = st.terms.get(&id).is_some_and(ours);
                st.terms.remove(&id);
                st.channels.remove(&id);
                st.attached.remove(&id);
                drop(st);
                self.send(DaemonMsg::Exited { id });
                self.send(DaemonMsg::SessionRemoved { id });
                // Our sessions go away when they end.
                if ours {
                    let me = self.clone();
                std::thread::spawn(move || drop(me.hc.call("terminal.rm", json!({"terminal": addr(id)}))));
                }
                return Ok(());
            }
            _ => {
                let Some(rec) = st.terms.get_mut(&id) else { return Ok(()) };
                match kind {
                    "foreground" => rec["foreground"] = data.clone(),
                    "lost" => {
                        merge(rec, data);
                        rec["pid"] = Value::Null;
                        rec["foreground"] = Value::Null;
                    }
                    "status" => {
                        merge(rec, data);
                        rec["status_ms"] = json!(now_ms());
                    }
                    _ => merge(rec, data),
                }
            }
        }
        let rec = st.terms.get(&id).cloned().unwrap_or(Value::Null);
        self.send(DaemonMsg::SessionChanged(info(id, &rec, &st.mail)));
        let reattach = kind == "restarted" && st.attached.contains(&id);
        drop(st);
        if kind == "restarted" {
            // Off this thread: these calls wait for replies.
            let me = self.clone();
            std::thread::spawn(move || {
                if reattach && let Err(e) = me.attach(id) {
                    eprintln!("battleground-hc: attach t{id} again: {e:#}");
                }
                me.restore(id, &rec);
            });
        }
        Ok(())
    }

    /// A kept terminal came back as a fresh shell (its pid isn't the one
    /// the restore command was set for): type that command (Claude:
    /// `claude --resume <id>`) into it, once. Checked on `restarted` and on
    /// subscribing, since hc restarts parked terminals when it starts, maybe
    /// before anyone listens.
    fn restore(&self, id: SessionId, rec: &Value) {
        let labels = &rec["labels"];
        let Some(argv) = labels.get("bg.restore").and_then(Value::as_str).and_then(|s| serde_json::from_str::<Vec<String>>(s).ok()) else {
            return;
        };
        let pid = rec["pid"].to_string();
        let label = |k: &str| labels.get(k).and_then(Value::as_str).unwrap_or("");
        if rec["pid"].is_null() || label("bg.restore_pid") == pid || label("bg.restored") == pid {
            return;
        }
        if self.label(id, json!({"bg.restored": pid})).is_err() {
            return;
        }
        let mut line = argv.iter().map(|a| sh_quote(a)).collect::<Vec<_>>().join(" ");
        if let Some(cwd) = labels.get("bg.restore_cwd").and_then(Value::as_str).filter(|c| !c.is_empty()) {
            line = format!("cd {} && {line}", sh_quote(cwd));
        }
        // Wait until the shell can take it.
        let _ = self.hc.call("terminal.wait", json!({"terminal": addr(id), "timeout": 5}));
        if let Err(e) = self.hc.call("terminal.send", json!({"terminal": addr(id), "text": line, "force": true})) {
            eprintln!("battleground-hc: restore t{id}: {e}");
        }
    }

    fn on_doc(&self, name: &str) -> Result<()> {
        match name {
            CARDS_DOC => self.send(DaemonMsg::Cards(self.doc::<CardsDoc>(CARDS_DOC)?.0.cards)),
            MAIL_DOC => {
                let mail = self.doc::<MailDoc>(MAIL_DOC)?.0.mail;
                let mut st = self.state.lock().unwrap();
                let fresh: Vec<Mail> = mail.iter().filter(|m| m.id > st.mail_told).cloned().collect();
                st.mail_told = st.mail_told.max(fresh.iter().map(|m| m.id).max().unwrap_or(0));
                let unread = |mail: &[Mail], id| mail.iter().filter(|m| m.to == id && !m.read).count();
                let changed: Vec<SessionId> =
                    st.terms.keys().filter(|&&id| unread(&st.mail, id) != unread(&mail, id)).copied().collect();
                st.mail = mail;
                for id in changed {
                    if let Some(rec) = st.terms.get(&id) {
                        self.send(DaemonMsg::SessionChanged(info(id, rec, &st.mail)));
                    }
                }
                if !fresh.is_empty() {
                    self.send(DaemonMsg::MailSent(fresh));
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn terms_of(snapshot: &Value) -> HashMap<SessionId, Value> {
    snapshot["terminals"].as_array().into_iter().flatten().filter_map(|t| Some((live_local(t)?, t.clone()))).collect()
}

/// Set each field of `data` on `rec`.
fn merge(rec: &mut Value, data: &Value) {
    if let (Some(rec), Some(data)) = (rec.as_object_mut(), data.as_object()) {
        for (k, v) in data {
            rec.insert(k.clone(), v.clone());
        }
    }
}

/// Keep unread mail, and the latest read mail per recipient.
fn prune(mail: &mut Vec<Mail>) {
    let mut read_seen: HashMap<SessionId, usize> = HashMap::new();
    let mut keep: Vec<bool> = vec![true; mail.len()];
    for (i, m) in mail.iter().enumerate().rev() {
        if m.read {
            let n = read_seen.entry(m.to).or_default();
            *n += 1;
            keep[i] = *n <= KEEP_READ_MAIL;
        }
    }
    let mut i = 0;
    mail.retain(|_| {
        i += 1;
        keep[i - 1]
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attention_takes_the_newest_signal_and_seen_done_is_idle() {
        let rec = json!({
            "labels": {"bg.state": "working", "bg.since": "100", "bg.pid": "9"}, "pid": 9,
            "status": {"state": "done", "app": "claude"}, "status_ms": 200,
        });
        let a = attention(&rec);
        assert_eq!((a.state, a.signal), (AgentState::Done, Some(Signal::ProgramStatus)));
        let mut seen = rec.clone();
        seen["labels"]["bg.seen"] = json!("250");
        assert_eq!(attention(&seen).state, AgentState::Idle);
        let mut hook_newer = rec.clone();
        hook_newer["labels"]["bg.since"] = json!("300");
        assert_eq!(attention(&hook_newer).signal, Some(Signal::Hook));
        // Another program now (hc restarted it as a shell): its hook state is stale.
        let mut replaced = hook_newer.clone();
        replaced["pid"] = json!(10);
        replaced["status"] = Value::Null;
        assert_eq!(attention(&replaced).state, AgentState::Unknown);
        assert_eq!(attention(&json!({"labels": {}, "title": "⠂ thinking"})).state, AgentState::Working);
        assert_eq!(attention(&json!({"labels": {}})).state, AgentState::Unknown);
    }

    #[test]
    fn info_reads_labels() {
        let rec = json!({
            "address": "t4", "state": "live", "argv": ["claude", "-c"], "cwd": "/a", "cols": 90, "rows": 20,
            "parent": "t2", "title": "x", "foreground": {"cwd": "/b"},
            "labels": {"bg.name": "worker-1", "bg.role": "worker", "bg.tags": "a,b", "bg.meta": "1,2,-"},
        });
        let i = info(4, &rec, &[]);
        assert_eq!((i.name.as_str(), i.role.as_deref(), i.tags.len(), i.parent), ("worker-1", Some("worker"), 2, Some(2)));
        assert_eq!((i.pwd.as_str(), i.command.as_str(), i.meta.as_str(), i.cols), ("/b", "claude -c", "1,2,-", 90));
        assert_eq!(parse_addr("box/t3"), None);
    }

    #[test]
    fn quoting() {
        assert_eq!(sh_quote("claude"), "claude");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
        assert_eq!(sh_quote(r#"["a"]"#), r#"'["a"]'"#);
    }
}

/// Made by Battleground (see `create`), as opposed to Herdr or `hc run`.
fn ours(rec: &Value) -> bool {
    rec["labels"]["bg"].as_str() == Some("1")
}
