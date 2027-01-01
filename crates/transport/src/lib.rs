//! The connection to this machine's herdr-core: `hc connect` as a child
//! process whose stdin/stdout are the stream (`docs/design/transport.md`).
//! Other machines are herdr-core's job, not this crate's.
//!
//! [`Transports::connect`] starts it in its own session and group, watched by a
//! small `sh` that kills the group when this process dies, so nothing is left
//! running even after a SIGKILL. The stream is a pair of `futures-io` halves,
//! usable from any executor.

mod backoff;
mod process;

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use backoff::Backoff;
pub use process::{Closed, Connection, Handle, Info, Reader, Watch, Writer};

/// What to connect to: this machine's core, or a command that stands in for
/// `hc connect` (tests use it to reach an isolated core).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Target {
    /// Shown in messages: `local` for this machine's core.
    pub host: String,
    /// The command line to run instead of `hc connect`, split on whitespace
    /// (no shell).
    pub service: Option<String>,
    /// Adds `--session S`: a named core instead of the default one.
    pub session: Option<String>,
}

impl Target {
    /// This machine's core.
    pub fn local() -> Self {
        Target { host: "local".into(), ..Default::default() }
    }

    /// `service` run in place of `hc connect`, shown as `host`.
    pub fn new(host: &str, service: &str) -> Self {
        Target { host: host.into(), service: Some(service.into()), session: None }
    }
}

/// The command to start: the program, its arguments and the environment
/// changes.
#[derive(Clone, Debug, PartialEq)]
pub struct Launch {
    /// A bare name is looked up in [`Transports::search`]; a path is used as is.
    pub program: String,
    pub args: Vec<String>,
    /// Environment changes, in order. `None` removes the variable.
    pub env: Vec<(String, Option<String>)>,
}

impl Launch {
    /// The whole command line, for messages and the UI.
    pub fn argv(&self) -> Vec<String> {
        std::iter::once(self.program.clone()).chain(self.args.iter().cloned()).collect()
    }
}

/// Why a connection couldn't be made. With each variant nothing was sent
/// to the core and nothing is left running: a command that did start is
/// killed and reaped before the error is returned.
#[derive(Debug)]
pub enum Error {
    /// The target can't work as written. Retrying won't help.
    Config(String),
    /// The program isn't installed. Retrying won't help until it is.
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

/// `hc connect` on this machine. Inside an hc terminal, the core that
/// terminal belongs to (`HC_TERMINAL_SOCKET`), unless `session` picks one
/// or `HC_SOCKET` is set ([`terminal_core`]).
fn local(target: &Target, env: &Transports) -> Result<Launch, Error> {
    let default_bin = || {
        std::env::var("BG_HC")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| env.find("herdr-core").map(|p| p.display().to_string()))
            .unwrap_or_else(|| "hc".into())
    };
    let mut words: Vec<String> = match &target.service {
        Some(s) => s.split_whitespace().map(String::from).collect(),
        None => vec![default_bin(), "connect".into()],
    };
    if let Some(s) = &target.session {
        words.extend(["--session".into(), s.clone()]);
    }
    let (prog, args) = words.split_first().ok_or_else(|| Error::Config(format!("host {:?}: service= is empty", target.host)))?;
    let mut l = Launch { program: prog.clone(), args: args.to_vec(), env: Vec::new() };
    // Terminals the core starts shouldn't think they're inside the
    // terminal that launched us.
    for (k, _) in std::env::vars_os() {
        if let Some(k) = k.to_str()
            && is_outer_terminal_var(k)
        {
            l.env.push((k.into(), None));
        }
    }
    if target.session.is_none()
        && let Some(s) = terminal_core(|k| std::env::var(k).ok())
    {
        l.env.push(("HC_SOCKET".into(), Some(s)));
    }
    Ok(l)
}

/// The socket to pass on as `HC_SOCKET`: the core of the hc terminal we run
/// in (`HC_TERMINAL_SOCKET`, which hc sets in each terminal; it doesn't set
/// `HC_SOCKET`). An `HC_SOCKET` set by hand wins, so a core isolated that way
/// stays isolated inside a terminal: then `None`, and hc reads it itself.
/// Empty counts as unset.
fn terminal_core(var: impl Fn(&str) -> Option<String>) -> Option<String> {
    let set = |k| var(k).filter(|s: &String| !s.is_empty());
    if set("HC_SOCKET").is_some() {
        return None;
    }
    set("HC_TERMINAL_SOCKET")
}

/// Where programs are found, and how connections are run.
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
        let mut l = local(target, self)?;
        let found = self.find(&l.program).ok_or_else(|| Error::NotFound {
            program: l.program.clone(),
            hint: format!("host {:?}: {} isn't installed (looked beside this program and on PATH)", target.host, l.program),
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

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Environment variables that describe the terminal that launched us.
fn is_outer_terminal_var(name: &str) -> bool {
    const PREFIXES: &[&str] = &["HERDR_", "GHOSTTY_", "KITTY_", "WEZTERM_", "CMUX_", "SUPACODE_", "ITERM_", "TMUX", "VSCODE_", "ZELLIJ"];
    const NAMES: &[&str] = &["TERM_PROGRAM_VERSION", "TERMINFO", "LC_TERMINAL", "LC_TERMINAL_VERSION", "STY", "WINDOWID", "TERM_SESSION_ID"];
    NAMES.contains(&name) || PREFIXES.iter().any(|p| name.starts_with(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Transports {
        Transports { search: Vec::new(), ..Transports::new() }
    }

    #[test]
    fn local_runs_hc_connect() {
        let l = local(&Target::local(), &env()).unwrap();
        assert_eq!(l.args, ["connect"]);
        let t = Target { session: Some("scratch".into()), ..Target::new("scratch", "/opt/hc connect") };
        let l = local(&t, &env()).unwrap();
        assert_eq!(l.argv(), ["/opt/hc", "connect", "--session", "scratch"]);
        assert!(!l.env.iter().any(|(k, _)| k == "HC_SOCKET"));
        assert!(matches!(local(&Target::new("x", " "), &env()), Err(Error::Config(_))));
    }

    fn vars<'a>(set: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| set.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn an_explicit_hc_socket_beats_the_terminal_socket() {
        let set = [("HC_TERMINAL_SOCKET", "/home/u/.local/state/herdr-core/default/default.sock"), ("HC_SOCKET", "/tmp/bg-x/hc.sock")];
        assert_eq!(terminal_core(vars(&set)), None);
        assert_eq!(terminal_core(vars(&set[1..])), None);
    }

    #[test]
    fn inside_a_terminal_its_core_is_reached() {
        // What hc sets in a terminal: HC_TERMINAL_SOCKET, and no HC_SOCKET.
        let sock = "/home/u/.local/state/herdr-core/default/default.sock";
        assert_eq!(terminal_core(vars(&[("HC_TERMINAL_SOCKET", sock)])).as_deref(), Some(sock));
        assert_eq!(terminal_core(vars(&[("HC_TERMINAL_SOCKET", sock), ("HC_SOCKET", "")])).as_deref(), Some(sock));
        assert_eq!(terminal_core(vars(&[("HC_TERMINAL_SOCKET", "")])), None);
        assert_eq!(terminal_core(vars(&[])), None);
    }

    #[test]
    fn a_missing_program_is_permanent() {
        let e = env().launch(&Target::new("x", "battleground-test-missing")).unwrap_err();
        assert!(matches!(e, Error::NotFound { .. }) && e.is_permanent(), "{e}");
    }
}
