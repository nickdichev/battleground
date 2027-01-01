//! Where a terminal or a document lives: this machine's core, or a machine
//! it added (`hc machine add`).

use std::fmt;

/// A machine, as the local core names it. `Local` is the core this client
/// is connected to; `Named("box")` is a machine that core added, whose
/// terminals are `box/t7` and whose documents are read with `on: "box"`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum Machine {
    #[default]
    Local,
    Named(String),
}

impl Machine {
    pub fn named(name: impl Into<String>) -> Self {
        Machine::Named(name.into())
    }

    /// The `on` parameter: `None` for this core.
    pub fn on(&self) -> Option<&str> {
        match self {
            Machine::Local => None,
            Machine::Named(n) => Some(n),
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self, Machine::Local)
    }

    /// From an event's or a record's `machine` field (absent: this core).
    pub(crate) fn from_field(v: Option<&str>) -> Self {
        match v {
            None | Some("") => Machine::Local,
            Some(n) => Machine::Named(n.into()),
        }
    }
}

/// For messages. `Local` shows as `this machine`, which no machine name can
/// be (hc's names are `a-z 0-9 - _ .`), so a machine named `local` stays
/// apart. Key state by the value, never by this text.
impl fmt::Display for Machine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Machine::Local => f.write_str("this machine"),
            Machine::Named(n) => f.write_str(n),
        }
    }
}

/// A terminal: its machine and its id there (`t7`, or a name). Displays as
/// hc writes it, `t7` or `box/t7`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Addr {
    pub machine: Machine,
    /// `t7` (or a terminal name): the part after the machine.
    pub id: String,
}

impl Addr {
    pub fn local(id: impl Into<String>) -> Self {
        Addr { machine: Machine::Local, id: id.into() }
    }

    pub fn on(machine: Machine, id: impl Into<String>) -> Self {
        Addr { machine, id: id.into() }
    }

    /// `t7` or `box/t7`. Addresses relayed through more than one core
    /// (`a/b/t7`) keep everything before the last `/` as the machine.
    pub fn parse(s: &str) -> Option<Self> {
        if s.is_empty() {
            return None;
        }
        Some(match s.rsplit_once('/') {
            Some((m, id)) if !m.is_empty() && !id.is_empty() => Addr { machine: Machine::Named(m.into()), id: id.into() },
            Some(_) => return None,
            None => Addr::local(s),
        })
    }
}

impl fmt::Display for Addr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.machine {
            Machine::Local => f.write_str(&self.id),
            Machine::Named(m) => write!(f, "{m}/{}", self.id),
        }
    }
}

/// After `t` and a first digit 1-9, herdr-core writes a terminal's counter
/// in these 30 symbols (no vowels, no `l`): `t1`..`t9`, `t10`..`t9z`,
/// `t100`, ... So the 20th terminal is `t1b`.
const ID_SYMBOLS: &[u8; 30] = b"0123456789bcdfghjkmnpqrstvwxyz";

/// `t7`, `t2q`: shaped like a terminal id as herdr-core writes one (its
/// `id_shaped`). hc reads such a string as an id, never as a name, and
/// refuses it as a terminal's name; whether a terminal has that id only
/// the core can say.
pub fn id_shaped(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('t') else { return false };
    rest.starts_with(|c: char| matches!(c, '1'..='9')) && rest.bytes().all(|b| ID_SYMBOLS.contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_round_trip() {
        for s in ["t7", "box/t7", "a/b/t1", "review"] {
            assert_eq!(Addr::parse(s).unwrap().to_string(), s);
        }
        assert_eq!(Addr::parse("box/t7").unwrap().machine, Machine::named("box"));
        assert_eq!(Addr::parse("t7").unwrap().machine, Machine::Local);
        for bad in ["", "/t7", "box/"] {
            assert!(Addr::parse(bad).is_none(), "{bad}");
        }
        assert_eq!(Machine::from_field(None), Machine::Local);
        assert_eq!(Machine::named("b").on(), Some("b"));
        assert_ne!(Machine::Local.to_string(), Machine::named("local").to_string());
    }

    #[test]
    fn ids_are_a_digit_then_digits_and_consonants() {
        // As herdr-core counts them: t1..t19, t1b (the 20th), t1z, t20, t9z, t100.
        for id in ["t1", "t9", "t10", "t19", "t1b", "t1q", "t1z", "t20", "t2q", "t9z", "t100", "t9zz", "t65jk", "t9zzzzzzzzzz"] {
            assert!(id_shaped(id), "{id}");
        }
        // Names hc allows, and other things that are not ids.
        for not_id in ["", "t", "t0", "t01", "tb", "t1l", "t1a", "t1e", "T1", "t1B", "x1", "7", "tmp", "test", "todo", "t3po", "t2-x", "box/t7", "t7 "] {
            assert!(!id_shaped(not_id), "{not_id}");
        }
    }
}
