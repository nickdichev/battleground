//! The settings that are one value each (`terminal on-exit="keep"`), in one
//! table. The table drives everything about them: reading `config.kdl`, the
//! commented starting point (`bgr config default`), the app's Settings rows,
//! changes saved in the app on top of the file, and the KDL for those changes.
//!
//! A setting is a property of a node (`terminal scrollback=…`) or the node's
//! value (`font "Menlo"`). Lists and blocks (`host`, `source`, `project`,
//! `colors`, ...) are read in `lib.rs` as before.
//!
//! Adding a setting: a field on [`Config`] with its default,
//! and one [`Setting`] here (in the order it should be listed). Reading,
//! checking, the template and the Settings row follow from it.

use kdl::{KdlNode, KdlValue};

use crate::{Config, LinkOpen, OnExit, PointerDrag, Problems, ShellCwd, as_f32};

/// A setting's value, whatever it came from (the file, the app, JSON).
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Num(f64),
    Bool(bool),
    Text(String),
}

impl Value {
    /// As KDL writes it: `13`, `1.3`, `#true`, `"keep"`.
    pub fn kdl(&self) -> String {
        match self {
            Value::Num(n) => num(*n),
            Value::Bool(b) => if *b { "#true" } else { "#false" }.into(),
            Value::Text(s) => quote(s),
        }
    }

    /// For a person: `13`, `on`, `keep`.
    pub fn show(&self) -> String {
        match self {
            Value::Num(n) => num(*n),
            Value::Bool(b) => if *b { "on" } else { "off" }.into(),
            Value::Text(s) => s.clone(),
        }
    }
}

/// What a setting takes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// A number in `min..=max`; the app steps it by `step`.
    Number {
        min: f64,
        max: f64,
        step: f64,
    },
    Toggle,
    /// One of these words.
    Choice(&'static [&'static str]),
    /// Any text (checked by the setting's `set`). Not changed in the app yet:
    /// it has no text field for it.
    Text,
}

/// When a change shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applies {
    Now,
    /// Terminals started after it (running ones keep theirs).
    NewTerminals,
    /// The next time the app starts.
    Restart,
}

impl Applies {
    pub fn note(self) -> Option<&'static str> {
        match self {
            Applies::Now => None,
            Applies::NewTerminals => Some("new terminals"),
            Applies::Restart => Some("after a restart"),
        }
    }
}

pub struct Setting {
    /// `node.prop`, or `node` for the node's value: the name the app saves it
    /// under.
    pub key: &'static str,
    pub node: &'static str,
    /// `None`: the node's (first) value.
    pub prop: Option<&'static str>,
    /// The Settings heading it is listed under.
    pub section: &'static str,
    pub label: &'static str,
    /// One line on what it does and what each choice means.
    pub help: &'static str,
    pub kind: Kind,
    pub applies: Applies,
    pub get: fn(&Config) -> Value,
    /// Store a value already checked against `kind`; `Err` for what only the
    /// setting can check (browser size's `COLSxROWS`).
    pub set: fn(&mut Config, Value) -> Result<(), String>,
}

impl std::fmt::Debug for Setting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.key)
    }
}

/// A comment for each node in the template, above its line.
pub const NODES: &[(&str, &str)] = &[
    (
        "font",
        "Terminal text. line-height is a multiple of the size. fallbacks: fonts for characters\n\
         it lacks (Nerd Font icons), comma-separated, tried before the system's.",
    ),
    (
        "terminal",
        "on-exit: \"close\" a plain shell's pane when its program ends (as ⌘W would) or\n\
         \"keep\" it to read the last output. An agent's or role's pane always stays. focus-new: a terminal you start takes the keyboard.",
    ),
    (
        "shell",
        "New shells (⌘T). The program is this machine's (default: $SHELL); others use their own.\n\
         cwd: \"home\", the \"focused\" terminal's folder, or the \"project\"'s dir (see project below).",
    ),
    (
        "browser",
        "Open browser: the page when no URL is given, and the node's size. links: where ⌘-clicking\n\
         a link in a terminal opens it, \"system\" (your default browser) or \"battleground\" (a browser\n\
         node); ⌘⇧-click opens it in the other.",
    ),
    (
        "canvas",
        "drag: what dragging the empty canvas does. \"select\": the magic wand selects (⇧ adds),\n\
         right-drag pans. \"pan\": it pans, and right-drag is the wand. ⌥-drag is the lasso either way.",
    ),
];

fn text(s: &str) -> Value {
    Value::Text(s.into())
}

fn take_text(v: Value) -> String {
    match v {
        Value::Text(s) => s,
        other => other.show(),
    }
}

fn take_num(v: &Value) -> f64 {
    match v {
        Value::Num(n) => *n,
        _ => 0.,
    }
}

fn take_bool(v: &Value) -> bool {
    matches!(v, Value::Bool(true))
}

/// Every one-value setting, in the order it is listed.
pub static SETTINGS: &[Setting] = &[
    Setting {
        key: "font",
        node: "font",
        prop: None,
        section: "Text",
        label: "Font",
        help: "The terminal font family.",
        kind: Kind::Text,
        applies: Applies::Restart,
        get: |c| text(&c.font.family),
        set: |c, v| {
            c.font.family = take_text(v);
            Ok(())
        },
    },
    Setting {
        key: "font.size",
        node: "font",
        prop: Some("size"),
        section: "Text",
        label: "Size",
        help: "Points, at zoom 1. ⌘= ⌘− change one terminal's.",
        kind: Kind::Number { min: 4., max: 72., step: 1. },
        applies: Applies::Restart,
        get: |c| Value::Num(c.font.size as f64),
        set: |c, v| {
            c.font.size = take_num(&v) as f32;
            Ok(())
        },
    },
    Setting {
        key: "font.line-height",
        node: "font",
        prop: Some("line-height"),
        section: "Text",
        label: "Line height",
        help: "A multiple of the font size.",
        kind: Kind::Number { min: 0.8, max: 3., step: 0.05 },
        applies: Applies::Restart,
        get: |c| Value::Num(c.font.line_height as f64),
        set: |c, v| {
            c.font.line_height = take_num(&v) as f32;
            Ok(())
        },
    },
    Setting {
        key: "font.fallbacks",
        node: "font",
        prop: Some("fallbacks"),
        section: "Text",
        label: "Fallback fonts",
        help: "Tried, in order, for characters the font lacks (Nerd Font icons). Comma-separated.",
        kind: Kind::Text,
        applies: Applies::Restart,
        get: |c| text(&c.font.fallbacks.join(", ")),
        set: |c, v| {
            c.font.fallbacks = take_text(v).split(',').map(str::trim).filter(|f| !f.is_empty()).map(String::from).collect();
            Ok(())
        },
    },
    Setting {
        key: "terminal.padding",
        node: "terminal",
        prop: Some("padding"),
        section: "Terminals",
        label: "Padding",
        help: "Space between a terminal's edge and its text, in points.",
        kind: Kind::Number { min: 0., max: 64., step: 1. },
        applies: Applies::Restart,
        get: |c| Value::Num(c.padding as f64),
        set: |c, v| {
            c.padding = take_num(&v) as f32;
            Ok(())
        },
    },
    Setting {
        key: "terminal.scrollback",
        node: "terminal",
        prop: Some("scrollback"),
        section: "Terminals",
        label: "Scrollback",
        help: "Lines of history each terminal keeps.",
        kind: Kind::Number { min: 0., max: 1_000_000., step: 5_000. },
        applies: Applies::NewTerminals,
        get: |c| Value::Num(c.scrollback as f64),
        set: |c, v| {
            c.scrollback = take_num(&v) as usize;
            Ok(())
        },
    },
    Setting {
        key: "terminal.on-exit",
        node: "terminal",
        prop: Some("on-exit"),
        section: "Terminals",
        label: "When a program ends",
        help: "close: its pane goes, as ⌘W would. keep: it stays, to read the last output.",
        kind: Kind::Choice(OnExit::NAMES),
        applies: Applies::Now,
        get: |c| text(c.on_exit.name()),
        set: |c, v| {
            c.on_exit = OnExit::from_name(&take_text(v)).unwrap_or_default();
            Ok(())
        },
    },
    Setting {
        key: "terminal.focus-new",
        node: "terminal",
        prop: Some("focus-new"),
        section: "Terminals",
        label: "New terminals take the keyboard",
        help: "A terminal you start is focused once it is on screen.",
        kind: Kind::Toggle,
        applies: Applies::Now,
        get: |c| Value::Bool(c.focus_new),
        set: |c, v| {
            c.focus_new = take_bool(&v);
            Ok(())
        },
    },
    Setting {
        key: "shell",
        node: "shell",
        prop: None,
        section: "Terminals",
        label: "Shell",
        help: "The program new shells run on this machine (empty: $SHELL).",
        kind: Kind::Text,
        applies: Applies::NewTerminals,
        get: |c| text(c.shell.as_deref().unwrap_or("")),
        set: |c, v| {
            let s = take_text(v);
            c.shell = (!s.is_empty()).then_some(s);
            Ok(())
        },
    },
    Setting {
        key: "shell.cwd",
        node: "shell",
        prop: Some("cwd"),
        section: "Terminals",
        label: "New shells start in",
        help: "home: your home folder. focused: the focused terminal's folder. project: the project's dir (config.kdl `project`), else home.",
        kind: Kind::Choice(ShellCwd::NAMES),
        applies: Applies::Now,
        get: |c| text(c.shell_cwd.name()),
        set: |c, v| {
            c.shell_cwd = ShellCwd::from_name(&take_text(v)).unwrap_or_default();
            Ok(())
        },
    },
    Setting {
        key: "browser.home",
        node: "browser",
        prop: Some("home"),
        section: "Browser",
        label: "Home page",
        help: "Opened when Open browser is given no URL.",
        kind: Kind::Text,
        applies: Applies::Now,
        get: |c| text(&c.browser.home),
        set: |c, v| {
            c.browser.home = take_text(v);
            Ok(())
        },
    },
    Setting {
        key: "browser.size",
        node: "browser",
        prop: Some("size"),
        section: "Browser",
        label: "Size",
        help: "COLSxROWS of a new browser node.",
        kind: Kind::Text,
        applies: Applies::Now,
        get: |c| text(&format!("{}x{}", c.browser.cols, c.browser.rows)),
        set: |c, v| {
            let s = take_text(v);
            match s.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))) {
                Some((cols, rows)) if cols >= 20 && rows >= 5 => {
                    (c.browser.cols, c.browser.rows) = (cols, rows);
                    Ok(())
                }
                _ => Err(format!("browser size {s:?} should be COLSxROWS, e.g. \"120x38\"")),
            }
        },
    },
    Setting {
        key: "browser.links",
        node: "browser",
        prop: Some("links"),
        section: "Browser",
        label: "Links open in",
        help: "Where ⌘-clicking a link in a terminal opens it (⌘⇧-click: the other). system: your default browser. battleground: a browser node.",
        kind: Kind::Choice(LinkOpen::NAMES),
        applies: Applies::Now,
        get: |c| text(c.links.name()),
        set: |c, v| {
            c.links = LinkOpen::from_name(&take_text(v)).unwrap_or_default();
            Ok(())
        },
    },
    Setting {
        key: "canvas.drag",
        node: "canvas",
        prop: Some("drag"),
        section: "Canvas",
        label: "Dragging the empty canvas",
        help: "select: the magic wand (right-drag pans). pan: moves the view (right-drag is the wand).",
        kind: Kind::Choice(PointerDrag::NAMES),
        applies: Applies::Now,
        get: |c| text(c.drag.name()),
        set: |c, v| {
            c.drag = PointerDrag::from_name(&take_text(v)).unwrap_or_default();
            Ok(())
        },
    },
];

/// The setting saved under `key`.
pub fn find(key: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.key == key)
}

/// Whether `name` is a node made only of table settings.
pub fn is_node(name: &str) -> bool {
    NODES.iter().any(|(n, _)| *n == name)
}

impl Setting {
    /// The name in messages: the property, or the node for its value.
    pub fn name(&self) -> &'static str {
        self.prop.unwrap_or(self.node)
    }

    /// Whether the app can change it (it has no text field yet).
    pub fn in_app(&self) -> bool {
        self.kind != Kind::Text
    }

    /// `value` if `kind` takes it (a number in range, one of the choices).
    pub fn check(&self, value: Value) -> Result<Value, String> {
        let name = self.name();
        match (self.kind, &value) {
            (Kind::Number { min, max, .. }, Value::Num(n)) => {
                if (min..=max).contains(n) {
                    Ok(value)
                } else {
                    Err(format!("{name}={} is out of range ({}–{})", num(*n), num(min), num(max)))
                }
            }
            (Kind::Number { .. }, other) => Err(format!("{name} wants a number, got {}", other.kdl())),
            (Kind::Toggle, Value::Bool(_)) => Ok(value),
            (Kind::Toggle, other) => Err(format!("{name} wants #true or #false, got {}", other.kdl())),
            (Kind::Choice(names), Value::Text(s)) => {
                if names.contains(&s.as_str()) {
                    Ok(value)
                } else {
                    let list: Vec<String> = names.iter().map(|n| quote(n)).collect();
                    Err(format!("{name}={} should be one of {}", quote(s), list.join(", ")))
                }
            }
            (Kind::Text, Value::Text(_)) => Ok(value),
            (Kind::Choice(_) | Kind::Text, other) => Err(format!("{name} wants text, got {}", other.kdl())),
        }
    }

    /// Check `value` and store it in `c`.
    pub fn apply(&self, c: &mut Config, value: Value) -> Result<(), String> {
        let v = self.check(value)?;
        (self.set)(c, v)
    }

    /// A KDL value read as this setting's kind, or why not.
    fn read_kdl(&self, v: &KdlValue) -> Result<Value, String> {
        let name = self.name();
        match self.kind {
            Kind::Number { .. } => as_f32(v).map(|n| Value::Num(n as f64)).ok_or_else(|| format!("{name} wants a number, got {v}")),
            Kind::Toggle => v.as_bool().map(Value::Bool).ok_or_else(|| format!("{name} wants #true or #false, got {v}")),
            Kind::Choice(_) | Kind::Text => v.as_string().map(|s| Value::Text(s.into())).ok_or_else(|| format!("{name} wants text, got {v}")),
        }
    }
}

/// Read a node made of table settings into `c`.
pub(crate) fn read_node(node: &KdlNode, c: &mut Config, p: &mut Problems) {
    let name = node.name().value();
    let mut props = Vec::new();
    let mut takes_value = false;
    for s in SETTINGS.iter().filter(|s| s.node == name) {
        let entry = match s.prop {
            Some(k) => {
                props.push(k);
                node.get(k)
            }
            None => {
                takes_value = true;
                node.get(0)
            }
        };
        let Some(v) = entry else { continue };
        if let Err(e) = s.read_kdl(v).and_then(|v| s.apply(c, v)) {
            p.at(node, e);
        }
    }
    p.only(node, &props, usize::from(takes_value));
}

/// `base` with the changes saved in the app on top (key, value). A change
/// that no longer fits (a setting gone or renamed, a value it refuses now)
/// is skipped and said.
pub fn overlay(base: &Config, changes: &[(String, Value)]) -> (Config, Vec<String>) {
    let mut c = base.clone();
    let mut problems = Vec::new();
    for (key, v) in changes {
        let result = match find(key) {
            Some(s) if s.in_app() => s.apply(&mut c, v.clone()),
            Some(_) => Err("it is set in config.kdl only".into()),
            None => Err("there is no such setting".into()),
        };
        if let Err(e) = result {
            problems.push(format!("changed here: {key}: {e}"));
        }
    }
    (c, problems)
}

/// KDL for these values: one line per node, in the table's order
/// (`terminal on-exit="keep" focus-new=#false`). An empty node value is left
/// out (`shell cwd="home"`, not `shell "" cwd="home"`).
pub fn kdl(values: &[(&Setting, Value)]) -> String {
    let mut out = String::new();
    for (node, _) in NODES {
        let mine: Vec<&(&Setting, Value)> = SETTINGS.iter().filter(|s| s.node == *node).filter_map(|s| values.iter().find(|(v, _)| v.key == s.key)).collect();
        if mine.is_empty() {
            continue;
        }
        out.push_str(node);
        for (s, v) in mine {
            match s.prop {
                None if *v == Value::Text(String::new()) => {}
                None => out.push_str(&format!(" {}", v.kdl())),
                Some(k) => out.push_str(&format!(" {k}={}", v.kdl())),
            }
        }
        out.push('\n');
    }
    out
}

/// Every setting's value in `c`.
pub fn values(c: &Config) -> Vec<(&'static Setting, Value)> {
    SETTINGS.iter().map(|s| (s, (s.get)(c))).collect()
}

/// The template's part for the table: each node's comment and its line at
/// the defaults.
pub fn template_part() -> String {
    let defaults = values(&Config::default());
    let mut out = String::new();
    for (node, comment) in NODES {
        for line in comment.lines() {
            out.push_str(&format!("// {}\n", line.trim()));
        }
        let mine: Vec<(&Setting, Value)> = defaults.iter().filter(|(s, _)| s.node == *node).cloned().collect();
        out.push_str(&kdl(&mine));
        out.push('\n');
    }
    out
}

/// `13`, `1.3`, `0.05`: no trailing zeros.
fn num(n: f64) -> String {
    if n.fract() == 0. && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        // Through f32 first: values come from f32 fields and would otherwise
        // print as 1.2999999523162842.
        format!("{}", n as f32)
    }
}

/// A KDL string.
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_unique_and_named_after_their_node() {
        for (i, s) in SETTINGS.iter().enumerate() {
            assert!(SETTINGS[..i].iter().all(|t| t.key != s.key), "{} twice", s.key);
            let want = s.prop.map(|p| format!("{}.{p}", s.node)).unwrap_or_else(|| s.node.to_string());
            assert_eq!(s.key, want);
            assert!(is_node(s.node), "{} has no NODES comment", s.node);
        }
    }

    #[test]
    fn every_default_passes_its_own_check() {
        let c = Config::default();
        for s in SETTINGS {
            let v = (s.get)(&c);
            assert_eq!(s.check(v.clone()), Ok(v), "{}", s.key);
        }
    }

    #[test]
    fn kdl_round_trips() {
        let mut c = Config::default();
        find("terminal.on-exit").unwrap().apply(&mut c, text("keep")).unwrap();
        find("terminal.focus-new").unwrap().apply(&mut c, Value::Bool(false)).unwrap();
        find("font.line-height").unwrap().apply(&mut c, Value::Num(1.25)).unwrap();
        find("shell.cwd").unwrap().apply(&mut c, text("project")).unwrap();
        let changed: Vec<(&Setting, Value)> = values(&c).into_iter().filter(|(s, v)| *v != (s.get)(&Config::default())).collect();
        let text = kdl(&changed);
        assert_eq!(text, "font line-height=1.25\nterminal on-exit=\"keep\" focus-new=#false\nshell cwd=\"project\"\n");
        let (back, problems) = crate::parse(&text);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(back, c);
    }

    #[test]
    fn checks_say_what_is_wrong() {
        let s = find("terminal.on-exit").unwrap();
        assert_eq!(s.check(text("vanish")), Err("on-exit=\"vanish\" should be one of \"close\", \"keep\"".into()));
        assert_eq!(find("terminal.focus-new").unwrap().check(text("yes")), Err("focus-new wants #true or #false, got \"yes\"".into()));
        assert_eq!(find("font.size").unwrap().check(Value::Num(100.)), Err("size=100 is out of range (4–72)".into()));
        let mut c = Config::default();
        assert!(find("browser.size").unwrap().apply(&mut c, text("big")).is_err());
    }
}
