//! battleground-hc against a real herdr-core, in its own session, socket and
//! state (never the user's). Skipped when `herdr-core` isn't on PATH (or
//! `BG_TEST_HC` doesn't name one).

use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use battleground_proto::{AgentState, CardColor, ClientMsg, CreateSpec, DaemonMsg, PROTOCOL_VERSION, Signal, read_frame, write_frame};

fn hc_bin() -> Option<String> {
    if let Ok(b) = std::env::var("BG_TEST_HC") {
        return Some(b);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join("herdr-core")).find(|p| p.is_file()).map(|p| p.display().to_string())
}

/// An isolated core: removed (and stopped) on drop.
struct Core {
    dir: PathBuf,
    hc: String,
}

impl Core {
    fn new(hc: String) -> Self {
        // Short: unix socket paths are limited to ~100 bytes.
        let dir = PathBuf::from(format!("/tmp/bghc-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self { dir, hc }
    }

    fn env(&self, c: &mut Command) {
        c.env("XDG_STATE_HOME", self.dir.join("state"))
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .env("HC_SESSION", "bgtest")
            .env("HC_SOCKET", self.dir.join("hc.sock"))
            .env("BG_HC", &self.hc)
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("HC_TERMINAL_SOCKET")
            .env_remove("HC_TERMINAL_ID");
    }

    fn hc(&self, args: &[&str]) {
        let mut c = Command::new(&self.hc);
        c.args(args).stdout(Stdio::null()).stderr(Stdio::null());
        self.env(&mut c);
        let _ = c.status();
    }

    fn client(&self) -> Client {
        let mut c = Command::new(env!("CARGO_BIN_EXE_battleground-hc"));
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
        self.env(&mut c);
        let mut child = c.spawn().unwrap();
        let w = BufWriter::new(child.stdin.take().unwrap());
        let mut r = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(m) = read_frame::<DaemonMsg>(&mut r) {
                if tx.send(m).is_err() {
                    break;
                }
            }
        });
        let mut client = Client { child, w, rx, nonce: 0 };
        client.send(ClientMsg::Hello { version: PROTOCOL_VERSION });
        client.expect("hello", |m| matches!(m, DaemonMsg::Hello { .. }));
        client
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        self.hc(&["server", "stop"]);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Client {
    child: Child,
    w: BufWriter<std::process::ChildStdin>,
    rx: mpsc::Receiver<DaemonMsg>,
    nonce: u64,
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Client {
    fn send(&mut self, m: ClientMsg) {
        write_frame(&mut self.w, &m).unwrap();
    }

    /// The first message matching `want` within 20s, skipping others.
    fn expect(&mut self, what: &str, mut want: impl FnMut(&DaemonMsg) -> bool) -> DaemonMsg {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(DaemonMsg::Error { message }) => panic!("{what}: error {message}"),
                Ok(m) if want(&m) => return m,
                Ok(_) => {}
                Err(_) => panic!("timed out waiting for {what}"),
            }
        }
    }

    /// Send, then wait until it has been handled.
    fn exec(&mut self, m: ClientMsg) {
        self.send(m);
        self.nonce += 1;
        let n = self.nonce;
        self.send(ClientMsg::Ping { nonce: n });
        self.expect("pong", |m| matches!(m, DaemonMsg::Pong { nonce } if *nonce == n));
    }

    fn create(&mut self, name: &str, script: &str) -> u64 {
        self.send(ClientMsg::Create(CreateSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            cols: 90,
            rows: 20,
            name: name.into(),
            role: Some("worker".into()),
            ..Default::default()
        }));
        match self.expect("created", |m| matches!(m, DaemonMsg::Created { .. })) {
            DaemonMsg::Created { id } => id,
            _ => unreachable!(),
        }
    }

    fn screen(&mut self, id: u64) -> String {
        self.send(ClientMsg::ReadScreen { id, scrollback: false });
        match self.expect("screen", |m| matches!(m, DaemonMsg::Screen { .. })) {
            DaemonMsg::Screen { text, .. } => text,
            _ => unreachable!(),
        }
    }
}

fn wait_for_screen(c: &mut Client, id: u64, needle: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let s = c.screen(id);
        if s.contains(needle) {
            return s;
        }
        assert!(Instant::now() < deadline, "screen of {id} never showed {needle:?}:\n{s}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn sessions_cards_status_and_restore_on_hc() {
    let Some(hc) = hc_bin() else {
        eprintln!("skipped: herdr-core not found");
        return;
    };
    let core = Core::new(hc);
    assert!(Path::new(&core.dir).is_dir());
    let mut c = core.client();
    c.send(ClientMsg::Subscribe);
    c.expect("cards", |m| matches!(m, DaemonMsg::Cards(cards) if cards.is_empty()));

    // Live output and typing through an attach stream.
    let id = c.create("echo", "while :; do echo tick; sleep 0.1; done & while read l; do echo \"got:$l\"; done");
    c.expect("session", |m| matches!(m, DaemonMsg::SessionChanged(i) if i.id == id && i.name == "echo" && i.alive));
    c.send(ClientMsg::Attach { id });
    c.expect("snapshot", |m| matches!(m, DaemonMsg::Snapshot { id: s, cols: 90, rows: 20, data } if *s == id && !data.is_empty()));
    let mut ticks = 0;
    c.expect("ticks", |m| {
        if let DaemonMsg::Output { id: s, data } = m
            && *s == id
        {
            ticks += String::from_utf8_lossy(data).matches("tick").count();
        }
        ticks >= 5
    });
    c.send(ClientMsg::Input { id, data: b"hello\r".to_vec() });
    let mut seen = String::new();
    c.expect("echo", |m| {
        if let DaemonMsg::Output { id: s, data } = m
            && *s == id
        {
            seen.push_str(&String::from_utf8_lossy(data));
        }
        seen.contains("got:hello")
    });

    // Hook status becomes attention.
    c.send(ClientMsg::SetStatus { id, state: AgentState::Blocked, kind: Some("permission".into()), message: None });
    c.expect("blocked", |m| {
        matches!(m, DaemonMsg::SessionChanged(i) if i.id == id && i.attention.state == AgentState::Blocked
            && i.attention.signal == Some(Signal::Hook) && i.attention.kind.as_deref() == Some("permission"))
    });

    // Cards live in an hc document and reach subscribers.
    c.send(ClientMsg::AddCard { text: "note".into(), color: CardColor::Yellow, session: Some(id), author: None, meta: String::new() });
    c.expect("card created", |m| matches!(m, DaemonMsg::CardCreated { id: 1 }));
    c.expect("cards", |m| matches!(m, DaemonMsg::Cards(cards) if cards.len() == 1 && cards[0].session == Some(id)));

    // Kill removes the session.
    let gone = c.create("gone", "sleep 100");
    c.send(ClientMsg::Kill { id: gone });
    c.expect("removed", |m| matches!(m, DaemonMsg::SessionRemoved { id: g } if *g == gone));

    // A session with a restore command, then hc stops (programs end).
    let r = c.create("resumable", "echo first-run; exec sleep 100");
    wait_for_screen(&mut c, r, "first-run");
    c.exec(ClientMsg::SetRestore { id: r, argv: vec!["sh".into(), "-c".into(), "echo RESUMED-$HC_TERMINAL_ID".into()], cwd: None });
    drop(c);
    core.hc(&["server", "stop"]);

    // Next start: kept terminals come back as shells; a subscribed client
    // types the restore command once.
    let mut c = core.client();
    c.send(ClientMsg::List);
    let list = match c.expect("sessions", |m| matches!(m, DaemonMsg::Sessions(_))) {
        DaemonMsg::Sessions(l) => l,
        _ => unreachable!(),
    };
    assert!(list.iter().any(|s| s.id == r && s.name == "resumable"), "{list:?}");
    c.send(ClientMsg::Subscribe);
    wait_for_screen(&mut c, r, &format!("RESUMED-t{r}"));
    // Its saved size survives hc's headless size.
    c.send(ClientMsg::Attach { id: r });
    c.expect("snapshot", |m| matches!(m, DaemonMsg::Snapshot { id: s, cols: 90, rows: 20, .. } if *s == r));
    // Cards outlive the restart too.
    c.send(ClientMsg::ListCards);
    c.expect("cards", |m| matches!(m, DaemonMsg::Cards(cards) if cards.len() == 1));
}
