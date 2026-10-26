//! End-to-end: real daemon binary, unix socket, zsh, detach/reattach.

use std::io::{BufReader, BufWriter};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use battleground_proto::{ClientMsg, CreateSpec, DaemonMsg, PROTOCOL_VERSION, read_frame, write_frame};
use libghostty_vt::{Terminal, TerminalOptions, render::{CellIterator, RenderState, RowIterator}};

struct Daemon {
    child: Child,
    sock: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.sock);
        for ext in ["db", "db-wal", "db-shm", "pid"] {
            let _ = std::fs::remove_file(self.sock.with_extension(ext));
        }
    }
}

fn start_daemon(name: &str) -> Daemon {
    let sock = std::env::temp_dir().join(format!("bg-test-{name}-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&sock);
    let _ = std::fs::remove_file(sock.with_extension("db"));
    start_daemon_at(sock)
}

fn start_daemon_at(sock: PathBuf) -> Daemon {
    let child = Command::new(env!("CARGO_BIN_EXE_battleground-daemon"))
        .arg("serve")
        .env("BATTLEGROUND_SOCKET", &sock)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while UnixStream::connect(&sock).is_err() {
        assert!(Instant::now() < deadline, "daemon didn't start");
        std::thread::sleep(Duration::from_millis(20));
    }
    Daemon { child, sock }
}

struct Client {
    w: BufWriter<UnixStream>,
    r: BufReader<UnixStream>,
}

impl Client {
    fn connect(d: &Daemon) -> Self {
        let s = UnixStream::connect(&d.sock).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut c = Client { w: BufWriter::new(s.try_clone().unwrap()), r: BufReader::new(s) };
        c.send(ClientMsg::Hello { version: PROTOCOL_VERSION });
        assert!(matches!(c.recv(), DaemonMsg::Hello { .. }));
        c
    }
    fn send(&mut self, m: ClientMsg) {
        write_frame(&mut self.w, &m).unwrap();
    }
    fn recv(&mut self) -> DaemonMsg {
        read_frame(&mut self.r).unwrap()
    }
}

fn screen(term: &Terminal<'_, '_>) -> String {
    let mut rs = RenderState::new().unwrap();
    let mut ri = RowIterator::new().unwrap();
    let mut ci = CellIterator::new().unwrap();
    let snap = rs.update(term).unwrap();
    let mut rows = ri.update(&snap).unwrap();
    let mut out = String::new();
    while let Some(row) = rows.next() {
        let mut cells = ci.update(row).unwrap();
        let mut line = String::new();
        while let Some(cell) = cells.next() {
            let g = cell.graphemes().unwrap();
            if g.is_empty() { line.push(' ') } else { line.extend(g) }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// Read Output frames into `term` until `pred(screen)` holds.
fn pump(c: &mut Client, term: &mut Terminal<'_, '_>, pred: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let s = screen(term);
        if pred(&s) {
            return s;
        }
        assert!(Instant::now() < deadline, "timed out; screen:\n{s}");
        match c.recv() {
            DaemonMsg::Output { data, .. } => term.vt_write(&data),
            DaemonMsg::Snapshot { data, .. } => term.vt_write(&data),
            _ => {}
        }
    }
}

#[test]
fn create_detach_reattach_snapshot() {
    let d = start_daemon("reattach");
    let mut c = Client::connect(&d);
    c.send(ClientMsg::Create(CreateSpec { program: "/bin/zsh".into(), args: vec!["-f".into()], cols: 80, rows: 24, meta: "{\"x\":1}".into(), ..Default::default() }));
    let id = match c.recv() { DaemonMsg::Created { id } => id, m => panic!("{m:?}") };
    c.send(ClientMsg::Attach { id });

    let mut term = Terminal::new(TerminalOptions { cols: 80, rows: 24, max_scrollback: 1000 }).unwrap();
    c.send(ClientMsg::Input { id, data: b"PS1='READY> '; for i in $(seq 1 60); do echo line-$i; done; printf '\\033[1;31mRED\\033[0m\\n'\r".to_vec() });
    pump(&mut c, &mut term, |s| s.contains("RED") && s.trim_end().ends_with("READY>"));

    // Disconnect entirely (app quit), then reconnect and reattach.
    drop(c);
    std::thread::sleep(Duration::from_millis(200));
    let mut c = Client::connect(&d);
    c.send(ClientMsg::List);
    match c.recv() {
        DaemonMsg::Sessions(list) => {
            assert_eq!(list.len(), 1);
            assert!(list[0].alive);
            assert_eq!(list[0].meta, "{\"x\":1}");
        }
        m => panic!("{m:?}"),
    }
    c.send(ClientMsg::Attach { id });
    let (snap, cols, rows) = match c.recv() { DaemonMsg::Snapshot { data, cols, rows, .. } => (data, cols, rows), m => panic!("{m:?}") };
    assert_eq!((cols, rows), (80, 24));
    let mut fresh = Terminal::new(TerminalOptions { cols, rows, max_scrollback: 1000 }).unwrap();
    fresh.vt_write(&snap);
    let s = screen(&fresh);
    assert!(s.contains("line-60") && s.contains("RED") && s.contains("READY>"), "restored screen:\n{s}");
    eprintln!("snapshot: {} bytes; scrollback restored: {}", snap.len(), String::from_utf8_lossy(&snap).contains("line-1\r"));

    // The restored terminal keeps working with live output.
    c.send(ClientMsg::Input { id, data: b"echo still-alive\r".to_vec() });
    pump(&mut c, &mut fresh, |s| s.lines().any(|l| l.trim() == "still-alive"));
}

#[test]
fn alt_screen_reattach() {
    let d = start_daemon("alt");
    let mut c = Client::connect(&d);
    c.send(ClientMsg::Create(CreateSpec { program: "/bin/zsh".into(), args: vec!["-f".into()], cols: 80, rows: 24, meta: String::new(), ..Default::default() }));
    let id = match c.recv() { DaemonMsg::Created { id } => id, m => panic!("{m:?}") };
    c.send(ClientMsg::Attach { id });
    let mut term = Terminal::new(TerminalOptions { cols: 80, rows: 24, max_scrollback: 1000 }).unwrap();
    // Like vim: switch to the alternate screen and draw, then wait.
    c.send(ClientMsg::Input { id, data: b"printf '\\033]2;my-title\\033\\\\\\033[5 q'\r".to_vec() });
    c.send(ClientMsg::Input { id, data: b"printf '\\033[?1049h\\033[H\\033[2JFULLSCREEN-APP\\033[10;5Hstatus'; sleep 30\r".to_vec() });
    pump(&mut c, &mut term, |s| s.starts_with("FULLSCREEN-APP"));
    drop(c);

    let mut c = Client::connect(&d);
    c.send(ClientMsg::Attach { id });
    let snap = match c.recv() { DaemonMsg::Snapshot { data, .. } => data, m => panic!("{m:?}") };
    let mut fresh = Terminal::new(TerminalOptions { cols: 80, rows: 24, max_scrollback: 1000 }).unwrap();
    fresh.vt_write(&snap);
    let s = screen(&fresh);
    assert!(s.starts_with("FULLSCREEN-APP"), "alt screen not restored:\n{s}");
    let line10 = s.lines().nth(9).unwrap_or("");
    assert!(line10.starts_with("    status"), "position lost: {line10:?}");
    let alt = fresh.mode(libghostty_vt::terminal::Mode::new(1049, libghostty_vt::terminal::ModeKind::Dec)).unwrap_or(false);
    assert!(alt, "alt-screen mode not restored");
    // Cursor ends right after "status" (row 10, col 11 / 0-based 9,10).
    assert_eq!((fresh.cursor_y().unwrap(), fresh.cursor_x().unwrap()), (9, 10), "cursor position");
    assert_eq!(fresh.title().unwrap(), "my-title");
    let mut rs = RenderState::new().unwrap();
    let shape = rs.update(&fresh).unwrap().cursor_visual_style().unwrap();
    assert!(matches!(shape, libghostty_vt::render::CursorVisualStyle::Bar), "cursor shape {shape:?}");
}

#[test]
fn latency_round_trip() {
    let d = start_daemon("latency");
    let mut c = Client::connect(&d);
    c.send(ClientMsg::Create(CreateSpec { program: "/bin/cat".into(), args: vec![], cols: 80, rows: 24, meta: String::new(), ..Default::default() }));
    let id = match c.recv() { DaemonMsg::Created { id } => id, m => panic!("{m:?}") };
    c.send(ClientMsg::Attach { id });
    assert!(matches!(c.recv(), DaemonMsg::Snapshot { .. }));
    // Keystroke -> daemon -> pty -> echo -> daemon -> client.
    let mut times = Vec::new();
    for i in 0..50u8 {
        let ch = b'a' + (i % 26);
        let t = Instant::now();
        c.send(ClientMsg::Input { id, data: vec![ch] });
        loop {
            if let DaemonMsg::Output { data, .. } = c.recv()
                && data.contains(&ch)
            {
                break;
            }
        }
        times.push(t.elapsed().as_secs_f64() * 1000.);
    }
    times.sort_by(f64::total_cmp);
    eprintln!("keystroke echo via daemon: p50={:.2}ms p95={:.2}ms", times[25], times[47]);
    assert!(times[25] < 20.0);
}

#[test]
fn restart_restores_sessions_cards_and_mail() {
    let mut d = start_daemon("restart");
    let mut c = Client::connect(&d);
    let shell = CreateSpec { program: "/bin/zsh".into(), args: vec!["-f".into()], cols: 90, rows: 20, name: "keeper".into(), meta: "10,20,".into(), ..Default::default() };
    c.send(ClientMsg::Create(shell.clone()));
    let id = match c.recv() { DaemonMsg::Created { id } => id, m => panic!("{m:?}") };
    c.send(ClientMsg::Create(CreateSpec { name: "resumer".into(), ..shell }));
    let resumer = match c.recv() { DaemonMsg::Created { id } => id, m => panic!("{m:?}") };
    c.send(ClientMsg::SetRestore { id: resumer, argv: vec!["/bin/sh".into(), "-c".into(), "echo RESUMED-$BG_SESSION_ID; exec sleep 100".into()], cwd: None });
    c.send(ClientMsg::Update { id, name: None, role: Some(Some("worker".into())), add_tags: vec!["t1".into()], remove_tags: vec![] });
    c.send(ClientMsg::AddCard { text: "[ ] ship it".into(), color: battleground_proto::CardColor::Blue, session: Some(id), author: None, meta: String::new() });
    assert!(matches!(c.recv(), DaemonMsg::CardCreated { .. }));
    c.send(ClientMsg::SendMail { from: None, to: battleground_proto::Address::Session(id), body: "hello again".into(), delivery: battleground_proto::Delivery::Inbox });
    assert!(matches!(c.recv(), DaemonMsg::MailSent(_)));
    c.send(ClientMsg::Ping { nonce: 1 });
    assert!(matches!(c.recv(), DaemonMsg::Pong { .. }));
    drop(c);

    // Crash: no clean shutdown.
    let sock = d.sock.clone();
    let _ = d.child.kill();
    let _ = d.child.wait();
    d.child = start_daemon_at(sock).child_take();

    let mut c = Client::connect(&d);
    c.send(ClientMsg::List);
    let list = match c.recv() { DaemonMsg::Sessions(l) => l, m => panic!("{m:?}") };
    assert_eq!(list.len(), 2, "{list:?}");
    let s = list.iter().find(|s| s.id == id).unwrap();
    assert!(s.alive);
    assert_eq!((s.name.as_str(), s.role.as_deref(), s.meta.as_str(), s.unread), ("keeper", Some("worker"), "10,20,", 1));
    assert_eq!(s.tags, vec!["t1".to_string()]);
    c.send(ClientMsg::ListCards);
    match c.recv() { DaemonMsg::Cards(cards) => assert_eq!(cards[0].text, "[ ] ship it"), m => panic!("{m:?}") }
    c.send(ClientMsg::ReadMail { id, all: true, mark_read: false });
    match c.recv() { DaemonMsg::Mail(m) => assert_eq!(m[0].body, "hello again"), m => panic!("{m:?}") }

    // The resumer ran its restore command, still as the same session.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        c.send(ClientMsg::ReadScreen { id: resumer, scrollback: false });
        if let DaemonMsg::Screen { text, .. } = c.recv() && text.contains(&format!("RESUMED-{resumer}")) {
            break;
        }
        assert!(Instant::now() < deadline, "restore command didn't run");
        std::thread::sleep(Duration::from_millis(200));
    }
    // New ids don't collide with restored ones.
    c.send(ClientMsg::Create(CreateSpec { program: "/bin/zsh".into(), args: vec!["-f".into()], cols: 80, rows: 24, ..Default::default() }));
    match c.recv() { DaemonMsg::Created { id: new } => assert!(new > resumer), m => panic!("{m:?}") }
}

impl Daemon {
    /// Take the child out, leaving the files for the caller's `Daemon` to clean up.
    fn child_take(mut self) -> Child {
        let child = std::mem::replace(&mut self.child, Command::new("true").spawn().unwrap());
        self.sock = PathBuf::from("/nonexistent/bg");
        child
    }
}
