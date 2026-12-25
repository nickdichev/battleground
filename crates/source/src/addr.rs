//! Source node addresses: `<source>:<kind>/<id>`.

use std::fmt;

/// Names that already mean something before a `:` in `bgr` arguments
/// (`role:worker`, `tag:x`, `card:3`, ...). A source can't be called these.
pub const RESERVED: &[&str] = &["role", "tag", "card", "self", "all", "local", "t"];

/// The node kinds Battleground has views for.
pub const KINDS: &[&str] = &["agent", "run"];

/// Why a source name can't be used, if it can't.
pub fn check_name(name: &str) -> Result<(), String> {
    let ok_chars = name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if name.is_empty() || name.len() > 32 || !ok_chars || !name.starts_with(|c: char| c.is_ascii_lowercase()) {
        return Err(format!("source name {name:?} should be 1-32 of a-z 0-9 - _, starting with a letter"));
    }
    if RESERVED.contains(&name) {
        return Err(format!("source name {name:?} is reserved (it already means something in bgr addresses)"));
    }
    Ok(())
}

/// `portal:agent/o11y-triage`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeAddr {
    pub source: String,
    /// The node's id as the source sends it: `agent/o11y-triage`.
    pub path: String,
}

impl NodeAddr {
    pub fn new(source: impl Into<String>, path: impl Into<String>) -> Self {
        NodeAddr { source: source.into(), path: path.into() }
    }

    /// The kind: the part of the path before the first `/`.
    pub fn kind(&self) -> &str {
        self.path.split_once('/').map_or("", |(k, _)| k)
    }

    /// The id within the kind: `o11y-triage`.
    pub fn id(&self) -> &str {
        self.path.split_once('/').map_or(self.path.as_str(), |(_, i)| i)
    }
}

impl fmt::Display for NodeAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.source, self.path)
    }
}

/// What a `bgr` argument is, given the configured source names.
#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    /// A node of a configured source.
    Node(NodeAddr),
    /// Not a source address: a terminal, `role:x`, `card:3`, ...
    NotSource,
}

/// Parse a `bgr` argument. A configured source's prefix is a node; a
/// reserved prefix is not; any other `x:kind/id` is an error naming the
/// unknown source.
pub fn parse(s: &str, sources: &[&str]) -> Result<Parsed, String> {
    let Some((src, path)) = s.split_once(':') else { return Ok(Parsed::NotSource) };
    if RESERVED.contains(&src) {
        return Ok(Parsed::NotSource);
    }
    if !sources.contains(&src) {
        if path.contains('/') && check_name(src).is_ok() {
            let known = if sources.is_empty() { "none configured".to_string() } else { sources.join(", ") };
            return Err(format!("no source {src:?} (sources: {known}; `bgr source list`)"));
        }
        return Ok(Parsed::NotSource);
    }
    let Some((kind, id)) = path.split_once('/') else {
        return Err(format!("{s:?}: say which kind of node, e.g. {src}:agent/{path} or {src}:run/<id>"));
    };
    if kind.is_empty() || id.is_empty() {
        return Err(format!("{s:?} isn't <source>:<kind>/<id>"));
    }
    Ok(Parsed::Node(NodeAddr::new(src, path)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_source_nodes_and_leaves_the_rest() {
        let src = ["portal"];
        assert_eq!(parse("portal:agent/o11y-triage", &src), Ok(Parsed::Node(NodeAddr::new("portal", "agent/o11y-triage"))));
        let n = NodeAddr::new("portal", "run/abc/def");
        assert_eq!((n.kind(), n.id(), n.to_string().as_str()), ("run", "abc/def", "portal:run/abc/def"));
        for s in ["t7", "box/t7", "role:worker", "tag:x", "card:3", "self", "all", "w1", "c:3"] {
            assert_eq!(parse(s, &src), Ok(Parsed::NotSource), "{s}");
        }
        assert!(parse("beads:issue/x", &src).unwrap_err().contains("no source \"beads\""));
        assert!(parse("portal:o11y-triage", &src).unwrap_err().contains("portal:agent/o11y-triage"));
        assert!(parse("portal:agent/", &src).is_err());
    }

    #[test]
    fn names() {
        assert!(check_name("portal").is_ok());
        assert!(check_name("my-src_2").is_ok());
        for bad in ["", "Portal", "2x", "role", "card", "a b", &"x".repeat(33)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }
}
