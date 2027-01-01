//! The screenshot build's guard. A scene creates and deletes real projects,
//! terminals and cards, so with `BG_SHOT_DIR` set the app starts only when
//! the environment names a core made for the run, and a config made for it
//! (`just shot <scene>`, or the isolation block in AGENTS.md). `main` checks
//! before gpui starts, so a refusal has connected to nothing.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// `Ok` when `var` names an isolated core, else why not. Conservative: what
/// it can't vouch for is refused. Isolated means all of:
///
/// - `HC_TERMINAL_SOCKET` is unset or empty. It is set inside an hc
///   terminal, and names that terminal's core, usually the user's.
/// - `BG_HC` is unset: another program may reach any core.
/// - `BG_HOSTS` is unset or empty: each name in it is a machine the core
///   would reach over ssh, with its real core.
/// - `HC_SOCKET` (the core's socket) and `XDG_STATE_HOME` (where a core it
///   starts keeps its state) are both set, absolute, without `..`, and inside
///   one of `temp` (not equal to it). The user's core keeps both under
///   `~/.local/state`, never in a temporary directory.
/// - The config file the app would load (`BG_CONFIG`, else under
///   `XDG_CONFIG_HOME`, else `~/.config`: [`battleground_config::path_from`])
///   is inside one of `temp` the same way. The user's config lists hosts,
///   which the core would reach.
///
/// The check reads paths as written: it doesn't resolve symlinks.
pub fn check(var: impl Fn(&str) -> Option<OsString>, temp: &[PathBuf]) -> Result<(), String> {
    let set = |k| var(k).filter(|v: &OsString| !v.is_empty());
    if set("HC_TERMINAL_SOCKET").is_some() {
        return Err("HC_TERMINAL_SOCKET is set, so this looks like a terminal of another core (probably yours)".into());
    }
    if set("BG_HC").is_some() {
        return Err("BG_HC is set, and another hc binary may reach any core".into());
    }
    if set("BG_HOSTS").is_some() {
        return Err("BG_HOSTS is set, and the core would reach those machines' real cores over ssh".into());
    }
    let inside = |p: &Path| {
        let clean = p.is_absolute() && !p.components().any(|c| c == Component::ParentDir);
        clean && temp.iter().any(|t| t.components().any(|c| matches!(c, Component::Normal(_))) && p.starts_with(t) && p != t)
    };
    let temps = || temp.iter().map(|t| t.display().to_string()).collect::<Vec<_>>().join(", ");
    for k in ["HC_SOCKET", "XDG_STATE_HOME"] {
        let Some(v) = set(k) else { return Err(format!("{k} isn't set")) };
        let p = Path::new(&v);
        if !inside(p) {
            return Err(format!("{k}={} isn't inside a temporary directory ({})", p.display(), temps()));
        }
    }
    let config = battleground_config::path_from(&var);
    if !inside(&config) {
        return Err(format!(
            "the config file it would load, {}, isn't inside a temporary directory ({}), and the hosts in a real one would be reached: unset BG_CONFIG and point XDG_CONFIG_HOME at the temp directory",
            config.display(),
            temps()
        ));
    }
    Ok(())
}

/// The temporary directories [`check`] accepts: `/tmp`, `/private/tmp` (what
/// `/tmp` is on macOS) and `$TMPDIR`.
pub fn temp_dirs() -> Vec<PathBuf> {
    vec![PathBuf::from("/tmp"), PathBuf::from("/private/tmp"), std::env::temp_dir()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars<'a>(set: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |k| set.iter().find(|(n, _)| *n == k).map(|(_, v)| OsString::from(v))
    }

    fn temp() -> Vec<PathBuf> {
        vec![PathBuf::from("/tmp"), PathBuf::from("/var/folders/x/T")]
    }

    const ISOLATED: &[(&str, &str)] = &[
        ("HC_SOCKET", "/tmp/bg-a/hc.sock"),
        ("XDG_STATE_HOME", "/var/folders/x/T/bg-a/state"),
        ("XDG_CONFIG_HOME", "/tmp/bg-a/config"),
        ("HOME", "/Users/u"),
        ("HC_SESSION", "bg-1"),
    ];

    #[test]
    fn the_isolation_block_passes() {
        assert_eq!(check(vars(ISOLATED), &temp()), Ok(()));
        // Empty counts as unset.
        let with = [ISOLATED, &[("HC_TERMINAL_SOCKET", ""), ("BG_HC", ""), ("BG_HOSTS", "")]].concat();
        assert_eq!(check(vars(&with), &temp()), Ok(()));
        // What `mktemp -d /tmp/bg-XXXXXX` gives, against the real list.
        assert_eq!(check(vars(&[("HC_SOCKET", "/tmp/bg-a/hc.sock"), ("XDG_STATE_HOME", "/tmp/bg-a/state"), ("XDG_CONFIG_HOME", "/tmp/bg-a/config")]), &temp_dirs()), Ok(()));
    }

    #[test]
    fn a_terminal_socket_another_binary_or_hosts_are_refused() {
        for extra in [("HC_TERMINAL_SOCKET", "/tmp/bg-a/hc.sock"), ("BG_HC", "/tmp/hc"), ("BG_HOSTS", "mini")] {
            let with = [ISOLATED, &[extra]].concat();
            let e = check(vars(&with), &temp()).unwrap_err();
            assert!(e.starts_with(extra.0), "{e}");
        }
    }

    #[test]
    fn the_core_must_live_in_a_temporary_directory() {
        let user = "/Users/u/.local/state/herdr-core/default/default.sock";
        for (k, v) in [
            ("HC_SOCKET", user),
            ("HC_SOCKET", "tmp/bg-a/hc.sock"),
            ("HC_SOCKET", "/tmp/../Users/u/.local/state/hc.sock"),
            ("HC_SOCKET", "/tmpx/hc.sock"),
            ("XDG_STATE_HOME", "/tmp"),
            ("XDG_STATE_HOME", "/Users/u/.local/state"),
        ] {
            let with: Vec<_> = ISOLATED.iter().map(|&(n, old)| (n, if n == k { v } else { old })).collect();
            let e = check(vars(&with), &temp()).unwrap_err();
            assert!(e.starts_with(k), "{k}={v}: {e}");
        }
        for k in ["HC_SOCKET", "XDG_STATE_HOME"] {
            let without: Vec<_> = ISOLATED.iter().copied().filter(|(n, _)| *n != k).collect();
            assert_eq!(check(vars(&without), &temp()), Err(format!("{k} isn't set")));
        }
        // `/` as a temporary directory would let anything through.
        assert!(check(vars(&[("HC_SOCKET", user), ("XDG_STATE_HOME", "/Users/u/.local/state")]), &[PathBuf::from("/")]).is_err());
    }

    #[test]
    fn the_config_must_live_in_a_temporary_directory() {
        // The config's hosts are machines the core would reach, so a real
        // config is refused: wherever `battleground_config::path_from` finds it.
        let without_xdg: Vec<_> = ISOLATED.iter().copied().filter(|(n, _)| *n != "XDG_CONFIG_HOME").collect();
        let e = check(vars(&without_xdg), &temp()).unwrap_err();
        assert!(e.contains("/Users/u/.config/battleground/config.kdl"), "{e}");
        for (k, v) in [
            ("XDG_CONFIG_HOME", "/Users/u/.config"),
            ("XDG_CONFIG_HOME", ""),
            ("XDG_CONFIG_HOME", "tmp/bg-a/config"),
            ("XDG_CONFIG_HOME", "/tmp/../Users/u/.config"),
            // BG_CONFIG beats a temporary XDG_CONFIG_HOME.
            ("BG_CONFIG", "/Users/u/.config/battleground/config.kdl"),
            // Empty is a path too, to the config lookup: relative, so refused.
            ("BG_CONFIG", ""),
            ("BG_CONFIG", "config.kdl"),
            ("BG_CONFIG", "/tmp"),
        ] {
            let mut with: Vec<_> = ISOLATED.iter().copied().filter(|(n, _)| *n != k).collect();
            with.push((k, v));
            let e = check(vars(&with), &temp()).unwrap_err();
            assert!(e.starts_with("the config file"), "{k}={v}: {e}");
        }
        // A BG_CONFIG made for the run is fine.
        let with = [ISOLATED, &[("BG_CONFIG", "/var/folders/x/T/bg-a/config.kdl")]].concat();
        assert_eq!(check(vars(&with), &temp()), Ok(()));
    }
}
