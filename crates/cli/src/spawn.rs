//! `bgr spawn` and `bgr browse`: starting terminals.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use battleground_harness as harness;
use battleground_hcclient::{Addr, Machine, Parent, Spec};
use battleground_state::{self as state, LayoutChange, RegionKey, Shown, clean};
use serde_json::{Value, json};

use crate::PENDING;
use crate::args::{key_value, now_ms, point_of, read_body, size_of};
use crate::cmd::Cmd;
use crate::ctx::{self, CallError, Ctx, block};
use crate::out::{self, print_json};
use crate::region::child_project;
use crate::{hook, source};

pub(super) fn run(c: Ctx, cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Spawn { role, name, tags, prompt, prompt_file, type_prompt, cwd, size, region, at, minimized, env, no_parent, die_with_parent, trust_mail, command } => {
            let prompt = match prompt_file.as_deref() {
                Some("-") => Some(read_body("-".into())?),
                Some(path) => Some(std::fs::read_to_string(path).with_context(|| format!("read {path}"))?),
                None => prompt,
            };
            if let Some(n) = name.as_deref().filter(|n| !n.is_empty()) {
                c.check_name(n, None)?;
            }
            let argv = if command.is_empty() { battleground_config::load().config.agent } else { command };
            let at = at.as_deref().map(point_of).transpose()?;
            let parent = if no_parent { None } else { ctx::me() };
            let project = child_project(&c, region.as_deref(), at.is_some(), parent.is_some());
            let s = SpawnSpec {
                argv,
                prompt,
                type_prompt,
                cwd,
                size: size_of(&size)?,
                name,
                role,
                tags: tags.clone(),
                env: env.iter().map(|kv| key_value(kv)).collect::<Result<_>>()?,
                parent,
                die_with_parent,
                trust_mail,
                project,
            };
            let (addr, typed) = spawn(&c, s)?;
            let placed = place_new(&c, &addr, region.as_deref(), at, minimized);
            let typed = typed.map_or(Ok(()), |p| type_prompt_in(&c, &addr, &p));
            print_json(&json!({ "id": out::addr(&addr) }));
            placed.with_context(|| format!("{addr} started, but placing it failed"))?;
            typed
        }
        Cmd::Browse { url, name, size } => {
            if let Some(n) = name.as_deref() {
                c.check_name(n, None)?;
            }
            let url = if url.chars().all(|c| c.is_ascii_digit()) { format!("localhost:{url}") } else { url };
            let before = browser_keys();
            let s = SpawnSpec {
                argv: ["terminal-browser", "open", &url].map(String::from).to_vec(),
                size: size_of(&size)?,
                name: Some(name.unwrap_or_else(|| "browser".into())),
                tags: vec!["browser".into()],
                parent: ctx::me(),
                ..SpawnSpec::default()
            };
            let (addr, _) = spawn(&c, s)?;
            // The new browser's key, for `terminal-browser action --browser KEY -- ...`.
            let deadline = Instant::now() + Duration::from_secs(45);
            let key = loop {
                if let Some(k) = browser_keys().into_iter().find(|k| !before.contains(k)) {
                    break Some(k);
                }
                if Instant::now() > deadline {
                    break None;
                }
                std::thread::sleep(Duration::from_millis(300));
            };
            print_json(&json!({ "id": out::addr(&addr), "browser": key }));
            Ok(())
        }
        // Other groups' commands: `main` never routes them here.
        Cmd::List { .. }
        | Cmd::Read { .. }
        | Cmd::Send { .. }
        | Cmd::Open { .. }
        | Cmd::Action { .. }
        | Cmd::Source(_)
        | Cmd::Type { .. }
        | Cmd::Set { .. }
        | Cmd::Region(_)
        | Cmd::Card(_)
        | Cmd::Mail(_)
        | Cmd::Sync(_)
        | Cmd::Kill { .. }
        | Cmd::Status { .. }
        | Cmd::NeedUser { .. }
        | Cmd::Waiting { .. }
        | Cmd::Offer { .. }
        | Cmd::OnRestart { .. }
        | Cmd::Config { .. }
        | Cmd::Hook { .. }
        | Cmd::Wait { .. }
        | Cmd::Seen { .. }
        | Cmd::Whoami
        | Cmd::Guide => bail!("internal error: routed to the wrong command group"),
    }
}

/// Keys of the running terminal-browser instances (empty if it isn't installed).
fn browser_keys() -> Vec<String> {
    let out = std::process::Command::new("terminal-browser").args(["ls", "--all", "--json"]).output();
    let Ok(out) = out else { return Vec::new() };
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    v["browsers"].as_array().into_iter().flatten().filter_map(|b| b["key"].as_str().map(String::from)).collect()
}

/// Where a spawn spec runs: its host when it is one of hc's machines;
/// anything else (empty, `local`, unknown) only with `allow_local`, since a
/// source must not be able to start programs on this computer by naming no
/// host.
fn spawn_machine(spawn_host: &str, machines: &[&str], allow_local: bool, argv: &str) -> Result<Machine> {
    if !spawn_host.is_empty() && spawn_host != "local" && machines.contains(&spawn_host) {
        return Ok(Machine::named(spawn_host));
    }
    let why = if spawn_host.is_empty() || spawn_host == "local" {
        "names no host".to_string()
    } else {
        format!("names host {:?}, which isn't one of hc's machines (`hc machine ls`)", clean(spawn_host))
    };
    if !allow_local {
        bail!("not opened: the spawn spec {why}, so it would run on this computer: {argv}\n  (--allow-local runs it here)");
    }
    eprintln!("bgr: the spawn spec {why}; running it on this computer (--allow-local)");
    Ok(Machine::Local)
}

/// `bgr action ... step_in --open`: the reply's spawn spec as a terminal, on
/// its host (one of this core's machines), or here with `--allow-local`.
pub(super) fn open_spawn(host: Option<&str>, node: &battleground_source::NodeAddr, s: &battleground_source::Spawn, allow_local: bool) -> Result<()> {
    if s.argv.is_empty() {
        bail!("the spawn spec from {node} has no argv");
    }
    let argv = clean(&battleground_source::text::command(&s.argv));
    // No core needed to refuse a spec that names no host.
    if !allow_local && (s.host.is_empty() || s.host == "local") {
        spawn_machine(&s.host, &[], false, &argv)?;
    }
    let c = Ctx::open(host, PENDING, ctx::Start::Bare)?;
    let machines = block(c.client.machines()).unwrap_or_default();
    let names: Vec<&str> = machines.iter().map(|m| m.name.as_str()).collect();
    let machine = spawn_machine(&s.host, &names, allow_local, &argv)?;
    eprintln!("bgr: opening on {}: {argv}", if machine.is_local() { "this computer".to_string() } else { clean(&s.host) });
    // A directory on the agent's host means nothing here.
    let cwd = s.cwd.clone().filter(|d| !machine.is_local() || std::path::Path::new(d).is_dir());
    let mut labels = BTreeMap::from([("bg".to_string(), "1".to_string()), ("bg.source".to_string(), node.to_string()), ("bg.role".to_string(), "step-in".to_string())]);
    if !s.title.is_empty() {
        labels.insert("bg.name".into(), s.title.chars().take(64).collect());
    }
    let spec = Spec {
        machine,
        argv: s.argv.clone(),
        cwd,
        labels,
        name: Some(source::terminal_name(s)),
        size: Some((120, 36)),
        parent: match ctx::me() {
            Some(p) => Parent::Caller(p),
            None => Parent::None,
        },
        outlive_parent: true,
        ..Spec::default()
    };
    let info = block(c.client.create(&spec)).map_err(CallError::write)?;
    print_json(&json!({ "id": out::addr(&info.addr), "node": node.to_string(), "argv": s.argv }));
    Ok(())
}

#[derive(Default)]
struct SpawnSpec {
    argv: Vec<String>,
    prompt: Option<String>,
    type_prompt: bool,
    cwd: Option<String>,
    size: (u16, u16),
    name: Option<String>,
    role: Option<String>,
    tags: Vec<String>,
    env: Vec<(String, String)>,
    parent: Option<Addr>,
    die_with_parent: bool,
    trust_mail: bool,
    /// Its `bg.project` label to start with ([`child_project`]).
    project: Option<String>,
}

/// Start a terminal through its harness: hooks and the prompt where the
/// harness wants them, labels for Battleground, `parent` = the caller, and
/// outliving its parent unless `--die-with-parent`. Returns the prompt to type, for
/// `--type` ([`type_prompt_in`]).
fn spawn(c: &Ctx, s: SpawnSpec) -> Result<(Addr, Option<String>)> {
    // The hook runs on the machine the program runs on.
    let hook_command = match &c.machine {
        Machine::Local => hook::hook_command(harness::for_argv(&s.argv).name()),
        Machine::Named(_) => format!("bgr hook {}", harness::for_argv(&s.argv).name()),
    };
    // A remote machine may not have the caller's directory; an explicit --cwd is kept.
    let cwd = s.cwd.or_else(|| c.machine.is_local().then(|| std::env::current_dir().ok()).flatten().map(|d| d.display().to_string()));
    let (spec, type_prompt, warnings) = state::launch::agent_spec(state::launch::AgentLaunch {
        machine: c.machine.clone(),
        argv: s.argv,
        prompt: s.prompt,
        type_prompt: s.type_prompt,
        cwd,
        size: Some(s.size),
        name: s.name,
        role: s.role,
        tags: s.tags,
        env: s.env,
        parent: s.parent,
        parent_kind: state::launch::ParentKind::Caller,
        die_with_parent: s.die_with_parent,
        trust_mail: s.trust_mail,
        project: s.project,
        hook_command: Some(hook_command),
        login_shell: false,
    })?;
    let info = block(c.client.create(&spec)).map_err(CallError::write)?;
    // On stderr only: stdout's JSON and the exit code are what they were.
    for w in warnings {
        eprintln!("bgr: warning: {}: {}", info.addr, ctx::one_line(&w));
    }
    Ok((info.addr, type_prompt))
}

/// `spawn --type`: the prompt, typed once the program is ready, and never
/// into a dialog (a folder-trust prompt, a login): the typed Enter would
/// answer it.
fn type_prompt_in(c: &Ctx, a: &Addr, prompt: &str) -> Result<()> {
    wait_ready(c, a);
    let now = c.get(a)?;
    if let Some(why) = c.state.typing_held(&now) {
        bail!("{a} started, but it is blocked ({why}), so the prompt wasn't typed; `bgr read {a}` shows it, `bgr type {a} TEXT -e` types it");
    }
    // Working, with hooks that run: a dialog it opens while hc waits for
    // quiet may show only in its hook, so hc's check wouldn't see it.
    if c.state.attention_of(&now, now_ms()).state == Shown::Working && state::attention::hook_live(&now) {
        bail!("{a} started, but it is working, so the prompt wasn't typed; `bgr read {a}` shows it, `bgr type {a} TEXT -e` types it");
    }
    // hc types after its wait for quiet; `if idle`: only if the program's
    // own status still says idle then (hc refuses a blocked one itself).
    match block(c.client.send_text_if(a, prompt, false, state::typing_if(&now))) {
        Err(e) if e.is_status_mismatch() => {
            bail!("{a} started, but its status changed before the prompt could be typed, so it wasn't; `bgr read {a}` shows it, `bgr type {a} TEXT -e` types it")
        }
        r => r.map_err(|e| CallError::write(e).context(format!("{a} started, but typing the prompt failed"))),
    }
}

/// Until `a`'s screen shows something and has stayed the same for 1.5 s,
/// at most 30 s. hc's `terminal.send` waits only for quiet, and a program
/// that hasn't drawn yet is quiet too: what is typed before it reads can be
/// lost (a TUI going raw flushes it).
fn wait_ready(c: &Ctx, a: &Addr) {
    let end = Instant::now() + Duration::from_secs(30);
    let (mut last, mut since) = (String::new(), Instant::now());
    while Instant::now() < end {
        let Ok(screen) = block(c.client.read(a, 0)) else { return };
        if screen.text != last {
            (last, since) = (screen.text, Instant::now());
        } else if !last.trim().is_empty() && since.elapsed() >= Duration::from_millis(1500) {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// `--region R [--at X,Y]`: a real entry in R; `--at` alone: in no region,
/// at that point (the machine's `home`). Neither: the app places it.
/// `minimized`: `min: true` on the entry just written, which the app draws
/// as just the header. (Nothing placed, nothing saved: clap refuses
/// `--minimized` without `--region` or `--at`.)
fn place_new(c: &Ctx, a: &Addr, region: Option<&str>, at: Option<(f64, f64)>, minimized: bool) -> Result<()> {
    if region.is_none() && at.is_none() {
        return Ok(());
    }
    block(c.state.refresh())?;
    let n = c.state.node_of(a).with_context(|| format!("{}'s core id", a.machine))?;
    let into = match region {
        Some(r) => block(c.state.find_region(&c.machine, r))?,
        None => RegionKey::home(a.machine.clone()),
    };
    block(c.state.place(&n, &into, at))?;
    if minimized {
        c.state.set_layout(&n, LayoutChange::Min(true));
        block(c.state.flush())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_specs_open_only_on_hc_machines() {
        let ms = ["netc-man-agents-1"];
        assert_eq!(spawn_machine("netc-man-agents-1", &ms, false, "x").unwrap(), Machine::named("netc-man-agents-1"));
        for host in ["", "local", "elsewhere"] {
            let e = spawn_machine(host, &ms, false, "rm -rf ~").unwrap_err().to_string();
            assert!(e.contains("not opened") && e.contains("rm -rf ~") && e.contains("--allow-local"), "{e}");
            assert!(spawn_machine(host, &ms, true, "x").unwrap().is_local());
        }
    }
}
