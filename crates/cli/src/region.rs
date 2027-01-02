//! `bgr region`, and finding nodes and projects by name.

use std::collections::BTreeMap;

use anyhow::{Context as _, Result, bail};
use battleground_hcclient::Machine;
use battleground_state::{self as state, CardRef, NewRegion, NodeRef, RegionChange, RegionKey, clean};
use serde_json::{Value, json};

use crate::args::{key_value, point_of, rect_of};
use crate::cmd::RegionCmd;
use crate::ctx::{self, CallError, Ctx, block, need_me};
use crate::out::{self, print_json};

/// A node by terminal (id, name, self), `card:N`, or node key (`t/<core>/t7`).
fn node_arg(c: &Ctx, s: &str) -> Result<NodeRef> {
    if let Some(n) = s.strip_prefix("card:") {
        let n: u64 = n.parse().with_context(|| format!("not a card number: {s:?}"))?;
        return c.state.card_node(&CardRef { machine: c.machine.clone(), n }).with_context(|| format!("{}'s core id", c.machine));
    }
    if (s.starts_with("t/") || s.starts_with("c/")) && s.matches('/').count() == 2 {
        return Ok(NodeRef::parse(s));
    }
    let a = c.resolve(s)?;
    c.state.node_of(&a).with_context(|| format!("{}'s core id", a.machine))
}

/// The machine whose core id a node key names.
fn machine_of_node(c: &Ctx, n: &NodeRef) -> Result<Machine> {
    let core = n.core().context("not a node of a known kind")?;
    if core == c.state.core_id() {
        return Ok(Machine::Local);
    }
    let machines = block(c.client.machines()).map_err(CallError::read)?;
    machines.into_iter().find(|m| m.id == core).map(|m| Machine::Named(m.name)).with_context(|| format!("no machine here has core {}", clean(core)))
}

pub(super) fn region_cmd(c: &Ctx, cmd: RegionCmd) -> Result<()> {
    match cmd {
        RegionCmd::Create { name, color, rect, meta, project } => {
            let by = ctx::me().filter(|_| c.machine.is_local()).map(|m| m.id);
            let mut meta: BTreeMap<String, String> = meta.iter().map(|kv| key_value(kv)).collect::<Result<_>>()?;
            let given = meta.contains_key(state::META_PROJECT);
            if given && project.is_some() {
                bail!("--project and --meta project=… both name its project; give one");
            }
            let mut shown = Value::Null;
            if !given && let Some((id, v)) = project_for_new(c, project.as_deref())? {
                meta.insert(state::META_PROJECT.into(), id);
                shown = v;
            }
            let new = NewRegion { name: name.clone(), color, rect: rect_of(&rect)?, meta, by, ..NewRegion::default() };
            let k = block(c.state.create_region(&c.machine, new))?;
            let canvas = c.state.canvas();
            // A project this machine can't read is known from the label only.
            let project = match out::region_ref(&canvas, canvas.project_of(&k).as_ref()) {
                Value::Null => shown,
                v => v,
            };
            print_json(&json!({"id": k.id, "name": clean(&name), "project": project}));
            Ok(())
        }
        RegionCmd::List { all } => {
            let rs = if all {
                block(c.state.load_all_checked())?;
                c.state.canvas().regions
            } else {
                block(c.state.regions(&c.machine))?
            };
            let canvas = c.state.canvas();
            print_json(&Value::Array(rs.iter().map(|r| out::region_json(r, &canvas)).collect()));
            Ok(())
        }
        RegionCmd::Set { region, name, color, rect, meta, unmeta } => {
            let r = block(c.state.find_region(&c.machine, &region))?;
            let mut changes = Vec::new();
            if let Some(n) = name {
                changes.push(RegionChange::Name(n));
            }
            if let Some(col) = color {
                changes.push(RegionChange::Color(col));
            }
            if let Some(rc) = rect {
                let (x, y, w, h) = rect_of(&rc)?;
                changes.push(RegionChange::Rect { x, y, w, h });
            }
            for kv in meta {
                let (k, v) = key_value(&kv)?;
                changes.push(RegionChange::Meta(k, Some(v)));
            }
            for k in unmeta {
                changes.push(RegionChange::Meta(k, None));
            }
            if changes.is_empty() {
                bail!("nothing to change (--name, --color, --rect, --meta, --unmeta)");
            }
            for ch in changes {
                block(c.state.update_region(&r, ch))?;
            }
            Ok(())
        }
        RegionCmd::Move { node, into, at } => {
            let n = node_arg(c, &node)?;
            let at = at.as_deref().map(point_of).transpose()?;
            let into = if into == "home" { RegionKey::home(machine_of_node(c, &n)?) } else { region_anywhere(c, &into)? };
            Ok(block(c.state.place(&n, &into, at))?)
        }
        RegionCmd::Remove { node, from } => {
            let n = node_arg(c, &node)?;
            let r = block(c.state.find_region(&c.machine, &from))?;
            Ok(block(c.state.remove_entry(&n, &r))?)
        }
        RegionCmd::Delete { region } => {
            let r = block(c.state.find_region(&c.machine, &region))?;
            Ok(block(c.state.delete_region(&r))?)
        }
    }
}

/// The project a new region goes in (`None`: the Inbox), as `--project`
/// says: "self" (the caller's, read from every machine's regions),
/// "inbox", or a project's name or id on any machine. Not given: the
/// caller's inside a terminal, the Inbox outside one.
fn project_for_new(c: &Ctx, asked: Option<&str>) -> Result<Option<(String, Value)>> {
    let canvas_or_label = |canvas: &state::Canvas, found: Option<RegionKey>, label: Option<state::labels::Project>| match found {
        Some(k) => Some((k.id.clone(), out::region_ref(canvas, Some(&k)))),
        None => label.map(|p| (p.id.clone(), out::label_project_ref(&p))),
    };
    let label = my_project_label(c);
    let asked = match asked.map(str::trim) {
        None => match ctx::me() {
            Some(_) => "self",
            None => return Ok(None),
        },
        Some(a) => a,
    };
    if asked.is_empty() || asked.eq_ignore_ascii_case("inbox") {
        return Ok(None);
    }
    block(c.state.load_all_checked())?;
    let canvas = c.state.canvas();
    if asked == "self" {
        let me = need_me()?;
        // Where the canvas shows the caller, else (its project's core can't
        // be read from here) the project the app labelled it with.
        return Ok(canvas_or_label(&canvas, c.state.node_of(&me).and_then(|n| canvas.project_of_node(&n)), label));
    }
    let by_id: Vec<_> = canvas.projects().filter(|p| p.key.id == asked).collect();
    let by_name: Vec<_> = canvas.projects().filter(|p| p.name == asked).collect();
    match (by_id.as_slice(), by_name.as_slice()) {
        ([one], _) | ([], [one]) => Ok(canvas_or_label(&canvas, Some(one.key.clone()), None)),
        ([], []) => match label.filter(|p| p.id == asked || p.name == asked) {
            Some(p) => Ok(canvas_or_label(&canvas, None, Some(p))),
            None => bail!("no project {asked:?} (`bgr region list --all` lists them: meta.kind = \"project\")"),
        },
        (ids, names) => {
            let many = if ids.len() > 1 { ids } else { names };
            bail!("more than one project is {asked:?} ({}); give its id", many.iter().map(|p| clean(&p.key.to_string())).collect::<Vec<_>>().join(", "))
        }
    }
}

/// The `bg.project` label a new terminal starts with: the caller's, when
/// the terminal goes where the caller is (its worker, not placed: the app
/// puts it by its parent) or into a region of the caller's project. So a
/// worker knows its project from its first command; the app corrects the
/// label once it places the terminal.
pub(super) fn child_project(c: &Ctx, region: Option<&str>, at: bool, has_parent: bool) -> Option<String> {
    let p = my_project_label(c)?;
    let same = match region {
        None => has_parent && !at,
        Some(r) => {
            let rs = block(c.state.regions(&c.machine)).ok()?;
            let g = rs.iter().find(|g| !g.home && g.key.id == r).or_else(|| rs.iter().find(|g| !g.home && g.name == r))?;
            g.meta.get(state::META_PROJECT).is_some_and(|m| *m == p.id || *m == p.name)
        }
    };
    same.then(|| p.to_label())
}

/// The caller's `bg.project` label (the app keeps it): its project when
/// the project's core can't be read from here.
fn my_project_label(c: &Ctx) -> Option<state::labels::Project> {
    let me = ctx::me()?;
    c.get(&me).ok()?.labels.get(state::labels::PROJECT).and_then(|s| state::labels::Project::parse(s))
}

/// A region by name or id on `--host`'s machine; failing that, one with
/// that id on any machine, or the one project with that name (a project
/// often lives on another machine than the terminals in it).
fn region_anywhere(c: &Ctx, s: &str) -> Result<RegionKey> {
    let e = match block(c.state.find_region(&c.machine, s)) {
        Err(e @ state::Error::NotFound { .. }) => e,
        r => return Ok(r?),
    };
    let canvas = c.state.canvas();
    let by_id: Vec<_> = canvas.regions.iter().filter(|r| !r.home && r.key.id == s).collect();
    let by_name: Vec<_> = canvas.projects().filter(|p| p.name == s).collect();
    match (by_id.as_slice(), by_name.as_slice()) {
        ([one], _) | ([], [one]) => Ok(one.key.clone()),
        _ => Err(e.into()),
    }
}
