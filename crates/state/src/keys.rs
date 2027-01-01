//! Names for things in documents: node keys, regions, cards, and which
//! machine a core id is.

use std::collections::BTreeMap;
use std::fmt;

use battleground_hcclient::{Addr, Compat, Machine, MachineInfo};

/// A node in a region document, by its key there.
///
/// - `t/<core id>/<addr>`: a terminal, by the id of the core it runs on
///   and its address there (`t7`).
/// - `c/<core id>/<n>`: a free card, card `n` of that core's `bg-cards`.
/// - `s/<source>/<path>`: a source's node (`s/portal/agent/o11y-triage`;
///   `s/portal/fleet` is the source's whole fleet as one block). It has no
///   machine of its own: an entry for it is near only on this client's core.
/// - anything else: a kind this client doesn't know. It is kept, and drawn
///   as a placeholder.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NodeRef {
    Terminal { core: String, id: String },
    Card { core: String, n: u64 },
    Source { source: String, path: String },
    Other(String),
}

impl NodeRef {
    pub fn terminal(core: impl Into<String>, id: impl Into<String>) -> Self {
        NodeRef::Terminal { core: core.into(), id: id.into() }
    }

    pub fn card(core: impl Into<String>, n: u64) -> Self {
        NodeRef::Card { core: core.into(), n }
    }

    pub fn source(source: impl Into<String>, path: impl Into<String>) -> Self {
        NodeRef::Source { source: source.into(), path: path.into() }
    }

    /// Any key parses: what isn't a well-formed terminal, card or source
    /// node is `Other`.
    pub fn parse(key: &str) -> Self {
        let part = |s: &str| !s.is_empty() && !s.contains('/');
        let mut it = key.splitn(3, '/');
        match (it.next(), it.next(), it.next()) {
            (Some("t"), Some(core), Some(id)) if part(core) && part(id) => NodeRef::terminal(core, id),
            (Some("c"), Some(core), Some(n)) if part(core) => match canonical_number(n) {
                Some(n) => NodeRef::card(core, n),
                None => NodeRef::Other(key.into()),
            },
            // The path may hold `/` (`agent/x`), never an empty segment.
            (Some("s"), Some(src), Some(path)) if part(src) && path.split('/').all(|p| !p.is_empty()) => NodeRef::source(src, path),
            _ => NodeRef::Other(key.into()),
        }
    }

    /// The key it has in a region document.
    pub fn key(&self) -> String {
        match self {
            NodeRef::Terminal { core, id } => format!("t/{core}/{id}"),
            NodeRef::Card { core, n } => format!("c/{core}/{n}"),
            NodeRef::Source { source, path } => format!("s/{source}/{path}"),
            NodeRef::Other(k) => k.clone(),
        }
    }

    /// The core it lives on; `None` for a source's node (no machine of its
    /// own) and an unknown kind.
    pub fn core(&self) -> Option<&str> {
        match self {
            NodeRef::Terminal { core, .. } | NodeRef::Card { core, .. } => Some(core),
            NodeRef::Source { .. } | NodeRef::Other(_) => None,
        }
    }

    pub fn is_known(&self) -> bool {
        !matches!(self, NodeRef::Other(_))
    }
}

/// A number written the one way (`3`, not `03` or `+3`), so a key maps to
/// one card and back to the same key.
pub(crate) fn canonical_number(s: &str) -> Option<u64> {
    let digits = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let n: u64 = s.parse().ok().filter(|_| digits)?;
    (n.to_string() == s).then_some(n)
}

impl fmt::Display for NodeRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.key())
    }
}

/// A region: the machine whose core holds its document, and its id
/// (`home`, or 8 of `[a-z0-9]`). Its document is `bg-r-<id>`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RegionKey {
    pub machine: Machine,
    pub id: String,
}

impl RegionKey {
    pub fn new(machine: Machine, id: impl Into<String>) -> Self {
        RegionKey { machine, id: id.into() }
    }

    pub fn home(machine: Machine) -> Self {
        RegionKey::new(machine, HOME)
    }

    pub fn is_home(&self) -> bool {
        self.id == HOME
    }

    pub fn doc(&self) -> String {
        region_doc(&self.id)
    }
}

impl fmt::Display for RegionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.machine {
            Machine::Local => f.write_str(&self.id),
            Machine::Named(m) => write!(f, "{m}/{}", self.id),
        }
    }
}

/// A card: its core's machine and its number there.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CardRef {
    pub machine: Machine,
    pub n: u64,
}

pub const HOME: &str = "home";
pub const INDEX: &str = "bg-regions";
pub const CARDS: &str = "bg-cards";
pub const RESTORE: &str = "bg-restore";
pub const VIEW: &str = "bg-view";

pub fn region_doc(id: &str) -> String {
    format!("bg-r-{id}")
}

pub fn mailbox_doc(addr_id: &str) -> String {
    format!("bg-mail-{addr_id}")
}

/// A region id this client accepts: `home`, or 8 of `[a-z0-9]`.
pub fn valid_region_id(id: &str) -> bool {
    id == HOME || (id.len() == 8 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
}

/// A fresh random region id.
pub fn new_region_id() -> String {
    const A: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    loop {
        let id: String = (0..8).map(|_| A[fastrand::usize(..A.len())] as char).collect();
        // Never `home`-shaped, never id-shaped for hc (`t7`-like is 2+ chars of
        // a letter then digits; 8 characters starting with a letter is fine).
        if id != HOME {
            return id;
        }
    }
}

/// A fresh token for an operation (`created.op`, a card's `op`, a mail
/// `id`, a restore claim's `by`).
pub fn new_token() -> String {
    const A: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    (0..8).map(|_| A[fastrand::usize(..A.len())] as char).collect()
}

/// Which machine each core id is, as this client sees it.
///
/// Core ids must be unique: near and far depend on them. A machine whose
/// id equals the local core's or another machine's is unusable, and so is
/// one that reports no id.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cores {
    pub local: String,
    machines: BTreeMap<String, MachineInfo>,
}

/// Why a machine's documents can't be used, if they can't.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    Usable,
    /// Not connected (`silent`: the client's probe, not hc).
    Unreachable {
        silent: bool,
    },
    TooOld,
    NotAdded,
    DuplicateCoreId,
}

impl Cores {
    pub fn new(local: impl Into<String>, machines: impl IntoIterator<Item = MachineInfo>) -> Self {
        Cores { local: local.into(), machines: machines.into_iter().map(|m| (m.name.clone(), m)).collect() }
    }

    pub fn set_machine(&mut self, name: &str, m: Option<MachineInfo>) {
        match m {
            Some(m) => {
                self.machines.insert(name.into(), m);
            }
            None => {
                self.machines.remove(name);
            }
        }
    }

    pub fn machines(&self) -> impl Iterator<Item = &MachineInfo> {
        self.machines.values()
    }

    pub fn info(&self, name: &str) -> Option<&MachineInfo> {
        self.machines.get(name)
    }

    fn duplicate(&self, name: &str, id: &str) -> bool {
        id.is_empty() || id == self.local || self.machines.values().any(|o| o.name != name && o.id == id)
    }

    /// The core id of a machine, if it is known and unique.
    pub fn core_of(&self, m: &Machine) -> Option<&str> {
        match m {
            Machine::Local => Some(&self.local),
            Machine::Named(n) => {
                let info = self.machines.get(n)?;
                (!self.duplicate(n, &info.id)).then_some(info.id.as_str())
            }
        }
    }

    /// The machine a core id is, if it is this core or a machine added here
    /// under a unique id.
    pub fn machine_of(&self, core: &str) -> Option<Machine> {
        if core == self.local {
            return Some(Machine::Local);
        }
        let m = self.machines.values().find(|m| m.id == core)?;
        (!self.duplicate(&m.name, &m.id)).then(|| Machine::Named(m.name.clone()))
    }

    /// Whether documents on `m` can be read and written now.
    pub fn reach(&self, m: &Machine) -> Reach {
        let Machine::Named(n) = m else { return Reach::Usable };
        let Some(info) = self.machines.get(n) else { return Reach::NotAdded };
        if self.duplicate(n, &info.id) {
            return Reach::DuplicateCoreId;
        }
        if info.compat != Compat::Ok {
            return Reach::TooOld;
        }
        match &info.link {
            battleground_hcclient::Link::Connected => Reach::Usable,
            battleground_hcclient::Link::Silent { .. } => Reach::Unreachable { silent: true },
            _ => Reach::Unreachable { silent: false },
        }
    }

    /// The terminal a node names, as an address this client can use.
    pub fn addr_of(&self, n: &NodeRef) -> Option<Addr> {
        match n {
            NodeRef::Terminal { core, id } => Some(Addr::on(self.machine_of(core)?, id.clone())),
            _ => None,
        }
    }

    /// The node key of a terminal.
    pub fn node_of(&self, a: &Addr) -> Option<NodeRef> {
        Some(NodeRef::terminal(self.core_of(&a.machine)?, a.id.clone()))
    }
}

#[cfg(test)]
pub(crate) use tests::machine as test_machine;

#[cfg(test)]
mod tests {
    use super::*;
    use battleground_hcclient::Link;

    pub(crate) fn machine(name: &str, id: &str) -> MachineInfo {
        MachineInfo {
            name: name.into(),
            host: format!("host-{name}"),
            id: id.into(),
            version: "0.1.23".into(),
            compat: Compat::Ok,
            link: Link::Connected,
            target: String::new(),
            via: true,
            session: None,
            temporary: false,
        }
    }

    #[test]
    fn node_keys_round_trip() {
        for k in [
            "t/abc/t7",
            "c/abc/3",
            "c/abc/0",
            "s/portal/agent/x",
            "s/portal/fleet",
            "s/portal",
            "s//fleet",
            "s/p/a//b",
            "x/abc",
            "t/abc",
            "t//t7",
            "c/abc/x",
            "c/abc/03",
            "t/a/b/c",
            "",
            "unit/1",
        ] {
            assert_eq!(NodeRef::parse(k).key(), k);
        }
        assert_eq!(NodeRef::parse("t/abc/t7"), NodeRef::terminal("abc", "t7"));
        assert_eq!(NodeRef::parse("c/abc/3"), NodeRef::card("abc", 3));
        assert_eq!(NodeRef::parse("s/portal/agent/o11y-triage"), NodeRef::source("portal", "agent/o11y-triage"));
        assert_eq!(NodeRef::parse("s/portal/fleet").core(), None);
        assert!(NodeRef::parse("s/portal/fleet").is_known());
        for other in ["s/portal", "s//fleet", "s/p/a//b", "s/p/a/"] {
            assert!(matches!(NodeRef::parse(other), NodeRef::Other(_)), "{other}");
        }
        for other in ["t/abc", "t//t7", "c/abc/x", "c/abc/03", "t/a/b/c", "c//3", "c/abc/99999999999999999999999"] {
            assert!(matches!(NodeRef::parse(other), NodeRef::Other(_)), "{other}");
        }
    }

    #[test]
    fn region_ids() {
        assert!(valid_region_id("home") && valid_region_id("k3f9x2qa"));
        for bad in ["K3F9X2QA", "k3f9x2q", "k3f9x2qa1", "k3f9-2qa", ""] {
            assert!(!valid_region_id(bad), "{bad}");
        }
        for _ in 0..100 {
            assert!(valid_region_id(&new_region_id()));
        }
    }

    /// A machine whose id is the local core's or another's is unusable, so
    /// a host can't make its entries for this laptop's nodes near.
    #[test]
    fn duplicate_core_ids_are_unusable() {
        let local = "a".repeat(32);
        let cores = Cores::new(&local, [machine("box", &local), machine("b", "bbbb"), machine("c", "cccc"), machine("c2", "cccc"), machine("e", "")]);
        assert_eq!(cores.reach(&Machine::named("box")), Reach::DuplicateCoreId);
        assert_eq!(cores.reach(&Machine::named("c")), Reach::DuplicateCoreId);
        assert_eq!(cores.reach(&Machine::named("c2")), Reach::DuplicateCoreId);
        assert_eq!(cores.reach(&Machine::named("e")), Reach::DuplicateCoreId);
        assert_eq!(cores.reach(&Machine::named("b")), Reach::Usable);
        assert_eq!(cores.reach(&Machine::named("zz")), Reach::NotAdded);
        assert_eq!(cores.machine_of(&local), Some(Machine::Local));
        assert_eq!(cores.machine_of("cccc"), None);
        assert_eq!(cores.core_of(&Machine::named("box")), None);
        assert_eq!(cores.machine_of("bbbb"), Some(Machine::named("b")));
        let n = cores.node_of(&Addr::on(Machine::named("b"), "t7")).unwrap();
        assert_eq!(n.key(), "t/bbbb/t7");
        assert_eq!(cores.addr_of(&n), Some(Addr::on(Machine::named("b"), "t7")));
    }
}
