//! Recorded source sessions: what a source sent a client, kept as a small
//! text file, scrubbed, and replayed to a client over the command transport
//! (`bg-fake-source --replay FILE`). Test machinery, behind the `fake`
//! feature; `docs/testing.md` ("Source recordings") has the how-to.
//!
//! The file, one item per line:
//!
//! ```text
//! # bg-source-recording 1
//! # topic: queue
//! # from: the fake (bg-fake-source --desk --play)
//! # made-by: bg-fake-source --record --for 22
//! # recorded: 2027-01-01
//! # scrubbed: 2027-01-01, scrub rules 1
//! # time-base: 1800000000
//! # tried-against-real: not yet
//! > ["1","1","queue","phx_join",{}]
//! < ["1","1","queue","phx_reply",{"response":{…},"status":"ok"}]
//! < [null,null,"queue","item",{"item":{…}}]
//! ```
//!
//! `>` is a frame the client sent, `<` one the source sent, each the
//! Phoenix v2 frame exactly as the command transport carries it (one JSON
//! array per line, object keys sorted). Lines starting with `#` are the
//! header (`key: value`); blank lines are ignored. Times are moved so the
//! session starts at `time-base`; the replayer moves them to its own clock.
//!
//! The recorder ([`record`]) joins the topic (and for `fleet` asks for
//! `history`, as the client does) and sends nothing else: never an `action`
//! or a `read`. The scrubber ([`scrub`]) runs before anything is written,
//! and fails closed: a field it does not know that looks like a secret stops
//! the recording (see [`scrub`] for the exact rules).

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, Write};
use std::time::{Duration, Instant};

use serde_json::{Number, Value, json};

use crate::frame::Frame;
use crate::wire::{Endpoint, Tls};

/// The first line of every recording.
pub const MAGIC: &str = "# bg-source-recording 1";
/// The version of the rules in [`scrub`], written in the `scrubbed` header.
pub const SCRUB_RULES: u32 = 1;
/// A recording's times are moved so its session starts here (unix seconds,
/// 2027-01-15): a fixed value, so a committed file does not change per run.
pub const TIME_BASE: u64 = 1_800_000_000;

/// Which way a frame went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    /// `>`: the client sent it.
    Sent,
    /// `<`: the source sent it.
    Got,
}

/// One recorded frame: the 5-element array, as JSON.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub dir: Dir,
    pub frame: Value,
}

impl Line {
    fn field(&self, i: usize) -> Option<&str> {
        self.frame.as_array().and_then(|a| a.get(i)).and_then(Value::as_str)
    }

    /// The frame's topic.
    pub fn topic(&self) -> &str {
        self.field(2).unwrap_or("")
    }

    /// The frame's event.
    pub fn event(&self) -> &str {
        self.field(3).unwrap_or("")
    }
}

/// A session: the header (in order) and the frames.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recording {
    pub header: Vec<(String, String)>,
    pub lines: Vec<Line>,
}

impl Recording {
    /// A header value.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.header.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    /// Set a header value (replacing one that is there, else added last).
    pub fn set(&mut self, key: &str, value: &str) {
        match self.header.iter_mut().find(|(k, _)| k == key) {
            Some(kv) => kv.1 = value.to_string(),
            None => self.header.push((key.to_string(), value.to_string())),
        }
    }

    /// The topic the session joined.
    pub fn topic(&self) -> &str {
        self.get("topic").unwrap_or("fleet")
    }

    /// Read a recording. Every frame must be a Phoenix v2 frame.
    pub fn parse(text: &str) -> Result<Recording, String> {
        let mut lines = text.lines().enumerate();
        match lines.next() {
            Some((_, l)) if l.trim_end() == MAGIC => {}
            _ => return Err(format!("line 1: not a recording (want {MAGIC:?})")),
        }
        let mut r = Recording::default();
        for (i, l) in lines {
            let n = i + 1;
            if l.trim().is_empty() {
                continue;
            }
            if let Some(h) = l.strip_prefix('#') {
                let (k, v) = h.trim().split_once(':').ok_or_else(|| format!("line {n}: a header line is `# key: value`"))?;
                r.header.push((k.trim().to_string(), v.trim().to_string()));
                continue;
            }
            let (dir, rest) = match (l.strip_prefix("> "), l.strip_prefix("< ")) {
                (Some(rest), _) => (Dir::Sent, rest),
                (_, Some(rest)) => (Dir::Got, rest),
                _ => return Err(format!("line {n}: a frame line starts with `> ` (sent) or `< ` (got)")),
            };
            Frame::decode(rest).map_err(|e| format!("line {n}: {e}"))?;
            let frame: Value = serde_json::from_str(rest).map_err(|e| format!("line {n}: {e}"))?;
            r.lines.push(Line { dir, frame });
        }
        Ok(r)
    }

    /// The file's text: the magic line, the header, one frame per line with
    /// object keys sorted (the same bytes whichever serde_json features a
    /// build has).
    pub fn to_text(&self) -> String {
        let mut s = format!("{MAGIC}\n");
        for (k, v) in &self.header {
            s.push_str(&format!("# {k}: {}\n", v.replace('\n', " ")));
        }
        for l in &self.lines {
            s.push_str(if l.dir == Dir::Sent { "> " } else { "< " });
            canonical(&l.frame, &mut s);
            s.push('\n');
        }
        s
    }
}

/// JSON with every object's keys sorted.
fn canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            out.push('{');
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                canonical(&m[k], out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(x, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Scrubbing

/// Keys whose value is replaced by `<scrubbed>` wherever they are.
pub const REDACT_KEYS: &[&str] =
    &["token", "access_token", "refresh_token", "id_token", "api_key", "apikey", "password", "secret", "client_secret", "authorization", "cookie", "set-cookie", "private_key"];
/// Words that make a key look like it holds a secret. A key holding one
/// (and not in [`REDACT_KEYS`] or [`PERSON_KEYS`]) with a value that is not
/// a number, a boolean, null, or made only of those, stops the recording.
pub const SECRET_WORDS: &[&str] = &["token", "secret", "passw", "credential", "auth", "cookie", "bearer", "apikey", "api_key", "private_key", "signature", "signing"];
/// Keys naming a person: each different text becomes `person-N`, and the
/// same text anywhere else in the recording (as a whole word) too. A key
/// ending in `_by` counts as well.
pub const PERSON_KEYS: &[&str] =
    &["author", "by", "filer", "owner", "queue_owner", "acting_for", "askers", "requested_by", "requested_by_id", "user", "username", "login", "email", "person", "actor"];
/// Values of a person key that are roles, not people: kept.
pub const ROLE_WORDS: &[&str] = &["agent", "person", "owner", "operator", "service", "system", "human", "user", "you", "me", "deploy_control", "policy"];
/// Keys naming a machine: each different text becomes `host-N`, and the
/// same text anywhere else (as a whole word) too.
pub const HOST_KEYS: &[&str] = &["host", "hostname", "machine", "origin"];
/// Keys whose value may be an id: skipped by the long mixed-case rule.
fn id_key(k: &str) -> bool {
    matches!(k, "id" | "sha" | "commit" | "release" | "digest" | "ref" | "version") || k.ends_with("_id") || k.ends_with("_sha")
}

/// A time: [`TIME_KEYS`] or a key ending in `_at`, when its value is a
/// number of unix seconds (1e9 to 1e10).
fn time_key(k: &str) -> bool {
    TIME_KEYS.contains(&k) || k.ends_with("_at")
}

/// Keys holding a time (besides `*_at`).
pub const TIME_KEYS: &[&str] = &["at", "deadline", "since", "until", "time", "timestamp", "ts", "expires"];

/// Prefixes of well-known token formats (and JWTs, `eyJ`).
const TOKEN_PREFIXES: &[&str] = &[
    "dca_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "sk-",
    "sk_live_",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxr-",
    "AKIA",
    "ASIA",
    "tskey-",
    "eyJ",
    "Bearer ",
    "Basic ",
    "-----BEGIN",
];

/// Why a recording could not be scrubbed: where, never the value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrubError {
    /// `line N: payload.response.items[0].api_token` (N counts frames from 1).
    pub at: String,
    pub why: String,
}

impl std::fmt::Display for ScrubError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.at, self.why)
    }
}

/// What the scrubber also removes, beyond the fields it knows: words seen
/// on this computer (the user's name, the home directory, the host name) and
/// any given with `--name`. Each is replaced as a whole word.
#[derive(Clone, Debug, Default)]
pub struct Known {
    /// (text, replacement), longest first.
    pub words: Vec<(String, String)>,
}

impl Known {
    /// Nothing beyond the field rules (tests; checking a committed file).
    pub fn none() -> Known {
        Known::default()
    }

    /// `$USER`, `$LOGNAME`, `$HOME` (and its last part), the host name (from
    /// `hostname`, whole and up to the first dot), and `extra`. Words
    /// shorter than 3 characters are left out (they would match too much).
    pub fn of_this_computer(extra: &[String]) -> Known {
        let mut k = Known::default();
        for v in ["USER", "LOGNAME"] {
            if let Ok(u) = std::env::var(v) {
                k.add(&u, "user");
            }
        }
        if let Ok(h) = std::env::var("HOME") {
            k.add(&h, "/home/user");
            if let Some(last) = h.rsplit('/').find(|s| !s.is_empty()) {
                k.add(last, "user");
            }
        }
        if let Ok(o) = std::process::Command::new("hostname").output() {
            let h = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if let Some(short) = h.split('.').next() {
                k.add(short, "host");
            }
            k.add(&h, "host");
        }
        for e in extra {
            k.add(e, "name");
        }
        k
    }

    pub fn add(&mut self, word: &str, as_: &str) {
        if word.chars().count() >= 3 && word != as_ && !self.words.iter().any(|(w, _)| w == word) {
            self.words.push((word.to_string(), as_.to_string()));
            self.words.sort_by_key(|(w, _)| std::cmp::Reverse(w.len()));
        }
    }
}

/// Numbers of what [`scrub`] changed, for the recorder's summary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scrubbed {
    pub redacted: usize,
    pub persons: usize,
    pub hosts: usize,
    pub times: usize,
    pub texts: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Ctx {
    Plain,
    Person,
    Host,
}

struct Scrubber<'a> {
    known: &'a Known,
    /// Seconds added to every time.
    shift: f64,
    persons: HashMap<String, String>,
    hosts: HashMap<String, String>,
    /// Person and host values in the order first seen: (text, pseudonym).
    seen: Vec<(String, String)>,
    count: Scrubbed,
}

/// Scrub a recording. `t0` is when the session began (unix seconds): times
/// are moved by `TIME_BASE - t0`. The rules, in order, for each object key
/// at any depth of a frame's payload:
///
/// 1. [`REDACT_KEYS`]: the value becomes `"<scrubbed>"`.
/// 2. [`PERSON_KEYS`] (and `*_by`): each text becomes `person-N` (the same
///    text, the same N), unless it is one of [`ROLE_WORDS`].
/// 3. [`HOST_KEYS`]: each text becomes `host-N`.
/// 4. Times ([`TIME_KEYS`] and `*_at`) holding unix seconds: moved.
///    `pid` and `ppid` become 0.
/// 5. A key containing one of [`SECRET_WORDS`] whose value is anything but
///    numbers, booleans and null: **stop**, nothing is written.
///
/// And every text value:
///
/// - a well-known token prefix (`ghp_`, `sk-`, `xoxb-`, `eyJ`, `Bearer `, …),
///   a URL with a user or password in it, or (outside id fields) a word of
///   20 or more of `A-Za-z0-9+/=_-` with a digit, an upper- and a lower-case
///   letter: **stop**;
/// - the person and host texts found by rules 2 and 3, and [`Known`] words:
///   replaced where they stand as whole words;
/// - paths: `/Users/<name>` and `/home/<name>` become `/home/user`;
///   `/tmp/…`, `/private/…`, `/var/folders/…` become `/tmp/scrubbed`;
/// - `127.0.0.1:<port>` and `localhost:<port>` lose the port (`:0`);
///   `<name>.<tailnet>.ts.net` becomes `host.example.ts.net`; an e-mail
///   address becomes `person@example.com`.
///
/// Topics and events are checked by the stop rules too. Scrubbing a
/// scrubbed recording (with `t0` = [`TIME_BASE`]) changes nothing.
pub fn scrub(rec: &Recording, t0: f64, known: &Known) -> Result<(Recording, Scrubbed), ScrubError> {
    let mut s = Scrubber { known, shift: TIME_BASE as f64 - t0, persons: HashMap::new(), hosts: HashMap::new(), seen: Vec::new(), count: Scrubbed::default() };
    // First pass: the keyed rules (and the stops), which also learn the
    // person and host texts; second: those texts in free text.
    let mut lines = Vec::new();
    for (i, l) in rec.lines.iter().enumerate() {
        let at = format!("line {}", i + 1);
        let mut frame = l.frame.clone();
        if let Some(a) = frame.as_array_mut() {
            for (j, what) in [(2, "topic"), (3, "event")] {
                if let Some(Value::String(t)) = a.get(j) {
                    check_text(t, false).map_err(|why| ScrubError { at: format!("{at}: {what}"), why })?;
                }
            }
            if let Some(p) = a.get_mut(4) {
                s.walk(p, None, Ctx::Plain, &format!("{at}: payload"))?;
            }
        }
        lines.push(Line { dir: l.dir, frame });
    }
    for l in &mut lines {
        if let Some(p) = l.frame.as_array_mut().and_then(|a| a.get_mut(4)) {
            s.text_pass(p);
        }
    }
    let mut out = Recording { header: rec.header.clone(), lines };
    // The header's free text (`from`) is scrubbed as text too.
    for (_, v) in &mut out.header {
        let mut t = Value::String(v.clone());
        s.text_pass(&mut t);
        if let Value::String(t) = t {
            *v = t;
        }
    }
    Ok((out, s.count))
}

impl Scrubber<'_> {
    fn walk(&mut self, v: &mut Value, key: Option<&str>, ctx: Ctx, path: &str) -> Result<(), ScrubError> {
        let stop = |why: String| ScrubError { at: path.to_string(), why };
        match v {
            Value::Object(m) => {
                // Sorted, so pseudonyms are numbered the same whichever order the map keeps.
                let mut keys: Vec<String> = m.keys().cloned().collect();
                keys.sort();
                for k in keys {
                    let Some(x) = m.get_mut(&k) else { continue };
                    let lk = k.to_ascii_lowercase();
                    let here = format!("{path}.{k}");
                    if REDACT_KEYS.contains(&lk.as_str()) {
                        if !x.is_null() && x.as_str() != Some("<scrubbed>") {
                            *x = Value::String("<scrubbed>".into());
                            self.count.redacted += 1;
                        }
                        continue;
                    }
                    let inner = if PERSON_KEYS.contains(&lk.as_str()) || lk.ends_with("_by") {
                        Ctx::Person
                    } else if HOST_KEYS.contains(&lk.as_str()) {
                        Ctx::Host
                    } else {
                        ctx
                    };
                    if time_key(&lk)
                        && let Some(t) = x.as_f64().filter(|t| (1e9..1e10).contains(t))
                    {
                        *x = shift_time(t, self.shift, x);
                        self.count.times += usize::from(self.shift != 0.0);
                        continue;
                    }
                    if matches!(lk.as_str(), "pid" | "ppid") && x.is_number() {
                        *x = json!(0);
                        continue;
                    }
                    if inner == Ctx::Plain && SECRET_WORDS.iter().any(|w| lk.contains(w)) && !only_numbers(x) {
                        return Err(ScrubError { at: here, why: "a field named like a secret holds text (add it to the scrubber's rules if it is not one)".into() });
                    }
                    self.walk(x, Some(&lk), inner, &here)?;
                }
                Ok(())
            }
            Value::Array(a) => {
                for (i, x) in a.iter_mut().enumerate() {
                    self.walk(x, key, ctx, &format!("{path}[{i}]"))?;
                }
                Ok(())
            }
            Value::String(t) => {
                check_text(t, key.is_some_and(id_key)).map_err(stop)?;
                match ctx {
                    Ctx::Person if !ROLE_WORDS.contains(&t.as_str()) && !t.is_empty() => *t = self.pseudonym(t, true),
                    Ctx::Host if !t.is_empty() => *t = self.pseudonym(t, false),
                    _ => {}
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn pseudonym(&mut self, t: &str, person: bool) -> String {
        let (map, prefix) = if person { (&mut self.persons, "person") } else { (&mut self.hosts, "host") };
        if let Some(p) = map.get(t) {
            return p.clone();
        }
        // Already a pseudonym (a scrubbed recording scrubbed again): kept,
        // and counted so the numbering goes on from it.
        let p =
            if t.strip_prefix(prefix).and_then(|r| r.strip_prefix('-')).is_some_and(|n| n.parse::<u32>().is_ok()) { t.to_string() } else { format!("{prefix}-{}", map.len() + 1) };
        map.insert(t.to_string(), p.clone());
        if p != t {
            self.seen.push((t.to_string(), p.clone()));
            if person {
                self.count.persons += 1;
            } else {
                self.count.hosts += 1;
            }
        }
        p
    }

    fn text_pass(&mut self, v: &mut Value) {
        match v {
            Value::Object(m) => m.values_mut().for_each(|x| self.text_pass(x)),
            Value::Array(a) => a.iter_mut().for_each(|x| self.text_pass(x)),
            Value::String(t) => {
                let mut s = t.clone();
                let mut words: Vec<(String, String)> = self.seen.clone();
                words.extend(self.known.words.iter().cloned());
                words.sort_by_key(|(w, _)| std::cmp::Reverse(w.len()));
                for (w, p) in &words {
                    s = replace_word(&s, w, p);
                }
                s = scrub_paths(&s);
                s = scrub_ports(&s);
                s = scrub_tailnet(&s);
                s = scrub_emails(&s);
                if s != *t {
                    self.count.texts += 1;
                    *t = s;
                }
            }
            _ => {}
        }
    }
}

fn shift_time(t: f64, shift: f64, was: &Value) -> Value {
    let moved = t + shift;
    if was.is_u64() || was.is_i64() { json!(moved.round() as i64) } else { Number::from_f64(moved).map(Value::Number).unwrap_or(Value::Null) }
}

fn only_numbers(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) => true,
        Value::Array(a) => a.iter().all(only_numbers),
        Value::Object(m) => m.values().all(only_numbers),
        Value::String(_) => false,
    }
}

/// `Err(why)` when a text looks like a secret.
fn check_text(t: &str, id_field: bool) -> Result<(), String> {
    for w in t.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | ')' | '<' | '>' | ',' | ';')) {
        if let Some(p) = TOKEN_PREFIXES.iter().find(|p| w.starts_with(**p) && w.len() > p.len() + 3) {
            return Err(format!("text that starts like a token ({p}…)"));
        }
        if !id_field && w.len() >= 20 {
            let token_chars = w.chars().all(|c| c.is_ascii_alphanumeric() || "+/=_-".contains(c));
            let mixed = w.chars().any(|c| c.is_ascii_digit()) && w.chars().any(|c| c.is_ascii_uppercase()) && w.chars().any(|c| c.is_ascii_lowercase());
            if token_chars && mixed {
                return Err("a long word of mixed case and digits, shaped like a token".into());
            }
        }
    }
    if t.starts_with("Bearer ") || t.starts_with("Basic ") {
        return Err("an Authorization header's value".into());
    }
    if let Some(i) = t.find("://") {
        let rest = t.get(i + 3..).unwrap_or("");
        let authority = rest.split(['/', '?', '#', ' ']).next().unwrap_or("");
        if authority.contains('@') {
            return Err("a URL with a user or password in it".into());
        }
    }
    Ok(())
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `word` replaced by `with` where it is not inside a longer word.
fn replace_word(s: &str, word: &str, with: &str) -> String {
    if word.is_empty() || !s.contains(word) {
        return s.to_string();
    }
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find(word) {
        let before = rest.get(..i).and_then(|b| b.chars().next_back());
        let after = rest.get(i + word.len()..).and_then(|a| a.chars().next());
        let edge = |c: Option<char>, w: Option<char>| c.is_none_or(|c| !is_word_char(c) || w.is_some_and(|w| !is_word_char(w)));
        let whole = edge(before, word.chars().next()) && edge(after, word.chars().next_back());
        out.push_str(rest.get(..i).unwrap_or(""));
        out.push_str(if whole { with } else { word });
        rest = rest.get(i + word.len()..).unwrap_or("");
    }
    out.push_str(rest);
    out
}

fn path_end(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '`' | ')' | ']' | '}' | ',' | ';' | ':')
}

/// Home and temp paths made the same everywhere.
fn scrub_paths(s: &str) -> String {
    let mut out = String::new();
    let mut i = 0;
    while let Some(c) = s.get(i..).and_then(|r| r.chars().next()) {
        let rest = s.get(i..).unwrap_or("");
        let starts_path = c == '/' && s.get(..i).and_then(|b| b.chars().next_back()).is_none_or(|p| !is_word_char(p) && p != '/' && p != '.');
        if starts_path {
            if let Some(home) = ["/Users/", "/home/"].iter().find(|p| rest.starts_with(**p)) {
                let name_len = rest.get(home.len()..).unwrap_or("").find(|c: char| c == '/' || path_end(c)).unwrap_or(rest.len() - home.len());
                if name_len > 0 {
                    out.push_str("/home/user");
                    i += home.len() + name_len;
                    continue;
                }
            }
            if ["/tmp/", "/private/", "/var/folders/"].iter().any(|p| rest.starts_with(p)) {
                let len = rest.find(path_end).unwrap_or(rest.len());
                out.push_str("/tmp/scrubbed");
                i += len;
                continue;
            }
        }
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// A local port is a per-run value.
fn scrub_ports(s: &str) -> String {
    let mut s = s.to_string();
    for host in ["127.0.0.1:", "localhost:"] {
        let mut out = String::new();
        let mut rest = s.as_str();
        while let Some(i) = rest.find(host) {
            out.push_str(rest.get(..i + host.len()).unwrap_or(""));
            rest = rest.get(i + host.len()..).unwrap_or("");
            let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            if digits > 0 {
                out.push('0');
                rest = rest.get(digits..).unwrap_or("");
            }
        }
        out.push_str(rest);
        s = out;
    }
    s
}

/// `name.tailnet.ts.net` names a machine on the owner's tailnet.
fn scrub_tailnet(s: &str) -> String {
    const TAIL: &str = ".ts.net";
    const SAFE: &str = "host.example.ts.net";
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find(TAIL) {
        let head = rest.get(..i).unwrap_or("");
        let start = head.rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '.')).map_or(0, |j| j + 1);
        let name = head.get(start..).unwrap_or("");
        out.push_str(head.get(..start).unwrap_or(""));
        out.push_str(if name.is_empty() { TAIL } else { SAFE });
        rest = rest.get(i + TAIL.len()..).unwrap_or("");
    }
    out.push_str(rest);
    out
}

/// Any e-mail address.
fn scrub_emails(s: &str) -> String {
    const SAFE: &str = "person@example.com";
    if !s.contains('@') {
        return s.to_string();
    }
    let local = |c: char| c.is_ascii_alphanumeric() || "._%+-".contains(c);
    let domain = |c: char| c.is_ascii_alphanumeric() || ".-".contains(c);
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('@') {
        let head = rest.get(..i).unwrap_or("");
        let tail = rest.get(i + 1..).unwrap_or("");
        let l0 = head.rfind(|c: char| !local(c)).map_or(0, |j| j + 1);
        let d1 = tail.find(|c: char| !domain(c)).unwrap_or(tail.len());
        let (user, dom) = (head.get(l0..).unwrap_or(""), tail.get(..d1).unwrap_or("").trim_end_matches('.'));
        if !user.is_empty() && dom.contains('.') {
            out.push_str(head.get(..l0).unwrap_or(""));
            out.push_str(SAFE);
            rest = tail.get(dom.len()..).unwrap_or("");
        } else {
            out.push_str(head);
            out.push('@');
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

/// Move every time in a payload by `shift` seconds (the replayer's clock).
pub fn shift_times(v: &mut Value, shift: f64) {
    match v {
        Value::Object(m) => {
            for (k, x) in m.iter_mut() {
                if time_key(&k.to_ascii_lowercase())
                    && let Some(t) = x.as_f64().filter(|t| (1e9..1e10).contains(t))
                {
                    *x = shift_time(t, shift, x);
                } else {
                    shift_times(x, shift);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| shift_times(x, shift)),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Recording

/// What [`record`] captured: the frames, unscrubbed (kept in memory only),
/// and when the session began.
pub struct Raw {
    pub lines: Vec<Line>,
    pub t0: f64,
}

fn now_secs() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Connect to a source and record `for_` of its session on `topic`: the
/// join and its reply, for `fleet` the `history` request and its reply, and
/// every push. Sends nothing else (never an `action` or a `read`); on a
/// websocket, heartbeats every 30 s (not recorded). Ends early when the
/// source closes the channel or the line.
pub fn record(endpoint: &Endpoint, topic: &str, for_: Duration, tls: Option<&Tls>) -> Result<Raw, String> {
    let mut wire = endpoint.open_with(tls)?;
    let t0 = now_secs();
    let start = Instant::now();
    let mut lines = Vec::new();
    let join = Frame::new(Some("1"), Some("1"), topic, "phx_join", json!({}));
    wire.send(&join.encode())?;
    lines.push(Line { dir: Dir::Sent, frame: frame_value(&join) });
    let mut next_ref = 2u64;
    let mut beat = Instant::now();
    let mut joined = false;
    while start.elapsed() < for_ {
        if wire.wants_heartbeat() && beat.elapsed() >= Duration::from_secs(30) {
            beat = Instant::now();
            wire.send(&Frame::new(None, Some(&next_ref.to_string()), "phoenix", "heartbeat", json!({})).encode())?;
            next_ref += 1;
        }
        let text = match wire.recv() {
            Ok(Some(t)) => t,
            Ok(None) => continue,
            Err(e) if joined => {
                eprintln!("the line ended: {e}");
                break;
            }
            Err(e) => return Err(e),
        };
        let Ok(f) = Frame::decode(&text) else { continue };
        if f.topic == "phoenix" {
            continue;
        }
        lines.push(Line { dir: Dir::Got, frame: frame_value(&f) });
        if let (Some((status, resp)), Some("1")) = (f.reply(), f.r#ref.as_deref()) {
            if status != "ok" {
                let why = resp.get("reason").and_then(Value::as_str).unwrap_or(status);
                return Err(format!("join refused: {why}"));
            }
            joined = true;
            if topic == "fleet" {
                let since = (now_secs() - crate::client::HISTORY_SPAN).floor() as u64;
                let h = Frame::new(Some("1"), Some(&next_ref.to_string()), topic, "history", json!({ "since": since }));
                next_ref += 1;
                wire.send(&h.encode())?;
                lines.push(Line { dir: Dir::Sent, frame: frame_value(&h) });
            }
        }
        if f.topic == topic && matches!(f.event.as_str(), "phx_error" | "phx_close") {
            break;
        }
    }
    wire.close();
    if !joined {
        return Err(format!("no reply to the join in {} s", for_.as_secs()));
    }
    Ok(Raw { lines, t0 })
}

fn frame_value(f: &Frame) -> Value {
    json!([f.join_ref, f.r#ref, f.topic, f.event, f.payload])
}

/// A unix time's UTC date, `YYYY-MM-DD`.
pub fn date(secs: f64) -> String {
    // Days to civil date (Howard Hinnant's algorithm).
    let z = (secs / 86_400.0).floor() as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// A recording from what [`record`] captured, scrubbed: the header says
/// what made it, from what, and when it was recorded and scrubbed.
pub fn finish(raw: &Raw, topic: &str, from: &str, made_by: &str, known: &Known) -> Result<(Recording, Scrubbed), ScrubError> {
    let today = date(now_secs());
    let mut rec = Recording { header: Vec::new(), lines: raw.lines.clone() };
    rec.set("topic", topic);
    rec.set("from", from);
    rec.set("made-by", made_by);
    rec.set("recorded", &date(raw.t0));
    rec.set("scrubbed", &format!("{today}, scrub rules {SCRUB_RULES}"));
    rec.set("time-base", &TIME_BASE.to_string());
    rec.set("tried-against-real", "not yet");
    scrub(&rec, raw.t0, known)
}

// ---------------------------------------------------------------------------
// Replaying

/// Play a recording as a command source: read the client's frames from
/// `input`, write the source's to `out`, one per line, in the recorded
/// order. Each recorded `>` frame waits for the client's frame with the
/// same topic and event, and the refs of the replies after it are the
/// client's. Times are moved to this clock. After the last frame it keeps
/// the line open until `input` ends, and answers what the client asks: a
/// `read` with `replayed N frames` (a test's barrier: every push was written
/// before it), anything else with an error `not in the recording`. A frame
/// that came while a `>` frame was awaited is answered then too.
pub fn replay(rec: &Recording, input: impl BufRead, mut out: impl Write) -> std::io::Result<()> {
    let base = rec.get("time-base").and_then(|b| b.parse::<f64>().ok()).unwrap_or(TIME_BASE as f64);
    let shift = now_secs() - base;
    let mut refs: BTreeMap<String, String> = BTreeMap::new();
    let mut later: Vec<Frame> = Vec::new();
    let mut input = input.lines();
    let mut sent = 0usize;
    for l in &rec.lines {
        match l.dir {
            Dir::Sent => loop {
                let Some(line) = input.next() else { return Ok(()) };
                let Ok(f) = Frame::decode(&line?) else { continue };
                if f.topic == l.topic() && f.event == l.event() {
                    let a = l.frame.as_array();
                    for (i, got) in [(0usize, &f.join_ref), (1, &f.r#ref)] {
                        if let (Some(rec_ref), Some(got)) = (a.and_then(|a| a.get(i)).and_then(ref_text), got) {
                            refs.insert(rec_ref, got.clone());
                        }
                    }
                    break;
                }
                later.push(f);
            },
            Dir::Got => {
                let mut frame = l.frame.clone();
                if let Some(a) = frame.as_array_mut() {
                    for slot in a.iter_mut().take(2) {
                        if let Some(r) = ref_text(slot).and_then(|r| refs.get(&r)) {
                            *slot = Value::String(r.clone());
                        }
                    }
                    if let Some(p) = a.get_mut(4) {
                        shift_times(p, shift);
                    }
                }
                writeln!(out, "{frame}")?;
                out.flush()?;
                sent += 1;
            }
        }
    }
    let answer = |f: &Frame, out: &mut dyn Write| -> std::io::Result<()> {
        if f.r#ref.is_none() || f.event == "phx_reply" {
            return Ok(());
        }
        let r = match f.event.as_str() {
            "read" => Frame::reply_to(f, "ok", json!({ "text": format!("replayed {sent} frames") })),
            "heartbeat" | "phx_leave" => Frame::reply_to(f, "ok", json!({})),
            _ => Frame::reply_to(f, "error", json!({ "reason": "not in the recording" })),
        };
        writeln!(out, "{}", r.encode())?;
        out.flush()
    };
    for f in later {
        answer(&f, &mut out)?;
    }
    for line in input {
        if let Ok(f) = Frame::decode(&line?) {
            answer(&f, &mut out)?;
        }
    }
    Ok(())
}

fn ref_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(lines: &[(&str, Value)]) -> Recording {
        let mut r = Recording::default();
        r.set("topic", "queue");
        r.set("time-base", &TIME_BASE.to_string());
        for (d, f) in lines {
            r.lines.push(Line { dir: if *d == ">" { Dir::Sent } else { Dir::Got }, frame: f.clone() });
        }
        r
    }

    fn push(payload: Value) -> Recording {
        rec(&[("<", json!([null, null, "queue", "item", payload]))])
    }

    fn scrubbed(payload: Value) -> Value {
        let (r, _) = scrub(&push(payload), TIME_BASE as f64, &Known::none()).unwrap();
        r.lines[0].frame[4].clone()
    }

    fn stops(payload: Value) -> ScrubError {
        scrub(&push(payload), TIME_BASE as f64, &Known::none()).unwrap_err()
    }

    #[test]
    fn a_recording_reads_back_as_it_was_written_with_sorted_keys() {
        let r =
            rec(&[(">", json!(["1", "1", "queue", "phx_join", {}])), ("<", json!(["1", "1", "queue", "phx_reply", {"status": "ok", "response": {"z": 1, "a": [true, null]}}]))]);
        let text = r.to_text();
        assert!(text.starts_with(MAGIC));
        assert!(text.contains(r#"< ["1","1","queue","phx_reply",{"response":{"a":[true,null],"z":1},"status":"ok"}]"#), "{text}");
        assert_eq!(Recording::parse(&text).unwrap(), r);
        assert!(Recording::parse("# something else\n").is_err());
        assert!(Recording::parse(&format!("{MAGIC}\n< [1,2]\n")).unwrap_err().contains("line 2"));
        assert!(Recording::parse(&format!("{MAGIC}\n? []\n")).is_err());
    }

    #[test]
    fn known_secret_fields_are_redacted_and_unknown_ones_stop_the_recording() {
        assert_eq!(
            scrubbed(json!({"token": "abc", "authorization": "x", "tokens": {"in": 3, "out": 4}, "tokens_in": 5})),
            json!({"token": "<scrubbed>", "authorization": "<scrubbed>", "tokens": {"in": 3, "out": 4}, "tokens_in": 5})
        );
        let e = stops(json!({"item": {"session_token": "abc"}}));
        assert_eq!(e.at, "line 1: payload.item.session_token");
        assert!(!e.to_string().contains("abc"), "the value is never in the error: {e}");
        assert!(stops(json!({"x": {"oauth": {"code": "q"}}})).at.ends_with(".oauth"));
        // A number, a boolean, null are not secrets.
        assert_eq!(scrubbed(json!({"auth_required": true, "token_count": 3})), json!({"auth_required": true, "token_count": 3}));
    }

    #[test]
    fn text_shaped_like_a_token_stops_the_recording() {
        for t in ["ghp_0123456789abcdef", "sk-abcdefghij", "eyJhbGciOiJIUzI1NiJ9.e30.x", "Bearer abc", "see https://me:pw@example.com/x", "k=Zq8XwP2mN5vB7cR1tY4uI0oLp"] {
            assert!(scrub(&push(json!({"body": t})), TIME_BASE as f64, &Known::none()).is_err(), "{t}");
        }
        // Ids, hex shas, uuids and ordinary words pass.
        let ok = json!({"id": "item/01JD8M3Q7ZAbcdefGhijk9", "commit": "0123456789abcdef0123456789abcdef01234567", "body": "a1b2c3d4-e5f6-7081-92a3-b4c5d6e7f809 portal-review-database-interactive"});
        assert_eq!(scrubbed(ok.clone()), ok);
        assert!(stops(json!({"topic_id": "ghp_0123456789abcdef"})).why.contains("token"), "a token prefix stops even in an id field");
    }

    #[test]
    fn people_and_machines_become_pseudonyms_everywhere_they_appear() {
        let p = scrubbed(json!({
            "filer": "nick", "queue_owner": "nick", "author": "agent", "requested_by_id": "nick@corp.example",
            "approved_by": "sam", "host": "netc-man-agents-1", "origin": "box/t7", "askers": ["sam", "owner"],
            "title": "nick asked sam to step in on netc-man-agents-1; mail nick@corp.example, or nickel"
        }));
        assert!(p["filer"].as_str().unwrap().starts_with("person-") && p["filer"] != p["approved_by"]);
        assert_eq!(p["queue_owner"], p["filer"]);
        assert_eq!(p["author"], "agent", "a role is kept");
        assert_eq!(p["askers"], json!([p["approved_by"].clone(), "owner"]));
        assert!(p["host"].as_str().unwrap().starts_with("host-") && p["origin"].as_str().unwrap().starts_with("host-"));
        let title = p["title"].as_str().unwrap();
        assert!(!title.contains("nick ") && !title.contains("sam") && !title.contains("netc-man") && !title.contains("corp.example"), "{title}");
        assert!(title.contains("nickel"), "only whole words: {title}");
    }

    #[test]
    fn paths_ports_tailnet_names_and_words_of_this_computer_are_replaced() {
        let mut known = Known::none();
        known.add("rohan", "host");
        let (r, _) = scrub(
            &push(json!({"cwd": "/Users/nick/Workspace/x", "text": "in /home/sam/a and /tmp/bg-XYZ/hc.sock, /var/folders/ab/T/x; ws://127.0.0.1:53121/desk on rohan.tailb22a98.ts.net (rohan)"})),
            TIME_BASE as f64,
            &known,
        )
        .unwrap();
        let p = &r.lines[0].frame[4];
        assert_eq!(p["cwd"], "/home/user/Workspace/x");
        assert_eq!(p["text"], "in /home/user/a and /tmp/scrubbed, /tmp/scrubbed; ws://127.0.0.1:0/desk on host.example.ts.net (host)");
    }

    #[test]
    fn times_move_to_the_base_and_back_to_the_replay_clock() {
        let t0 = 1_767_000_000.0;
        let (r, n) =
            scrub(&push(json!({"created_at": 1_766_999_000, "deadline": 1_767_000_060.5, "seq": 1_767_000_000u64, "deadline_remaining_s": 60, "pid": 4242})), t0, &Known::none())
                .unwrap();
        let p = &r.lines[0].frame[4];
        assert_eq!(p["created_at"], json!(TIME_BASE - 1000));
        assert_eq!(p["deadline"], json!(TIME_BASE as f64 + 60.5));
        assert_eq!(p["seq"], json!(1_767_000_000u64), "only time keys move");
        assert_eq!(p["deadline_remaining_s"], json!(60));
        assert_eq!(p["pid"], json!(0));
        assert_eq!(n.times, 2);
        let mut back = p.clone();
        shift_times(&mut back, 100.0);
        assert_eq!(back["created_at"], json!(TIME_BASE - 900));
    }

    #[test]
    fn scrubbing_a_scrubbed_recording_changes_nothing() {
        let raw = rec(&[
            (">", json!(["1", "1", "queue", "phx_join", {}])),
            (
                "<",
                json!(["1", "1", "queue", "phx_reply", {"status": "ok", "response": {"items": [{"id": "item/a", "filer": "zed", "origin": "m1/t2", "created_at": 1_767_000_000, "why": "zed said /Users/zed/x"}]}}]),
            ),
            ("<", json!([null, null, "queue", "item", {"item": {"id": "item/b", "filer": "amy", "author": "zed", "token": "q"}}])),
        ]);
        let (once, _) = scrub(&raw, 1_767_000_100.0, &Known::none()).unwrap();
        let (twice, n) = scrub(&once, TIME_BASE as f64, &Known::none()).unwrap();
        assert_eq!(twice, once);
        assert_eq!(n, Scrubbed::default(), "nothing counted as changed");
        assert_eq!(Recording::parse(&once.to_text()).unwrap(), once);
    }

    #[test]
    fn the_replay_answers_with_the_clients_refs_and_keeps_the_line_open() {
        let r = rec(&[
            (">", json!(["1", "1", "queue", "phx_join", {}])),
            ("<", json!(["1", "1", "queue", "phx_reply", {"status": "ok", "response": {"items": [{"id": "item/a", "created_at": TIME_BASE}]}}])),
            ("<", json!([null, null, "queue", "item", {"item": {"id": "item/b"}}])),
        ]);
        // The client joins with ref 7, asks to read before the join is
        // answered, and acts once after.
        let input = ["[\"7\",\"8\",\"queue\",\"read\",{\"node\":\"x\"}]", "[\"7\",\"7\",\"queue\",\"phx_join\",{}]", "[\"7\",\"9\",\"queue\",\"action\",{}]"].join("\n");
        let mut out = Vec::new();
        replay(&r, input.as_bytes(), &mut out).unwrap();
        let lines: Vec<Frame> = String::from_utf8(out).unwrap().lines().map(|l| Frame::decode(l).unwrap()).collect();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert_eq!((lines[0].join_ref.as_deref(), lines[0].r#ref.as_deref(), lines[0].event.as_str()), (Some("7"), Some("7"), "phx_reply"));
        let created = lines[0].payload.pointer("/response/items/0/created_at").and_then(Value::as_f64).unwrap();
        assert!((created - now_secs()).abs() < 5.0, "moved to now: {created}");
        assert_eq!(lines[1].event, "item");
        assert_eq!((lines[2].r#ref.as_deref(), lines[2].payload.pointer("/response/text")), (Some("8"), Some(&json!("replayed 2 frames"))));
        assert_eq!((lines[3].r#ref.as_deref(), lines[3].payload["status"].as_str()), (Some("9"), Some("error")));
    }

    #[test]
    fn dates_are_utc_days() {
        assert_eq!(date(0.0), "1970-01-01");
        assert_eq!(date(TIME_BASE as f64), "2027-01-15");
        assert_eq!(date(1_798_761_600.0), "2027-01-01");
    }
}
