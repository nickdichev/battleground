//! Measures a host command end to end: connect time, keystroke round trips
//! and reattach. The host command is anything whose stdio speaks the daemon
//! protocol, so the same probe covers ssh, battleground-link and a local core.
//!
//!   cargo run -p battleground-hc --example remote_probe -- [-n 300] -- \
//!       target/debug/battleground-hc --via ssh box /path/to/connect.sh

use std::io::{BufReader, BufWriter};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use battleground_proto::{ClientMsg, CreateSpec, DaemonMsg, PROTOCOL_VERSION, read_frame, write_frame};

struct Client {
    child: Child,
    w: BufWriter<std::process::ChildStdin>,
    rx: mpsc::Receiver<DaemonMsg>,
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Client {
    /// Spawn the host command and finish the hello. Returns the time that took.
    fn connect(cmd: &[String]) -> (Self, Duration, String) {
        let t = Instant::now();
        let mut child = Command::new(&cmd[0])
            .args(&cmd[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn host command");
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
        let mut c = Client { child, w, rx };
        c.send(ClientMsg::Hello { version: PROTOCOL_VERSION });
        let host = match c.expect("hello", 30, |m| matches!(m, DaemonMsg::Hello { .. })) {
            DaemonMsg::Hello { hostname, .. } => hostname,
            _ => unreachable!(),
        };
        (c, t.elapsed(), host)
    }

    fn send(&mut self, m: ClientMsg) {
        write_frame(&mut self.w, &m).unwrap();
    }

    fn expect(&mut self, what: &str, secs: u64, mut want: impl FnMut(&DaemonMsg) -> bool) -> DaemonMsg {
        let deadline = Instant::now() + Duration::from_secs(secs);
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

    /// Wait until `needle` has appeared in this session's output.
    fn output_contains(&mut self, id: u64, needle: &str, secs: u64) {
        let mut seen = String::new();
        self.expect(needle, secs, |m| {
            if let DaemonMsg::Output { id: s, data } = m
                && *s == id
            {
                seen.push_str(&String::from_utf8_lossy(data));
            }
            seen.contains(needle)
        });
    }

    /// Drop output until the session has been quiet for `quiet`.
    fn settle(&mut self, quiet: Duration) {
        while self.rx.recv_timeout(quiet).is_ok() {}
    }
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    sorted[((sorted.len() as f64 - 1.0) * p).round() as usize]
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut n = 300usize;
    if args.first().map(String::as_str) == Some("-n") {
        n = args[1].parse().expect("-n COUNT");
        args.drain(..2);
    }
    if args.first().map(String::as_str) == Some("--") {
        args.remove(0);
    }
    assert!(!args.is_empty(), "usage: remote_probe [-n COUNT] -- <host command...>");

    let start = Instant::now();
    let (mut c, connect, host) = Client::connect(&args);
    println!("host            {host}");
    println!("connect+hello   {:.0} ms", connect.as_secs_f64() * 1e3);

    // `cat` under a tty: the kernel echoes each typed byte straight back.
    let t = Instant::now();
    c.send(ClientMsg::Create(CreateSpec {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), "echo probe-ready; exec cat".into()],
        cols: 100,
        rows: 30,
        name: "bg-remote-probe".into(),
        ..Default::default()
    }));
    let id = match c.expect("created", 30, |m| matches!(m, DaemonMsg::Created { .. })) {
        DaemonMsg::Created { id } => id,
        _ => unreachable!(),
    };
    println!("create          {:.0} ms", t.elapsed().as_secs_f64() * 1e3);

    let t = Instant::now();
    c.send(ClientMsg::Attach { id });
    c.expect("snapshot", 30, |m| matches!(m, DaemonMsg::Snapshot { id: s, .. } if *s == id));
    println!("attach→snapshot {:.0} ms", t.elapsed().as_secs_f64() * 1e3);
    c.settle(Duration::from_millis(600));

    // One byte out, wait for any output from that session, repeat.
    let mut ms = Vec::with_capacity(n);
    for i in 0..n {
        let ch = b'a' + (i % 26) as u8;
        let t = Instant::now();
        c.send(ClientMsg::Input { id, data: vec![ch] });
        // A stalled echo is reported with its index rather than a bare timeout.
        let mut got = false;
        let deadline = Instant::now() + Duration::from_secs(10);
        while !got {
            match c.rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(DaemonMsg::Output { id: s, data }) if s == id && data.contains(&ch) => got = true,
                Ok(DaemonMsg::Error { message }) => panic!("echo: error {message}"),
                Ok(_) => {}
                Err(e) => {
                    println!("STALL           keystroke {i} of {n} got no echo in 10 s ({e}); {:.1} s into the run", start.elapsed().as_secs_f64());
                    std::process::exit(2);
                }
            }
        }
        let took = t.elapsed().as_secs_f64() * 1e3;
        if took > 100.0 {
            println!("slow            keystroke {i}: {took:.0} ms at {:.1} s", start.elapsed().as_secs_f64());
        }
        ms.push(took);
        std::thread::sleep(Duration::from_millis(15));
    }
    ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    println!(
        "keystroke echo  n={n}  p50 {:.2} ms  p95 {:.2} ms  p99 {:.2} ms  max {:.2} ms",
        pct(&ms, 0.50),
        pct(&ms, 0.95),
        pct(&ms, 0.99),
        ms[ms.len() - 1]
    );

    // Leave a marker, drop the connection, come back and find it.
    c.send(ClientMsg::Input { id, data: b"\rREATTACH-MARKER-7341\r".to_vec() });
    c.output_contains(id, "REATTACH-MARKER-7341", 10);
    drop(c);

    let (mut c, reconnect, _) = Client::connect(&args);
    let t = Instant::now();
    c.send(ClientMsg::Attach { id });
    let snap = c.expect("snapshot", 30, |m| matches!(m, DaemonMsg::Snapshot { id: s, .. } if *s == id));
    let snapshot_ms = t.elapsed().as_secs_f64() * 1e3;
    let mut restored = matches!(&snap, DaemonMsg::Snapshot { data, .. } if String::from_utf8_lossy(data).contains("REATTACH-MARKER-7341"));
    if !restored {
        // hc sends its first paint as output after a minimal snapshot.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = String::new();
        while Instant::now() < deadline && !restored {
            if let Ok(DaemonMsg::Output { id: s, data }) = c.rx.recv_timeout(Duration::from_millis(500))
                && s == id
            {
                seen.push_str(&String::from_utf8_lossy(&data));
                restored = seen.contains("REATTACH-MARKER-7341");
            }
        }
    }
    println!(
        "reattach        reconnect {:.0} ms, snapshot {:.0} ms, screen restored: {}",
        reconnect.as_secs_f64() * 1e3,
        snapshot_ms,
        if restored { "yes" } else { "NO" }
    );

    // Still live after reattach?
    let t = Instant::now();
    c.send(ClientMsg::Input { id, data: b"z".to_vec() });
    c.expect("echo after reattach", 10, |m| matches!(m, DaemonMsg::Output { id: s, data } if *s == id && data.contains(&b'z')));
    println!("echo after      {:.2} ms", t.elapsed().as_secs_f64() * 1e3);

    c.send(ClientMsg::Kill { id });
    c.send(ClientMsg::Ping { nonce: 1 });
    c.expect("pong", 10, |m| matches!(m, DaemonMsg::Pong { nonce: 1 }));
    println!("cleaned up      session {id} killed");
}
