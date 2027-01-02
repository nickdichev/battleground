//! The user's config: `~/.config/battleground/config.kdl` with the settings
//! changed in the app (Settings, saved in `bg-view`'s `settings`) on top.
//!
//! The file is read at start and again when it changes (`reload_if_changed`,
//! polled by the canvas): Nix replaces it on a switch, so nothing else has
//! to happen for a new value to show. Each version read is leaked, so
//! `get()` stays a plain `&'static Config`: a few KB per edit of the file.

use std::path::PathBuf;
#[cfg(not(test))]
use std::sync::Mutex;
use std::time::SystemTime;

use battleground_config::{Config, Loaded, Value};

struct Store {
    /// As the file says.
    file: &'static Loaded,
    /// The file with `changes` on top: what the app uses.
    effective: &'static Loaded,
    /// Settings changed in the app: (key, value), in the order made.
    changes: Vec<(String, Value)>,
    /// The file's identity when read, to see a new version.
    stamp: Option<Stamp>,
}

/// What tells one version of the file from the next: where its symlink
/// leads (a Nix switch points it at a new store path), its time and size.
#[derive(Clone, PartialEq, Debug)]
struct Stamp(Option<PathBuf>, Option<SystemTime>, u64);

#[cfg_attr(test, allow(dead_code, reason = "the tests never look at a file"))]
fn stamp(path: &std::path::Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(Stamp(std::fs::canonicalize(path).ok(), meta.modified().ok(), meta.len()))
}

#[cfg(not(test))]
static STORE: Mutex<Option<Store>> = Mutex::new(None);

fn leak(l: Loaded) -> &'static Loaded {
    Box::leak(Box::new(l))
}

/// The file with the app's changes on top.
fn combine(file: &'static Loaded, changes: &[(String, Value)]) -> &'static Loaded {
    if changes.is_empty() {
        return file;
    }
    let (config, more) = battleground_config::settings::overlay(&file.config, changes);
    let mut problems = file.problems.clone();
    problems.extend(more);
    leak(Loaded { config, path: file.path.clone(), problems, schemes: file.schemes.clone() })
}

/// The file's identity now.
#[cfg(not(test))]
fn file_stamp() -> Option<Stamp> {
    stamp(&battleground_config::path())
}

/// The file, read.
#[cfg(not(test))]
fn read_file() -> Loaded {
    battleground_config::load()
}

/// Where the tests' config would be: nowhere.
#[cfg(test)]
const TEST_PATH: &str = "/nonexistent/battleground/config.kdl";

// Tests run side by side in one process: each thread has its own settings
// (`STORE`) and its own stand-in for the file (`TEST_FILE`: its text, and
// how many times a test wrote it).
#[cfg(test)]
thread_local! {
    static STORE: std::cell::RefCell<Option<Store>> = const { std::cell::RefCell::new(None) };
    static TEST_FILE: std::cell::RefCell<(String, u64)> = const { std::cell::RefCell::new((String::new(), 0)) };
}

/// Tests never look at the user's file, at start or later: it never
/// changes ([`reload_if_changed`] finds nothing new) unless the test
/// writes its own ([`write_file_for_test`])...
#[cfg(test)]
fn file_stamp() -> Option<Stamp> {
    let writes = TEST_FILE.with_borrow(|f| f.1);
    (writes > 0).then_some(Stamp(None, None, writes))
}

/// ...and reads as empty (or as the test wrote it): every setting is its
/// default and the schemes are the built-ins, whoever runs them.
#[cfg(test)]
fn read_file() -> Loaded {
    let path = PathBuf::from(TEST_PATH);
    let text = TEST_FILE.with_borrow(|f| f.0.clone());
    let (config, _) = battleground_config::parse(&text);
    let (schemes, problems) = battleground_config::theme::catalog(&config.theme_files, &path);
    Loaded { config, path, problems, schemes }
}

/// The file as read at start.
fn first_read() -> Store {
    let stamp = file_stamp();
    let file = leak(read_file());
    Store { file, effective: file, changes: Vec::new(), stamp }
}

#[cfg(not(test))]
fn with<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    let mut guard = STORE.lock().unwrap();
    let store = guard.get_or_insert_with(first_read);
    f(store)
}

#[cfg(test)]
fn with<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    STORE.with_borrow_mut(|s| f(s.get_or_insert_with(first_read)))
}

/// Tests only: this thread's config file now says `text` (as a Nix switch
/// writes it); [`reload_if_changed`] reads it, as the watch would.
#[cfg(test)]
pub fn write_file_for_test(text: &str) {
    TEST_FILE.with_borrow_mut(|f| {
        f.0 = text.into();
        f.1 += 1;
    });
}

/// The config in use, with the problems found and the color schemes.
pub fn loaded() -> &'static Loaded {
    with(|s| s.effective)
}

pub fn get() -> &'static Config {
    &loaded().config
}

/// The config as the file says, without the app's changes.
pub fn file() -> &'static Loaded {
    with(|s| s.file)
}

/// The settings changed in the app.
pub fn changes() -> Vec<(String, Value)> {
    with(|s| s.changes.clone())
}

/// Use these changes on top of the file (from `bg-view`, or one just made).
pub fn set_changes(changes: Vec<(String, Value)>) {
    with(|s| {
        s.changes = changes;
        s.effective = combine(s.file, &s.changes);
    });
}

/// A new version of the file, read.
pub struct Reloaded {
    /// Problems in it (and in the changes on top).
    pub problems: Vec<String>,
    /// Hosts or sources changed: those are connected at start only.
    pub needs_restart: bool,
    /// Changes made in the app that the file now says too, dropped (the
    /// config caught up, e.g. a Nix switch after "Update Nix config").
    pub caught_up: Vec<String>,
}

/// Read the file again if it changed since it was read.
pub fn reload_if_changed() -> Option<Reloaded> {
    let now = file_stamp();
    with(|s| {
        if now == s.stamp {
            return None;
        }
        s.stamp = now;
        let old = s.file;
        let file = leak(read_file());
        // A change the file now agrees with has done its job.
        let mut caught_up = Vec::new();
        s.changes.retain(|(key, v)| {
            let same = battleground_config::settings::find(key).is_some_and(|set| (set.get)(&file.config) == *v);
            if same {
                caught_up.push(key.clone());
            }
            !same
        });
        s.file = file;
        s.effective = combine(file, &s.changes);
        Some(Reloaded { problems: s.effective.problems.clone(), needs_restart: old.config.hosts != file.config.hosts || old.config.sources != file.config.sources, caught_up })
    })
}

/// `bg-view`'s `settings` (`{"terminal.on-exit": "keep", ...}`) as changes:
/// a number, `true`/`false` or text for each key.
pub fn changes_from_json(v: &serde_json::Value) -> Vec<(String, Value)> {
    let Some(map) = v.as_object() else { return Vec::new() };
    map.iter()
        .filter_map(|(k, v)| {
            let value = match v {
                serde_json::Value::Number(n) => Value::Num(n.as_f64()?),
                serde_json::Value::Bool(b) => Value::Bool(*b),
                serde_json::Value::String(s) => Value::Text(s.clone()),
                _ => return None,
            };
            Some((k.clone(), value))
        })
        .collect()
}

/// Changes as `bg-view`'s `settings`.
pub fn changes_to_json(changes: &[(String, Value)]) -> serde_json::Value {
    let map = changes
        .iter()
        .map(|(k, v)| {
            let j = match v {
                Value::Num(n) => serde_json::Number::from_f64(*n).map(serde_json::Value::Number).unwrap_or(serde_json::Value::Null),
                Value::Bool(b) => serde_json::Value::Bool(*b),
                Value::Text(s) => serde_json::Value::String(s.clone()),
            };
            (k.clone(), j)
        })
        .collect();
    serde_json::Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The user's `config.kdl` is never read in a test, at start or when
    /// the canvas polls for a new version (it would be, with the real
    /// path: its stamp differs from "no file").
    #[test]
    fn tests_never_read_the_users_config() {
        assert_eq!(file().path, PathBuf::from(TEST_PATH));
        assert!(reload_if_changed().is_none());
        assert_eq!(file().path, PathBuf::from(TEST_PATH));
        assert!(file().problems.is_empty());
    }

    #[test]
    fn changes_survive_json() {
        let changes = vec![
            ("terminal.on-exit".to_string(), Value::Text("keep".into())),
            ("terminal.focus-new".to_string(), Value::Bool(false)),
            ("font.line-height".to_string(), Value::Num(1.25)),
        ];
        let mut back = changes_from_json(&changes_to_json(&changes));
        back.sort_by(|a, b| a.0.cmp(&b.0));
        let mut want = changes.clone();
        want.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(back, want);
    }
}
