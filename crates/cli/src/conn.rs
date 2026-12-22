//! A request/reply connection to a daemon.
//!
//! Locally `bgr` connects straight to the unix socket. If nothing is
//! listening (or for `--host`), it runs `battleground-daemon proxy`, which
//! starts the daemon if needed, the same way the app does.

use std::io::{BufReader, BufWriter, Read, Write};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};

use anyhow::{Context as _, Result, bail};
use battleground_proto::{
    ClientMsg, DaemonMsg, PROTOCOL_VERSION, SessionId, SessionInfo, read_frame, socket_path, write_frame,
};

pub struct Conn {
    r: BufReader<Box<dyn Read>>,
    w: BufWriter<Box<dyn Write>>,
    _child: Option<Child>,
    nonce: u64,
}

/// `battleground-daemon` next to this executable (cargo builds them side by side), else PATH.
fn daemon_bin() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("battleground-daemon")))
        .filter(|p| p.exists())
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "battleground-daemon".into())
}

/// Inside a herdr-core terminal (and not a battleground-daemon session):
/// its id. `bgr` then talks to that core through `battleground-hc`.
pub fn hc_terminal() -> Option<SessionId> {
    if std::env::var(battleground_proto::ENV_SESSION_ID).is_ok_and(|s| !s.is_empty()) {
        return None;
    }
    std::env::var("HC_TERMINAL_ID").ok()?.strip_prefix('t')?.parse().ok()
}

/// `battleground-hc` next to this executable, else PATH.
fn hc_bridge() -> Vec<String> {
    let bin = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("battleground-hc")))
        .filter(|p| p.exists())
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "battleground-hc".into());
    vec![bin]
}

/// The command for `--host NAME`: its BG_HOSTS entry, else its `host` in the
/// config file, else plain ssh.
fn host_command(name: &str) -> Vec<String> {
    let spec = std::env::var("BG_HOSTS").unwrap_or_default();
    for entry in spec.split(';').map(str::trim) {
        match entry.split_once('=') {
            Some((n, cmd)) if n.trim() == name => return cmd.split_whitespace().map(String::from).collect(),
            _ => {}
        }
    }
    if let Some(h) = battleground_config::load().config.hosts.into_iter().find(|h| h.name == name) {
        return h.command;
    }
    ["ssh", name, "battleground-daemon", "proxy"].map(String::from).to_vec()
}

impl Conn {
    /// Connect to a daemon that is already running; never start one. For hooks,
    /// which may fire after their daemon is gone (e.g. SessionEnd on shutdown).
    pub fn open_existing() -> Result<Self> {
        if hc_terminal().is_some() {
            return Self::open(None);
        }
        let s = UnixStream::connect(socket_path()).context("daemon not running")?;
        let mut conn = Self { r: BufReader::new(Box::new(s.try_clone()?)), w: BufWriter::new(Box::new(s)), _child: None, nonce: 0 };
        conn.send(ClientMsg::Hello { version: PROTOCOL_VERSION })?;
        match conn.recv()? {
            DaemonMsg::Hello { .. } => Ok(conn),
            m => bail!("unexpected greeting {m:?}"),
        }
    }

    pub fn open(host: Option<&str>) -> Result<Self> {
        let mut conn = match host {
            None | Some("local") if hc_terminal().is_some() => Self::spawn(&hc_bridge())?,
            None | Some("local") => match UnixStream::connect(socket_path()) {
                Ok(s) => Self {
                    r: BufReader::new(Box::new(s.try_clone()?)),
                    w: BufWriter::new(Box::new(s)),
                    _child: None,
                    nonce: 0,
                },
                Err(_) => Self::spawn(&[daemon_bin(), "proxy".into()])?,
            },
            Some(name) => Self::spawn(&host_command(name))?,
        };
        conn.send(ClientMsg::Hello { version: PROTOCOL_VERSION })?;
        match conn.recv()? {
            DaemonMsg::Hello { .. } => Ok(conn),
            m => bail!("unexpected greeting {m:?}"),
        }
    }

    fn spawn(cmd: &[String]) -> Result<Self> {
        let (prog, args) = cmd.split_first().context("empty host command")?;
        let mut child = Command::new(prog)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("run {cmd:?}"))?;
        Ok(Self {
            w: BufWriter::new(Box::new(child.stdin.take().unwrap())),
            r: BufReader::new(Box::new(child.stdout.take().unwrap())),
            _child: Some(child),
            nonce: 0,
        })
    }

    pub fn send(&mut self, m: ClientMsg) -> Result<()> {
        write_frame(&mut self.w, &m).context("send to daemon")
    }

    /// Next message; daemon errors become `Err`.
    pub fn recv(&mut self) -> Result<DaemonMsg> {
        match read_frame(&mut self.r).context("read from daemon")? {
            DaemonMsg::Error { message } => bail!("{message}"),
            m => Ok(m),
        }
    }

    /// Send a request that has a reply, and return it.
    pub fn call(&mut self, m: ClientMsg) -> Result<DaemonMsg> {
        self.send(m)?;
        self.recv()
    }

    /// Send a request with no reply, and wait until the daemon has handled it
    /// (a `Ping` barrier), so errors are reported.
    pub fn exec(&mut self, m: ClientMsg) -> Result<()> {
        self.send(m)?;
        self.nonce += 1;
        let nonce = self.nonce;
        self.send(ClientMsg::Ping { nonce })?;
        loop {
            if let DaemonMsg::Pong { nonce: n } = self.recv()?
                && n == nonce
            {
                return Ok(());
            }
        }
    }

    pub fn sessions(&mut self) -> Result<Vec<SessionInfo>> {
        match self.call(ClientMsg::List)? {
            DaemonMsg::Sessions(list) => Ok(list),
            m => bail!("unexpected reply {m:?}"),
        }
    }

    pub fn screen(&mut self, id: SessionId, scrollback: bool) -> Result<String> {
        match self.call(ClientMsg::ReadScreen { id, scrollback })? {
            DaemonMsg::Screen { text, .. } => Ok(text),
            m => bail!("unexpected reply {m:?}"),
        }
    }
}
