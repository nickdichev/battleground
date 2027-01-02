//! The two ways frames travel: a websocket (one text message per frame) and
//! a child's stdio (one line per frame). Both are blocking, polled by the
//! client's thread with a short timeout.

use std::io::{BufRead as _, BufReader, ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs as _};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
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
    /// `ws://host:port/path` or `wss://…` (TLS). `token` goes in the query
    /// as `token=`, or with `bearer` in the handshake's
    /// `Authorization: Bearer` header instead (deploy-control refuses a
    /// credential in a URL).
    Url { url: String, token: Option<String>, bearer: bool },
    /// [`Endpoint::Url`] with its token read from `file` at every connect
    /// ([`read_token_file`](crate::read_token_file)). A file that can't be
    /// used fails the connect: nothing is sent without the token.
    UrlTokenFile { url: String, file: std::path::PathBuf, bearer: bool },
    /// A program speaking the frames on stdin/stdout.
    Command { argv: Vec<String> },
}

impl Endpoint {
    /// For status lines: `ws://…` or the program name. Never the token.
    pub fn describe(&self) -> String {
        match self {
            Endpoint::Url { url, .. } | Endpoint::UrlTokenFile { url, .. } => url.clone(),
            Endpoint::Command { argv } => format!("command {}", argv.join(" ")),
        }
    }

    /// Connect (a `wss://` URL checked against the system's roots).
    pub fn open(&self) -> Result<Box<dyn Wire>, String> {
        self.open_with(None)
    }

    /// Connect, a `wss://` URL checked against `tls` when given.
    pub fn open_with(&self, tls: Option<&Tls>) -> Result<Box<dyn Wire>, String> {
        match self {
            Endpoint::Url { url, token, bearer } => Ok(Box::new(Ws::connect(url, token.as_deref(), *bearer, tls)?)),
            Endpoint::UrlTokenFile { url, file, bearer } => {
                let token = crate::read_token_file(file)?;
                Ok(Box::new(Ws::connect(url, Some(&token), *bearer, tls)?))
            }
            Endpoint::Command { argv } => Ok(Box::new(Stdio_::spawn(argv)?)),
        }
    }
}

/// How a `wss://` server's certificate is checked. Always checked: the
/// chain against trusted roots and the name against the URL's host (also
/// sent as SNI). There is no way to turn that off.
#[derive(Clone)]
pub struct Tls(Arc<ClientConfig>);

impl std::fmt::Debug for Tls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tls")
    }
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

impl Tls {
    /// The platform's verifier: the roots the system trusts (Keychain on
    /// macOS), as a browser would. Built once.
    pub fn platform() -> Result<Tls, String> {
        static PLATFORM: OnceLock<Result<Tls, String>> = OnceLock::new();
        PLATFORM
            .get_or_init(|| {
                use rustls_platform_verifier::BuilderVerifierExt as _;
                let b = ClientConfig::builder_with_provider(provider()).with_safe_default_protocol_versions().map_err(|e| format!("tls: {e}"))?;
                Ok(Tls(Arc::new(b.with_platform_verifier().map_err(|e| format!("tls: the system's certificate verifier: {e}"))?.with_no_client_auth())))
            })
            .clone()
    }

    /// Only these roots (tests: a CA of their own). Checked as strictly as
    /// [`Tls::platform`], name included.
    pub fn with_roots(roots: RootCertStore) -> Tls {
        let b = ClientConfig::builder_with_provider(provider()).with_safe_default_protocol_versions().expect("ring supports the default TLS versions");
        Tls(Arc::new(b.with_root_certificates(roots).with_no_client_auth()))
    }
}

pub(crate) fn percent(s: &str) -> String {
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

/// The upgrade request: the token in the query, or with `bearer` in an
/// `Authorization: Bearer` header (never both).
pub fn handshake_request(url: &str, token: Option<&str>, bearer: bool) -> Result<tungstenite::handshake::client::Request, String> {
    use tungstenite::client::IntoClientRequest as _;
    let mut req = socket_url(url, token.filter(|_| !bearer)).into_client_request().map_err(|e| format!("{url:?}: {e}"))?;
    if let Some(t) = token.filter(|_| bearer) {
        let v = tungstenite::http::HeaderValue::from_str(&format!("Bearer {t}")).map_err(|_| "the token isn't a valid header value".to_string())?;
        req.headers_mut().insert(tungstenite::http::header::AUTHORIZATION, v);
    }
    Ok(req)
}

/// (host, port) of a `ws://` or `wss://` URL; the port defaults to 80 or 443.
pub fn host_port(url: &str) -> Result<(String, u16), String> {
    let (rest, default) = match (url.strip_prefix("ws://"), url.strip_prefix("wss://")) {
        (Some(r), _) => (r, 80),
        (_, Some(r)) => (r, 443),
        _ => return Err(format!("{url:?} should start with ws:// or wss://")),
    };
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    let port_of = |p: &str| p.parse::<u16>().map_err(|_| format!("bad port in {url:?}"));
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        // `[::1]:4000`, `[::1]`: the brackets go, for the socket address.
        let (h, after) = v6.split_once(']').ok_or_else(|| format!("unclosed [ in {url:?}"))?;
        match after {
            "" => (h, default),
            p => (h, port_of(p.strip_prefix(':').ok_or_else(|| format!("bad port in {url:?}"))?)?),
        }
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h, port_of(p)?),
            None => (authority, default),
        }
    };
    if host.is_empty() {
        return Err(format!("no host in {url:?}"));
    }
    Ok((host.to_string(), port))
}

/// The websocket's byte stream: plain TCP, or TLS over it.
enum Stream {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Stream {
    fn tcp(&self) -> &TcpStream {
        match self {
            Stream::Plain(s) => s,
            Stream::Tls(s) => &s.sock,
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            Stream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

/// The TLS handshake, done before the websocket's so a refused certificate
/// says so (rather than as an I/O error in the HTTP upgrade). The socket's
/// read timeout ([`CONNECT_TIMEOUT`]) bounds it.
fn tls_handshake(tls: &Tls, host: &str, mut tcp: TcpStream) -> Result<Stream, String> {
    let name = ServerName::try_from(host.to_string()).map_err(|e| format!("tls: {host:?} isn't a server name: {e}"))?;
    let mut conn = ClientConnection::new(tls.0.clone(), name).map_err(|e| format!("tls {host}: {e}"))?;
    while conn.is_handshaking() {
        match conn.complete_io(&mut tcp) {
            Ok((0, 0)) => return Err(format!("tls {host}: the server closed the connection during the handshake")),
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Err(format!("tls {host}: handshake timed out")),
            Err(e) => return Err(format!("tls {host}: {e}")),
        }
    }
    Ok(Stream::Tls(Box::new(StreamOwned::new(conn, tcp))))
}

struct Ws {
    socket: WebSocket<Stream>,
}

impl Ws {
    fn connect(url: &str, token: Option<&str>, bearer: bool, tls: Option<&Tls>) -> Result<Ws, String> {
        let (host, port) = host_port(url)?;
        let addr = (host.as_str(), port).to_socket_addrs().map_err(|e| format!("{host}: {e}"))?.next().ok_or_else(|| format!("{host}: no address"))?;
        let tcp = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|e| format!("connect {host}:{port}: {e}"))?;
        tcp.set_read_timeout(Some(CONNECT_TIMEOUT)).ok();
        let _ = tcp.set_nodelay(true);
        let stream = if url.starts_with("wss://") {
            let platform;
            let tls = match tls {
                Some(t) => t,
                None => {
                    platform = Tls::platform()?;
                    &platform
                }
            };
            tls_handshake(tls, &host, tcp)?
        } else {
            Stream::Plain(tcp)
        };
        let request = handshake_request(url, token, bearer)?;
        let (socket, _) = tungstenite::client::client(request, stream).map_err(|e| match e {
            tungstenite::HandshakeError::Failure(tungstenite::Error::Http(r)) => {
                let body = r.body().as_ref().map(|b| String::from_utf8_lossy(b).trim().chars().take(120).collect::<String>()).unwrap_or_default();
                format!("refused: HTTP {}{}", r.status().as_u16(), if body.is_empty() { String::new() } else { format!(" ({body})") })
            }
            tungstenite::HandshakeError::Failure(e) => format!("websocket handshake: {e}"),
            tungstenite::HandshakeError::Interrupted(_) => "websocket handshake timed out".into(),
        })?;
        socket.get_ref().tcp().set_read_timeout(Some(POLL)).map_err(|e| e.to_string())?;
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
        // A bare name is looked for beside this program first, then on PATH,
        // as transports are: the app started from Finder has almost no PATH,
        // and `bg-signoz` ships beside it and `bgr`.
        let beside = (!prog.contains('/')).then(|| std::env::current_exe().ok().map(|e| e.with_file_name(prog))).flatten().filter(|p| p.is_file());
        let program = beside.map_or_else(|| std::ffi::OsString::from(prog), std::path::PathBuf::into_os_string);
        let mut child = Command::new(program).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().map_err(|e| format!("start {prog}: {e}"))?;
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
        assert_eq!(host_port("wss://box.tailnet.ts.net/fleet").unwrap(), ("box.tailnet.ts.net".into(), 443));
        assert_eq!(host_port("wss://box:8443/fleet").unwrap(), ("box".into(), 8443));
        assert_eq!(host_port("wss://[::1]/fleet").unwrap(), ("::1".into(), 443));
        assert_eq!(socket_url("wss://h/fleet/socket/websocket", Some("t")), "wss://h/fleet/socket/websocket?vsn=2.0.0&token=t");
        assert!(host_port("http://box").is_err());
        assert_eq!(host_port("ws://[::1]:4000/fleet").unwrap(), ("::1".into(), 4000));
        assert_eq!(host_port("ws://[fe80::1]/fleet").unwrap(), ("fe80::1".into(), 80));
        assert!(host_port("ws://[::1/fleet").is_err());
        assert!(host_port("ws://[::1]x/fleet").is_err());
    }

    #[test]
    fn the_platform_verifier_builds() {
        // The system's roots load (no connection is made).
        Tls::platform().unwrap();
    }
}
