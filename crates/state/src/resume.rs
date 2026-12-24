//! The resume fallback (`bg.restore`), for when OSC 7577 can't be sent:
//! when it is offered, and the line typed on a click. Pure.

use battleground_hcclient::TerminalInfo;

use crate::attention::is_bare_shell;
use crate::doc::Claim;
use crate::labels::{self, Restore};

/// The command to offer for `t`: its `bg.restore`, when the program that
/// wrote it is gone (its pid isn't the terminal's), no claim names the
/// terminal's pid, and the terminal is a bare shell (so typed text lands
/// in the shell, not in a program).
pub fn offered(t: &TerminalInfo, claim: Option<&Claim>) -> Option<Restore> {
    if !t.is_live() {
        return None;
    }
    let r = Restore::parse(t.labels.get(labels::RESTORE)?)?;
    let pid = t.pid?;
    if r.pid == Some(pid) || claim.is_some_and(|c| c.pid == pid) || !is_bare_shell(t) {
        return None;
    }
    Some(r)
}

/// The shell's name, as a bare shell's foreground names it.
fn shell_of(t: &TerminalInfo) -> &str {
    let name = t.foreground.as_ref().map_or("", |f| f.name.as_str());
    let name = name.strip_prefix('-').unwrap_or(name);
    name.rsplit('/').next().unwrap_or(name)
}

/// What to type: `cd <cwd> && <argv>`, each word quoted for the shell.
/// `None` when a word holds a newline or control character and the shell
/// has no `$'…'` quoting to carry it (sh, dash, fish, csh, tcsh): nothing
/// is typed then.
pub fn line(t: &TerminalInfo, r: &Restore) -> Option<String> {
    let ansi = matches!(shell_of(t), "zsh" | "bash" | "ksh");
    let words: Option<Vec<String>> = r.argv.iter().map(|w| quote(w, ansi)).collect();
    let cmd = words?.join(" ");
    Some(match &r.cwd {
        Some(c) => format!("cd {} && {cmd}", quote(c, ansi)?),
        None => cmd,
    })
}

/// One word: plain when safe, `'…'` when printable, `$'…'` (if `ansi`)
/// when it holds control characters.
pub fn quote(w: &str, ansi: bool) -> Option<String> {
    if !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./=:,+@%".contains(&b)) {
        return Some(w.to_string());
    }
    if !w.chars().any(char::is_control) {
        return Some(format!("'{}'", w.replace('\'', r"'\''")));
    }
    if !ansi {
        return None;
    }
    let mut s = String::from("$'");
    for c in w.chars() {
        match c {
            '\\' => s.push_str(r"\\"),
            '\'' => s.push_str(r"\'"),
            '\n' => s.push_str(r"\n"),
            '\t' => s.push_str(r"\t"),
            '\r' => s.push_str(r"\r"),
            c if c.is_control() && (c as u32) < 0x80 => s.push_str(&format!("\\x{:02x}", c as u32)),
            c if c.is_control() => s.push_str(&format!("\\u{:04x}", c as u32)),
            c => s.push(c),
        }
    }
    s.push('\'');
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use battleground_hcclient::{Addr, Foreground};
    use std::collections::BTreeMap;

    fn shell(pid: u64, label: Option<&Restore>) -> TerminalInfo {
        let argv = vec!["/bin/zsh".to_string(), "-l".to_string()];
        let mut labels = BTreeMap::new();
        if let Some(r) = label {
            labels.insert(labels::RESTORE.to_string(), r.to_label());
        }
        TerminalInfo {
            addr: Addr::local("t1"),
            name: None,
            labels,
            argv: argv.clone(),
            cwd: "/".into(),
            state: "live".into(),
            cols: 80,
            rows: 24,
            pid: Some(pid),
            title: String::new(),
            status: None,
            status_ms: None,
            foreground: Some(Foreground { pid, name: "-zsh".into(), argv, cwd: "/".into() }),
            exit_code: None,
            signal: None,
            reason: None,
            keep: true,
            created_ms: 0,
            finished_ms: None,
            parent: None,
            die_with_parent: false,
            turn: 0,
            reported: false,
            raw: serde_json::Value::Null,
        }
    }

    #[test]
    fn offered_only_into_a_bare_shell_after_the_program_went() {
        let r = Restore { argv: vec!["claude".into(), "--resume".into(), "abc".into()], cwd: Some("/src/my x".into()), pid: Some(10) };
        assert_eq!(offered(&shell(11, Some(&r)), None), Some(r.clone()));
        // The program that wrote it still runs.
        assert_eq!(offered(&shell(10, Some(&r)), None), None);
        // Claimed for this pid already.
        let c = Claim { pid: 11, by: "x".into(), ms: 0 };
        assert_eq!(offered(&shell(11, Some(&r)), Some(&c)), None);
        // A claim for an older pid doesn't stop it.
        assert!(offered(&shell(11, Some(&r)), Some(&Claim { pid: 3, ..c })).is_some());
        // Something runs in the shell.
        let mut busy = shell(11, Some(&r));
        busy.foreground.as_mut().unwrap().pid = 12;
        assert_eq!(offered(&busy, None), None);
        assert_eq!(offered(&shell(11, None), None), None);
        let mut done = shell(11, Some(&r));
        done.state = "finished".into();
        assert_eq!(offered(&done, None), None);
        assert_eq!(line(&shell(11, None), &r).unwrap(), "cd '/src/my x' && claude --resume abc");
    }

    #[test]
    fn quoting() {
        assert_eq!(quote("a'b c", false).unwrap(), r"'a'\''b c'");
        assert_eq!(quote("", false).unwrap(), "''");
        let prompt = "line one\nit's \x1b[31mred\x07";
        assert_eq!(quote(prompt, false), None);
        assert_eq!(quote(prompt, true).unwrap(), r"$'line one\nit\'s \x1b[31mred\x07'");
        let r = Restore { argv: vec!["claude".into(), "--append-system-prompt".into(), prompt.into()], cwd: None, pid: Some(1) };
        let mut sh = shell(2, None);
        assert!(line(&sh, &r).unwrap().starts_with("claude --append-system-prompt $'"));
        sh.foreground.as_mut().unwrap().name = "dash".into();
        assert_eq!(line(&sh, &r), None);
    }
}
