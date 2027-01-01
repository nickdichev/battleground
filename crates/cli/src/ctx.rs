//! What every command needs: a connection to this machine's herdr-core
//! (`hc connect`, through `crates/transport`), the state layer on it, the
//! machine the command is about, and "self".
//!
//! `bgr` talks only to the core it runs on. Another machine (`--host box`)
//! is reached through that core (`on: "box"`): option B in
//! `docs/design/transport.md`. So `--host` names a machine the local core
//! added (`hc machine ls`), not a command to run.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use battleground_hcclient::{self as hc, Addr, Client, Link, Machine, TerminalInfo};
use battleground_state::{self as state, State};
use battleground_transport::Transports;
use serde_json::json;

/// Exit code for "it may not have been saved": the line went while a write
/// was out and didn't come back in time (`EX_TEMPFAIL`).
pub const EXIT_UNKNOWN: i32 = 75;

/// How long the core gets to answer `hello`. hc starts a stopped core
/// itself in about 0.1 s; anything near this is a core that hangs.
const HELLO: Duration = Duration::from_secs(5);

/// How long `--host NAME` gets to answer one forwarded call before a
/// command starts. hc keeps calling a frozen line `connected`; without this
/// a read waits 30 s for it, and a listing shows none of its terminals.
const LIVE: Duration = Duration::from_secs(5);

pub struct Ctx {
    pub client: Arc<Client>,
    pub state: State,
    /// What `--host` names (default: this machine).
    pub machine: Machine,
    /// The terminals have been read (a [`Start::Bare`] context reads them
    /// only when a name must be resolved).
    listed: std::cell::Cell<bool>,
}

/// What a command reads before it starts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// Every machine's terminals (`State::once`): listings, names, the
    /// canvas.
    Listed,
    /// Nothing (`State::bare`): a hook, or a command about one terminal by
    /// address. hc's listing waits ~3 s for any added machine that doesn't
    /// answer; this must not.
    Bare,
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
    pub fn open(host: Option<&str>, pending: Duration, start: Start) -> Result<Ctx> {
        block(Self::open_async(host, pending, start))
    }

    async fn open_async(host: Option<&str>, pending: Duration, start: Start) -> Result<Ctx> {
        let mut o = hc::Options::local(Transports::new());
        o.hello_timeout = HELLO;
        // One-shot: no probes. A call to a silent machine is bounded by the
        // state layer's call timeout instead.
        o.probe_timeout = None;
        let client = Arc::new(Client::connect(o).await.map_err(|e| anyhow!(connect_error(&e)))?);
        let machine = machine_of(host);
        if let Machine::Named(n) = &machine {
            check_machine(&client, n).await?;
        }
        let opts = state::Options { pending_expiry: pending, ..state::Options::default() };
        let state = match start {
            Start::Listed => State::once(client.clone(), opts).await?,
            Start::Bare => State::bare(client.clone(), opts).await?,
        };
        Ok(Ctx { client, state, machine, listed: std::cell::Cell::new(start == Start::Listed) })
    }

    /// The terminals, read now if they haven't been. An error when the
    /// listing left the `--host` machine out ([`State::unlisted`]): never
    /// an empty list that looks like "nothing there".
    pub fn terminals(&self) -> Result<Vec<TerminalInfo>> {
        if !self.listed.get() {
            block(self.state.refresh())?;
            self.listed.set(true);
        }
        if self.state.unlisted(&self.machine) {
            return Err(state::Error::Unlisted { machine: self.machine.clone() }.into());
        }
        Ok(self.state.terminals())
    }

    /// One stderr line per machine the listing left out: attention that
    /// counts a parent or child there may be off.
    pub fn warn_unlisted(&self) {
        for m in self.state.unlisted_machines() {
            eprintln!("bgr: {} answered too slowly to be listed (hc waits about 3 s); a parent or child there isn't counted", one_line(&m.to_string()));
        }
    }

    /// A terminal by "self", an address (`t7`, `t2q`, `box/t7`), or its
    /// name on the `--host` machine. See [`resolve_in`].
    pub fn resolve(&self, target: &str) -> Result<Addr> {
        resolve_in(target, &self.machine, |a| self.has_id(a), || self.terminals())
    }

    /// Whether a terminal has `a`'s id, live or finished: one `get`, no
    /// listing. Only hc's `not_found` says no; when the call fails another
    /// way this can't tell, and says yes (the command's own call then
    /// reports the failure).
    pub fn has_id(&self, a: &Addr) -> bool {
        !matches!(block(self.client.get(a)), Err(hc::Error::NotFound { .. }))
    }

    /// Refuse a `--name` that can't work as one ([`name_problem`]); warn on
    /// stderr when a live terminal other than `except` already has it.
    pub fn check_name(&self, name: &str, except: Option<&Addr>) -> Result<()> {
        if let Some(p) = name_problem(name, |a| self.has_id(a), &self.machine) {
            bail!("{p}");
        }
        // A listing that fails only costs the warning.
        if let Ok(terms) = self.terminals() {
            warn_duplicate(&same_name(&terms, &self.machine, name, except), name);
        }
        Ok(())
    }

    /// The record of `a`, read now.
    pub fn get(&self, a: &Addr) -> Result<TerminalInfo> {
        block(self.client.get(a)).map_err(|e| match e {
            hc::Error::NotFound { .. } => anyhow!("no terminal {a}"),
            e => CallError::read(e),
        })
    }
}

/// `--host n`, before anything is sent there: added here, new enough, its
/// line up, and answering one forwarded call within [`LIVE`]. Else one line
/// saying what to do.
async fn check_machine(client: &Client, n: &str) -> Result<()> {
    let name = state::clean(n);
    let machines = client.machines().await.map_err(CallError::read)?;
    let Some(m) = machines.into_iter().find(|m| m.name == n) else {
        bail!("no machine {name:?} here (`hc machine ls` lists them; `hc machine add` adds one)");
    };
    if m.compat != hc::Compat::Ok {
        let min = hc::MIN_VERSION;
        bail!("{name}'s herdr-core is {:?}, older than {min}: run `hc machine update {name}`", state::clean(&m.version));
    }
    match &m.link {
        Link::Unreachable { why, .. } => bail!(unreachable_line(n, why.as_deref())),
        Link::NeedsLogin { .. } => bail!("{name} needs a login (a password or a code): run `hc machine login {name}`; nothing was sent"),
        _ => {}
    }
    // doc.get is forwarded to the machine (terminal.list is answered by
    // the local core from its own view), so a reply is the machine's.
    let on = Machine::named(n);
    let probe = client.call_raw("doc.get", json!({"name": "bg-regions", "on": n}), &on);
    match within(LIVE, probe).await {
        None => bail!("{name} is not answering (no reply in {} s); nothing was sent. `hc machine ls` shows its line", LIVE.as_secs()),
        Some(Err(e)) if e.is_unreachable() || matches!(e, hc::Error::MachineUnknown { .. }) => Err(CallError::read(e)),
        Some(_) => Ok(()),
    }
}

/// "n is unreachable: why", with what to do when hc isn't installed there.
fn unreachable_line(n: &str, why: Option<&str>) -> String {
    let name = state::clean(n);
    let mut s = match why.filter(|w| !w.trim().is_empty()) {
        Some(w) => format!("{name} is unreachable: {}", one_line(w)),
        None => format!("{name} is unreachable"),
    };
    if why.is_some_and(|w| w.contains("not installed") || w.contains("hc_missing")) {
        s.push_str(&format!(" (run `hc machine update {name}` to install it)"));
    }
    s.push_str("; nothing was sent");
    s
}

/// `f`, or `None` after `d`.
pub async fn within<T>(d: Duration, f: impl std::future::Future<Output = T>) -> Option<T> {
    futures_lite::future::or(async { Some(f.await) }, async {
        async_io::Timer::after(d).await;
        None
    })
    .await
}

/// An hcclient error, kept typed, with whether the call was a write: a
/// write whose line went while it was out may have happened (exit 75); a
/// read didn't change anything (exit 1).
#[derive(Debug)]
pub struct CallError {
    pub error: hc::Error,
    pub write: bool,
}

impl CallError {
    pub fn read(e: hc::Error) -> anyhow::Error {
        CallError { error: e, write: false }.into()
    }

    pub fn write(e: hc::Error) -> anyhow::Error {
        CallError { error: e, write: true }.into()
    }

    fn line(&self) -> String {
        match &self.error {
            hc::Error::LineLost { machine, .. } if !self.write => format!("{}'s line went quiet or dropped before it answered", one_line(machine)),
            e if self.write && e.may_have_happened() => {
                format!("{}: check, then run it again", hc_error(e))
            }
            e => hc_error(e),
        }
    }
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.line())
    }
}

impl std::error::Error for CallError {}

/// Test hook (`BGR_TEST_HOLD=FILE`, for `tests/cli.rs`): before a write
/// call, say so (`FILE.at`) and wait while FILE exists (at most 60 s), so
/// a test can freeze or cut a machine's line while the call is out. Only
/// in debug builds (the tests'): a release `bgr` ignores the variable.
#[doc(hidden)]
pub fn test_hold() {
    #[cfg(debug_assertions)]
    test_hold_debug();
}

#[cfg(debug_assertions)]
fn test_hold_debug() {
    let Some(f) = std::env::var_os("BGR_TEST_HOLD").map(std::path::PathBuf::from) else { return };
    let _ = std::fs::write(f.with_extension("at"), "");
    let end = std::time::Instant::now() + Duration::from_secs(60);
    while f.exists() && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// [`Ctx::resolve`] on `machine`, and the only place a token becomes a
/// terminal (mail goes through it too). In order:
///
/// - `self`: the caller's terminal.
/// - `box/t7`: that machine's terminal, as written, nothing asked. (A name
///   can't hold `/`, see [`name_problem`].)
/// - Exactly the id of a terminal on `machine`: that terminal. `has_id` is
///   asked only when the token is written like an id ([`hc::id_shaped`]):
///   that is the id grammar, used to save a call and because hc reads such a
///   string as an id, not a guess at what the user meant. A terminal's id
///   beats another terminal's name.
/// - Otherwise a name: one live terminal called so. None or several is an
///   error, the same for every command and for mail.
///
/// `terms` is read only when a name must be looked up, so a command by id
/// on a [`Start::Bare`] context lists nothing. A bare number (`7`) is a
/// name like any other.
fn resolve_in(target: &str, machine: &Machine, has_id: impl FnOnce(&Addr) -> bool, terms: impl FnOnce() -> Result<Vec<TerminalInfo>>) -> Result<Addr> {
    let target = target.trim();
    if target == "self" {
        return need_me();
    }
    if target.contains('/')
        && let Some(a) = Addr::parse(target)
    {
        return Ok(a);
    }
    if hc::id_shaped(target) {
        let a = Addr::on(machine.clone(), target);
        if has_id(&a) {
            return Ok(a);
        }
    }
    let terms = terms()?;
    match named(&terms, machine, target).as_slice() {
        [one] => Ok(one.addr.clone()),
        [] => bail!("no terminal {:?} on {}", state::clean(target), machine),
        many => Err(several(many, target)),
    }
}

/// Words the CLI reads as something other than a terminal's name.
pub const RESERVED_NAMES: &[&str] = &["self", "all", "*"];

/// Why `name` can't be a terminal's `--name`, or `None`. `has_id` says
/// whether a terminal on the machine has that id (an id beats a name, so a
/// name equal to one could never be used).
pub fn name_problem(name: &str, has_id: impl FnOnce(&Addr) -> bool, machine: &Machine) -> Option<String> {
    let shown = state::clean(name);
    if RESERVED_NAMES.contains(&name) {
        return Some(format!("{shown:?} is a reserved word (self, all, *); pick another name"));
    }
    if name.contains(':') || name.contains('/') {
        return Some(format!("{shown:?} has a ':' or '/', which addresses use (role:x, box/t7); pick another name"));
    }
    if hc::id_shaped(name) && has_id(&Addr::on(machine.clone(), name)) {
        return Some(format!("{shown:?} is the id of a terminal on {machine}; pick another name"));
    }
    None
}

/// The live terminals other than `except` that already have `name`.
fn same_name<'a>(terms: &'a [TerminalInfo], machine: &Machine, name: &str, except: Option<&Addr>) -> Vec<&'a TerminalInfo> {
    named(terms, machine, name).into_iter().filter(|t| Some(&t.addr) != except).collect()
}

/// The live terminals on `machine` called `name`.
fn named<'a>(terms: &'a [TerminalInfo], machine: &Machine, name: &str) -> Vec<&'a TerminalInfo> {
    terms.iter().filter(|t| &t.addr.machine == machine && t.is_live() && name_matches(t, name)).collect()
}

fn warn_duplicate(same: &[&TerminalInfo], name: &str) {
    if !same.is_empty() {
        eprintln!(
            "bgr: warning: {} already named {:?} ({}); by name it will need an id to tell them apart",
            if same.len() == 1 { "a terminal is" } else { "terminals are" },
            state::clean(name),
            same.iter().map(|t| t.addr.to_string()).collect::<Vec<_>>().join(", ")
        );
    }
}

fn several(many: &[&TerminalInfo], name: &str) -> anyhow::Error {
    anyhow!("{} terminals are named {:?}; use an id ({})", many.len(), state::clean(name), many.iter().map(|t| t.addr.to_string()).collect::<Vec<_>>().join(", "))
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
        hc::Error::MachineUnreachable { machine, why } => unreachable_line(machine, why.as_deref()),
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
                state::Error::Unlisted { machine } => {
                    let m = one_line(&machine.to_string());
                    format!("{}. Address its terminals by id (`--host {m} read t1`)", one_line(&se.to_string()))
                }
                se => one_line(&se.to_string()),
            };
            // Keep context added on top ("card 3: ...").
            let top = one_line(&e.to_string());
            return (code, if top == one_line(&se.to_string()) { msg } else { top.replace(&one_line(&se.to_string()), &msg) });
        }
        if let Some(ce) = c.downcast_ref::<CallError>() {
            let code = if ce.write && ce.error.may_have_happened() { EXIT_UNKNOWN } else { 1 };
            return (code, one_line(&format!("{e:#}")));
        }
        if let Some(h) = c.downcast_ref::<hc::Error>() {
            return (1, hc_error(h));
        }
        if c.downcast_ref::<crate::source::RunRemoved>().is_some() {
            return (crate::source::EXIT_RUN_REMOVED, one_line(&format!("{e:#}")));
        }
        if c.downcast_ref::<crate::source::MayHaveHappened>().is_some() {
            return (EXIT_UNKNOWN, one_line(&format!("{e:#}")));
        }
    }
    (1, one_line(&format!("{e:#}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_line_is_75_for_a_write_and_1_for_a_read() {
        let lost = || hc::Error::LineLost { machine: "b".into(), why: Some("x\u{1b}[2J".into()) };
        let (code, msg) = failure(&CallError::write(lost()));
        assert_eq!(code, EXIT_UNKNOWN);
        assert!(msg.contains("may or may not have happened") && msg.contains("run it again") && !msg.contains('\u{1b}'), "{msg}");
        let (code, msg) = failure(&CallError::read(lost()));
        assert_eq!(code, 1);
        assert!(msg.contains("b's line went quiet or dropped before it answered"), "{msg}");
        // Context on top is kept.
        let (code, msg) = failure(&CallError::write(lost()).context("t3 started, but typing the prompt failed"));
        assert!(code == EXIT_UNKNOWN && msg.starts_with("t3 started") && msg.contains("may or may not"), "{msg}");
        // Refused before it went: nothing happened, and why is said.
        let e = hc::Error::MachineUnreachable { machine: "n".into(), why: Some("hc is not installed on n".into()) };
        let (code, msg) = failure(&CallError::write(e));
        assert_eq!(code, 1);
        assert!(msg.contains("n is unreachable: hc is not installed on n") && msg.contains("hc machine update n") && msg.contains("nothing was sent"), "{msg}");
    }

    fn term(id: &str, name: &str) -> TerminalInfo {
        TerminalInfo {
            addr: Addr::local(id),
            name: None,
            labels: [("bg.name".to_string(), name.to_string())].into(),
            argv: vec![],
            cwd: String::new(),
            state: "live".into(),
            cols: 80,
            rows: 24,
            pid: Some(1),
            title: String::new(),
            status: None,
            status_ms: None,
            foreground: None,
            exit_code: None,
            signal: None,
            reason: None,
            keep: false,
            created_ms: 0,
            finished_ms: None,
            parent: None,
            die_with_parent: false,
            turn: 0,
            reported: false,
            raw: serde_json::Value::Null,
        }
    }

    fn no_listing() -> Result<Vec<TerminalInfo>> {
        panic!("an address must not need a listing")
    }
    fn not_asked(a: &Addr) -> bool {
        panic!("{a} isn't shaped like an id: hc must not be asked")
    }

    #[test]
    fn an_existing_id_is_that_terminal() {
        let on = |m: &Machine, id: &str| Addr::on(m.clone(), id);
        for m in [Machine::Local, Machine::named("box")] {
            for id in ["t7", "t30", "t1q", "t2q", "t2v", "t9z", "t65jk"] {
                let asked = std::cell::Cell::new(None);
                let has = |a: &Addr| {
                    asked.set(Some(a.clone()));
                    true
                };
                assert_eq!(resolve_in(id, &m, has, no_listing).unwrap(), on(&m, id), "{id}");
                assert_eq!(asked.take(), Some(on(&m, id)), "hc is asked on the --host machine");
            }
        }
        assert_eq!(resolve_in("box/t2q", &Machine::Local, not_asked, no_listing).unwrap(), on(&Machine::named("box"), "t2q"));
    }

    #[test]
    fn a_bare_number_is_a_name() {
        // `7` is no longer `t7`: hc is not asked, and with no terminal so named, it is an error.
        let e = resolve_in("7", &Machine::Local, not_asked, || Ok(vec![term("t7", "w")])).unwrap_err().to_string();
        assert!(e.contains("no terminal \"7\" on this machine"), "{e}");
        assert_eq!(resolve_in("7", &Machine::Local, not_asked, || Ok(vec![term("t3", "7")])).unwrap(), Addr::local("t3"));
    }

    #[test]
    fn names_that_only_look_like_ids_are_names() {
        // hc allows these as names (a vowel, an `l`, a leading 0, no digit),
        // so it is never asked about them.
        let terms = || Ok(vec![term("t4", "test"), term("t5", "t1l"), term("t6", "t01"), term("t7", "todo"), term("t8", "t3po")]);
        for (name, id) in [("test", "t4"), ("t1l", "t5"), ("t01", "t6"), ("todo", "t7"), ("t3po", "t8")] {
            assert_eq!(resolve_in(name, &Machine::Local, not_asked, terms).unwrap(), Addr::local(id), "{name}");
        }
        let e = resolve_in("tmp", &Machine::Local, not_asked, terms).unwrap_err().to_string();
        assert!(e.contains("no terminal \"tmp\" on this machine"), "{e}");
    }

    #[test]
    fn an_id_beats_a_name_shaped_like_it() {
        // t5's `bg.name` is "t2q", and terminal t2q exists: the id wins.
        assert_eq!(resolve_in("t2q", &Machine::Local, |_| true, no_listing).unwrap(), Addr::local("t2q"));
        // No terminal has id t2q: the name.
        let terms = || Ok(vec![term("t5", "t2q"), term("t6", "w")]);
        assert_eq!(resolve_in("t2q", &Machine::Local, |_| false, terms).unwrap(), Addr::local("t5"));
    }

    #[test]
    fn an_id_nothing_has_is_not_found() {
        // Neither an id nor a name: an error naming it, not an address to try.
        let terms = || Ok(vec![term("t5", "w")]);
        for id in ["t7", "t2q"] {
            let e = resolve_in(id, &Machine::Local, |_| false, terms).unwrap_err().to_string();
            assert!(e.contains(&format!("no terminal \"{id}\" on this machine")), "{e}");
        }
        // Two terminals with that name and no such id: say so.
        let terms = || Ok(vec![term("t5", "t2q"), term("t6", "t2q")]);
        let e = resolve_in("t2q", &Machine::Local, |_| false, terms).unwrap_err().to_string();
        assert!(e.contains("2 terminals are named \"t2q\"; use an id (t5, t6)"), "{e}");
    }

    #[test]
    fn names_that_cannot_be_used() {
        let m = Machine::Local;
        for bad in ["self", "all", "*", "a:b", "role:x", "box/t7", "a/b"] {
            assert!(name_problem(bad, not_asked, &m).is_some(), "{bad}");
        }
        // An existing id; but `t2q` with no such terminal, and `worker-3`, are fine.
        assert!(name_problem("t2q", |_| true, &m).unwrap().contains("id of a terminal"));
        assert!(name_problem("t2q", |_| false, &m).is_none());
        assert!(name_problem("worker-3", not_asked, &m).is_none());
    }

    #[test]
    fn a_duplicate_is_found_except_the_terminal_itself() {
        let terms = vec![term("t1", "w"), term("t2", "w"), term("t3", "x")];
        assert_eq!(same_name(&terms, &Machine::Local, "w", None).len(), 2);
        assert_eq!(same_name(&terms, &Machine::Local, "w", Some(&Addr::local("t1"))).len(), 1);
        assert!(same_name(&terms, &Machine::Local, "x", Some(&Addr::local("t3"))).is_empty());
    }
}
