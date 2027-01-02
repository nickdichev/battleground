//! Goldens for `bgr`'s output (plan item 5.2): what every command prints, as
//! committed text, so that any change to it shows in a pull request as a
//! snapshot diff. `bgr`'s output is an interface agents parse (JSON shapes,
//! exit codes, the mail text, the nudge line); there is no compatibility
//! promise, but a change must be on purpose.
//!
//! Each call is recorded as
//!
//! ```text
//! $ bgr list -H
//! exit: 0
//! stdout:
//! ...
//! stderr:
//! ...
//! ```
//!
//! and a test snapshots the calls of one scenario (`insta`, in
//! `tests/snapshots/golden__NAME.snap`). The real `bgr` runs against an
//! isolated herdr-core started through the test kit, or against the fake
//! source of `source.rs`; never the user's core.
//!
//! **Redactions** are made in one place ([`Env::clean`]) and are narrow: the
//! temp directory, this build's `bgr` path, the numbers of the keys
//! `since_ms`, `sent_ms` and `created_ms`, and the ids the test names with
//! [`Env::redact`] (random region ids, a fake's URL). Terminal ids are not
//! redacted: a fresh core numbers them `t1`, `t2`, ...
//!
//! To accept a changed golden: `INSTA_UPDATE=always cargo test -p
//! battleground-cli --test golden`, then read the `.snap` diff.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use battleground_source::fake::{Control, FakeFleet, FakeState, demo_model, finished_run};
use battleground_testkit::{self as testkit, Root, need_hc_dir, until};
use serde_json::Value;

/// One finished `bgr` call.
struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Out {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|e| panic!("not JSON: {e}: {}", self.stdout))
    }
}

/// A `bgr` that has started and not finished.
struct Pending {
    child: std::process::Child,
    head: String,
    what: String,
}

impl Pending {
    /// Wait for it (with the kit's deadline) and record it.
    fn finish(self, e: &Env) -> Out {
        let out = Env::finish(testkit::wait_output_as(self.child, &self.what));
        e.record(&self.head, &out);
        out
    }
}

/// A private temp dir, an isolated config, and (for most tests) one isolated
/// herdr-core that `bgr` starts on first use. Everything `bgr` is run with
/// is recorded in `log`.
struct Env {
    // The core stops first, then the directory goes.
    core: Option<testkit::Core>,
    root: Root,
    hc_dir: Option<PathBuf>,
    log: RefCell<String>,
    subs: RefCell<Vec<(String, String)>>,
}

impl Env {
    /// No herdr-core: `hc` can't be started (`BG_HC`), so only what needs none works.
    fn bare(tag: &str) -> Env {
        let root = Root::new(&format!("gold-{tag}"));
        Env { core: None, root, hc_dir: None, log: RefCell::default(), subs: RefCell::default() }
    }

    /// An isolated core (started by the first `bgr` that needs it), whose
    /// default agent is `cat`.
    fn core(tag: &str, hc_dir: PathBuf) -> Env {
        let root = Root::new(&format!("gold-{tag}"));
        let core = testkit::Core::new(&root, &hc_dir.join("hc"), tag);
        let id = core.id.clone();
        let e = Env { core: Some(core), root, hc_dir: Some(hc_dir), log: RefCell::default(), subs: RefCell::default() };
        e.redact(&id, "<core-id>");
        e.config("agent \"cat\"\n");
        e
    }

    fn dir(&self) -> &Path {
        &self.root.0
    }

    /// `config.kdl` (what `BG_CONFIG` points at).
    fn config(&self, text: &str) {
        std::fs::write(self.dir().join("config.kdl"), text).unwrap();
    }

    /// `what` is printed as `as_`: from now on, and in what is recorded already
    /// (the call that told the test `what`).
    fn redact(&self, what: &str, as_: &str) {
        let done = self.log.borrow().replace(what, as_);
        *self.log.borrow_mut() = done;
        self.subs.borrow_mut().push((what.to_string(), as_.to_string()));
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_bgr"));
        c.args(args).current_dir(self.dir());
        match (&self.core, &self.hc_dir) {
            (Some(core), Some(hc)) => {
                core.isolate(&mut c);
                let bgr = Path::new(env!("CARGO_BIN_EXE_bgr")).parent().unwrap().to_path_buf();
                c.env("PATH", std::env::join_paths([bgr, hc.clone(), "/bin".into(), "/usr/bin".into()]).unwrap());
                c.env("SHELL", "/bin/sh");
            }
            _ => {
                testkit::isolate(&mut c, self.dir(), "bggold");
                c.env("BG_HC", "/nonexistent/hc");
            }
        }
        c.env("BG_CONFIG", self.dir().join("config.kdl"));
        c
    }

    /// A call, not recorded: to wait for something or to learn an id.
    fn quiet(&self, args: &[&str]) -> Out {
        Self::finish(testkit::output(&mut self.command(args)))
    }

    fn finish(o: std::process::Output) -> Out {
        Out { code: o.status.code().unwrap_or(-1), stdout: String::from_utf8_lossy(&o.stdout).into_owned(), stderr: String::from_utf8_lossy(&o.stderr).into_owned() }
    }

    /// `bgr args...`, recorded.
    fn run(&self, args: &[&str]) -> Out {
        self.call(args, None, None, &[])
    }

    /// `bgr args...` from inside terminal `me`, recorded.
    fn run_as(&self, me: &str, args: &[&str]) -> Out {
        self.call(args, Some(me), None, &[])
    }

    /// `bgr args...` with `stdin`, recorded.
    fn run_stdin(&self, stdin: &str, args: &[&str]) -> Out {
        self.call(args, None, Some(stdin), &[])
    }

    /// `bgr hook claude` with `payload` on stdin, as terminal `me`.
    fn run_hook(&self, me: &str, payload: &str) -> Out {
        self.call(&["hook", "claude"], Some(me), Some(payload), &[])
    }

    fn run_env(&self, env: &[(&str, &str)], args: &[&str]) -> Out {
        self.call(args, None, None, env)
    }

    fn call(&self, args: &[&str], me: Option<&str>, stdin: Option<&str>, env: &[(&str, &str)]) -> Out {
        self.launch(args, me, stdin, env).finish(self)
    }

    /// `bgr args...` started, to be finished later (with [`Pending::finish`]):
    /// for a call that waits while the test changes something.
    fn start(&self, args: &[&str]) -> Pending {
        self.launch(args, None, None, &[])
    }

    fn launch(&self, args: &[&str], me: Option<&str>, stdin: Option<&str>, env: &[(&str, &str)]) -> Pending {
        let mut c = self.command(args);
        if let Some(me) = me {
            c.env("HC_TERMINAL_ID", me);
        }
        for (k, v) in env {
            c.env(k, v);
        }
        // Stdin is a file (the kit's `output` gives a child no stdin pipe).
        let stdin_file = self.dir().join(format!("stdin-{}.txt", self.log.borrow().len()));
        std::fs::write(&stdin_file, stdin.unwrap_or("")).unwrap();
        c.stdin(Stdio::from(std::fs::File::open(&stdin_file).unwrap()));
        let child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let mut head = String::from("$ bgr");
        if let Some(me) = me {
            head = format!("(in terminal {me}) $ bgr");
        }
        for a in args {
            head.push(' ');
            head.push_str(&shell_word(a));
        }
        if let Some(s) = stdin {
            head.push_str(&format!("   (stdin: {s:?})"));
        }
        for (k, v) in env {
            head = format!("{k}={v} {head}");
        }
        Pending { child, head, what: format!("bgr {args:?}") }
    }

    fn record(&self, head: &str, out: &Out) {
        let head = self.clean(head);
        let mut log = self.log.borrow_mut();
        log.push_str(&format!("{head}\nexit: {}\n", out.code));
        for (name, text) in [("stdout", &out.stdout), ("stderr", &out.stderr)] {
            if !text.is_empty() {
                let shown = if name == "stdout" { canonical_json(text) } else { text.clone() };
                log.push_str(&format!("{name}:\n{}", self.clean(&shown)));
                if !text.ends_with('\n') {
                    log.push_str("\n<no newline at the end>\n");
                }
            }
        }
        log.push('\n');
    }

    /// A heading in the recorded text.
    fn note(&self, text: &str) {
        self.log.borrow_mut().push_str(&format!("## {text}\n\n"));
    }

    /// What varies per run, made the same; see the module docs.
    fn clean(&self, text: &str) -> String {
        let mut s = text.to_string();
        let mut dirs = Vec::new();
        if let Ok(real) = std::fs::canonicalize(self.dir()) {
            dirs.push(real);
        }
        dirs.push(self.dir().to_path_buf());
        for d in dirs {
            s = s.replace(d.to_str().unwrap(), "<DIR>");
        }
        s = s.replace(env!("CARGO_BIN_EXE_bgr"), "<BGR>");
        for (what, as_) in self.subs.borrow().iter() {
            s = s.replace(what.as_str(), as_);
        }
        for key in ["since_ms", "sent_ms", "created_ms", "placed"] {
            s = number_after(&s, &format!("\"{key}\": "), "<ms>");
        }
        s = redact_ages(&s);
        s = redact_attempts(&s);
        s = redact_after(&s, "0193f0c0-0000-7000-", 17, "<from-the-attempt>");
        s
    }

    /// The recorded calls so far, as a golden named `name`.
    fn snap(&self, name: &str) {
        let log = self.log.borrow().clone();
        insta::with_settings!({ omit_expression => true }, {
            insta::assert_snapshot!(name, log.trim_end());
        });
    }

    /// Until terminal `id`'s screen has `needle` (not recorded).
    fn until_screen(&self, id: &str, needle: &str) {
        until(Duration::from_secs(20), &format!("{id}'s screen to show {needle:?}"), || self.quiet(&["read", id]).stdout.contains(needle));
    }

    /// Spawn a `cat` named `name` (recorded), returning its id.
    fn spawn(&self, args: &[&str]) -> String {
        let mut a = vec!["spawn"];
        a.extend_from_slice(args);
        let o = self.run(&a);
        assert_eq!(o.code, 0, "{}", o.stderr);
        o.json()["id"].as_str().unwrap().to_string()
    }
}

/// `s` with the digits after each `key` replaced by `as_` (zero stays: a
/// report that has not come is not a time).
fn number_after(s: &str, key: &str, as_: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find(key) {
        let (head, tail) = rest.split_at(i + key.len());
        out.push_str(head);
        let n = tail.bytes().take_while(u8::is_ascii_digit).count();
        out.push_str(if &tail[..n] == "0" { "0" } else { as_ });
        rest = &tail[n..];
    }
    out.push_str(rest);
    out
}

/// `text` with its keys in order, when it is one JSON document. `bgr`'s key order
/// follows the build: `gpui` turns on `serde_json/preserve_order`, so a `bgr`
/// built together with the app (`cargo test --workspace`) prints its keys in the
/// order the code made them, and one built alone (`-p`, Nix) prints them sorted
/// (scan, bug 24). An agent parses JSON, so the goldens keep the sorted order,
/// and the layout (one line or indented) as `bgr` printed it.
fn canonical_json(text: &str) -> String {
    fn sorted(v: Value) -> Value {
        match v {
            Value::Object(m) => {
                let mut kv: Vec<_> = m.into_iter().collect();
                kv.sort_by(|a, b| a.0.cmp(&b.0));
                Value::Object(kv.into_iter().map(|(k, v)| (k, sorted(v))).collect())
            }
            Value::Array(a) => Value::Array(a.into_iter().map(sorted).collect()),
            v => v,
        }
    }
    let trimmed = text.trim();
    let Ok(v @ (Value::Object(_) | Value::Array(_))) = serde_json::from_str::<Value>(trimmed) else { return text.to_string() };
    let v = sorted(v);
    let mut out = if trimmed.contains('\n') { serde_json::to_string_pretty(&v) } else { serde_json::to_string(&v) }.unwrap();
    if text.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// `s` with each age before " ago" (`8986h56m`, `3m`, `40s`) replaced by `<age>`:
/// `bgr` prints it against the clock.
fn redact_ages(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find(" ago") {
        let (head, tail) = rest.split_at(i);
        let age = head.len() - head.trim_end_matches(|c: char| c.is_ascii_digit() || "hmsd".contains(c)).len();
        if age > 0 && head[head.len() - age..].starts_with(|c: char| c.is_ascii_digit()) {
            out.push_str(&head[..head.len() - age]);
            out.push_str("<age>");
        } else {
            out.push_str(head);
        }
        out.push_str(" ago");
        rest = &tail[" ago".len()..];
    }
    out.push_str(rest);
    out
}

/// `s` with each `bgr-` and 16 hex digits (an action's attempt id, made
/// from the clock) replaced by `bgr-<attempt>`.
fn redact_attempts(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("bgr-") {
        let (head, tail) = rest.split_at(i + 4);
        out.push_str(head);
        let n = tail.bytes().take_while(u8::is_ascii_hexdigit).count();
        if n == 16 {
            out.push_str("<attempt>");
            rest = &tail[n..];
        } else {
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

/// `s` with the `n` characters after each `key` replaced by `as_`.
fn redact_after(s: &str, key: &str, n: usize, as_: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find(key) {
        let (head, tail) = rest.split_at(i + key.len());
        out.push_str(head);
        let cut = tail.char_indices().nth(n).map_or(tail.len(), |(i, _)| i);
        out.push_str(as_);
        rest = &tail[cut..];
    }
    out.push_str(rest);
    out
}

/// `a` as a shell would need it written.
fn shell_word(a: &str) -> String {
    if !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=,@%+#".contains(c)) { a.to_string() } else { format!("{a:?}") }
}

// ---------------------------------------------------------------------------
// `--help` of every command, and the guide

/// Every command path of `bgr`, read from clap's own `--help` (so a new
/// command is found without anyone listing it): `[]` is `bgr` itself,
/// `["region", "create"]` is `bgr region create`.
fn command_paths(e: &Env) -> Vec<Vec<String>> {
    fn walk(e: &Env, at: &[String], into: &mut Vec<Vec<String>>) {
        into.push(at.to_vec());
        let mut args: Vec<&str> = at.iter().map(String::as_str).collect();
        args.push("--help");
        let help = e.quiet(&args).stdout;
        let mut in_commands = false;
        for line in help.lines() {
            if line == "Commands:" {
                in_commands = true;
            } else if in_commands && line.trim().is_empty() {
                break;
            } else if in_commands && line.starts_with("  ") && !line.starts_with("   ") {
                let name = line.split_whitespace().next().unwrap().to_string();
                if name != "help" {
                    let mut p = at.to_vec();
                    p.push(name);
                    walk(e, &p, into);
                }
            }
        }
    }
    let mut v = Vec::new();
    walk(e, &[], &mut v);
    v
}

fn help_name(path: &[String]) -> String {
    if path.is_empty() { "help".to_string() } else { format!("help__{}", path.join("_")) }
}

#[test]
fn every_command_has_its_help_as_a_golden() {
    let e = Env::bare("help");
    let paths = command_paths(&e);
    assert!(paths.len() > 40, "the walk found only {} commands: {paths:?}", paths.len());
    for p in &paths {
        let mut args: Vec<&str> = p.iter().map(String::as_str).collect();
        args.push("--help");
        let o = e.quiet(&args);
        assert_eq!(o.code, 0, "bgr {args:?}: {}", o.stderr);
        let name = help_name(p);
        let text = format!("$ bgr {}\nexit: {}\nstdout:\n{}stderr:\n{}", args.join(" "), o.code, e.clean(&o.stdout), e.clean(&o.stderr));
        insta::with_settings!({ omit_expression => true }, {
            insta::assert_snapshot!(name, text.trim_end());
        });
    }
}

/// A command with no committed `--help` golden fails here even when the
/// snapshot was written by `INSTA_UPDATE=always` and never read; so does a
/// golden of a command that is gone.
#[test]
fn no_command_lacks_a_help_golden_and_none_is_left_over() {
    let e = Env::bare("helpfiles");
    let want: std::collections::BTreeSet<String> = command_paths(&e).iter().map(|p| format!("golden__{}.snap", help_name(p))).collect();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots");
    let have: std::collections::BTreeSet<String> =
        std::fs::read_dir(&dir).unwrap().filter_map(|f| f.ok()?.file_name().into_string().ok()).filter(|n| n.starts_with("golden__help") && n.ends_with(".snap")).collect();
    let missing: Vec<_> = want.difference(&have).collect();
    let left: Vec<_> = have.difference(&want).collect();
    assert!(missing.is_empty(), "commands with no --help golden: {missing:?} (run this test file with INSTA_UPDATE=always, then read the new .snap files)");
    assert!(left.is_empty(), "--help goldens of commands that no longer exist: {left:?} (delete them)");
}

#[test]
fn the_guide_whole_and_the_version() {
    let e = Env::bare("guide");
    e.run(&["guide"]);
    e.note("the version is redacted: it changes with every release");
    let o = e.quiet(&["--version"]);
    assert!(o.stdout.starts_with("bgr "), "{}", o.stdout);
    e.snap("guide");
}

// ---------------------------------------------------------------------------
// Usage errors (exit 2) and failures that need no core

#[test]
fn usage_errors_are_exit_2() {
    let e = Env::bare("usage");
    e.note("nothing, an unknown command, a missing argument");
    e.run(&[]);
    e.run(&["frobnicate"]);
    e.run(&["spawn", "--size"]);
    e.run(&["read"]);
    e.run(&["mail", "send", "a"]);
    e.run(&["card", "check", "1"]);
    e.note("a value that is not a number");
    e.run(&["card", "check", "x", "1"]);
    e.run(&["read", "t1", "-n", "many"]);
    e.run(&["wait", "t1", "--timeout", "soon"]);
    e.note("flags that exclude each other, or need another");
    e.run(&["spawn", "--prompt", "x", "--prompt-file", "f"]);
    e.run(&["spawn", "--no-parent", "--die-with-parent"]);
    e.run(&["set", "--role", "r", "--no-role"]);
    e.run(&["card", "add", "x", "--on", "t1", "--free"]);
    e.run(&["need-user"]);
    e.run(&["need-user", "why", "--clear"]);
    e.run(&["waiting"]);
    e.run(&["waiting", "ci", "--clear"]);
    e.run(&["waiting", "--for", "5m", "--clear"]);
    e.run(&["offer"]);
    e.run(&["offer", "--clear", "a.txt"]);
    e.run(&["action", "portal:agent/x", "run_now", "--allow-local"]);
    e.run(&["hook"]);
    e.run(&["config"]);
    e.run(&["source"]);
    e.run(&["region"]);
    e.snap("usage_errors");
}

#[test]
fn a_command_that_needs_herdr_core_says_so_when_it_is_missing() {
    let e = Env::bare("nohc");
    e.run(&["list"]);
    e.run(&["read", "t1"]);
    e.run(&["mail", "send", "t1", "hi"]);
    e.run_as("t1", &["whoami"]);
    e.run(&["--host", "box", "list"]);
    e.snap("no_hc");
}

#[test]
fn the_config_commands() {
    let e = Env::bare("config");
    e.note("no config file yet");
    e.run(&["config", "path"]);
    e.run(&["config", "check"]);
    e.run(&["config", "default"]);
    e.note("init writes the default, once");
    e.run(&["config", "init"]);
    e.run(&["config", "init"]);
    e.run(&["config", "check"]);
    e.note("a config with problems");
    e.config("agent\nfrobnicate 1\nsource \"x\"\n");
    e.run(&["config", "check"]);
    e.snap("config");
}

#[test]
fn the_hook_command() {
    let e = Env::bare("hook");
    e.note("the settings that install the hooks (this build's path is <BGR>)");
    e.run(&["hook", "claude", "--print-settings"]);
    e.note("a hook never fails: not outside a terminal, not on garbage, not without a core");
    e.run_stdin("{}", &["hook", "claude"]);
    e.run_as("t1", &["hook", "claude"]);
    e.run_stdin("not json", &["hook", "claude"]);
    e.run_stdin("{\"hook_event_name\":\"Stop\"}", &["hook", "claude"]);
    e.note("an unknown harness is the one failure");
    e.run_stdin("{}", &["hook", "codex"]);
    e.snap("hook");
}

// ---------------------------------------------------------------------------
// Terminals, with a core

#[test]
fn terminals_from_spawn_to_kill() {
    let hc = need_hc_dir!();
    let e = Env::core("term", hc);
    e.note("nothing yet");
    e.run(&["list"]);
    e.run(&["list", "-H"]);
    e.note("spawn, in the ways it takes");
    let a = e.spawn(&["--name", "a", "--", "cat"]);
    let b = e.spawn(&["--name", "b", "--role", "worker", "--tag", "x", "--tag", "y", "--size", "80x24", "--env", "K=V", "--cwd", e.dir().to_str().unwrap(), "--", "cat"]);
    e.note("the config's agent, with no command");
    let c = e.spawn(&["--name", "c"]);
    assert_eq!((a.as_str(), b.as_str(), c.as_str()), ("t1", "t2", "t3"));
    e.note("spawn's refusals");
    for name in ["t1", "self", "all", "*", "a:b", "a/b"] {
        e.run(&["spawn", "--name", name, "--", "cat"]);
    }
    e.run(&["spawn", "--size", "big", "--", "cat"]);
    e.run(&["spawn", "--at", "1", "--", "cat"]);
    e.run(&["spawn", "--env", "NOEQUALS", "--", "cat"]);
    e.run(&["spawn", "--region", "nowhere", "--at", "1,2", "--", "cat"]);
    e.run(&["spawn", "--prompt-file", "/nonexistent/prompt", "--", "cat"]);
    e.note("a name another live terminal has is allowed, with a warning");
    e.run(&["spawn", "--name", "a", "--", "cat"]);
    e.note("list");
    e.run(&["list"]);
    e.run(&["list", "-H"]);
    e.run(&["list", "--role", "worker"]);
    e.run(&["list", "--role", "nobody"]);
    e.note("read a screen, after typing into it");
    e.run(&["type", "t1", "hello there", "--enter"]);
    e.until_screen("t1", "hello there\nhello there");
    e.run(&["read", "t1"]);
    e.run(&["read", "t1", "--json"]);
    e.run(&["read", "t1", "-n", "1"]);
    e.run(&["read", "t1", "-s"]);
    e.run(&["read", "t1", "-n", "1", "--json"]);
    e.run(&["read", "nobody"]);
    e.run(&["read", "t99"]);
    e.run(&["type", "nobody", "x"]);
    e.note("two live terminals named a: by name it is ambiguous, by id it is not");
    e.run(&["read", "a"]);
    e.note("set");
    e.run(&["set", "t3", "--name", "cee", "--role", "lead", "--tag", "k"]);
    e.run(&["set", "t3", "--untag", "k", "--no-role"]);
    e.run(&["set", "t3", "--name", "t1"]);
    e.run(&["set", "nobody", "--role", "r"]);
    e.run_as("t3", &["set", "--role", "self-set"]);
    e.note("status, seen and wait");
    e.run(&["status", "blocked", "--on", "t2", "--kind", "permission", "-m", "run rm -rf?"]);
    e.run(&["status", "weird", "--on", "t2"]);
    e.run(&["status", "working", "--on", "nobody"]);
    e.run(&["list", "-H"]);
    e.run(&["wait", "t2"]);
    e.run(&["wait", "t2", "--until", "working", "--timeout", "1"]);
    e.run(&["wait", "t2", "--until", "sleepy", "--timeout", "1"]);
    e.run(&["status", "done", "--on", "t2"]);
    e.run(&["wait", "t2", "--until", "done", "--timeout", "5"]);
    e.run(&["seen", "t2"]);
    e.run(&["seen", "nobody"]);
    e.run(&["status", "unknown", "--on", "t2"]);
    e.run(&["status", "working"]);
    e.run_as("t3", &["status", "working"]);
    e.note("what the agent declares about itself");
    e.run(&["need-user", "why"]);
    e.run(&["waiting", "CI run 7"]);
    e.run(&["offer", "x"]);
    e.run(&["on-restart", "--on", "t3", "--cwd", "/tmp", "--", "cat", "-n"]);
    e.run(&["on-restart", "--on", "t3"]);
    e.run(&["on-restart", "--on", "nobody", "cat"]);
    e.run_as("t3", &["need-user", "decide X"]);
    e.run_as("t3", &["waiting", "CI run 7", "--for", "20m"]);
    e.run_as("t3", &["waiting", "CI run 7", "--for", "soon"]);
    e.run_as("t3", &["waiting", "--clear"]);
    e.run_as("t3", &["need-user", "--clear"]);
    e.note("offer: the files are real ones in the test's directory");
    std::fs::write(e.dir().join("report.txt"), "twelve bytes").unwrap();
    std::fs::create_dir(e.dir().join("folder")).unwrap();
    e.run_as("t3", &["offer", "report.txt"]);
    e.run_as("t3", &["offer", "folder"]);
    e.run_as("t3", &["offer", "missing.txt"]);
    let many: Vec<String> = (0..9).map(|i| format!("f{i}")).collect();
    let mut args: Vec<&str> = vec!["offer"];
    args.extend(many.iter().map(String::as_str));
    e.run_as("t3", &args);
    e.run_as("t3", &["offer", "--clear"]);
    e.note("whoami, inside a terminal");
    e.run_as("t3", &["whoami"]);
    e.run_as("t99", &["whoami"]);
    e.note("a terminal started by a terminal is its worker; the flags that change that");
    e.run_as("t3", &["spawn", "--name", "kid", "--trust-mail", "--", "cat"]);
    e.run_as("t3", &["spawn", "--name", "loner", "--no-parent", "--", "cat"]);
    e.run_as("t3", &["spawn", "--name", "helper", "--die-with-parent", "--", "cat"]);
    e.run_as("t6", &["whoami"]);
    e.run_as("t7", &["whoami"]);
    e.note("a prompt typed in once the program is ready");
    e.run(&["spawn", "--name", "typed", "--prompt", "hello typed", "--type", "--", "cat"]);
    e.until_screen("typed", "hello typed");
    e.run(&["read", "typed"]);
    e.note("a machine that is not there");
    e.run(&["--host", "box", "list"]);
    e.run(&["--host", "box", "spawn", "--", "cat"]);
    e.note("typing into a blocked terminal answers its dialog, and says so");
    e.run(&["status", "blocked", "--on", "t5", "--kind", "question", "-m", "continue?"]);
    e.run(&["type", "t5", "yes", "--enter"]);
    e.note("browse: without a terminal-browser it can only be refused");
    e.run(&["browse", "localhost:1", "--size", "wide"]);
    e.run(&["browse", "localhost:1", "--name", "all"]);
    e.note("kill, twice");
    e.run(&["kill", "t2"]);
    e.run(&["kill", "t2"]);
    e.run(&["kill", "nobody"]);
    e.run(&["list", "-H"]);
    e.run(&["list", "--all", "-H"]);
    e.snap("terminals");
}

#[test]
fn mail() {
    let hc = need_hc_dir!();
    let e = Env::core("mail", hc);
    e.spawn(&["--name", "a", "--role", "worker", "--", "cat"]);
    e.spawn(&["--name", "b", "--role", "worker", "--tag", "t", "--", "cat"]);
    e.note("send: to a name, an id, a role, a tag, all");
    e.run(&["mail", "send", "a", "hello a"]);
    e.run(&["mail", "send", "t2", "hello t2"]);
    e.run(&["mail", "send", "role:worker", "hello workers"]);
    e.run(&["mail", "send", "tag:t", "hello tag"]);
    e.run(&["mail", "send", "all", "hello all"]);
    e.note("a terminal that does not exist, a group nobody is in, bad delivery");
    e.run(&["mail", "send", "nobody", "hi"]);
    e.run(&["mail", "send", "role:nobody", "hi"]);
    e.run(&["mail", "send", "a", "hi", "--via", "pigeon"]);
    e.note("the body from stdin");
    e.run_stdin("from\nstdin\n", &["mail", "send", "a", "-"]);
    e.note("read: text, JSON, --all, --peek, and when there is nothing");
    e.run(&["mail", "read", "--on", "a", "--peek"]);
    e.run(&["mail", "read", "--on", "a", "--json", "--peek"]);
    e.run(&["mail", "read", "--on", "a"]);
    e.run(&["mail", "read", "--on", "a"]);
    e.run(&["mail", "read", "--on", "a", "--json"]);
    e.run(&["mail", "read", "--on", "a", "--all"]);
    e.run(&["mail", "read", "--on", "nobody"]);
    e.run(&["mail", "read"]);
    e.note("from a terminal: the sender is named");
    e.run_as("t1", &["mail", "send", "b", "from a"]);
    e.run_as("t1", &["send", "b", "same, with `bgr send`"]);
    e.run_as("t2", &["mail", "read"]);
    e.run_as("t2", &["mail", "read", "--json", "--all"]);
    e.note("a plain program never gets mail typed in (it would run as a command)");
    e.run(&["mail", "send", "b", "typed in", "--via", "inject"]);
    e.note("an agent (a stand-in claude, so its hooks are assumed) gets it typed in whole, and a nudge under auto");
    let claude = e.dir().join("bin/claude");
    std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
    std::fs::write(&claude, "#!/bin/sh\nexec cat\n").unwrap();
    std::fs::set_permissions(&claude, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    e.spawn(&["--name", "ag", "--", claude.to_str().unwrap()]);
    e.run(&["mail", "send", "ag", "rebase\u{1b}[2J on main", "--via", "inject"]);
    e.until_screen("ag", "[mail from user] rebase[2J on main");
    e.run(&["read", "ag"]);
    e.run(&["mail", "send", "ag", "look at t3"]);
    e.until_screen("ag", "[Battleground] New mail from user");
    e.run(&["read", "ag"]);
    e.run(&["mail", "read", "--on", "ag"]);
    e.note("the hooks of an agent hand mail over: at a prompt, and when its turn ends");
    e.run(&["mail", "send", "ag", "second", "--via", "inbox"]);
    e.run_hook("t3", r#"{"hook_event_name":"UserPromptSubmit","session_id":"s1"}"#);
    e.run(&["mail", "send", "ag", "third", "--via", "inbox"]);
    e.run_hook("t3", r#"{"hook_event_name":"Stop","session_id":"s1"}"#);
    e.run_hook("t3", r#"{"hook_event_name":"Stop","session_id":"s1"}"#);
    e.note("`bgr send` to a terminal is refused with --wait");
    e.run(&["send", "a", "x", "--wait"]);
    e.snap("mail");
}

#[test]
fn regions_and_cards() {
    let hc = need_hc_dir!();
    let e = Env::core("canvas", hc);
    e.spawn(&["--name", "a", "--", "cat"]);
    e.note("regions: create, list, set, move, remove, delete");
    let o = e.run(&["region", "create", "Work", "--color", "#ff0000", "--meta", "k=v"]);
    e.redact(o.json()["id"].as_str().unwrap(), "<region-Work>");
    let o = e.run(&["region", "create", "Second", "--rect", "10,20,300,400"]);
    e.redact(o.json()["id"].as_str().unwrap(), "<region-Second>");
    e.run(&["region", "create", "Bad", "--rect", "1,2"]);
    e.run(&["region", "create", "Bad", "--meta", "novalue"]);
    e.run(&["region", "create", "Bad", "--project", "nowhere"]);
    e.run(&["region", "create", "Bad", "--project", "self"]);
    e.run(&["region", "create", "Bad", "--project", "inbox", "--meta", "project=x"]);
    e.run(&["region", "list"]);
    e.run(&["region", "list", "--all"]);
    e.run(&["region", "set", "Work", "--name", "Work2", "--color", "#00ff00", "--rect", "5,5,50,50", "--meta", "a=b", "--unmeta", "k"]);
    e.run(&["region", "set", "Work2"]);
    e.run(&["region", "set", "nobody", "--name", "x"]);
    e.run(&["region", "set", "Work2", "--rect", "x"]);
    e.run(&["region", "move", "a", "Work2"]);
    e.run(&["region", "move", "a", "Second", "--at", "30,40"]);
    e.run(&["region", "move", "a", "nobody"]);
    e.run(&["region", "move", "nobody", "Second"]);
    e.run(&["region", "list"]);
    e.run(&["region", "move", "a", "home"]);
    e.run(&["region", "remove", "a", "Second"]);
    e.run(&["region", "remove", "a", "nobody"]);
    e.run(&["region", "delete", "Work2"]);
    e.run(&["region", "delete", "Work2"]);
    e.run(&["region", "list"]);
    e.note("a terminal spawned into a region");
    e.run(&["spawn", "--region", "Second", "--at", "1,2", "--name", "in-second", "--", "cat"]);
    e.run(&["region", "list"]);
    e.run_as("t1", &["whoami"]);
    e.run_as("t2", &["whoami"]);
    e.note("cards: add, list, check, add-item, archive, restore, rm");
    e.run(&["card", "list"]);
    e.run(&["card", "add", "a note"]);
    e.run(&["card", "add", "pinned", "--on", "a", "--color", "red"]);
    e.run(&["card", "add", "[ ] one\n[ ] two", "-c", "todo", "--free"]);
    e.run(&["card", "add", "x", "--color", "purple"]);
    e.run(&["card", "add", "x", "--on", "nobody"]);
    e.run_as("t1", &["card", "add", "from a terminal"]);
    e.run(&["card", "list"]);
    e.run(&["card", "check", "3", "1"]);
    e.run(&["card", "check", "3", "2"]);
    e.run(&["card", "check", "3", "1", "--undo"]);
    e.run(&["card", "check", "3", "9"]);
    e.run(&["card", "check", "99", "1"]);
    e.run(&["card", "add-item", "3", "three"]);
    e.run(&["card", "add-item", "99", "three"]);
    e.run(&["card", "archive", "1"]);
    e.run(&["card", "list"]);
    e.run(&["card", "list", "--all"]);
    e.run(&["card", "restore", "1"]);
    e.run(&["card", "rm", "2"]);
    e.run(&["card", "rm", "2"]);
    e.run(&["card", "archive", "99"]);
    e.run(&["card", "list", "--all"]);
    e.snap("regions_and_cards");
}

// ---------------------------------------------------------------------------
// Sources, on the fake

/// A config whose one source is `fake`, and the core (or not) beside it.
struct Src {
    env: Env,
    fake: FakeFleet,
}

impl Src {
    fn new(tag: &str, state: FakeState, name: &str, extra: &str, core: Option<PathBuf>) -> Src {
        let fake = FakeFleet::serve("127.0.0.1:0", state).unwrap();
        let env = match core {
            Some(hc) => Env::core(tag, hc),
            None => Env::bare(tag),
        };
        env.config(&format!("source {name:?} url=\"{}\"{extra}\n", fake.url()));
        env.redact(&fake.url(), "<URL>");
        Src { env, fake }
    }
}

/// Until the fake has been joined by one more `bgr` than `before` (so what
/// the test pushes next reaches the one that is waiting).
fn until_joined(fake: &FakeState, before: u64) {
    until(Duration::from_secs(20), "a bgr to join the fake", || fake.joins() > before);
}

fn live_run(id: &str) -> battleground_source::Run {
    let mut r = finished_run("morning-report", id, "running", 1_766_600_000, 0, None);
    r.ended_at = None;
    r
}

#[test]
fn the_portal_source() {
    let s = Src::new("portal", FakeState::new(fixed_demo()), "portal", " token-env=\"BG_GOLD_TOKEN\"", None);
    let e = &s.env;
    e.note("source list: the token");
    e.run_env(&[("BG_GOLD_TOKEN", "tok")], &["source", "list"]);
    e.run_env(&[("BG_GOLD_TOKEN", "tok")], &["source", "list", "--json"]);
    e.run(&["source", "list"]);
    e.run(&["source", "list", "--json"]);
    let with = |args: &[&str]| e.run_env(&[("BG_GOLD_TOKEN", "tok")], args);
    e.note("read: agents and runs, as text and JSON");
    with(&["read", "portal:agent/morning-report"]);
    with(&["read", "portal:agent/morning-report", "--json"]);
    with(&["read", "portal:run/b2c3d4e5f6071829"]);
    with(&["read", "portal:run/b2c3d4e5f6071829", "--json"]);
    with(&["read", "portal:run/d4e5f60718293a4b", "-n", "3"]);
    with(&["read", "portal:agent/nobody"]);
    with(&["read", "portal:run/nope"]);
    with(&["read", "portal:flavor/x"]);
    with(&["read", "beads:issue/1"]);
    e.note("wait: a run that has finished, an agent that is idle, one that never finishes");
    with(&["wait", "portal:run/b2c3d4e5f6071829"]);
    with(&["wait", "portal:run/b2c3d4e5f6071829", "--json"]);
    with(&["wait", "portal:agent/morning-report"]);
    with(&["wait", "portal:agent/morning-report", "--json"]);
    s.fake.state.push_run(live_run("1111111111111111"));
    with(&["wait", "portal:run/1111111111111111", "--timeout", "1"]);
    with(&["wait", "portal:run/nope", "--timeout", "1"]);
    with(&["wait", "portal:run/b2c3d4e5f6071829", "--until", "done"]);
    with(&["wait", "portal:run/b2c3d4e5f6071829", "--ok"]);
    e.note("wait on a run that ends while it waits");
    let before = s.fake.state.joins();
    let p = e.start(&["wait", "portal:run/1111111111111111", "--timeout", "30", "--json"]);
    until_joined(&s.fake.state, before);
    s.fake.state.push_run(finished_run("morning-report", "1111111111111111", "succeeded", 1_766_600_000, 42, None));
    p.finish(e);
    e.note("wait on a run the source removes: exit 3");
    s.fake.state.push_run(live_run("4444444444444444"));
    let before = s.fake.state.joins();
    let p = e.start(&["wait", "portal:run/4444444444444444", "--timeout", "30"]);
    until_joined(&s.fake.state, before);
    s.fake.state.remove_run("4444444444444444");
    p.finish(e);
    e.note("send and action: refused, then accepted");
    with(&["send", "portal:agent/o11y-triage", "look at X"]);
    with(&["action", "portal:agent/o11y-triage", "run_now"]);
    s.fake.state.set_control(Control::Accept);
    with(&["send", "portal:agent/o11y-triage", "look at X"]);
    with(&["send", "portal:agent/o11y-triage", "and Y", "--json"]);
    e.run_stdin("from stdin", &["send", "portal:agent/o11y-triage", "-"]);
    with(&["action", "portal:agent/o11y-triage", "run_now"]);
    with(&["action", "portal:agent/o11y-triage", "run_now", "--json"]);
    with(&["action", "portal:agent/o11y-triage", "run_now", "--arg", "why=test", "--arg", "n=1"]);
    with(&["action", "portal:agent/o11y-triage", "run_now", "--arg", "novalue"]);
    with(&["action", "portal:agent/o11y-triage", "explode"]);
    with(&["send", "portal:run/b2c3d4e5f6071829", "hi"]);
    with(&["send", "portal:agent/nobody", "hi"]);
    e.note("step_in: the spawn spec, and the reasons --open refuses");
    with(&["action", "portal:run/b2c3d4e5f6071829", "step_in"]);
    with(&["action", "portal:run/b2c3d4e5f6071829", "step_in", "--json"]);
    with(&["action", "portal:agent/o11y-triage", "run_now", "--open"]);
    with(&["action", "t7", "step_in"]);
    e.note("the actions of a source that sends nothing the fake knows");
    with(&["action", "portal:run/nope", "step_in"]);
    e.snap("source_portal");
}

#[test]
fn the_portal_source_with_a_core() {
    let hc = need_hc_dir!();
    let s = Src::new("portalhc", FakeState::new(fixed_demo()), "portal", "", Some(hc));
    let e = &s.env;
    s.fake.state.set_control(Control::Accept);
    e.note("open asks the app to show a node (this core has no app)");
    e.run(&["open", "portal:run/b2c3d4e5f6071829"]);
    e.run(&["open", "portal:agent/o11y-triage"]);
    e.run(&["open", "t7"]);
    e.run(&["open", "portal:nothing/x"]);
    e.run(&["--host", "box", "open", "portal:agent/o11y-triage"]);
    e.note("step_in --open: the spec's host is not one of the core's machines");
    e.run(&["action", "portal:run/b2c3d4e5f6071829", "step_in", "--open"]);
    e.run(&["action", "portal:run/b2c3d4e5f6071829", "step_in", "--open", "--allow-local"]);
    e.run(&["list", "--all", "-H"]);
    e.snap("source_portal_with_a_core");
}

#[test]
fn asking_an_agent_and_waiting_for_its_answer() {
    let s = Src::new("ask", FakeState::new(fixed_demo()), "portal", "", None);
    let e = &s.env;
    s.fake.state.set_control(Control::Ask);
    let job_of = || -> String {
        until(Duration::from_secs(20), "a job", || !s.fake.state.jobs().is_empty());
        s.fake.state.jobs()[0]["job_id"].as_str().unwrap().to_string()
    };
    let run = |id: &str, job: &str, outcome: &str, answer: Option<&str>| {
        let mut r = finished_run("morning-report", id, outcome, 1_766_600_000, 2, None);
        if outcome == "running" {
            r.ended_at = None;
        }
        r.job_id = Some(job.into());
        r.trigger_kind = Some("operator".into());
        r.answer = answer.map(String::from);
        r
    };
    e.note("send --wait: the run with the job's id, its answer");
    let p = e.start(&["send", "portal:agent/morning-report", "why?", "--wait", "--timeout", "30"]);
    let job = job_of();
    e.redact(&job, "<job>");
    s.fake.state.push_run(run("bbbbbbbbbbbbbbbb", &job, "running", None));
    s.fake.state.push_run(run("bbbbbbbbbbbbbbbb", &job, "succeeded", Some("p99 rose at 14:10\n\u{1b}[2Jbecause of X")));
    p.finish(e);
    e.note("the same as JSON");
    let before = s.fake.state.jobs().len();
    let p = e.start(&["send", "portal:agent/morning-report", "why again?", "--wait", "--timeout", "30", "--json"]);
    until(Duration::from_secs(20), "a second job", || s.fake.state.jobs().len() > before);
    let job2 = s.fake.state.jobs()[before]["job_id"].as_str().unwrap().to_string();
    e.redact(&job2, "<job2>");
    let mut done = run("cccccccccccccccc", &job2, "succeeded", Some("the answer"));
    done.answer_truncated = Some(true);
    s.fake.state.push_run(done);
    p.finish(e);
    e.note("no run comes: the timeout says so");
    let p = e.start(&["send", "portal:agent/morning-report", "still there?", "--wait", "--timeout", "1"]);
    until(Duration::from_secs(20), "a third job", || s.fake.state.jobs().len() > before + 1);
    e.redact(s.fake.state.jobs()[before + 1]["job_id"].as_str().unwrap(), "<job3>");
    p.finish(e);
    e.snap("source_ask");
}

#[test]
fn the_desk_source() {
    use battleground_source::fakedesk::DeskActor;
    let s = Src::new("desk", FakeState::desk(fixed_desk(), DeskActor::Agent), "desk", " topic=\"queue\"", None);
    let e = &s.env;
    let items = fixed_desk();
    let open = &items[0].id;
    let back = &items[items.len() - 1].id;
    e.note("read an item");
    e.run(&["read", &format!("desk:{open}")]);
    e.run(&["read", &format!("desk:{open}"), "--json"]);
    e.run(&["read", &format!("desk:{back}")]);
    e.run(&["read", "desk:item/nope"]);
    e.note("what an agent may do with them");
    e.run(&["action", &format!("desk:{open}"), "answer", "--arg", "form=accept_recommendation"]);
    e.run(&["send", &format!("desk:{open}"), "a reply"]);
    e.run(&["send", &format!("desk:{back}"), "the runs are X and Y"]);
    e.run(&["action", &format!("desk:{open}"), "withdraw"]);
    e.run(&["action", &format!("desk:{open}"), "withdraw", "--json"]);
    e.run(&["read", &format!("desk:{open}")]);
    e.note("wait on an item that is decided");
    e.run(&["wait", &format!("desk:{open}"), "--timeout", "1"]);
    e.run(&["wait", &format!("desk:{open}"), "--timeout", "1", "--json"]);
    e.snap("source_desk");
}

#[test]
fn the_deploy_source() {
    use battleground_source::fakedeploys::{PRODUCTION, PROMOTION, STAGING, STAGING_DEPLOYMENT, TRAIN_SHA, deploys_model};
    let s = Src::new("deploy", FakeState::deploys(deploys_model(1_766_500_000.0)), "deploy", " topic=\"deploys\"", None);
    let e = &s.env;
    e.note("read each kind of node");
    e.run(&["read", &format!("deploy:target/{STAGING}")]);
    e.run(&["read", &format!("deploy:target/{PRODUCTION}"), "--json"]);
    e.run(&["read", &format!("deploy:{STAGING_DEPLOYMENT}")]);
    e.run(&["read", &format!("deploy:{PROMOTION}")]);
    e.run(&["read", "deploy:target/nope"]);
    e.note("wait on something that is not over");
    e.run(&["wait", &format!("deploy:{STAGING_DEPLOYMENT}"), "--timeout", "1"]);
    e.run(&["wait", &format!("deploy:{PROMOTION}"), "--timeout", "1", "--ok"]);
    e.note("an action");
    e.run(&["action", &format!("deploy:target/{STAGING}"), "request_staging"]);
    e.run(&["action", &format!("deploy:target/{STAGING}"), "request_staging", "--arg", &format!("commit={TRAIN_SHA}")]);
    e.run(&["action", &format!("deploy:target/{STAGING}"), "explode"]);
    e.snap("source_deploy");
}

/// The fake's demo fleet with its times moved to a fixed moment: the model
/// is built from the clock, and `bgr read` prints dates.
fn fixed_demo() -> battleground_source::Model {
    use serde_json::Number;
    const AT: i64 = 1_766_500_000;
    let mut m = demo_model();
    let live = m.runs.get("run/d4e5f60718293a4b").and_then(|r| r.started_at.as_ref()).and_then(Number::as_i64).expect("the demo's live run");
    let d = AT - (live + 40);
    let shift = |n: &mut Option<Number>| {
        if let Some(v) = n.as_ref().and_then(Number::as_i64) {
            *n = Some(Number::from(v + d));
        }
    };
    for r in m.runs.values_mut() {
        shift(&mut r.started_at);
        shift(&mut r.ended_at);
        shift(&mut r.deadline_at);
        if let Some(l) = r.live.as_mut() {
            shift(&mut l.last_event_at);
        }
    }
    for es in m.events.values_mut() {
        for e in es.iter_mut() {
            shift(&mut e.at);
        }
    }
    for a in m.agents.values_mut() {
        if let Some(l) = a.last_run.as_mut() {
            shift(&mut l.started_at);
            shift(&mut l.ended_at);
        }
    }
    m.history.clear();
    m
}

/// The fake's demo queue with fixed times (it is built from the clock).
fn fixed_desk() -> Vec<battleground_source::Item> {
    use serde_json::Number;
    const AT: u64 = 1_766_500_000;
    let mut items = battleground_source::fakedesk::desk_items();
    for (i, it) in items.iter_mut().enumerate() {
        let filed = AT - 3600 * (i as u64 + 1);
        it.created_at = Some(Number::from(filed));
        it.updated_at = Some(Number::from(filed));
        if it.deadline.is_some() {
            it.deadline = Some(Number::from(AT + 900));
        }
        for m in &mut it.messages {
            m.at = Some(Number::from(AT - 1800));
        }
    }
    items
}
