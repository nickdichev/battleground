//! herdr-core for the app: the hosts in the user's config as hc machines,
//! and terminals attached through hcclient.
//!
//! The app opens one connection, to this machine's core (`hc connect`), and
//! that core reaches every other machine (`docs/design/transport.md`,
//! option B). A host in the config becomes an hc machine of the same name,
//! added when it is missing and never removed or installed on.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use battleground_hcclient::{self as hc, Compat, Link, MachineInfo, Reach};

use crate::pty::PtyBackend;

/// A configured host, as the app would add it to hc.
#[derive(Clone, Debug, PartialEq)]
pub struct HostPlan {
    pub name: String,
    /// How hc reaches it, and the remote session; or why the app can't add it.
    pub reach: Result<(Reach, Option<String>), String>,
    /// Its ssh destination and port, for the browser's `--ssh`.
    pub ssh: Option<(String, Option<String>)>,
    /// Said about the entry along with any problem adding it.
    pub note: Option<String>,
}

impl HostPlan {
    /// `host` entries from the config file, then `BG_HOSTS` (which wins on a
    /// name both have).
    pub fn configured() -> Vec<Self> {
        let mut out: Vec<Self> = crate::settings::get().hosts.iter().map(Self::from_config).collect();
        if let Ok(spec) = std::env::var("BG_HOSTS") {
            for h in Self::parse_env(&spec) {
                match out.iter_mut().find(|x| x.name == h.name) {
                    Some(x) => *x = h,
                    None => out.push(h),
                }
            }
        }
        out
    }

    pub fn from_config(h: &battleground_config::Host) -> Self {
        let name = h.name.clone();
        let mut ssh = None;
        let mut note = None;
        let reach = match &h.transport {
            Some(t) => match t.name.as_str() {
                "ssh" => {
                    let dest = t.get("target").unwrap_or(&h.name).to_string();
                    if !dest.starts_with('-') {
                        ssh = Some((dest.clone(), t.get("port").map(String::from)));
                    }
                    if t.get("service").is_some() {
                        note = Some(SERVICE_NOTE.to_string());
                    }
                    let target = match t.get("port") {
                        Some(p) => format!("{dest}:{p}"),
                        None => dest,
                    };
                    Ok((Reach::Ssh(target), t.get("session").map(String::from)))
                }
                "local" => Err("a second core on this machine can't be shown here; remove the entry or add it to hc yourself".into()),
                "iroh" => Err("iroh hosts can't be reached through herdr-core yet; use transport=\"ssh\"".into()),
                other => Err(format!("transport \"{other}\" isn't supported by the app yet; use transport=\"ssh\", or add it yourself with `hc machine add {} --via CMD`", h.name)),
            },
            None => {
                ssh = ssh_of_command(&h.command);
                Self::from_command(&h.name, &h.command)
            }
        };
        HostPlan { name, reach, ssh, note }
    }

    /// An old `command=` entry. One that runs the old daemon over ssh
    /// becomes that ssh command as hc's `--via` (hc gives it the remote line
    /// as its last argument, like ssh); anything else can't be used.
    fn from_command(name: &str, command: &[String]) -> Result<(Reach, Option<String>), String> {
        let ends_in_daemon = command.len() >= 3 && command[command.len() - 2].ends_with("battleground-daemon") && command[command.len() - 1] == "proxy";
        match command.first().map(String::as_str) {
            Some(p) if p.ends_with("ssh") && ends_in_daemon => Ok((Reach::Via(command[..command.len() - 2].join(" ")), None)),
            Some(p) if p.ends_with("battleground-link") => Err("iroh hosts can't be reached through herdr-core yet; use transport=\"ssh\"".into()),
            _ => Err(format!("a command= host can't be used with herdr-core: use transport=\"ssh\", or add it yourself with `hc machine add {name} --via CMD`")),
        }
    }

    /// `BG_HOSTS="mini; nas=ssh nas battleground-daemon proxy"`. A bare name is an ssh host.
    fn parse_env(spec: &str) -> Vec<Self> {
        spec.split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|entry| match entry.split_once('=') {
                Some((name, cmd)) => {
                    let name = name.trim().to_string();
                    let command: Vec<String> = cmd.split_whitespace().map(String::from).collect();
                    HostPlan { reach: Self::from_command(&name, &command), ssh: ssh_of_command(&command), note: None, name }
                }
                None => HostPlan { name: entry.into(), reach: Ok((Reach::Ssh(entry.into()), None)), ssh: Some((entry.into(), None)), note: None },
            })
            .collect()
    }
}

/// `service=` on an ssh host: hc starts herdr-core itself.
pub const SERVICE_NOTE: &str = "(service= isn't used: hc runs herdr-core from the non-interactive PATH; ~/.local/bin works)";

/// The destination and port of `ssh … HOST battleground-daemon proxy`:
/// the last argument before the daemon, and `-p PORT` if given.
fn ssh_of_command(command: &[String]) -> Option<(String, Option<String>)> {
    if !command.first().is_some_and(|p| p.ends_with("ssh")) || command.len() < 4 {
        return None;
    }
    let args = &command[1..command.len() - 2];
    let dest = args.last()?.clone();
    if dest.starts_with('-') {
        return None;
    }
    let port = args.windows(2).find(|w| w[0] == "-p").map(|w| w[1].clone()).or_else(|| args.iter().find_map(|a| a.strip_prefix("-p").filter(|p| !p.is_empty()).map(String::from)));
    Some((dest, port))
}

/// One clear line, with what to do, for a host hc couldn't add.
pub fn add_problem(name: &str, e: &hc::Error) -> String {
    match e {
        hc::Error::Rpc(r) if r.kind == "hc_missing" => format!(
            "{name}: herdr-core isn't installed there. Install it on {name} yourself (on its PATH or in ~/.local/bin), or run `hc machine add {name} --install` in a terminal; Battleground installs nothing."
        ),
        hc::Error::Rpc(r) if r.kind == "incompatible" || r.kind == "too_old" => {
            format!("{name}: its herdr-core is too old ({}). Run `hc machine update {name}` in a terminal.", clean(&r.message))
        }
        hc::Error::MachineTooOld { version, minimum, .. } => {
            format!("{name}: its herdr-core {} is older than {minimum}. Run `hc machine update {name}` in a terminal.", clean(version))
        }
        hc::Error::Rpc(r) if r.kind.contains("login") || r.kind == "auth" => {
            format!("{name} needs a login. Run `hc machine login {name}` in a terminal.")
        }
        hc::Error::AlreadyAdded { message, .. } => format!("{name}: {} (it is already added under another name)", clean(message)),
        e => format!("{name}: couldn't add it ({}). Trying again in a minute.", clean(&e.to_string())),
    }
}

/// Whether adding should be tried again later (the host may come up).
pub fn add_retries(e: &hc::Error) -> bool {
    !matches!(e, hc::Error::Rpc(r) if r.kind == "hc_missing" || r.kind == "incompatible" || r.kind == "too_old" || r.kind.contains("login") || r.kind == "auth")
        && !matches!(e, hc::Error::MachineTooOld { .. } | hc::Error::AlreadyAdded { .. })
}

/// A machine that is added but can't be used: one line with what to do.
pub fn machine_problem(m: &MachineInfo) -> Option<String> {
    let name = &m.name;
    match (&m.compat, &m.link) {
        (Compat::TooOld { minimum }, _) => Some(format!(
            "{name}: its herdr-core {} is older than {minimum}. Run `hc machine update {name}` in a terminal.",
            clean(&m.version)
        )),
        (Compat::Unknown, Link::Connected) => Some(format!("{name}: its herdr-core says version {:?}. Run `hc machine update {name}` in a terminal.", clean(&m.version))),
        (_, Link::NeedsLogin { .. }) => Some(format!("{name} needs a login. Run `hc machine login {name}` in a terminal.")),
        _ => None,
    }
}

/// How a machine's line reads on the canvas: `None` when it is usable.
/// "not answering" (the client's probe) and "unreachable" (hc's own word)
/// are kept apart.
pub fn link_word(m: Option<&MachineInfo>) -> Option<&'static str> {
    let Some(m) = m else { return Some("not added here") };
    if m.compat != Compat::Ok {
        return Some("herdr-core too old");
    }
    match m.link {
        Link::Connected => None,
        Link::Silent { .. } => Some("not answering"),
        Link::Connecting => Some("reconnecting…"),
        Link::NeedsLogin { .. } => Some("needs a login"),
        Link::Unreachable { .. } | Link::Other(_) => Some("unreachable"),
    }
}

/// Untrusted text (from another machine) without control characters.
pub fn clean(s: &str) -> String {
    battleground_state::clean(s)
}

/// Why typed input wasn't sent, for the status bar.
pub fn refused_line(e: &hc::Error) -> String {
    match e {
        hc::Error::MachineSilent { machine, .. } => format!("{} is not answering: keys not sent", clean(machine)),
        hc::Error::MachineUnreachable { machine, .. } => format!("{} is unreachable: keys not sent", clean(machine)),
        hc::Error::MachineTooOld { machine, .. } => format!("{}'s herdr-core is too old: keys not sent", clean(machine)),
        hc::Error::NotConnected => "herdr-core isn't connected (reconnecting): keys not sent".into(),
        hc::Error::Ended { .. } => "the program has ended".into(),
        e => format!("keys not sent: {}", clean(&e.to_string())),
    }
}

/// An hc terminal seen as a PTY. Input that can't arrive is refused by
/// hcclient and nothing is sent; the refusal is kept for the view to show.
pub struct HcPty {
    term: RefCell<Option<Arc<hc::Terminal>>>,
    /// While set, size changes stay in the emulator (another viewer's resize).
    quiet: Cell<bool>,
    refused: RefCell<Option<hc::Error>>,
    /// Bytes handed to hc since the last check (typing clears a lost-keys note).
    sent: Cell<usize>,
}

impl HcPty {
    pub fn new(term: Arc<hc::Terminal>) -> Self {
        Self { term: RefCell::new(Some(term)), quiet: Cell::new(false), refused: RefCell::new(None), sent: Cell::new(0) }
    }

    /// The last refusal, once.
    pub fn take_refused(&self) -> Option<hc::Error> {
        self.refused.borrow_mut().take()
    }

    /// Bytes sent since the last call.
    pub fn take_sent(&self) -> usize {
        self.sent.replace(0)
    }

    /// Run `f` with size changes kept out of hc.
    pub fn quietly(&self, f: impl FnOnce()) {
        self.quiet.set(true);
        f();
        self.quiet.set(false);
    }

    /// Stop using the terminal (the reader detaches it).
    pub fn detach(&self) {
        self.term.borrow_mut().take();
    }
}

impl PtyBackend for HcPty {
    fn write(&self, data: &[u8]) {
        let Some(t) = self.term.borrow().clone() else {
            *self.refused.borrow_mut() = Some(hc::Error::NotConnected);
            return;
        };
        match t.input(data) {
            Ok(()) => self.sent.set(self.sent.get() + data.len()),
            Err(e) => *self.refused.borrow_mut() = Some(e),
        }
    }

    fn resize(&self, cols: u16, rows: u16, pixel_width: u16, pixel_height: u16) {
        if self.quiet.get() {
            return;
        }
        let Some(t) = self.term.borrow().clone() else { return };
        let _ = t.resize(cols, rows);
        if cols > 0 && rows > 0 && pixel_width > 0 && pixel_height > 0 {
            t.set_cell_size(pixel_width / cols, pixel_height / rows);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use battleground_config::{Host, HostTransport};

    fn host(name: &str, command: &[&str], transport: Option<(&str, &[(&str, &str)])>) -> Host {
        Host {
            name: name.into(),
            command: command.iter().map(|s| s.to_string()).collect(),
            transport: transport.map(|(n, o)| HostTransport { name: n.into(), options: o.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() }),
        }
    }

    #[test]
    fn config_hosts_become_hc_machines() {
        let p = HostPlan::from_config(&host("mini", &[], Some(("ssh", &[]))));
        assert_eq!(p.reach, Ok((Reach::Ssh("mini".into()), None)));
        let p = HostPlan::from_config(&host("box", &[], Some(("ssh", &[("target", "me@box"), ("port", "2222"), ("session", "bg")]))));
        assert_eq!(p.reach, Ok((Reach::Ssh("me@box:2222".into()), Some("bg".into()))));
        assert_eq!(p.ssh, Some(("me@box".into(), Some("2222".into()))));
        assert_eq!(p.note, None);
        let p = HostPlan::from_config(&host("box", &["ssh", "-p", "2222", "box", "battleground-daemon", "proxy"], None));
        assert_eq!(p.reach, Ok((Reach::Via("ssh -p 2222 box".into()), None)));
        assert_eq!(p.ssh, Some(("box".into(), Some("2222".into()))));
        let p = HostPlan::from_config(&host("s", &[], Some(("ssh", &[("service", "~/.nix-profile/bin/hc connect")]))));
        assert_eq!(p.note.as_deref(), Some(SERVICE_NOTE));
        assert!(HostPlan::from_config(&host("c", &["docker", "exec", "-i", "dev", "hc", "connect"], None)).reach.is_err());
        assert!(HostPlan::from_config(&host("m", &[], Some(("iroh", &[("id", "x")])))).reach.is_err());
        let env = HostPlan::parse_env("mini; nas=ssh nas ~/bin/battleground-daemon proxy");
        assert_eq!(env[0].reach, Ok((Reach::Ssh("mini".into()), None)));
        assert_eq!(env[1].reach, Ok((Reach::Via("ssh nas".into()), None)));
        assert_eq!((env[0].ssh.clone(), env[1].ssh.clone()), (Some(("mini".into(), None)), Some(("nas".into(), None))));
    }

    #[test]
    fn problems_say_what_to_do() {
        let missing = hc::Error::Rpc(hc::RpcError { kind: "hc_missing".into(), message: "hc is not installed on fw".into(), hint: None });
        let line = add_problem("fw", &missing);
        assert!(line.contains("hc machine add fw --install") && line.contains("installs nothing"), "{line}");
        assert!(!add_retries(&missing));
        let down = hc::Error::Rpc(hc::RpcError { kind: "unreachable".into(), message: "ssh: connect\x1b[31m refused".into(), hint: None });
        assert!(add_retries(&down));
        assert!(!add_problem("fw", &down).contains('\x1b'));
        let mut m = MachineInfo {
            name: "box".into(),
            host: "box".into(),
            id: "x".into(),
            version: "0.1.5".into(),
            compat: Compat::TooOld { minimum: hc::MIN_VERSION },
            link: Link::Connected,
            target: "box".into(),
            via: false,
            session: None,
            temporary: false,
        };
        assert!(machine_problem(&m).unwrap().contains("hc machine update box"));
        m.compat = Compat::Ok;
        m.link = Link::NeedsLogin { why: None };
        assert!(machine_problem(&m).unwrap().contains("hc machine login box"));
        m.link = Link::Silent { for_ms: 5000 };
        assert_eq!(link_word(Some(&m)), Some("not answering"));
        m.link = Link::Unreachable { since_ms: None, why: None };
        assert_eq!(link_word(Some(&m)), Some("unreachable"));
    }
}
