//! `~/.config/battleground/config.kdl`, read by the app, the daemon and `bgr`.
//!
//! Every setting is optional; a missing file means the defaults. Mistakes
//! never stop anything from starting: a bad value is reported (the app shows
//! it in the status bar, `bgr config check` prints it) and its default used.
//! `bgr config default` prints a commented starting point ([`TEMPLATE`]).

use std::path::PathBuf;

use kdl::{KdlDocument, KdlNode, KdlValue};

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub font: Font,
    /// Space between a terminal's edge and its text, in points.
    pub padding: f32,
    /// Lines of history each terminal keeps.
    pub scrollback: usize,
    /// Program for new terminals on this machine (default: `$SHELL`). Remote
    /// hosts always use their own `$SHELL`.
    pub shell: Option<String>,
    /// What ⌘K → Start agent runs, before the prompt.
    pub agent: Vec<String>,
    pub browser: Browser,
    /// Daemons to connect to besides this machine's (`BG_HOSTS` adds more).
    pub hosts: Vec<Host>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Font {
    pub family: String,
    pub size: f32,
    pub line_height: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Browser {
    /// Opened when "Open browser" is given no URL.
    pub home: String,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Host {
    pub name: String,
    /// Runs the daemon's `proxy` on that host, speaking the protocol on stdio.
    pub command: Vec<String>,
}

impl Host {
    /// `ssh <name> <daemon> proxy`.
    pub fn ssh(name: &str, daemon: &str) -> Host {
        Host { name: name.into(), command: ["ssh", name, daemon, "proxy"].map(String::from).to_vec() }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            font: Font { family: "Menlo".into(), size: 13.0, line_height: 1.3 },
            padding: 6.0,
            scrollback: 10_000,
            shell: None,
            agent: vec!["claude".into()],
            browser: Browser { home: "https://example.com".into(), cols: 120, rows: 38 },
            hosts: Vec::new(),
        }
    }
}

/// A commented config with every setting at its default.
pub const TEMPLATE: &str = r#"// Battleground config (KDL). Every line is optional.

// Terminal text. line-height is a multiple of the font size.
font "Menlo" size=13 line-height=1.3

terminal padding=6 scrollback=10000

// New terminals on this machine. Default: $SHELL.
// shell "/bin/zsh"

// What ⌘K → Start agent runs; the prompt goes after it. Claude gets
// Battleground's hooks added, and keeps these flags when it's resumed.
agent "claude"
// agent "claude" "--model" "opus"

// Open browser: the page when no URL is given, and the node's size.
browser home="https://example.com" size="120x38"

// Other machines. A bare name means `ssh NAME battleground-daemon proxy`.
// host "mini"
// host "nas" daemon="~/bin/battleground-daemon"
// host "box" command="ssh -p 2222 box battleground-daemon proxy"
"#;

/// `$BG_CONFIG`, else `$XDG_CONFIG_HOME/battleground/config.kdl`, else
/// `~/.config/battleground/config.kdl`.
pub fn path() -> PathBuf {
    if let Some(p) = std::env::var_os("BG_CONFIG") {
        return p.into();
    }
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| {
        std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/tmp".into()).join(".config")
    });
    base.join("battleground/config.kdl")
}

pub struct Loaded {
    pub config: Config,
    pub path: PathBuf,
    /// Problems found, each "line N: ..." (empty when all is well).
    pub problems: Vec<String>,
}

/// Read the config file. Never fails: problems come back with defaults.
pub fn load() -> Loaded {
    let path = path();
    let (config, problems) = match std::fs::read_to_string(&path) {
        Ok(text) => parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Config::default(), Vec::new()),
        Err(e) => (Config::default(), vec![format!("can't read it: {e}")]),
    };
    Loaded { config, path, problems }
}

/// Parse config text: the settings, and any problems.
pub fn parse(text: &str) -> (Config, Vec<String>) {
    let mut c = Config::default();
    let mut p = Problems { text, list: Vec::new() };
    let doc = match KdlDocument::parse(text) {
        Ok(d) => d,
        Err(e) => {
            for d in &e.diagnostics {
                let what = d.message.clone().unwrap_or_else(|| "syntax error".into());
                let help = d.help.as_ref().map(|h| format!(" ({h})")).unwrap_or_default();
                p.list.push(format!("line {}: {what}{help}", line_of(text, d.span.offset())));
            }
            if p.list.is_empty() {
                p.list.push(format!("{e}"));
            }
            return (c, p.list);
        }
    };
    for node in doc.nodes() {
        let name = node.name().value();
        match name {
            "font" => {
                if let Some(f) = p.arg_str(node, 0) {
                    c.font.family = f.into();
                }
                p.number(node, "size", 4.0, 72.0, &mut c.font.size);
                p.number(node, "line-height", 0.8, 3.0, &mut c.font.line_height);
                p.only(node, &["size", "line-height"], 1);
            }
            "terminal" => {
                p.number(node, "padding", 0.0, 64.0, &mut c.padding);
                let mut lines = c.scrollback as f32;
                p.number(node, "scrollback", 0.0, 1_000_000.0, &mut lines);
                c.scrollback = lines as usize;
                p.only(node, &["padding", "scrollback"], 0);
            }
            "shell" => {
                c.shell = p.arg_str(node, 0).map(String::from);
                p.only(node, &[], 1);
            }
            "agent" => {
                let argv: Vec<String> = node.entries().iter().filter(|e| e.name().is_none()).filter_map(|e| e.value().as_string()).map(String::from).collect();
                if argv.is_empty() {
                    p.at(node, "agent needs a command, e.g. agent \"claude\"".into());
                } else {
                    c.agent = argv;
                }
                p.only(node, &[], usize::MAX);
            }
            "browser" => {
                if let Some(h) = p.prop_str(node, "home") {
                    c.browser.home = h.into();
                }
                if let Some(s) = p.prop_str(node, "size") {
                    match s.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))) {
                        Some((cols, rows)) if cols >= 20 && rows >= 5 => (c.browser.cols, c.browser.rows) = (cols, rows),
                        _ => p.at(node, format!("browser size {s:?} should be COLSxROWS, e.g. \"120x38\"")),
                    }
                }
                p.only(node, &["home", "size"], 0);
            }
            "host" => {
                let Some(host) = p.arg_str(node, 0) else { continue };
                let host = host.to_string();
                let entry = match (p.prop_str(node, "command"), p.prop_str(node, "daemon")) {
                    (Some(cmd), _) => Host { name: host, command: cmd.split_whitespace().map(String::from).collect() },
                    (None, Some(daemon)) => Host::ssh(&host, daemon),
                    (None, None) => Host::ssh(&host, "battleground-daemon"),
                };
                if entry.name == "local" {
                    p.at(node, "\"local\" is this machine; pick another name".into());
                } else if c.hosts.iter().any(|h| h.name == entry.name) {
                    p.at(node, format!("host {:?} is listed twice", entry.name));
                } else {
                    c.hosts.push(entry);
                }
                p.only(node, &["command", "daemon"], 1);
            }
            other => p.at(node, format!("unknown setting {other:?}")),
        }
    }
    (c, p.list)
}

fn line_of(text: &str, offset: usize) -> usize {
    text[..offset.min(text.len())].matches('\n').count() + 1
}

struct Problems<'a> {
    text: &'a str,
    list: Vec<String>,
}

impl Problems<'_> {
    fn at(&mut self, node: &KdlNode, msg: String) {
        self.list.push(format!("line {}: {msg}", line_of(self.text, node.span().offset())));
    }

    fn arg_str<'n>(&mut self, node: &'n KdlNode, i: usize) -> Option<&'n str> {
        match node.get(i) {
            Some(v) => match v.as_string() {
                Some(s) => Some(s),
                None => {
                    self.at(node, format!("{} wants text, got {v}", node.name().value()));
                    None
                }
            },
            None => {
                self.at(node, format!("{} is missing its value", node.name().value()));
                None
            }
        }
    }

    fn prop_str<'n>(&mut self, node: &'n KdlNode, key: &str) -> Option<&'n str> {
        let v = node.get(key)?;
        let s = v.as_string();
        if s.is_none() {
            self.at(node, format!("{key} wants text, got {v}"));
        }
        s
    }

    fn number(&mut self, node: &KdlNode, key: &str, min: f32, max: f32, out: &mut f32) {
        let Some(v) = node.get(key) else { return };
        match as_f32(v) {
            Some(n) if (min..=max).contains(&n) => *out = n,
            Some(n) => self.at(node, format!("{key}={n} is out of range ({min}–{max})")),
            None => self.at(node, format!("{key} wants a number, got {v}")),
        }
    }

    /// Complain about properties not in `keys`, and more than `args` arguments.
    fn only(&mut self, node: &KdlNode, keys: &[&str], args: usize) {
        let mut n = 0;
        for e in node.entries() {
            match e.name() {
                Some(k) if !keys.contains(&k.value()) => {
                    let msg = format!("{} has no setting {:?}", node.name().value(), k.value());
                    self.at(node, msg);
                }
                Some(_) => {}
                None => n += 1,
            }
        }
        if n > args {
            self.at(node, format!("{} takes {} value{}", node.name().value(), args, if args == 1 { "" } else { "s" }));
        }
        if node.children().is_some() {
            self.at(node, format!("{} doesn't take a {{ }} block", node.name().value()));
        }
    }
}

fn as_f32(v: &KdlValue) -> Option<f32> {
    v.as_float().map(|f| f as f32).or_else(|| v.as_integer().map(|i| i as f32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_is_the_defaults() {
        let (c, problems) = parse(TEMPLATE);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(c, Config::default());
    }

    #[test]
    fn reads_settings() {
        let (c, problems) = parse(
            r#"
font "JetBrains Mono" size=14.5 line-height=1.2
terminal padding=4 scrollback=50000
shell "/opt/homebrew/bin/fish"
agent "claude" "--model" "opus"
browser home="http://localhost:3000" size="100x30"
host "mini"
host "nas" daemon="~/bin/battleground-daemon"
host "box" command="ssh -p 2222 box battleground-daemon proxy"
"#,
        );
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(c.font, Font { family: "JetBrains Mono".into(), size: 14.5, line_height: 1.2 });
        assert_eq!((c.padding, c.scrollback), (4.0, 50_000));
        assert_eq!(c.shell.as_deref(), Some("/opt/homebrew/bin/fish"));
        assert_eq!(c.agent, ["claude", "--model", "opus"]);
        assert_eq!((c.browser.home.as_str(), c.browser.cols, c.browser.rows), ("http://localhost:3000", 100, 30));
        assert_eq!(c.hosts[0].command, ["ssh", "mini", "battleground-daemon", "proxy"]);
        assert_eq!(c.hosts[1].command, ["ssh", "nas", "~/bin/battleground-daemon", "proxy"]);
        assert_eq!(c.hosts[2].command, ["ssh", "-p", "2222", "box", "battleground-daemon", "proxy"]);
    }

    #[test]
    fn mistakes_are_reported_and_defaulted() {
        let (c, problems) = parse("font \"Iosevka\" size=200 weight=3\nbrowser size=\"big\"\nfonts \"x\"\nhost \"mini\"\nhost \"mini\"\n");
        assert_eq!(c.font.family, "Iosevka");
        assert_eq!(c.font.size, 13.0);
        assert_eq!(c.hosts.len(), 1);
        assert_eq!(
            problems,
            [
                "line 1: size=200 is out of range (4–72)",
                "line 1: font has no setting \"weight\"",
                "line 2: browser size \"big\" should be COLSxROWS, e.g. \"120x38\"",
                "line 3: unknown setting \"fonts\"",
                "line 5: host \"mini\" is listed twice",
            ]
        );
        let (c, problems) = parse("font \"Menlo\" size=\n");
        assert_eq!(c, Config::default());
        assert!(problems[0].starts_with("line 1"), "{problems:?}");
    }
}
