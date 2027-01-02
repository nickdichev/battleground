//! A source widget's filter: which of its source's things a widget shows.
//!
//! Terms are separated by spaces or commas. `key:value` matches a field of
//! the thing; a bare word matches its name. `*` is a wildcard; a value
//! without one matches as a substring (case-insensitive). `a|b` is either.
//! Terms on the same key are alternatives, different keys must all
//! match, and a term with a leading `-` excludes what it matches.
//!
//! ```text
//! pr-review-*  host:box          agents named pr-review-* on box
//! env:production -owner:legacy   production targets deploy-control owns
//! state:deploying,state:flagged  targets with work under way or flagged
//! urgency:high from:orchestrator decisions
//! ```
//!
//! The keys a widget kind knows are in [`keys`]; an unknown key matches
//! nothing, so a typo shows an empty widget rather than everything.

/// One parsed term.
#[derive(Clone, Debug, PartialEq)]
struct Term {
    /// `None`: the name.
    key: Option<String>,
    /// Alternatives (`a|b`), lowercased.
    values: Vec<String>,
    /// The same, as typed (for showing).
    shown: Vec<String>,
    not: bool,
}

/// A term as the user reads it (a chip): its key (`None`: the name), its
/// alternatives as typed, and whether it excludes.
#[derive(Clone, Debug, PartialEq)]
pub struct Chip {
    pub key: Option<String>,
    pub values: Vec<String>,
    pub not: bool,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Filter {
    terms: Vec<Term>,
}

/// The keys each widget kind fills in, for help text and the status line.
pub fn keys(kind: &str) -> &'static str {
    match kind {
        "fleet" => "name, host:, state:live|needs|failed|ok|idle",
        "desk" => "title, urgency:, from:, state:",
        "deploys" => "target, env:, owner:, state:deploying|flagged|idle, observed:, kind: (deployments shown)",
        "alerts" => "name, state:firing|pending|recovering|inactive, severity:, label:<key>=<value>",
        _ => "name",
    }
}

impl Filter {
    pub fn parse(text: &str) -> Filter {
        let terms = text
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|t| !t.is_empty() && *t != "-")
            .filter_map(|t| {
                let (not, t) = match t.strip_prefix('-') {
                    Some(rest) if !rest.is_empty() => (true, rest),
                    _ => (false, t),
                };
                let (key, value) = match t.split_once(':') {
                    Some((k, v)) if !k.is_empty() => (Some(k.to_lowercase()), v),
                    _ => (None, t),
                };
                let shown: Vec<String> = value.split('|').filter(|v| !v.is_empty()).map(String::from).collect();
                let values: Vec<String> = shown.iter().map(|v| v.to_lowercase()).collect();
                (!values.is_empty()).then_some(Term { key, values, shown, not })
            })
            .collect();
        Filter { terms }
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// The terms as chips, in the order typed.
    pub fn chips(&self) -> Vec<Chip> {
        self.terms.iter().map(|t| Chip { key: t.key.clone(), values: t.shown.clone(), not: t.not }).collect()
    }

    /// Whether a thing with these fields passes. `field(None)` is its
    /// name; `field(Some(key))` the values it has for a key (`None`: the
    /// kind has no such key). Terms on a key in `skip` are not looked at
    /// (they apply to something else, such as `kind:` on a target row).
    pub fn matches(&self, field: impl Fn(Option<&str>) -> Option<Vec<String>>, skip: &[&str]) -> bool {
        // Positive terms: grouped by key, each group needs one hit.
        let mut groups: Vec<(Option<&str>, bool)> = Vec::new();
        for t in &self.terms {
            let key = t.key.as_deref();
            if key.is_some_and(|k| skip.contains(&k)) {
                continue;
            }
            let hit = match field(key) {
                Some(have) => have.iter().any(|h| t.values.iter().any(|v| matches_one(v, &h.to_lowercase()))),
                None => false,
            };
            if t.not {
                if hit {
                    return false;
                }
                continue;
            }
            match groups.iter_mut().find(|(k, _)| *k == key) {
                Some(g) => g.1 |= hit,
                None => groups.push((key, hit)),
            }
        }
        groups.iter().all(|g| g.1)
    }

    /// Only the terms on `key`, as their own filter (matched with
    /// [`Filter::matches`] against that key).
    pub fn only(&self, key: &str) -> Filter {
        Filter { terms: self.terms.iter().filter(|t| t.key.as_deref() == Some(key)).cloned().collect() }
    }
}

/// `*` anywhere is a wildcard; without one, a substring.
fn matches_one(pat: &str, s: &str) -> bool {
    if !pat.contains('*') {
        return s.contains(pat);
    }
    let parts: Vec<&str> = pat.split('*').collect();
    let mut rest = s;
    for (i, p) in parts.iter().enumerate() {
        if p.is_empty() {
            continue;
        }
        if i == 0 {
            match rest.strip_prefix(p) {
                Some(r) => rest = r,
                None => return false,
            }
        } else if i == parts.len() - 1 {
            return rest.ends_with(p);
        } else {
            match rest.find(p) {
                Some(at) => rest = &rest[at + p.len()..],
                None => return false,
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent<'a>(name: &'a str, host: &'a str, state: &'a str) -> impl Fn(Option<&str>) -> Option<Vec<String>> + 'a {
        move |k| match k {
            None => Some(vec![name.into()]),
            Some("host") => Some(vec![host.into()]),
            Some("state") => Some(vec![state.into()]),
            Some(_) => None,
        }
    }

    #[test]
    fn empty_matches_everything() {
        let f = Filter::parse("  , ");
        assert!(f.is_empty());
        assert!(f.matches(agent("x", "h", "idle"), &[]));
    }

    #[test]
    fn globs_substrings_and_alternatives() {
        assert!(Filter::parse("pr-review-*").matches(agent("pr-review-api", "box", "idle"), &[]));
        assert!(!Filter::parse("pr-review-*").matches(agent("my-pr-review-api", "box", "idle"), &[]));
        assert!(Filter::parse("review").matches(agent("my-pr-review-api", "box", "idle"), &[]));
        assert!(Filter::parse("*-api").matches(agent("pr-review-api", "box", "idle"), &[]));
        assert!(Filter::parse("pr*api").matches(agent("pr-review-api", "box", "idle"), &[]));
        assert!(!Filter::parse("pr*web").matches(agent("pr-review-api", "box", "idle"), &[]));
        assert!(Filter::parse("state:live|needs").matches(agent("a", "box", "needs"), &[]));
        assert!(Filter::parse("PR-REVIEW").matches(agent("pr-review-api", "box", "idle"), &[]));
    }

    #[test]
    fn same_key_is_or_different_keys_are_and() {
        let f = Filter::parse("host:box,host:cave state:live");
        assert!(f.matches(agent("a", "cave", "live"), &[]));
        assert!(!f.matches(agent("a", "cave", "idle"), &[]));
        assert!(!f.matches(agent("a", "attic", "live"), &[]));
    }

    #[test]
    fn minus_excludes() {
        let f = Filter::parse("-host:box");
        assert!(f.matches(agent("a", "cave", "idle"), &[]));
        assert!(!f.matches(agent("a", "box", "idle"), &[]));
        // A lone `-` is no term.
        assert!(Filter::parse("-").is_empty());
    }

    #[test]
    fn unknown_keys_match_nothing_and_skipped_keys_are_ignored() {
        assert!(!Filter::parse("colour:red").matches(agent("a", "box", "idle"), &[]));
        let f = Filter::parse("env:production kind:hotfix");
        let target = |k: Option<&str>| match k {
            Some("env") => Some(vec!["production".to_string()]),
            None => Some(vec!["cms-production".to_string()]),
            _ => None,
        };
        assert!(f.matches(target, &["kind"]));
        let kinds = f.only("kind");
        assert!(kinds.matches(|k| (k == Some("kind")).then(|| vec!["hotfix".to_string()]), &[]));
        assert!(!kinds.matches(|k| (k == Some("kind")).then(|| vec!["staging".to_string()]), &[]));
    }
}

#[cfg(test)]
mod chip_tests {
    use super::*;

    #[test]
    fn chips_keep_what_was_typed() {
        let c = Filter::parse("Host:Box|Cave -owner:legacy pr-*").chips();
        assert_eq!(c[0], Chip { key: Some("host".into()), values: vec!["Box".into(), "Cave".into()], not: false });
        assert_eq!(c[1], Chip { key: Some("owner".into()), values: vec!["legacy".into()], not: true });
        assert_eq!(c[2], Chip { key: None, values: vec!["pr-*".into()], not: false });
    }
}
