//! The two ways frames travel: a websocket (one text message per frame) and
//! a child's stdio (one line per frame). Both are blocking, polled by the
//! client's thread with a short timeout.

use std::io::{BufRead as _, BufReader, ErrorKind, Write as _};
use std::net::{TcpStream, ToSocketAddrs as _};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use tungstenite::{Message, WebSocket};

/// How long one `recv` waits for a frame.
pub const POLL: Duration = Duration::from_millis(100);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub trait Wire: Send {
    fn send(&mut self, text: &str) -> Result<(), String>;
    /// `Ok(None)`: nothing came within [`POLL`].
    fn recv(&mut self) -> Result<Option<String>, String>;
    /// Phoenix heartbeats are needed (a websocket; a pipe is its own liveness).
    fn wants_heartbeat(&self) -> bool;
    fn close(&mut self);
}

/// Where a source is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Endpoint {
    /// `ws://host:port/path`; `token` goes in the query as `token=`.
    Url { url: String, token: Option<String> },
    /// A program speaking the frames on stdin/stdout.
    Command { argv: Vec<String> },
}

impl Endpoint {
    /// For status lines: `ws://…` or the program name. Never the token.
    pub fn describe(&self) -> String {
        match self {
            Endpoint::Url { url, .. } => url.clone(),
            Endpoint::Command { argv } => format!("command {}", argv.join(" ")),
        }
    }

    pub fn open(&self) -> Result<Box<dyn Wire>, String> {
        match self {
            Endpoint::Url { url, token } => Ok(Box::new(Ws::connect(url, token.as_deref())?)),
            Endpoint::Command { argv } => Ok(Box::new(Stdio_::spawn(argv)?)),
        }
    }
}

fn percent(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The URL with `vsn=2.0.0` and the token added.
pub fn socket_url(url: &str, token: Option<&str>) -> String {
    let mut u = url.to_string();
    u.push(if u.contains('?') { '&' } else { '?' });
    u.push_str("vsn=2.0.0");
    if let Some(t) = token {
        u.push_str("&token=");
        u.push_str(&percent(t));
    }
    u
}

/// (host, port) of a `ws://` URL.
pub fn host_port(url: &str) -> Result<(String, u16), String> {
    if url.starts_with("wss://") {
        return Err("wss:// isn't supported yet (spike: ws:// only; see docs/design/sources.md, Open)".into());
    }
    let rest = url.strip_prefix("ws://").ok_or_else(|| format!("{url:?} should start with ws://"))?;
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    let port_of = |p: &str| p.parse::<u16>().map_err(|_| format!("bad port in {url:?}"));
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        // `[::1]:4000`, `[::1]`: the brackets go, for the socket address.
        let (h, after) = v6.split_once(']').ok_or_else(|| format!("unclosed [ in {url:?}"))?;
        match after {
            "" => (h, 80),
            p => (h, port_of(p.strip_prefix(':').ok_or_else(|| format!("bad port in {url:?}"))?)?),
        }
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h, port_of(p)?),
            None => (authority, 80),
        }
    };
    if host.is_empty() {
        return Err(format!("no host in {url:?}"));
    }
    Ok((host.to_string(), port))
}

struct Ws {
    socket: WebSocket<TcpStream>,
}

impl Ws {
    fn connect(url: &str, token: Option<&str>) -> Result<Ws, String> {
        let (host, port) = host_port(url)?;
        let addr = (host.as_str(), port).to_socket_addrs().map_err(|e| format!("{host}: {e}"))?.next().ok_or_else(|| format!("{host}: no address"))?;
        let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|e| format!("connect {host}:{port}: {e}"))?;
        stream.set_read_timeout(Some(CONNECT_TIMEOUT)).ok();
        let _ = stream.set_nodelay(true);
        let (socket, _) = tungstenite::client::client(socket_url(url, token), stream).map_err(|e| match e {
            tungstenite::HandshakeError::Failure(tungstenite::Error::Http(r)) => {
                let body = r.body().as_ref().map(|b| String::from_utf8_lossy(b).trim().chars().take(120).collect::<String>()).unwrap_or_default();
                format!("refused: HTTP {}{}", r.status().as_u16(), if body.is_empty() { String::new() } else { format!(" ({body})") })
            }
            tungstenite::HandshakeError::Failure(e) => format!("websocket handshake: {e}"),
            tungstenite::HandshakeError::Interrupted(_) => "websocket handshake timed out".into(),
        })?;
        socket.get_ref().set_read_timeout(Some(POLL)).map_err(|e| e.to_string())?;
        Ok(Ws { socket })
    }
}

impl Wire for Ws {
    fn send(&mut self, text: &str) -> Result<(), String> {
        self.socket.send(Message::Text(text.to_string().into())).map_err(|e| format!("send: {e}"))
    }

    fn recv(&mut self) -> Result<Option<String>, String> {
        match self.socket.read() {
            Ok(Message::Text(t)) => Ok(Some(t.to_string())),
            Ok(Message::Close(_)) => Err("closed by the source".into()),
            Ok(_) => Ok(None),
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => Ok(None),
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => Err("closed by the source".into()),
            Err(e) => Err(format!("websocket: {e}")),
        }
    }

    fn wants_heartbeat(&self) -> bool {
        true
    }

    fn close(&mut self) {
        let _ = self.socket.close(None);
        let _ = self.socket.flush();
    }
}

/// A child speaking frames as lines.
struct Stdio_ {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<Option<String>>,
}

impl Stdio_ {
    fn spawn(argv: &[String]) -> Result<Stdio_, String> {
        let (prog, args) = argv.split_first().ok_or("command= is empty")?;
        let mut child = Command::new(prog).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().map_err(|e| format!("start {prog}: {e}"))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let (tx, lines) = mpsc::channel();
        std::thread::Builder::new()
            .name("bg-source-stdio".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if tx.send(Some(line)).is_err() {
                        return;
                    }
                }
                let _ = tx.send(None);
            })
            .map_err(|e| e.to_string())?;
        Ok(Stdio_ { child, stdin, lines })
    }
}

/// After its stdout closes, how long a command gets to exit before it is
/// killed (one that closed stdout and kept running would block a `wait`).
const EXIT_GRACE: Duration = Duration::from_millis(500);

impl Stdio_ {
    /// Stdout closed: the exit status, killing the child if it lingers.
    fn ended(&mut self) -> String {
        let end = std::time::Instant::now() + EXIT_GRACE;
        loop {
            match self.child.try_wait() {
                Ok(Some(s)) => return format!("the command ended ({s})"),
                Ok(None) if std::time::Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
                Ok(None) => {
                    let _ = self.child.kill();
                    let s = self.child.wait().map(|s| s.to_string()).unwrap_or_else(|e| e.to_string());
                    return format!("the command closed its stdout and was killed ({s})");
                }
                Err(e) => return format!("the command ended ({e})"),
            }
        }
    }
}

impl Wire for Stdio_ {
    fn send(&mut self, text: &str) -> Result<(), String> {
        writeln!(self.stdin, "{text}").and_then(|_| self.stdin.flush()).map_err(|e| format!("write to the command: {e}"))
    }

    fn recv(&mut self) -> Result<Option<String>, String> {
        match self.lines.recv_timeout(POLL) {
            Ok(Some(l)) if l.trim().is_empty() => Ok(None),
            Ok(Some(l)) => Ok(Some(l)),
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => Err(self.ended()),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
        }
    }

    fn wants_heartbeat(&self) -> bool {
        false
    }

    fn close(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Stdio_ {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(socket_url("ws://h:4000/fleet/socket/websocket", Some("a b&c")), "ws://h:4000/fleet/socket/websocket?vsn=2.0.0&token=a%20b%26c");
        assert_eq!(socket_url("ws://h/x?y=1", None), "ws://h/x?y=1&vsn=2.0.0");
        assert_eq!(host_port("ws://127.0.0.1:4000/fleet").unwrap(), ("127.0.0.1".into(), 4000));
        assert_eq!(host_port("ws://box/fleet").unwrap(), ("box".into(), 80));
        assert!(host_port("wss://box/fleet").unwrap_err().contains("wss"));
        assert!(host_port("http://box").is_err());
        assert_eq!(host_port("ws://[::1]:4000/fleet").unwrap(), ("::1".into(), 4000));
        assert_eq!(host_port("ws://[fe80::1]/fleet").unwrap(), ("fe80::1".into(), 80));
        assert!(host_port("ws://[::1/fleet").is_err());
        assert!(host_port("ws://[::1]x/fleet").is_err());
    }
}
