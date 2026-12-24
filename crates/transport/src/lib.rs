//! Transports: from a `host` entry in the config to a connected byte stream
//! to that host's herdr-core (`docs/design/transport.md`).
//!
//! The lowest layer is a command whose stdin/stdout are the stream. Each
//! named transport only decides which command that is:
//!
//! | transport | runs |
//! |---|---|
//! | `local` | `hc connect` |
//! | `ssh` | `ssh -T … TARGET 'hc connect'` |
//! | `iroh` | `battleground-link proxy ID` (unchanged; see the design doc for what it reaches) |
//! | `command` | the entry's `command=`, as written |
//! | anything else, `foo` | `battleground-net-foo connect HOST SERVICE [KEY=VALUE]...` |
//!
//! [`Transports::connect`] starts it in its own session and group, watched by a
//! small `sh` that kills the group when this process dies, so nothing is left
//! running even after a SIGKILL. The stream is a pair of `futures-io` halves,
//! usable from any executor.

mod backoff;
mod process;

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use backoff::Backoff;
pub use battleground_config::{Host, HostTransport};
pub use process::{Closed, Connection, Handle, Info, Reader, Watch, Writer};

/// What runs on the far side when an entry doesn't say (`service=`).
pub const DEFAULT_SERVICE: &str = "hc connect";

/// One host to reach: the parsed form of a `host` entry.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Target {
    /// The name the user knows it by (`host "box"`), `local` for this machine.
    pub host: String,
    /// `local`, `ssh`, `iroh`, `command`, or an external transport's name.
    pub transport: String,
    /// The entry's settings, every value as text.
    pub options: BTreeMap<String, String>,
    /// For `command`: the command line, split on whitespace.
    pub command: Vec<String>,
}

impl Target {
    /// This machine's core.
    pub fn local() -> Self {
        Target { host: "local".into(), transport: "local".into(), ..Default::default() }
    }

    pub fn from_config(h: &Host) -> Self {
        match &h.transport {
            Some(t) => Target {
                host: h.name.clone(),
                transport: t.name.clone(),
                options: t.options.iter().cloned().collect(),
                command: Vec::new(),
            },
            None => Target { host: h.name.clone(), transport: "command".into(), options: BTreeMap::new(), command: h.command.clone() },
        }
    }

    /// `transport` with `key=value` settings, mostly for tests.
    pub fn new(host: &str, transport: &str, options: &[(&str, &str)]) -> Self {
        Target {
            host: host.into(),
            transport: transport.into(),
            options: options.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            command: Vec::new(),
        }
    }

    pub fn option(&self, key: &str) -> Option<&str> {
        self.options.get(key).map(String::as_str)
    }

    /// The command line to run on the far side: `service=` (default
    /// `hc connect`), then `--session S` for `session=`. It's a shell line:
    /// ssh hands it to the remote shell, so `~/bin/hc connect` works.
    pub fn service(&self) -> String {
        let mut line = self.option("service").unwrap_or(DEFAULT_SERVICE).trim().to_string();
        if let Some(s) = self.option("session") {
            line.push_str(" --session ");
            line.push_str(&sh_quote(s));
        }
        line
    }

    /// Whether the entry chose what runs on the far side.
    fn names_service(&self) -> bool {
        self.options.contains_key("service") || self.options.contains_key("session")
    }
}

/// A command to start: the bottom of every transport.
#[derive(Clone, Debug, PartialEq)]
pub struct Launch {
    /// A bare name is looked up in [`Transports::search`]; a path is used as is.
    pub program: String,
    pub args: Vec<String>,
    /// Environment changes, in order. `None` removes the variable.
    pub env: Vec<(String, Option<String>)>,
}

impl Launch {
    fn new(program: impl Into<String>, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Launch { program: program.into(), args: args.into_iter().map(Into::into).collect(), env: Vec::new() }
    }

    /// The whole command line, for messages and the UI.
    pub fn argv(&self) -> Vec<String> {
        std::iter::once(self.program.clone()).chain(self.args.iter().cloned()).collect()
    }
}

/// Why a connection couldn't be made.
#[derive(Debug)]
pub enum Error {
    /// The entry can't work as written. Retrying won't help; fix the config.
    Config(String),
    /// A program the transport needs isn't installed. Retrying won't help
    /// until it is.
    NotFound { program: String, hint: String },
    /// Starting the command failed.
    Spawn(std::io::Error),
}

impl Error {
    /// True when retrying without a config or install change is pointless.
    pub fn is_permanent(&self) -> bool {
        matches!(self, Error::Config(_) | Error::NotFound { .. })
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Config(m) => f.write_str(m),
            Error::NotFound { hint, .. } => f.write_str(hint),
            Error::Spawn(e) => write!(f, "couldn't start it: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// One way of reaching a host. Implementations only build the command; the
/// process, its cleanup and the stream are the same for all of them.
pub trait Transport: Send + Sync {
    /// Shown in the UI and in errors: `ssh`, `iroh`, …
    fn name(&self) -> &str;
    /// The command whose stdio is the stream to `target`'s herdr-core.
    fn launch(&self, target: &Target, env: &Transports) -> Result<Launch, Error>;
}

/// `hc connect` on this machine. Inside an hc terminal, the core that
/// terminal belongs to (`HC_TERMINAL_SOCKET`), unless `session=` picks one.
pub struct Local;

impl Transport for Local {
    fn name(&self) -> &str {
        "local"
    }

    fn launch(&self, target: &Target, env: &Transports) -> Result<Launch, Error> {
        let default_bin = || {
            std::env::var("BG_HC")
                .ok()
                .filter(|s| !s.is_empty())
                .or_else(|| env.find("herdr-core").map(|p| p.display().to_string()))
                .unwrap_or_else(|| "hc".into())
        };
        // A local command line, split on whitespace like `command=`.
        let mut words: Vec<String> = match target.option("service") {
            Some(s) => s.split_whitespace().map(String::from).collect(),
            None => vec![default_bin(), "connect".into()],
        };
        if let Some(s) = target.option("session") {
            words.extend(["--session".into(), s.into()]);
        }
        let (prog, args) = words.split_first().ok_or_else(|| Error::Config(format!("host {:?}: service= is empty", target.host)))?;
        let mut l = Launch::new(prog.clone(), args.to_vec());
        // Terminals the core starts shouldn't think they're inside the
        // terminal that launched us, or inside a battleground-daemon session.
        for (k, _) in std::env::vars_os() {
            if let Some(k) = k.to_str()
                && (is_outer_terminal_var(k) || k == OLD_SESSION_ID || k == OLD_SOCKET)
            {
                l.env.push((k.into(), None));
            }
        }
        if !target.options.contains_key("session")
            && let Some(s) = std::env::var("HC_TERMINAL_SOCKET").ok().filter(|s| !s.is_empty())
        {
            l.env.push(("HC_SOCKET".into(), Some(s)));
        }
        Ok(l)
    }
}

/// `ssh TARGET 'hc connect'`. Never prompts (`BatchMode`), gives up on a
/// host that doesn't answer in 10 s (`ConnectTimeout`) instead of TCP's
/// 75 s or more, and notices a dead network in about 45 s (`ServerAlive*`)
/// instead of TCP's hours.
pub struct Ssh;

impl Transport for Ssh {
    fn name(&self) -> &str {
        "ssh"
    }

    fn launch(&self, target: &Target, _: &Transports) -> Result<Launch, Error> {
        let dest = target.option("target").unwrap_or(&target.host);
        if dest.is_empty() || dest.starts_with('-') {
            return Err(Error::Config(format!("host {:?}: ssh target {dest:?} isn't a destination", target.host)));
        }
        let mut args: Vec<String> =
            ["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3"].map(String::from).to_vec();
        if let Some(port) = target.option("port") {
            if port.parse::<u16>().is_err() {
                return Err(Error::Config(format!("host {:?}: port {port:?} isn't a port number", target.host)));
            }
            args.extend(["-p".into(), port.into()]);
        }
        args.extend(["--".into(), dest.into(), target.service()]);
        Ok(Launch::new("ssh", args))
    }
}

/// `battleground-link proxy ID`, unchanged. Its remote end always runs
/// `battleground-daemon proxy` beside the remote link (spike-findings §19),
/// so `service=` can't be honoured and is refused.
pub struct Iroh;

impl Transport for Iroh {
    fn name(&self) -> &str {
        "iroh"
    }

    fn launch(&self, target: &Target, _: &Transports) -> Result<Launch, Error> {
        let id = target
            .option("id")
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::Config(format!("host {:?}: iroh needs id= (the remote's `battleground-link id`)", target.host)))?;
        if target.names_service() {
            return Err(Error::Config(format!(
                "host {:?}: iroh can't choose what runs on the far side yet; battleground-link always runs \
                 `battleground-daemon proxy` there (drop service=/session=)",
                target.host
            )));
        }
        Ok(Launch::new("battleground-link", ["proxy", id]))
    }
}

/// `host NAME command="..."`: the command as written. The user owns what it
/// reaches.
pub struct CommandLine;

impl Transport for CommandLine {
    fn name(&self) -> &str {
        "command"
    }

    fn launch(&self, target: &Target, _: &Transports) -> Result<Launch, Error> {
        let (prog, args) = target
            .command
            .split_first()
            .ok_or_else(|| Error::Config(format!("host {:?}: command= is empty", target.host)))?;
        Ok(Launch::new(prog.clone(), args.to_vec()))
    }
}

/// Any other name `foo`: the program `battleground-net-foo`, run as
/// `battleground-net-foo connect HOST SERVICE [KEY=VALUE]...`, whose stdio is
/// the stream. Lines on its stderr of the form `bg-net: key=value ...` are
/// facts about the link (`latency-ms=7`); everything else is diagnostics.
/// Exit status 2 means the entry is wrong (not retried).
pub struct External {
    pub name: String,
}

impl External {
    pub fn program(&self) -> String {
        format!("battleground-net-{}", self.name)
    }
}

impl Transport for External {
    fn name(&self) -> &str {
        &self.name
    }

    fn launch(&self, target: &Target, _: &Transports) -> Result<Launch, Error> {
        if !is_name(&self.name) {
            return Err(Error::Config(format!("host {:?}: {:?} isn't a transport name", target.host, self.name)));
        }
        // Nothing the program could read as an option.
        if target.host.is_empty() || target.host.starts_with('-') {
            return Err(Error::Config(format!("host {:?}: a host name for an external transport can't start with '-'", target.host)));
        }
        let mut args = vec!["connect".to_string(), target.host.clone(), target.service()];
        for (k, v) in target.options.iter().filter(|(k, _)| !["service", "session"].contains(&k.as_str())) {
            if !is_name(k) {
                return Err(Error::Config(format!("host {:?}: {k:?} isn't a setting name", target.host)));
            }
            args.push(format!("{k}={v}"));
        }
        Ok(Launch::new(self.program(), args))
    }
}

/// The transports and the environment they run in.
#[derive(Clone, Debug)]
pub struct Transports {
    /// Where programs are found: this executable's folder, then `PATH`.
    pub search: Vec<PathBuf>,
    /// Environment changes applied after the transport's own (tests use it
    /// to isolate a core).
    pub env: Vec<(String, Option<String>)>,
    /// How long a closed connection's processes get after SIGTERM before
    /// SIGKILL.
    pub grace: Duration,
    /// Copy the command's stderr to ours (it's also kept for [`Closed`]).
    pub forward_stderr: bool,
}

impl Default for Transports {
    fn default() -> Self {
        Self::new()
    }
}

impl Transports {
    pub fn new() -> Self {
        let mut search: Vec<PathBuf> = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).into_iter().collect();
        if let Some(path) = std::env::var_os("PATH") {
            search.extend(std::env::split_paths(&path));
        }
        Transports { search, env: Vec::new(), grace: Duration::from_secs(1), forward_stderr: true }
    }

    /// The transport called `name`: built in, else external.
    pub fn get(&self, name: &str) -> Box<dyn Transport> {
        match name {
            "local" => Box::new(Local),
            "ssh" => Box::new(Ssh),
            "iroh" => Box::new(Iroh),
            "command" => Box::new(CommandLine),
            other => Box::new(External { name: other.into() }),
        }
    }

    /// `name` in [`Self::search`], or `None`.
    pub fn find(&self, name: &str) -> Option<PathBuf> {
        if name.contains('/') {
            return Some(PathBuf::from(name)).filter(|p| p.is_file());
        }
        self.search.iter().map(|d| d.join(name)).find(|p| is_executable(p))
    }

    /// The command `target` would run, with its program found. Doesn't start
    /// anything.
    pub fn launch(&self, target: &Target) -> Result<Launch, Error> {
        let transport = self.get(&target.transport);
        let mut l = transport.launch(target, self)?;
        let found = self.find(&l.program).ok_or_else(|| Error::NotFound {
            program: l.program.clone(),
            hint: match target.transport.as_str() {
                "local" | "ssh" | "iroh" | "command" => {
                    format!("host {:?} ({}): {} isn't installed (looked beside this program and on PATH)", target.host, transport.name(), l.program)
                }
                name => format!(
                    "host {:?}: no transport {name:?}; it would be the program {} (looked beside this program and on PATH)",
                    target.host, l.program
                ),
            },
        })?;
        l.program = found.display().to_string();
        l.env.extend(self.env.iter().cloned());
        Ok(l)
    }

    /// Start `target`'s command and hand back its stream. Returns as soon as
    /// it's running: whether the far side answers is for the protocol's
    /// hello to find out.
    pub fn connect(&self, target: &Target) -> Result<Connection, Error> {
        let launch = self.launch(target)?;
        process::spawn(self, target, launch)
    }
}

/// A transport or setting name: letters, digits, `-` and `_`, not starting
/// with `-`. Names can come from elsewhere than the config (`BG_HOSTS`).
fn is_name(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The old daemon's session variables (`battleground-daemon`).
const OLD_SESSION_ID: &str = "BG_SESSION_ID";
const OLD_SOCKET: &str = "BATTLEGROUND_SOCKET";

/// Environment variables that describe the terminal that launched us.
fn is_outer_terminal_var(name: &str) -> bool {
    const PREFIXES: &[&str] = &["HERDR_", "GHOSTTY_", "KITTY_", "WEZTERM_", "CMUX_", "SUPACODE_", "ITERM_", "TMUX", "VSCODE_", "ZELLIJ"];
    const NAMES: &[&str] = &["TERM_PROGRAM_VERSION", "TERMINFO", "LC_TERMINAL", "LC_TERMINAL_VERSION", "STY", "WINDOWID", "TERM_SESSION_ID"];
    NAMES.contains(&name) || PREFIXES.iter().any(|p| name.starts_with(p))
}

/// One shell word.
pub fn sh_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c)) {
        s.into()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Transports {
        Transports { search: Vec::new(), ..Transports::new() }
    }

    #[test]
    fn config_entries_become_targets() {
        let (c, problems) = battleground_config::parse(
            "host \"mini\"\nhost \"box\" transport=\"ssh\" target=\"me@box\" port=2222\nhost \"dev\" command=\"fly ssh console\"\n",
        );
        assert!(problems.is_empty(), "{problems:?}");
        let t: Vec<Target> = c.hosts.iter().map(Target::from_config).collect();
        assert_eq!(t[0], Target::new("mini", "ssh", &[]));
        assert_eq!(t[1], Target::new("box", "ssh", &[("target", "me@box"), ("port", "2222")]));
        assert_eq!((t[2].transport.as_str(), t[2].command.clone()), ("command", vec!["fly".into(), "ssh".into(), "console".into()]));
    }

    #[test]
    fn ssh_runs_the_service_there() {
        let l = Ssh.launch(&Target::new("box", "ssh", &[]), &env()).unwrap();
        assert_eq!(l.program, "ssh");
        assert_eq!(l.args[l.args.len() - 3..], ["--", "box", "hc connect"]);
        assert!(l.args.contains(&"BatchMode=yes".to_string()) && l.args.contains(&"ConnectTimeout=10".to_string()));

        let t = Target::new("box", "ssh", &[("target", "me@10.0.0.2"), ("port", "2222"), ("service", "~/bin/hc connect"), ("session", "bg test")]);
        let l = Ssh.launch(&t, &env()).unwrap();
        assert_eq!(l.args[l.args.len() - 5..], ["-p", "2222", "--", "me@10.0.0.2", "~/bin/hc connect --session 'bg test'"]);

        assert!(matches!(Ssh.launch(&Target::new("box", "ssh", &[("port", "x")]), &env()), Err(Error::Config(_))));
        assert!(matches!(Ssh.launch(&Target::new("box", "ssh", &[("target", "-oProxyCommand=x")]), &env()), Err(Error::Config(_))));
    }

    #[test]
    fn iroh_wraps_the_link_and_refuses_a_service() {
        let l = Iroh.launch(&Target::new("mini", "iroh", &[("id", "abc")]), &env()).unwrap();
        assert_eq!(l.argv(), ["battleground-link", "proxy", "abc"]);
        let e = Iroh.launch(&Target::new("mini", "iroh", &[("id", "abc"), ("service", "hc connect")]), &env()).unwrap_err();
        assert!(e.to_string().contains("battleground-daemon proxy"), "{e}");
        assert!(Iroh.launch(&Target::new("mini", "iroh", &[]), &env()).unwrap_err().is_permanent());
    }

    #[test]
    fn local_runs_hc_connect() {
        let l = Local.launch(&Target::local(), &env()).unwrap();
        assert_eq!(l.args, ["connect"]);
        let l = Local.launch(&Target::new("scratch", "local", &[("service", "/opt/hc connect"), ("session", "scratch")]), &env()).unwrap();
        assert_eq!(l.argv(), ["/opt/hc", "connect", "--session", "scratch"]);
        assert!(!l.env.iter().any(|(k, _)| k == "HC_SOCKET"));
    }

    #[test]
    fn unknown_names_are_external_programs() {
        let t = Target::new("lab", "tailscale", &[("machine", "lab"), ("session", "s")]);
        let l = env().get("tailscale").launch(&t, &env()).unwrap();
        assert_eq!(l.argv(), ["battleground-net-tailscale", "connect", "lab", "hc connect --session s", "machine=lab"]);
        let e = env().launch(&t).unwrap_err();
        assert!(e.is_permanent());
        assert!(e.to_string().contains("no transport \"tailscale\""), "{e}");
        // Nothing that reaches the program as an option, or a path.
        for bad in [Target::new("-x", "tailscale", &[]), Target::new("lab", "tailscale", &[("-o", "1")]), Target::new("lab", "../x", &[]), Target::new("lab", "-x", &[])] {
            assert!(matches!(env().launch(&bad), Err(Error::Config(_))), "{bad:?}");
        }
    }
}
