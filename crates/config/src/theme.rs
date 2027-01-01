//! Color schemes: every color the app draws, by name (`docs/design/themes.md`).
//!
//! A scheme is KDL, one node per token: `accent "#9aa8e0"`. The built-ins
//! are files in `crates/config/themes/`; users add their own in
//! `~/.config/battleground/themes/*.kdl` or name one with `theme-file`. A
//! scheme may say `base "catppuccin-latte"` to start from another and change
//! a few tokens; tokens it leaves out come from its base (by default
//! `battleground-dark`). The config's `colors { }` block takes the same
//! nodes and applies them on top of whichever scheme is shown.
//!
//! Plain `0xRRGGBB` values: no gpui here; the app turns them into colors.

use std::path::{Path, PathBuf};

use kdl::{KdlDocument, KdlNode};

use crate::{Problems, line_of};

/// The scheme shown when nothing else is chosen.
pub const DEFAULT_SCHEME: &str = "battleground-dark";

/// The built-in schemes: (name, KDL).
pub const BUILTIN: &[(&str, &str)] = &[
    ("battleground-dark", include_str!("../themes/battleground-dark.kdl")),
    ("catppuccin-mocha", include_str!("../themes/catppuccin-mocha.kdl")),
    ("catppuccin-latte", include_str!("../themes/catppuccin-latte.kdl")),
    ("tokyo-night", include_str!("../themes/tokyo-night.kdl")),
    ("gruvbox-dark", include_str!("../themes/gruvbox-dark.kdl")),
];

macro_rules! tokens {
    ($( $(#[doc = $doc:literal])* $field:ident = $key:literal, )*) => {
        /// Every color of a scheme.
        #[derive(Debug, Clone, PartialEq, Default)]
        pub struct Colors {
            $( $(#[doc = $doc])* pub $field: u32, )*
            /// New workspaces take these in turn (`workspaces "#.." "#.." ...`).
            pub workspaces: Vec<u32>,
            /// Roles other than orchestrator, worker and reviewer, picked by
            /// the role's name (`role-other "#.." ...`).
            pub role_other: Vec<u32>,
            /// The terminal's 16 colors (`ansi-0` ... `ansi-15`): black, red,
            /// green, yellow, blue, magenta, cyan, white, then the bright ones.
            pub ansi: [u32; 16],
        }

        /// Single-color tokens: (key, what it colors).
        pub const TOKENS: &[(&str, &str)] = &[ $( ($key, concat!($($doc),*)), )* ];

        impl Colors {
            fn scalar(&mut self, key: &str) -> Option<&mut u32> {
                match key {
                    $( $key => Some(&mut self.$field), )*
                    _ => None,
                }
            }
        }
    };
}

tokens! {
    /// The canvas behind everything.
    bg = "bg",
    /// Panels over the canvas: sidebar, status bar, menus, palette, Settings.
    panel = "panel",
    /// Node bodies and headers, chips, inputs.
    surface = "surface",
    /// A row under the pointer or picked; a pressed button.
    surface_hi = "surface-hi",
    /// Hairlines: node edges, panel edges, separators.
    border = "border",
    /// A focused node's edge.
    border_hi = "border-hi",
    /// The dot grid on the canvas.
    grid = "grid",
    /// Body text.
    text = "text",
    /// Secondary text: details, inactive labels.
    text_dim = "text-dim",
    /// Section labels, hints, counts, idle buttons.
    text_faint = "text-faint",
    /// Text on a filled colored chip (needs you, key chips).
    on_color = "on-color",
    /// The one accent: selection, the palette's keys, focus.
    accent = "accent",
    /// Working, connected, passed.
    ok = "ok",
    /// Waiting, warnings, timeouts.
    warn = "warn",
    /// Needs you, errors, down, failed.
    err = "err",
    /// Done, running fleet work.
    info = "info",
    /// Note cards.
    card_yellow = "card-yellow",
    /// Todo cards.
    card_blue = "card-blue",
    /// Blocked cards.
    card_red = "card-red",
    /// Done cards.
    card_green = "card-green",
    /// The orchestrator role's chip and links.
    role_orchestrator = "role-orchestrator",
    /// The worker role.
    role_worker = "role-worker",
    /// The reviewer role.
    role_reviewer = "role-reviewer",
    /// Terminal text with no color of its own.
    foreground = "foreground",
    /// Terminal background (also a fleet run's trace).
    background = "background",
    /// The terminal's cursor.
    cursor = "cursor",
    /// Selected terminal text's background.
    selection_bg = "selection-bg",
    /// Selected terminal text.
    selection_fg = "selection-fg",
}

/// List tokens: (key, what it colors).
pub const LIST_TOKENS: &[(&str, &str)] = &[("workspaces", "New workspaces' colors, taken in turn."), ("role-other", "Other roles' colors, picked by the role's name.")];

/// One token set: `accent "#89b4fa"`, or a list for `workspaces`.
#[derive(Debug, Clone, PartialEq)]
pub struct ColorSet {
    pub key: String,
    pub values: Vec<u32>,
}

impl Colors {
    /// Set a token; `Err` says why it can't be.
    pub fn set(&mut self, key: &str, values: &[u32]) -> Result<(), String> {
        let one = |v: &[u32]| match v {
            [x] => Ok(*x),
            _ => Err(format!("{key} takes one color")),
        };
        if let Some(slot) = self.scalar(key) {
            *slot = one(values)?;
        } else if let Some(i) = ansi_index(key) {
            self.ansi[i] = one(values)?;
        } else if key == "workspaces" || key == "role-other" {
            if values.is_empty() {
                return Err(format!("{key} takes one or more colors"));
            }
            let list = if key == "workspaces" { &mut self.workspaces } else { &mut self.role_other };
            *list = values.to_vec();
        } else {
            return Err(format!("unknown color {key:?}"));
        }
        Ok(())
    }

    pub fn apply(&mut self, sets: &[ColorSet]) {
        for s in sets {
            let _ = self.set(&s.key, &s.values);
        }
    }

    /// The canvas is light (dark text): its perceived luminance is over half.
    pub fn is_light(&self) -> bool {
        let (r, g, b) = ((self.bg >> 16) & 0xff, (self.bg >> 8) & 0xff, self.bg & 0xff);
        (0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32) / 255. > 0.5
    }
}

/// `ansi-0` ... `ansi-15`.
fn ansi_index(key: &str) -> Option<usize> {
    let n = key.strip_prefix("ansi-")?;
    let canonical = n == "0" || (!n.starts_with('0') && n.chars().all(|c| c.is_ascii_digit()));
    n.parse::<usize>().ok().filter(|&i| canonical && i < 16)
}

/// Every key a scheme can set, lists and `ansi-N` included.
pub fn all_keys() -> Vec<String> {
    let mut keys: Vec<String> = TOKENS.iter().chain(LIST_TOKENS).map(|(k, _)| k.to_string()).collect();
    keys.extend((0..16).map(|i| format!("ansi-{i}")));
    keys
}

/// `#rrggbb` or `#rgb`.
pub fn parse_hex(s: &str) -> Option<u32> {
    let h = s.strip_prefix('#')?;
    if !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    match h.len() {
        6 => u32::from_str_radix(h, 16).ok(),
        3 => {
            let v = u32::from_str_radix(h, 16).ok()?;
            let (r, g, b) = ((v >> 8) & 0xf, (v >> 4) & 0xf, v & 0xf);
            Some(((r * 17) << 16) | ((g * 17) << 8) | (b * 17))
        }
        _ => None,
    }
}

/// A scheme as written: its name, what it starts from and what it sets.
#[derive(Debug, Clone, PartialEq)]
pub struct SchemeDef {
    pub name: String,
    pub base: Option<String>,
    pub sets: Vec<ColorSet>,
    /// The file it came from (`None`: built in).
    pub path: Option<PathBuf>,
}

/// A scheme with every token resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct Scheme {
    pub name: String,
    pub colors: Colors,
    pub path: Option<PathBuf>,
}

/// Color nodes (`accent "#…"`), checked: unknown keys, bad colors and wrong
/// counts are problems and skipped.
pub(crate) fn read_sets<'a>(nodes: impl IntoIterator<Item = &'a KdlNode>, p: &mut Problems) -> Vec<ColorSet> {
    let mut out = Vec::new();
    for node in nodes {
        let key = node.name().value();
        let mut values = Vec::new();
        let mut bad = false;
        for e in node.entries() {
            if let Some(k) = e.name() {
                p.at(node, format!("{key} has no setting {:?}", k.value()));
                bad = true;
                continue;
            }
            match e.value().as_string().and_then(parse_hex) {
                Some(v) => values.push(v),
                None => {
                    let v = e.value().as_string().map(|s| format!("{s:?}")).unwrap_or_else(|| e.value().to_string());
                    p.at(node, format!("{key}: {v} isn't a color (\"#rrggbb\")"));
                    bad = true;
                }
            }
        }
        if node.children().is_some() {
            p.at(node, format!("{key} doesn't take a {{ }} block"));
            bad = true;
        }
        if bad {
            continue;
        }
        match Colors::default().set(key, &values) {
            Ok(()) => out.push(ColorSet { key: key.to_string(), values }),
            Err(e) => p.at(node, e),
        }
    }
    out
}

/// A scheme file. `name` defaults to `fallback_name` (the file's stem).
pub fn parse_scheme(text: &str, fallback_name: &str) -> (SchemeDef, Vec<String>) {
    let mut p = Problems { text, list: Vec::new() };
    let mut def = SchemeDef { name: fallback_name.to_string(), base: None, sets: Vec::new(), path: None };
    let doc = match KdlDocument::parse(text) {
        Ok(d) => d,
        Err(e) => {
            let list = e
                .diagnostics
                .iter()
                .map(|d| format!("line {}: {}", line_of(text, d.span.offset()), d.message.clone().unwrap_or_else(|| "syntax error".into())))
                .collect::<Vec<_>>();
            return (def, if list.is_empty() { vec![e.to_string()] } else { list });
        }
    };
    let mut colors = Vec::new();
    for node in doc.nodes() {
        match node.name().value() {
            "name" => {
                if let Some(n) = p.arg_str(node, 0) {
                    def.name = n.to_string();
                }
                p.only(node, &[], 1);
            }
            "base" => {
                def.base = p.arg_str(node, 0).map(String::from);
                p.only(node, &[], 1);
            }
            _ => colors.push(node),
        }
    }
    def.sets = read_sets(colors, &mut p);
    (def, p.list)
}

/// The built-in schemes as written.
pub fn builtin_defs() -> Vec<SchemeDef> {
    BUILTIN
        .iter()
        .map(|(name, text)| {
            let (def, problems) = parse_scheme(text, name);
            debug_assert!(problems.is_empty(), "{name}: {problems:?}");
            def
        })
        .collect()
}

/// `battleground-dark`: what every scheme starts from.
pub fn default_colors() -> Colors {
    let mut c = Colors::default();
    let (def, _) = parse_scheme(BUILTIN[0].1, DEFAULT_SCHEME);
    c.apply(&def.sets);
    c
}

/// Every token of `name`: its base's (and so on), then its own.
pub fn resolve(defs: &[SchemeDef], name: &str) -> Option<Colors> {
    let mut chain = Vec::new();
    let mut at = defs.iter().find(|d| d.name == name)?;
    loop {
        chain.push(at);
        let Some(base) = &at.base else { break };
        match defs.iter().find(|d| &d.name == base) {
            Some(b) if chain.len() < 8 && !chain.iter().any(|c| c.name == b.name) => at = b,
            _ => break,
        }
    }
    let mut c = default_colors();
    for d in chain.iter().rev() {
        c.apply(&d.sets);
    }
    Some(c)
}

/// `~/x` against `$HOME`, a relative path against the config's folder.
fn expand(path: &str, dir: &Path) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        return std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(rest);
    }
    let p = PathBuf::from(path);
    if p.is_relative() { dir.join(p) } else { p }
}

/// The schemes to choose from: the built-ins, then the user's
/// (`themes/*.kdl` beside the config, then each `theme-file`; a user scheme
/// with a built-in's name replaces it). Problems name their file.
pub fn catalog(theme_files: &[String], config_path: &Path) -> (Vec<Scheme>, Vec<String>) {
    let dir = config_path.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut defs = builtin_defs();
    let mut problems = Vec::new();
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir.join("themes"))
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|x| x == "kdl")).collect())
        .unwrap_or_default();
    files.sort();
    for f in theme_files {
        let p = expand(f, &dir);
        if !files.contains(&p) {
            files.push(p);
        }
    }
    for path in files {
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                problems.push(format!("theme file {}: can't read it: {e}", path.display()));
                continue;
            }
        };
        let (mut def, ps) = parse_scheme(&text, &stem);
        problems.extend(ps.into_iter().map(|m| format!("theme file {}: {m}", path.display())));
        def.path = Some(path);
        defs.retain(|d| d.name != def.name);
        defs.push(def);
    }
    for d in &defs {
        if let Some(b) = &d.base
            && !defs.iter().any(|x| &x.name == b)
        {
            problems.push(format!("theme {:?}: base {b:?} isn't a scheme (using {DEFAULT_SCHEME})", d.name));
        }
    }
    let schemes = defs.iter().filter_map(|d| Some(Scheme { name: d.name.clone(), colors: resolve(&defs, &d.name)?, path: d.path.clone() })).collect();
    (schemes, problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_set_every_token() {
        for (name, text) in BUILTIN {
            let (def, problems) = parse_scheme(text, name);
            assert!(problems.is_empty(), "{name}: {problems:?}");
            assert_eq!(&def.name, name);
            assert_eq!(def.base, None, "{name}");
            let mut keys: Vec<&str> = def.sets.iter().map(|s| s.key.as_str()).collect();
            keys.sort();
            let mut all = all_keys();
            all.sort();
            assert_eq!(keys, all, "{name} should set every token once");
        }
    }

    #[test]
    fn every_token_is_documented() {
        // Read, not included: a source tree without docs/ (the Nix build) still builds.
        let Ok(doc) = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/design/themes.md")) else { return };
        for key in TOKENS.iter().chain(LIST_TOKENS).map(|(k, _)| *k) {
            assert!(doc.contains(&format!("| `{key}` |")), "docs/design/themes.md doesn't list {key}");
        }
    }

    #[test]
    fn light_and_dark() {
        let defs = builtin_defs();
        for (name, light) in [("battleground-dark", false), ("catppuccin-mocha", false), ("catppuccin-latte", true), ("tokyo-night", false), ("gruvbox-dark", false)] {
            assert_eq!(resolve(&defs, name).unwrap().is_light(), light, "{name}");
        }
    }

    #[test]
    fn published_palettes() {
        let defs = builtin_defs();
        let mocha = resolve(&defs, "catppuccin-mocha").unwrap();
        assert_eq!((mocha.bg, mocha.text, mocha.ansi[1], mocha.ansi[4]), (0x1e1e2e, 0xcdd6f4, 0xf38ba8, 0x89b4fa));
        let latte = resolve(&defs, "catppuccin-latte").unwrap();
        assert_eq!((latte.background, latte.foreground, latte.ansi[1], latte.ansi[2]), (0xeff1f5, 0x4c4f69, 0xd20f39, 0x40a02b));
        let tn = resolve(&defs, "tokyo-night").unwrap();
        assert_eq!((tn.background, tn.foreground, tn.ansi[5]), (0x1a1b26, 0xc0caf5, 0xbb9af7));
        let gb = resolve(&defs, "gruvbox-dark").unwrap();
        assert_eq!((gb.background, gb.ansi[9], gb.ansi[15]), (0x282828, 0xfb4934, 0xebdbb2));
    }

    #[test]
    fn hex() {
        assert_eq!(parse_hex("#89b4fa"), Some(0x89b4fa));
        assert_eq!(parse_hex("#fff"), Some(0xffffff));
        assert_eq!(parse_hex("#a1b"), Some(0xaa11bb));
        assert_eq!(parse_hex("89b4fa"), None);
        assert_eq!(parse_hex("#89b4fz"), None);
        assert_eq!(parse_hex("#89b4f"), None);
    }

    #[test]
    fn user_scheme_with_a_base() {
        let (def, problems) = parse_scheme("name \"mine\"\nbase \"catppuccin-latte\"\naccent \"#ff0000\"\nworkspaces \"#111111\" \"#222222\"\n", "file");
        assert!(problems.is_empty(), "{problems:?}");
        let mut defs = builtin_defs();
        defs.push(def);
        let c = resolve(&defs, "mine").unwrap();
        let latte = resolve(&defs, "catppuccin-latte").unwrap();
        assert_eq!(c.accent, 0xff0000);
        assert_eq!(c.workspaces, [0x111111, 0x222222]);
        assert_eq!((c.bg, c.ansi), (latte.bg, latte.ansi));
        // No base: battleground-dark's tokens fill in; the name is the file's.
        let (def, _) = parse_scheme("bg \"#000000\"\n", "plain");
        assert_eq!(def.name, "plain");
        let c = resolve(&[def], "plain").unwrap();
        assert_eq!((c.bg, c.text), (0, default_colors().text));
    }

    #[test]
    fn scheme_mistakes() {
        let (def, problems) = parse_scheme("accent \"#zzzzzz\"\nbogus \"#000000\"\nansi-16 \"#000000\"\ntext \"#111111\" \"#222222\"\nok 5\nwarn \"#123\"\n", "x");
        assert_eq!(def.sets, [ColorSet { key: "warn".into(), values: vec![0x112233] }]);
        assert_eq!(
            problems,
            [
                "line 1: accent: \"#zzzzzz\" isn't a color (\"#rrggbb\")",
                "line 2: unknown color \"bogus\"",
                "line 3: unknown color \"ansi-16\"",
                "line 4: text takes one color",
                "line 5: ok: 5 isn't a color (\"#rrggbb\")",
            ]
        );
    }

    #[test]
    fn catalog_reads_the_themes_folder_and_theme_files() {
        let dir = std::env::temp_dir().join(format!("bg-theme-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("themes")).unwrap();
        std::fs::create_dir_all(dir.join("other")).unwrap();
        std::fs::write(dir.join("themes/night.kdl"), "base \"tokyo-night\"\naccent \"#010203\"\n").unwrap();
        std::fs::write(dir.join("themes/broken.kdl"), "base \"nope\"\nbg \"red\"\n").unwrap();
        std::fs::write(dir.join("themes/notes.txt"), "not a scheme").unwrap();
        std::fs::write(dir.join("other/gruvbox-dark.kdl"), "base \"gruvbox-dark\"\n").unwrap();
        std::fs::write(dir.join("other/extra.kdl"), "name \"extra\"\nbase \"gruvbox-dark\"\nerr \"#ff0000\"\n").unwrap();
        let config = dir.join("config.kdl");
        let (schemes, problems) = catalog(&["other/extra.kdl".into(), "missing.kdl".into()], &config);
        let names: Vec<&str> = schemes.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["battleground-dark", "catppuccin-mocha", "catppuccin-latte", "tokyo-night", "gruvbox-dark", "broken", "night", "extra"]);
        let night = &schemes[6];
        assert_eq!((night.colors.accent, night.colors.bg), (0x010203, 0x1a1b26));
        assert_eq!(schemes[7].colors.err, 0xff0000);
        assert_eq!(schemes[5].colors, default_colors());
        let broken = dir.join("themes/broken.kdl");
        assert_eq!(
            problems,
            [
                format!("theme file {}: line 2: bg: \"red\" isn't a color (\"#rrggbb\")", broken.display()),
                format!("theme file {}: can't read it: No such file or directory (os error 2)", dir.join("missing.kdl").display()),
                "theme \"broken\": base \"nope\" isn't a scheme (using battleground-dark)".to_string(),
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
