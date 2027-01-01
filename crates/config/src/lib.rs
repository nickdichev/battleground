//! `~/.config/battleground/config.kdl`, read by the app, the daemon and `bgr`.
//!
//! Every setting is optional; a missing file means the defaults. Mistakes
//! never stop anything from starting: a bad value is reported (the app shows
//! it in the status bar, `bgr config check` prints it) and its default used.
//! `bgr config default` prints a commented starting point ([`template`]).

use std::path::PathBuf;

use kdl::{KdlDocument, KdlNode, KdlValue};

pub mod settings;
pub mod theme;

pub use settings::{SETTINGS, Setting, Value};
pub use theme::{ColorSet, Colors, Scheme};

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
    /// Programs that own nodes (`docs/design/sources.md`).
    pub sources: Vec<SourceEntry>,
    /// The color scheme shown by default (`theme "catppuccin-mocha"`); the
    /// one picked in the app (⌘K → Color scheme) wins over it.
    pub theme: Option<String>,
    /// User scheme files besides `themes/*.kdl` (`theme-file "…"`).
    pub theme_files: Vec<String>,
    /// `colors { accent "#…" }`: tokens changed on top of any scheme.
    pub colors: Vec<ColorSet>,
    /// Where a new shell starts (`shell cwd=`).
    pub shell_cwd: ShellCwd,
    /// What a terminal's pane does when its program ends (`terminal on-exit=`).
    pub on_exit: OnExit,
    /// A terminal started here takes the focus (`terminal focus-new=`).
    pub focus_new: bool,
    /// What dragging the empty canvas does (`canvas drag=`).
    pub drag: PointerDrag,
    /// Where ⌘-clicking a link in a terminal opens it (`browser links=`);
    /// ⌘⇧-click opens it in the other.
    pub links: LinkOpen,
    /// `project NAME dir=…`: each project's folder, for `shell cwd="project"`.
    pub projects: Vec<ProjectDir>,
    /// `managed-by dir=… file=…`: the repository that writes this file (Nix),
    /// so the app can start an agent there to copy in what was changed in
    /// the app.
    pub managed_by: Option<ManagedBy>,
}

/// A word-valued setting: its names, in order, the first the default.
macro_rules! choice {
    ($(#[$m:meta])* $name:ident { $($(#[$vm:meta])* $v:ident = $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
        pub enum $name { #[default] $($(#[$vm])* $v),+ }

        impl $name {
            pub const NAMES: &'static [&'static str] = &[$($s),+];

            pub fn name(self) -> &'static str {
                match self { $($name::$v => $s),+ }
            }

            pub fn from_name(s: &str) -> Option<Self> {
                match s { $($s => Some($name::$v),)+ _ => None }
            }
        }
    };
}

choice!(
    /// Where a new shell starts.
    ShellCwd {
        /// The home folder (another machine's shell: its own home).
        Home = "home",
        /// The focused terminal's folder, when it is on that machine.
        Focused = "focused",
        /// The project's `dir` (`project NAME dir=…`), else home.
        Project = "project",
    }
);

choice!(
    /// A terminal whose program ended.
    OnExit {
        /// Its pane closes, as ⌘W would.
        Close = "close",
        /// It stays, showing the last output.
        Keep = "keep",
    }
);

choice!(
    /// Dragging the empty canvas with the left button.
    PointerDrag {
        /// The magic wand; right-drag pans.
        Select = "select",
        /// Pans; right-drag is the wand.
        Pan = "pan",
    }
);

choice!(
    /// Where a link ⌘-clicked in a terminal opens.
    LinkOpen {
        /// The Mac's default browser.
        System = "system",
        /// A Battleground browser node (terminal-browser), through the
        /// terminal's machine when it is another one.
        Battleground = "battleground",
    }
);

/// `project "battleground" dir="~/Workspace/personal/battleground"`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectDir {
    pub name: String,
    /// As written (`~` not expanded).
    pub dir: String,
}

/// `managed-by dir="~/src/nix-config" file="modules/battleground.nix"`.
#[derive(Debug, Clone, PartialEq)]
pub struct ManagedBy {
    /// The repository's folder, as written.
    pub dir: String,
    /// The file there that writes config.kdl, if named.
    pub file: Option<String>,
}

/// `~` or `~/…` as `$HOME/…`.
pub fn expand_home(path: &str) -> String {
    match (path.strip_prefix('~'), std::env::var("HOME")) {
        (Some(rest), Ok(home)) if rest.is_empty() || rest.starts_with('/') => format!("{home}{rest}"),
        _ => path.to_string(),
    }
}

/// `source NAME url=… [token-env=…]` or `source NAME command=…`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SourceEntry {
    pub name: String,
    /// A Phoenix Channels websocket (`ws://…/websocket`).
    pub url: Option<String>,
    /// The environment variable holding the token (never the token itself).
    pub token_env: Option<String>,
    /// A program speaking the frames on stdio, split on whitespace.
    pub command: Vec<String>,
    /// The channel topic joined: `fleet` (the agent console's Fleet feed,
    /// the default), `queue` (agent-desk's decision queue) or `deploys`
    /// (deploy-control).
    pub topic: Option<String>,
    /// `token-in="header"`: send `token-env`'s token as `Authorization:
    /// Bearer` on the handshake rather than as `?token=` (`"query"`, the
    /// default). deploy-control refuses a credential in a URL.
    pub token_header: bool,
}

/// The topics a source may name with `topic=`.
pub const SOURCE_TOPICS: &[&str] = &["fleet", "queue", "deploys"];

impl SourceEntry {
    /// The channel topic joined (`topic=`, else `fleet`).
    pub fn topic(&self) -> &str {
        self.topic.as_deref().unwrap_or("fleet")
    }
}

/// Names that already mean something before a `:` in `bgr` arguments
/// (`role:worker`, `tag:x`, `card:3`, ...); no source can be called these.
pub const RESERVED_SOURCE_NAMES: &[&str] = &["role", "tag", "card", "self", "all", "local", "t"];

/// Why a source name can't be used, if it can't: 1-32 of `a-z 0-9 - _`,
/// starting with a letter, not reserved.
pub fn check_source_name(name: &str) -> Result<(), String> {
    let ok_chars = name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if name.is_empty() || name.len() > 32 || !ok_chars || !name.starts_with(|c: char| c.is_ascii_lowercase()) {
        return Err(format!("source name {name:?} should be 1-32 of a-z 0-9 - _, starting with a letter"));
    }
    if RESERVED_SOURCE_NAMES.contains(&name) {
        return Err(format!("source name {name:?} is reserved (it already means something in bgr addresses)"));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Font {
    pub family: String,
    pub size: f32,
    pub line_height: f32,
    /// Families tried, in order, for characters `family` doesn't have (Nerd
    /// Font icons, powerline symbols), before the system's own fallbacks.
    /// Families that aren't installed are skipped.
    pub fallbacks: Vec<String>,
}

/// Nerd Font families tried by default for the icons `ls`/prompt tools print.
pub const DEFAULT_FONT_FALLBACKS: &[&str] = &[
    "Symbols Nerd Font Mono",
    "FiraCode Nerd Font Mono",
    "JetBrainsMono Nerd Font Mono",
    "MesloLGS Nerd Font Mono",
    "Hack Nerd Font Mono",
];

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
    /// Empty for `transport=` entries, which only the herdr-core stack reads.
    pub command: Vec<String>,
    /// How the herdr-core stack (`crates/transport`) reaches this host. Set
    /// for `transport=` entries, and to plain `ssh` for a bare name or
    /// `daemon=` (the daemon path means nothing to herdr-core). `None` for
    /// `command=`: that command is used as it is.
    pub transport: Option<HostTransport>,
}

/// `host NAME transport=T key=value...`: a transport and its settings, every
/// value as text (`port=2222` is `"2222"`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HostTransport {
    pub name: String,
    pub options: Vec<(String, String)>,
}

impl HostTransport {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.options.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
}

/// Settings every transport takes: what to run on the far side.
pub const SERVICE_KEYS: &[&str] = &["service", "session"];

/// The built-in transports and the settings each takes besides
/// [`SERVICE_KEYS`] and `transport`. Any other name is an external
/// `battleground-net-NAME`, which may take any settings.
pub const BUILTIN_TRANSPORTS: &[(&str, &[&str])] = &[("local", &[]), ("ssh", &["target", "port"]), ("iroh", &["id"])];

impl Host {
    /// `ssh <name> <daemon> proxy`.
    pub fn ssh(name: &str, daemon: &str) -> Host {
        Host {
            name: name.into(),
            command: ["ssh", name, daemon, "proxy"].map(String::from).to_vec(),
            transport: Some(HostTransport { name: "ssh".into(), options: Vec::new() }),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            font: Font {
                family: "Menlo".into(),
                size: 13.0,
                line_height: 1.3,
                fallbacks: DEFAULT_FONT_FALLBACKS.iter().map(|f| f.to_string()).collect(),
            },
            padding: 6.0,
            scrollback: 10_000,
            shell: None,
            agent: vec!["claude".into()],
            browser: Browser { home: "https://example.com".into(), cols: 120, rows: 38 },
            hosts: Vec::new(),
            sources: Vec::new(),
            theme: None,
            theme_files: Vec::new(),
            colors: Vec::new(),
            shell_cwd: ShellCwd::default(),
            on_exit: OnExit::default(),
            focus_new: true,
            drag: PointerDrag::default(),
            links: LinkOpen::default(),
            projects: Vec::new(),
            managed_by: None,
        }
    }
}

/// A commented config with every setting at its default.
pub fn template() -> String {
    format!("{TEMPLATE_HEAD}{}{TEMPLATE_TAIL}", settings::template_part())
}

const TEMPLATE_HEAD: &str = "// Battleground config (KDL). Every line is optional.\n\
// Settings (⌘,) shows each setting; one changed there is kept on this\n\
// computer, on top of this file, until it is reset.\n\n";

const TEMPLATE_TAIL: &str = r##"// What ⌘K → Start agent runs; the prompt goes after it. Claude gets
// Battleground's hooks added, and keeps these flags when it's resumed.
agent "claude"
// agent "claude" "--model" "opus"

// Projects' folders, for shell cwd="project" (shells on this machine).
// project "battleground" dir="~/Workspace/personal/battleground"

// The repository that writes this file, if a tool like Nix does. Settings
// then offers to start an agent there to copy in what you changed in the app.
// managed-by dir="~/src/nix-config" file="modules/battleground.nix"

// Other machines. A bare name means `ssh NAME battleground-daemon proxy`.
// host "mini"
// host "nas" daemon="~/bin/battleground-daemon"
// host "box" command="ssh -p 2222 box battleground-daemon proxy"
// For herdr-core (not used by the app yet): a transport and what to run there.
// host "box" transport="ssh" target="me@box" port=2222 service="hc connect"
// host "mini" transport="iroh" id="<battleground-link id>"
// host "lab" transport="tailscale" machine="lab"   // runs battleground-net-tailscale

// Sources: programs that own nodes (docs/design/sources.md). The agent
// console's Fleet feed, with its token read from an environment variable:
// source "portal" url="ws://127.0.0.1:4000/fleet/socket/websocket" token-env="BG_PORTAL_TOKEN"
// A program speaking the same frames on stdio:
// source "fake" command="bg-fake-fleet --stdio --play"
// agent-desk's decision queue (topic "queue"). No token: through Tailscale
// Serve the app is you, and answers; with a token it is that agent.
// source "desk" url="wss://<agent-desk host>/desk/socket/websocket" topic="queue"
// deploy-control's deploys (topic "deploys"). No token: you, through
// Tailscale Serve; an agent key goes in a header (token-in="header").
// source "deploy" url="wss://<deploy-control host>/deploy/socket/websocket" topic="deploys"

// Colors. Built-in schemes: battleground-dark (the default), catppuccin-mocha,
// catppuccin-latte, tokyo-night, gruvbox-dark. ⌘K → Color scheme… (or
// Settings → Appearance) picks one live and remembers it on this computer;
// that choice wins over this line.
// theme "catppuccin-mocha"
// Your own schemes: any themes/*.kdl beside this file, or a file named here.
// A scheme is one line per color (accent "#89b4fa"), may start from another
// (base "catppuccin-latte") and is named by its file or name "…".
// Every color is listed in docs/design/themes.md.
// theme-file "~/.config/battleground/themes/mine.kdl"
// Colors changed on top of whichever scheme is shown:
// colors {
//     accent "#89b4fa"
//     ansi-1 "#f38ba8"
//     workspaces "#cba6f7" "#a6e3a1" "#fab387"
// }
"##;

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
    /// The color schemes to choose from: built-ins, then the user's.
    pub schemes: Vec<Scheme>,
}

/// Read the config file and the user's color schemes. Never fails: problems
/// come back with defaults.
pub fn load() -> Loaded {
    let path = path();
    let (mut config, mut problems) = match std::fs::read_to_string(&path) {
        Ok(text) => parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Config::default(), Vec::new()),
        Err(e) => (Config::default(), vec![format!("can't read it: {e}")]),
    };
    let (schemes, more) = theme::catalog(&config.theme_files, &path);
    problems.extend(more);
    if let Some(t) = &config.theme
        && !schemes.iter().any(|s| &s.name == t)
    {
        let names: Vec<&str> = schemes.iter().map(|s| s.name.as_str()).collect();
        problems.push(format!("theme {t:?} isn't a scheme (have: {}); using {}", names.join(", "), theme::DEFAULT_SCHEME));
        config.theme = None;
    }
    Loaded { config, path, problems, schemes }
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
            name if settings::is_node(name) => settings::read_node(node, &mut c, &mut p),
            "agent" => {
                let argv: Vec<String> = node.entries().iter().filter(|e| e.name().is_none()).filter_map(|e| e.value().as_string()).map(String::from).collect();
                if argv.is_empty() {
                    p.at(node, "agent needs a command, e.g. agent \"claude\"".into());
                } else {
                    c.agent = argv;
                }
                p.only(node, &[], usize::MAX);
            }
            "project" => {
                let Some(pname) = p.arg_str(node, 0) else { continue };
                let pname = pname.to_string();
                let dir = p.prop_str(node, "dir").map(String::from);
                p.only(node, &["dir"], 1);
                match dir {
                    None => p.at(node, format!("project {pname:?} needs dir=\"…\"")),
                    Some(_) if c.projects.iter().any(|q| q.name == pname) => p.at(node, format!("project {pname:?} is listed twice")),
                    Some(dir) => c.projects.push(ProjectDir { name: pname, dir }),
                }
            }
            "managed-by" => {
                let dir = p.prop_str(node, "dir").map(String::from);
                let file = p.prop_str(node, "file").map(String::from);
                p.only(node, &["dir", "file"], 0);
                match dir {
                    Some(dir) => c.managed_by = Some(ManagedBy { dir, file }),
                    None => p.at(node, "managed-by needs dir=\"…\" (the repository that writes this file)".into()),
                }
            }
            "host" => {
                let Some(host) = p.arg_str(node, 0) else { continue };
                let host = host.to_string();
                // `transport=5`: reported by prop_str; not an ssh host with its settings unchecked.
                if node.get("transport").is_some_and(|v| v.as_string().is_none()) {
                    let _ = p.prop_str(node, "transport");
                    continue;
                }
                let entry = match (p.prop_str(node, "transport"), p.prop_str(node, "command"), p.prop_str(node, "daemon")) {
                    (Some(t), cmd, daemon) => {
                        if cmd.is_some() || daemon.is_some() {
                            p.at(node, "host takes transport= or command=/daemon=, not both".into());
                        }
                        let t = t.to_string();
                        Host { name: host, command: Vec::new(), transport: Some(p.transport(node, t)) }
                    }
                    (None, Some(cmd), _) => {
                        Host { name: host, command: cmd.split_whitespace().map(String::from).collect(), transport: None }
                    }
                    (None, None, Some(daemon)) => Host::ssh(&host, daemon),
                    (None, None, None) => Host::ssh(&host, "battleground-daemon"),
                };
                if entry.name == "local" {
                    p.at(node, "\"local\" is this machine; pick another name".into());
                } else if c.hosts.iter().any(|h| h.name == entry.name) {
                    p.at(node, format!("host {:?} is listed twice", entry.name));
                } else {
                    c.hosts.push(entry);
                }
                if node.get("transport").is_none() {
                    p.only(node, &["command", "daemon"], 1);
                }
            }
            "source" => {
                let Some(name) = p.arg_str(node, 0) else { continue };
                let name = name.to_string();
                let url = p.prop_str(node, "url").map(String::from);
                let token_env = p.prop_str(node, "token-env").map(String::from);
                let command: Vec<String> = p.prop_str(node, "command").map(|c| c.split_whitespace().map(String::from).collect()).unwrap_or_default();
                let topic = p.prop_str(node, "topic").map(String::from);
                let token_in = p.prop_str(node, "token-in").map(String::from);
                let token_header = token_in.as_deref() == Some("header");
                p.only(node, &["url", "token-env", "command", "topic", "token-in"], 1);
                if let Err(e) = check_source_name(&name) {
                    p.at(node, e);
                    continue;
                }
                let problem = match (&url, command.is_empty()) {
                    (Some(_), false) => Some("source takes url= or command=, not both"),
                    (None, true) => Some("source needs url=\"ws://…\" or command=\"…\""),
                    (None, false) if token_env.is_some() => Some("token-env= goes with url="),
                    _ if token_in.as_deref().is_some_and(|t| t != "header" && t != "query") => Some("token-in= is \"query\" (the default) or \"header\""),
                    _ if token_in.is_some() && token_env.is_none() => Some("token-in= goes with token-env="),
                    (Some(u), true) if !u.starts_with("ws://") && !u.starts_with("wss://") => Some("url= should start with ws:// (or wss://)"),
                    _ if topic.as_deref().is_some_and(|t| !SOURCE_TOPICS.contains(&t)) => Some("topic= is \"fleet\" (the default), \"queue\" (agent-desk) or \"deploys\" (deploy-control)"),
                    _ => None,
                };
                if let Some(msg) = problem {
                    p.at(node, msg.into());
                } else if c.sources.iter().any(|s| s.name == name) {
                    p.at(node, format!("source {name:?} is listed twice"));
                } else {
                    c.sources.push(SourceEntry { name, url, token_env, command, topic, token_header });
                }
            }
            "theme" => {
                c.theme = p.arg_str(node, 0).map(String::from);
                p.only(node, &[], 1);
            }
            "theme-file" => {
                if let Some(f) = p.arg_str(node, 0) {
                    c.theme_files.push(f.into());
                }
                p.only(node, &[], 1);
            }
            "colors" => {
                if node.entries().iter().next().is_some() {
                    p.at(node, "colors takes a { } block of colors, e.g. colors { accent \"#89b4fa\"; }".into());
                }
                match node.children() {
                    Some(kids) => {
                        let sets = theme::read_sets(kids.nodes(), &mut p);
                        c.colors.extend(sets);
                    }
                    None => p.at(node, "colors takes a { } block of colors, e.g. colors { accent \"#89b4fa\"; }".into()),
                }
            }
            other => p.at(node, format!("unknown setting {other:?}")),
        }
    }
    (c, p.list)
}

fn line_of(text: &str, offset: usize) -> usize {
    text[..offset.min(text.len())].matches('\n').count() + 1
}

pub(crate) struct Problems<'a> {
    text: &'a str,
    list: Vec<String>,
}

impl Problems<'_> {
    pub(crate) fn at(&mut self, node: &KdlNode, msg: String) {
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

    /// A `transport=` host's settings. Built-in transports get their keys
    /// checked; an external one gets every key passed on.
    fn transport(&mut self, node: &KdlNode, name: String) -> HostTransport {
        let builtin = BUILTIN_TRANSPORTS.iter().find(|(n, _)| *n == name).map(|(_, keys)| *keys);
        if name.is_empty() || name == "command" || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            self.at(node, format!("transport {name:?} isn't a transport name (for a command, use command=)"));
        }
        let mut options = Vec::new();
        let mut positional = 0;
        for e in node.entries() {
            let Some(key) = e.name().map(|k| k.value()) else {
                positional += 1;
                continue;
            };
            if ["transport", "command", "daemon"].contains(&key) {
                continue;
            }
            if name == "iroh" && SERVICE_KEYS.contains(&key) {
                self.at(node, format!("transport \"iroh\" can't choose what runs on the far side yet (drop {key}=)"));
                continue;
            }
            if let Some(keys) = builtin
                && !keys.contains(&key)
                && !SERVICE_KEYS.contains(&key)
            {
                self.at(node, format!("transport {name:?} has no setting {key:?}"));
                continue;
            }
            let v = e.value();
            let value = match (v.as_string(), v.as_integer()) {
                (Some(s), _) => s.to_string(),
                (None, Some(i)) => i.to_string(),
                _ => {
                    self.at(node, format!("{key} wants text or a whole number, got {v}"));
                    continue;
                }
            };
            options.push((key.to_string(), value));
        }
        if name == "iroh" && !options.iter().any(|(k, _)| k == "id") {
            self.at(node, "transport \"iroh\" needs id= (the remote's `battleground-link id`)".into());
        }
        if positional > 1 {
            self.at(node, "host takes 1 value".into());
        }
        if node.children().is_some() {
            self.at(node, "host doesn't take a { } block".into());
        }
        HostTransport { name, options }
    }

    /// Complain about properties not in `keys`, and more than `args` arguments.
    pub(crate) fn only(&mut self, node: &KdlNode, keys: &[&str], args: usize) {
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

pub(crate) fn as_f32(v: &KdlValue) -> Option<f32> {
    v.as_float().map(|f| f as f32).or_else(|| v.as_integer().map(|i| i as f32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_is_the_defaults() {
        let (c, problems) = parse(&template());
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
        assert_eq!(c.font.family, "JetBrains Mono");
        assert_eq!((c.font.size, c.font.line_height), (14.5, 1.2));
        assert_eq!(c.font.fallbacks, Config::default().font.fallbacks);
        assert_eq!((c.padding, c.scrollback), (4.0, 50_000));
        assert_eq!(c.shell.as_deref(), Some("/opt/homebrew/bin/fish"));
        assert_eq!(c.agent, ["claude", "--model", "opus"]);
        assert_eq!((c.browser.home.as_str(), c.browser.cols, c.browser.rows), ("http://localhost:3000", 100, 30));
        assert_eq!(c.hosts[0].command, ["ssh", "mini", "battleground-daemon", "proxy"]);
        assert_eq!(c.hosts[1].command, ["ssh", "nas", "~/bin/battleground-daemon", "proxy"]);
        assert_eq!(c.hosts[2].command, ["ssh", "-p", "2222", "box", "battleground-daemon", "proxy"]);
    }

    #[test]
    fn font_fallbacks() {
        let (c, problems) = parse("font \"Menlo\" fallbacks=\" Symbols Nerd Font Mono, Apple Color Emoji ,\"\n");
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(c.font.fallbacks, ["Symbols Nerd Font Mono", "Apple Color Emoji"]);
        // Empty: only the system's fallbacks.
        let (c, _) = parse("font \"Menlo\" fallbacks=\"\"\n");
        assert!(c.font.fallbacks.is_empty());
        let (c, problems) = parse("font \"Menlo\" fallbacks=3\n");
        assert_eq!(c.font.fallbacks, Config::default().font.fallbacks);
        assert_eq!(problems, ["line 1: fallbacks wants text, got 3"]);
    }

    #[test]
    fn theme_and_colors() {
        let (c, problems) = parse(
            "theme \"catppuccin-mocha\"\ntheme-file \"~/themes/mine.kdl\"\ncolors {\n    accent \"#89b4fa\"\n    ansi-1 \"#f38ba8\"\n    workspaces \"#111\" \"#222222\"\n}\n",
        );
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(c.theme.as_deref(), Some("catppuccin-mocha"));
        assert_eq!(c.theme_files, ["~/themes/mine.kdl"]);
        assert_eq!(
            c.colors,
            [
                ColorSet { key: "accent".into(), values: vec![0x89b4fa] },
                ColorSet { key: "ansi-1".into(), values: vec![0xf38ba8] },
                ColorSet { key: "workspaces".into(), values: vec![0x111111, 0x222222] },
            ]
        );
        // Overrides go on top of the scheme.
        let defs = theme::builtin_defs();
        let mut colors = theme::resolve(&defs, "catppuccin-latte").unwrap();
        colors.apply(&c.colors);
        assert_eq!((colors.accent, colors.ansi[1], colors.bg), (0x89b4fa, 0xf38ba8, 0xe6e9ef));
        assert_eq!(colors.workspaces, [0x111111, 0x222222]);
    }

    #[test]
    fn color_mistakes_are_reported_and_skipped() {
        let (c, problems) = parse("theme 3\ncolors {\n    accent \"blue\"\n    acent \"#89b4fa\"\n    ok \"#a6e3a1\"\n}\ncolors \"x\"\n");
        assert_eq!(c.theme, None);
        assert_eq!(c.colors, [ColorSet { key: "ok".into(), values: vec![0xa6e3a1] }]);
        assert_eq!(
            problems,
            [
                "line 1: theme wants text, got 3",
                "line 3: accent: \"blue\" isn't a color (\"#rrggbb\")",
                "line 4: unknown color \"acent\"",
                "line 7: colors takes a { } block of colors, e.g. colors { accent \"#89b4fa\"; }",
                "line 7: colors takes a { } block of colors, e.g. colors { accent \"#89b4fa\"; }",
            ]
        );
    }

    #[test]
    fn transport_hosts() {
        let (c, problems) = parse(
            r#"
host "box" transport="ssh" target="me@box" port=2222 service="~/bin/hc connect" session="bg"
host "mini" transport="iroh" id="abc123"
host "lab" transport="tailscale" machine="lab" fast=1
host "scratch" transport="local" session="scratch"
host "dev" command="fly ssh console -C 'hc connect'"
"#,
        );
        assert!(problems.is_empty(), "{problems:?}");
        let t = |i: usize| c.hosts[i].transport.clone().unwrap();
        assert!(c.hosts[0].command.is_empty());
        assert_eq!(t(0).name, "ssh");
        assert_eq!(t(0).options, [("target", "me@box"), ("port", "2222"), ("service", "~/bin/hc connect"), ("session", "bg")].map(|(k, v)| (k.to_string(), v.to_string())));
        assert_eq!((t(1).name.as_str(), t(1).get("id")), ("iroh", Some("abc123")));
        assert_eq!((t(2).name.as_str(), t(2).get("machine"), t(2).get("fast")), ("tailscale", Some("lab"), Some("1")));
        assert_eq!((t(3).name.as_str(), t(3).get("session")), ("local", Some("scratch")));
        assert_eq!(c.hosts[4].transport, None);
        // Split on whitespace, quotes and all, as before (so a quoted argument needs a wrapper script).
        assert_eq!(c.hosts[4].command, ["fly", "ssh", "console", "-C", "'hc", "connect'"]);

        let (_, problems) = parse(
            "host \"a\" transport=\"ssh\" id=\"x\"\nhost \"b\" transport=\"iroh\"\nhost \"c\" transport=\"ssh\" command=\"ssh c\"\nhost \"d\" transport=\"command\"\nhost \"e\" transport=\"iroh\" id=\"x\" session=\"s\"\nhost \"f\" transport=5 bogus=1\n",
        );
        assert_eq!(
            problems,
            [
                "line 1: transport \"ssh\" has no setting \"id\"",
                "line 2: transport \"iroh\" needs id= (the remote's `battleground-link id`)",
                "line 3: host takes transport= or command=/daemon=, not both",
                "line 4: transport \"command\" isn't a transport name (for a command, use command=)",
                "line 5: transport \"iroh\" can't choose what runs on the far side yet (drop session=)",
                "line 6: transport wants text, got 5",
            ]
        );
    }

    #[test]
    fn sources() {
        let (c, problems) = parse(
            r#"
source "portal" url="ws://127.0.0.1:4000/fleet/socket/websocket" token-env="BG_PORTAL_TOKEN"
source "fake" command="bg-fake-fleet --stdio --play"
source "desk" url="wss://desk.example/desk/socket/websocket" topic="queue"
source "deploy" url="wss://deploy.example/deploy/socket/websocket" topic="deploys" token-env="DC_KEY" token-in="header"
"#,
        );
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(c.sources[0], SourceEntry { name: "portal".into(), url: Some("ws://127.0.0.1:4000/fleet/socket/websocket".into()), token_env: Some("BG_PORTAL_TOKEN".into()), command: Vec::new(), topic: None, token_header: false });
        assert_eq!(c.sources[1].command, ["bg-fake-fleet", "--stdio", "--play"]);
        assert_eq!((c.sources[0].topic(), c.sources[2].topic(), c.sources[3].topic()), ("fleet", "queue", "deploys"));
        assert!(c.sources[3].token_header);
        let (c, problems) = parse(
            "source \"role\" url=\"ws://x\"\nsource \"a\" url=\"ws://x\" command=\"y\"\nsource \"b\"\nsource \"c\" command=\"y\" token-env=\"T\"\nsource \"d\" url=\"http://x\"\nsource \"e\" url=\"ws://x\" bogus=1\nsource \"e\" url=\"ws://y\"\nsource \"f\" url=\"ws://x\" topic=\"items\"\nsource \"g\" url=\"ws://x\" token-in=\"header\"\nsource \"h\" url=\"ws://x\" token-env=\"T\" token-in=\"body\"\n",
        );
        assert_eq!(c.sources.len(), 1);
        assert_eq!(
            problems,
            [
                "line 1: source name \"role\" is reserved (it already means something in bgr addresses)",
                "line 2: source takes url= or command=, not both",
                "line 3: source needs url=\"ws://…\" or command=\"…\"",
                "line 4: token-env= goes with url=",
                "line 5: url= should start with ws:// (or wss://)",
                "line 6: source has no setting \"bogus\"",
                "line 7: source \"e\" is listed twice",
                "line 8: topic= is \"fleet\" (the default), \"queue\" (agent-desk) or \"deploys\" (deploy-control)",
                "line 9: token-in= goes with token-env=",
                "line 10: token-in= is \"query\" (the default) or \"header\"",
            ]
        );
    }

    #[test]
    fn new_behaviour_settings_projects_and_managed_by() {
        let (c, problems) = parse(
            r#"
terminal on-exit="keep" focus-new=#false
shell cwd="project"
canvas drag="pan"
project "battleground" dir="~/Workspace/personal/battleground"
managed-by dir="~/src/nix-config" file="modules/battleground.nix"
"#,
        );
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!((c.on_exit, c.focus_new, c.shell_cwd, c.drag), (OnExit::Keep, false, ShellCwd::Project, PointerDrag::Pan));
        assert_eq!(c.links, LinkOpen::System);
        let (l, problems) = parse("browser links=\"battleground\"\n");
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(l.links, LinkOpen::Battleground);
        assert_eq!(c.projects, [ProjectDir { name: "battleground".into(), dir: "~/Workspace/personal/battleground".into() }]);
        assert_eq!(c.managed_by, Some(ManagedBy { dir: "~/src/nix-config".into(), file: Some("modules/battleground.nix".into()) }));
        let (c, problems) = parse("shell cwd=\"there\"\nproject \"a\"\nproject \"b\" dir=\"/b\"\nproject \"b\" dir=\"/c\"\nmanaged-by file=\"x\"\nterminal focus-new=\"yes\"\n");
        assert_eq!((c.shell_cwd, c.projects.len(), c.managed_by.is_none(), c.focus_new), (ShellCwd::Home, 1, true, true));
        assert_eq!(
            problems,
            [
                "line 1: cwd=\"there\" should be one of \"home\", \"focused\", \"project\"",
                "line 2: project \"a\" needs dir=\"…\"",
                "line 4: project \"b\" is listed twice",
                "line 5: managed-by needs dir=\"…\" (the repository that writes this file)",
                "line 6: focus-new wants #true or #false, got yes",
            ]
        );
    }

    #[test]
    fn old_hosts_keep_their_command_and_gain_ssh() {
        let (c, _) = parse("host \"mini\"\nhost \"nas\" daemon=\"~/bin/battleground-daemon\"\n");
        let ssh = Some(HostTransport { name: "ssh".into(), options: Vec::new() });
        assert_eq!(c.hosts[0], Host { name: "mini".into(), command: ["ssh", "mini", "battleground-daemon", "proxy"].map(String::from).to_vec(), transport: ssh.clone() });
        assert_eq!(c.hosts[1].transport, ssh);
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
