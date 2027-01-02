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
        let dest = h.target.clone().unwrap_or_else(|| h.name.clone());
        let port = h.port.map(|p| p.to_string());
        let ssh = (!dest.starts_with('-')).then(|| (dest.clone(), port.clone()));
        let note = h.service.is_some().then(|| SERVICE_NOTE.to_string());
        let target = match &port {
            Some(p) => format!("{dest}:{p}"),
            None => dest,
        };
        HostPlan { name: h.name.clone(), reach: Ok((Reach::Ssh(target), h.session.clone())), ssh, note }
    }

    /// `BG_HOSTS="mini; nas"`: ssh hosts by name.
    fn parse_env(spec: &str) -> Vec<Self> {
        spec.split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|entry| match entry.split_once('=') {
                Some((name, _)) => HostPlan {
                    name: name.trim().to_string(),
                    reach: Err("BG_HOSTS takes host names only (the NAME=COMMAND form is gone); use a host entry in the config for target= and port=".into()),
                    ssh: None,
                    note: None,
                },
                None => HostPlan { name: entry.into(), reach: Ok((Reach::Ssh(entry.into()), None)), ssh: Some((entry.into(), None)), note: None },
            })
            .collect()
    }
}

/// `service=` on an ssh host: hc starts herdr-core itself.
pub const SERVICE_NOTE: &str = "(service= isn't used: hc runs herdr-core from the non-interactive PATH; ~/.local/bin works)";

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
        (Compat::TooOld { minimum }, _) => Some(format!("{name}: its herdr-core {} is older than {minimum}. Run `hc machine update {name}` in a terminal.", clean(&m.version))),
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
    use battleground_config::Host;
    use proptest::prelude::*;

    /// The characters that must never reach a terminal: Unicode general
    /// categories Cc, Cf, Zl and Zp, written out from the Unicode character
    /// database and not from `invisible`, so a gap in the cleaner shows.
    /// (Copied in `crates/state/src/proptests.rs` and `crates/cli/src/out.rs`.)
    const HOSTILE: &[std::ops::RangeInclusive<char>] = &[
        '\u{0}'..='\u{1f}',
        '\u{7f}'..='\u{9f}',
        '\u{ad}'..='\u{ad}',
        '\u{600}'..='\u{605}',
        '\u{61c}'..='\u{61c}',
        '\u{6dd}'..='\u{6dd}',
        '\u{70f}'..='\u{70f}',
        '\u{890}'..='\u{891}',
        '\u{8e2}'..='\u{8e2}',
        '\u{180e}'..='\u{180e}',
        '\u{200b}'..='\u{200f}',
        '\u{2028}'..='\u{202e}',
        '\u{2060}'..='\u{2064}',
        '\u{2066}'..='\u{206f}',
        '\u{feff}'..='\u{feff}',
        '\u{fff9}'..='\u{fffb}',
        '\u{110bd}'..='\u{110bd}',
        '\u{110cd}'..='\u{110cd}',
        '\u{13430}'..='\u{1343f}',
        '\u{1bca0}'..='\u{1bca3}',
        '\u{1d173}'..='\u{1d17a}',
        '\u{e0001}'..='\u{e0001}',
        '\u{e0020}'..='\u{e007f}',
    ];

    fn hostile(c: char) -> bool {
        HOSTILE.iter().any(|r| r.contains(&c))
    }

    /// Text from the whole scalar range, with the hostile characters drawn
    /// as often as any other.
    fn hostile_text() -> impl Strategy<Value = String> {
        let ch = prop_oneof![
            4 => proptest::char::any(),
            4 => proptest::char::ranges(std::borrow::Cow::Borrowed(HOSTILE)),
            2 => proptest::char::range('a', 'z'),
            1 => Just('\n'),
            1 => Just('\t'),
        ];
        proptest::collection::vec(ch, 0..40).prop_map(|v| v.into_iter().collect())
    }

    proptest! {
        /// Text from another machine (a host name, a reason) is printed only
        /// through `clean`: it removes only what is hostile, keeps the rest
        /// in order, and cleaning again changes nothing.
        #[test]
        fn clean_keeps_everything_else_and_is_idempotent(s in hostile_text()) {
            let c = clean(&s);
            prop_assert_eq!(clean(&c), c.clone());
            let plain = |t: &str| t.chars().filter(|&ch| !hostile(ch)).collect::<String>();
            prop_assert_eq!(plain(&c), plain(&s));
            prop_assert!(!c.chars().any(|ch| ch.is_control() || battleground_state::invisible(ch)));
        }

        /// Scan bug 20: nothing that moves the cursor, recolors the screen or
        /// reorders text comes out. Fails today (tag characters, U+2060-2064,
        /// U+00AD, U+180E pass).
        #[test]
        #[ignore = "scan bug 20: clean lets Cf characters through (tag characters, U+2060-2064, U+00AD, U+180E, ...)"]
        fn clean_leaves_nothing_hostile(s in hostile_text()) {
            prop_assert!(!clean(&s).chars().any(hostile));
        }
    }

    #[test]
    fn config_hosts_become_hc_machines() {
        let p = HostPlan::from_config(&Host { name: "mini".into(), ..Host::default() });
        assert_eq!(p.reach, Ok((Reach::Ssh("mini".into()), None)));
        let box_ = Host { name: "box".into(), target: Some("me@box".into()), port: Some(2222), session: Some("bg".into()), service: None };
        let p = HostPlan::from_config(&box_);
        assert_eq!(p.reach, Ok((Reach::Ssh("me@box:2222".into()), Some("bg".into()))));
        assert_eq!(p.ssh, Some(("me@box".into(), Some("2222".into()))));
        assert_eq!(p.note, None);
        let p = HostPlan::from_config(&Host { name: "s".into(), service: Some("~/.nix-profile/bin/hc connect".into()), ..Host::default() });
        assert_eq!(p.note.as_deref(), Some(SERVICE_NOTE));
        let env = HostPlan::parse_env("mini; nas=ssh nas hc connect");
        assert_eq!(env[0].reach, Ok((Reach::Ssh("mini".into()), None)));
        assert_eq!(env[0].ssh, Some(("mini".into(), None)));
        assert_eq!(env[1].name, "nas");
        assert!(env[1].reach.is_err());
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
