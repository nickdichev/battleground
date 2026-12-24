//! What every command needs: a connection to this machine's herdr-core
//! (`hc connect`, `crates/transport`'s `local`), the state layer on it, the
//! machine the command is about, and "self".
//!
//! `bgr` talks only to the core it runs on. Another machine (`--host box`)
//! is reached through that core (`on: "box"`): option B in
//! `docs/design/transport.md`. So `--host` names a machine the local core
//! added (`hc machine ls`), not a command to run.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use battleground_hcclient::{self as hc, Addr, Client, Machine, TerminalInfo};
use battleground_state::{self as state, State};
use battleground_transport::Transports;

/// Exit code for "it may not have been saved": the line went while a write
/// was out and didn't come back in time (`EX_TEMPFAIL`).
pub const EXIT_UNKNOWN: i32 = 75;

/// How long the core gets to answer `hello`. hc starts a stopped core
/// itself in about 0.1 s; anything near this is a core that hangs.
const HELLO: Duration = Duration::from_secs(5);

pub struct Ctx {
    pub client: Arc<Client>,
    pub state: State,
    /// What `--host` names (default: this machine).
    pub machine: Machine,
}

/// This terminal (`$HC_TERMINAL_ID`, always on the local core), if `bgr`
/// runs inside one.
pub fn me() -> Option<Addr> {
    let id = std::env::var("HC_TERMINAL_ID").ok().filter(|s| !s.is_empty())?;
    Addr::parse(&id).filter(|a| a.machine.is_local())
}

pub fn need_me() -> Result<Addr> {
    me().ok_or_else(|| anyhow!("not inside a herdr-core terminal (HC_TERMINAL_ID is unset)"))
}

/// `--host`: a machine the local core added, or this one.
pub fn machine_of(host: Option<&str>) -> Machine {
    match host.map(str::trim) {
        None | Some("" | "local") => Machine::Local,
        Some(h) => Machine::named(h),
    }
}

impl Ctx {
    pub fn open(host: Option<&str>, pending: Duration) -> Result<Ctx> {
        block(Self::open_async(host, pending))
    }

    async fn open_async(host: Option<&str>, pending: Duration) -> Result<Ctx> {
        let mut o = hc::Options::local(Transports::new());
        o.hello_timeout = HELLO;
        // One-shot: no probes. A call to a silent machine is bounded by the
        // state layer's call timeout instead.
        o.probe_timeout = None;
        let client = Arc::new(Client::connect(o).await.map_err(|e| anyhow!(connect_error(&e)))?);
        let opts = state::Options { pending_expiry: pending, ..state::Options::default() };
        let state = State::once(client.clone(), opts).await?;
        let machine = machine_of(host);
        if let Machine::Named(n) = &machine {
            let Some(m) = client.machine(n) else {
                bail!("no machine {:?} here (`hc machine ls` lists them; `hc machine add` adds one)", state::clean(n));
            };
            if m.compat != hc::Compat::Ok {
                let min = hc::MIN_VERSION;
                bail!("{}'s herdr-core is {:?}, older than {min}: run `hc machine update {}`", state::clean(n), state::clean(&m.version), state::clean(n));
            }
        }
        Ok(Ctx { client, state, machine })
    }

    /// A terminal by "self", an address (`t7`, `box/t7`, `7`), or its name on
    /// the `--host` machine.
    pub fn resolve(&self, target: &str) -> Result<Addr> {
        let target = target.trim();
        if target == "self" {
            return need_me();
        }
        if !target.is_empty() && target.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(Addr::on(self.machine.clone(), format!("t{target}")));
        }
        if let Some(a) = Addr::parse(target) {
            if target.contains('/') {
                return Ok(a);
            }
            if is_terminal_id(target) {
                return Ok(Addr::on(self.machine.clone(), a.id));
            }
        }
        let terms = self.state.terminals();
        let named: Vec<&TerminalInfo> = terms.iter().filter(|t| t.addr.machine == self.machine && t.is_live() && name_matches(t, target)).collect();
        match named.as_slice() {
            [one] => Ok(one.addr.clone()),
            [] => bail!("no terminal {:?} on {}", state::clean(target), self.machine),
            many => bail!("{} terminals are named {:?}; use an id ({})", many.len(), state::clean(target), many.iter().map(|t| t.addr.to_string()).collect::<Vec<_>>().join(", ")),
        }
    }

    /// The record of `a`, read now.
    pub fn get(&self, a: &Addr) -> Result<TerminalInfo> {
        block(self.client.get(a)).map_err(|e| match e {
            hc::Error::NotFound { .. } => anyhow!("no terminal {a}"),
            e => anyhow!(hc_error(&e)),
        })
    }
}

/// `t7`: a terminal id as hc writes it.
pub fn is_terminal_id(s: &str) -> bool {
    s.len() > 1 && s.starts_with('t') && s[1..].bytes().all(|b| b.is_ascii_digit())
}

fn name_matches(t: &TerminalInfo, name: &str) -> bool {
    t.labels.get("bg.name").is_some_and(|n| n == name) || t.name.as_deref() == Some(name)
}

/// Run a future to its end on this thread (hcclient and the state layer
/// need no runtime).
pub fn block<T>(f: impl std::future::Future<Output = T>) -> T {
    futures_lite::future::block_on(f)
}

/// One line saying what to do, for a failed first connect.
pub fn connect_error(e: &hc::Error) -> String {
    match e {
        hc::Error::Transport { message, permanent: true } => {
            format!("herdr-core isn't installed here: {} (install hc, then try again)", one_line(message))
        }
        hc::Error::Transport { message, .. } => format!("couldn't start `hc connect`: {}", one_line(message)),
        hc::Error::HelloTimeout(d) => format!("herdr-core didn't answer within {d:?}; is it stuck? (`hc server status`, `hc server restart`)"),
        hc::Error::CoreTooOld { version, minimum } => format!("herdr-core here is {}; bgr needs {minimum} or newer: update hc", one_line(version)),
        hc::Error::Handshake(m) => format!("`hc connect` didn't reach a herdr-core bgr can use: {}", one_line(m)),
        e => hc_error(e),
    }
}

/// An hcclient error as one line, with what to do where there is something.
pub fn hc_error(e: &hc::Error) -> String {
    match e {
        hc::Error::MachineTooOld { machine, version, minimum } => {
            format!("{}'s herdr-core is {}, older than {minimum}: run `hc machine update {}`", one_line(machine), one_line(version), one_line(machine))
        }
        hc::Error::MachineUnknown { machine, .. } => format!("no machine {:?} here (`hc machine ls`)", one_line(machine)),
        hc::Error::Rpc(r) if r.kind == "hc_missing" => {
            format!("herdr-core isn't installed on that machine: {} (`hc machine update NAME` installs it)", one_line(&r.to_string()))
        }
        hc::Error::MachineUnreachable { machine, .. } => format!("{} is unreachable; nothing was sent", one_line(machine)),
        hc::Error::MachineSilent { machine, .. } => format!("{} is not answering; nothing was sent", one_line(machine)),
        hc::Error::NotConnected => "lost the connection to herdr-core; nothing was sent".into(),
        e => one_line(&e.to_string()),
    }
}

/// Untrusted text on one line, without control characters.
pub fn one_line(s: &str) -> String {
    state::clean(&s.replace(['\n', '\r'], " "))
}

/// The message and exit code for a failed command.
pub fn failure(e: &anyhow::Error) -> (i32, String) {
    for c in e.chain() {
        if let Some(se) = c.downcast_ref::<state::Error>() {
            let code = if matches!(se, state::Error::MayNotHaveBeenSaved { .. }) { EXIT_UNKNOWN } else { 1 };
            let msg = match se {
                state::Error::Client(h) => hc_error(h),
                se => one_line(&se.to_string()),
            };
            // Keep context added on top ("card 3: ...").
            let top = one_line(&e.to_string());
            return (code, if top == one_line(&se.to_string()) { msg } else { top.replace(&one_line(&se.to_string()), &msg) });
        }
        if let Some(h) = c.downcast_ref::<hc::Error>() {
            return (1, hc_error(h));
        }
    }
    (1, one_line(&format!("{e:#}")))
}
