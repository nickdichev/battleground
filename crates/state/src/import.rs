//! The import and the read switch (`docs/plans/sync-engine.md`, item S4).
//!
//! **The import** writes today's region documents, as this client read
//! them, into the canvas document (`bg-sync`, [`crate::syncmodel`]): each
//! project and workspace with its fields, and each node once, where
//! today's canvas shows it ([`crate::rank`] picks among its entries, with
//! the importing core as "here"), with its layout fields, label and pins.
//! It is [`apply`], pure and safe to apply twice. Until S5 every write
//! still goes to the old documents, so the import is kept up: only the
//! app runs it (like the relay: [`crate::Options::relay`]), into its own
//! core's copy, at the start of each relay round, whenever what it read of
//! the old documents isn't what that copy says it imported; the relay
//! then carries it to every machine. A machine not read yet (offline when
//! the app started) is imported once it is read.
//!
//! **What it records**, per core, in `imported` (S1's model): the version
//! of each document it imported (`bg-regions`, `home`, each listed region),
//! the importing core, and whether something of them couldn't be imported
//! (`partial`: a region id another core has, a region whose kind changed,
//! one unknown-kind key in two regions).
//!
//! **It deletes nothing a listing leaves out.** A core not read keeps all
//! it has. A node placed by a document that was read, and that no longer
//! has it (and no other read document has it either), is unplaced, as
//! today's canvas shows it. A region whose document reads `null` is marked
//! deleted; one no longer listed stays, and isn't shown ([`syncmodel`]'s
//! read view shows only the regions a core's record names). The old
//! documents are only read.
//!
//! **The read switch**: [`crate::State::canvas`] is built from this
//! core's copy ([`syncmodel::view`]) when, for every machine whose region
//! documents this client read, the copy's record names exactly the
//! versions read, nothing of them was left out, and every one is of a
//! schema this client reads ([`fresh`]); else from the old documents, as
//! before. Only the cores read are shown, so both give the same canvas
//! (the tests here check it). A record made by another core's import used
//! that core's rank, and possibly documents this client has not read: it is
//! used only when this client's own ranking of each node's entries in the
//! documents it read puts the node where the copy does ([`places_agree`]).

use std::collections::{BTreeMap, BTreeSet};

use battleground_hcclient::Machine;
use loro::{LoroDoc, LoroMapValue, LoroValue};
use serde_json::Value;

use crate::canvas::{KIND_PROJECT, META_KIND, META_PROJECT, RegionSrc, Snapshot};
use crate::doc::{self, CardData, Envelope, Kind, Rect, RegionData};
use crate::engine::{Inner, Shared};
use crate::keys::{self, NodeRef};
use crate::rank::{self, Cand};
use crate::syncmodel::{self as sm, Model};
use crate::{Error, syncstore};

/// One machine's old documents as read: each that its regions were built
/// from (`bg-regions`, `home`, every listed region read), by name, with
/// its version; and whether every one is of a schema this client reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Docs {
    pub versions: BTreeMap<String, u64>,
    pub usable: bool,
}

/// What [`crate::State::canvas`] and the import read out of the cache.
pub(crate) struct Old {
    pub srcs: Vec<RegionSrc>,
    pub docs: BTreeMap<Machine, Docs>,
    pub cards: BTreeMap<Machine, Vec<CardData>>,
}

/// Every machine's region documents and cards, as cached.
pub(crate) fn old(st: &Shared) -> Old {
    let mut out = Old { srcs: Vec::new(), docs: BTreeMap::new(), cards: BTreeMap::new() };
    let mut machines: Vec<Machine> = vec![Machine::Local];
    machines.extend(st.cores.machines().map(|m| Machine::Named(m.name.clone())));
    for m in &machines {
        let mut d = Docs { versions: BTreeMap::new(), usable: true };
        let ix = st.docs.get(&(m.clone(), keys::INDEX.to_string()));
        if let Some(c) = ix {
            d.versions.insert(keys::INDEX.into(), c.version);
            d.usable &= matches!(doc::envelope(Kind::Regions, &c.value), Envelope::Ok | Envelope::Absent);
        }
        let listed: Vec<(String, u64)> = ix.map(|c| doc::index_entries(&c.value)).unwrap_or_default();
        let mut ids: Vec<(String, u64)> = listed.into_iter().filter(|(id, _)| id != keys::HOME).collect();
        ids.push((keys::HOME.to_string(), 0));
        for (id, ms) in ids {
            let name = keys::region_doc(&id);
            if let Some(c) = st.docs.get(&(m.clone(), name.clone())) {
                d.versions.insert(name, c.version);
                d.usable &= matches!(doc::envelope(Kind::Region, &c.value), Envelope::Ok | Envelope::Absent);
                out.srcs.push(RegionSrc { key: keys::RegionKey::new(m.clone(), id), version: c.version, value: c.value.clone(), ms });
            }
        }
        if !d.versions.is_empty() {
            out.docs.insert(m.clone(), d);
        }
        if let Some(c) = st.docs.get(&(m.clone(), keys::CARDS.to_string()))
            && doc::envelope(Kind::Cards, &c.value) != Envelope::Unreadable
        {
            out.cards.insert(m.clone(), doc::cards(&c.value));
        }
    }
    out
}

/// The cores whose regions the canvas document may show in place of the
/// old documents (see the module's notes), or `None`: build from the old
/// documents.
pub(crate) fn fresh(m: &Model, s: &Snapshot, docs: &BTreeMap<Machine, Docs>) -> Option<BTreeSet<String>> {
    let mut only = BTreeSet::new();
    for (mach, d) in docs {
        let core = s.cores.core_of(mach)?;
        let rec = m.imported.get(core)?;
        if !d.usable || rec.partial || rec.docs != d.versions {
            return None;
        }
        only.insert(core.to_string());
    }
    if only.is_empty() || !places_agree(m, s) {
        return None;
    }
    Some(only)
}

/// Whether every node with usable entries in the documents read is placed
/// in the copy where this client's own ranking of those entries puts it.
/// A copy another core imported ranked them as that core, and with other
/// documents (a region this client doesn't see, a machine since removed):
/// it may have chosen an entry this client can't show, where the old
/// documents show another.
fn places_agree(m: &Model, s: &Snapshot) -> bool {
    struct F<'a> {
        core: &'a str,
        doc: String,
        home: bool,
        id: &'a str,
        placed: u64,
    }
    let mut by_node: BTreeMap<NodeRef, Vec<F>> = BTreeMap::new();
    for src in &s.regions {
        let Some(core) = s.cores.core_of(&src.key.machine) else { continue };
        if doc::envelope(Kind::Region, &src.value) == Envelope::Unreadable {
            continue;
        }
        for (key, e) in RegionData::parse(&src.value).nodes {
            let r = NodeRef::parse(&key);
            if let Some(e) = e.filter(|_| r.is_known()) {
                by_node.entry(r).or_default().push(F { core, doc: src.key.doc(), home: src.key.is_home(), id: src.key.id.as_str(), placed: e.placed });
            }
        }
    }
    by_node.iter().all(|(r, found)| {
        let cands: Vec<Cand> = found.iter().map(|f| Cand { core: f.core, doc: &f.doc, home: f.home, placed: f.placed }).collect();
        let Some(w) = rank::winner(&s.cores.local, r.core().unwrap_or(""), &cands) else { return true };
        let f = &found[w];
        let Some(Some(p)) = m.place.get(&r.key()) else { return false };
        let spot = if f.home { p.r.is_none() && p.home.as_deref() == Some(f.core) } else { p.r.as_deref() == Some(f.id) };
        spot && p.at == f.placed
    })
}

/// Whether the copy already holds every machine's documents as read (the
/// app's import has nothing to do).
pub(crate) fn current(m: &Model, s: &Snapshot, docs: &BTreeMap<Machine, Docs>) -> bool {
    docs.iter().all(|(mach, d)| match s.cores.core_of(mach) {
        Some(core) => m.imported.get(core).is_some_and(|r| r.docs == d.versions),
        // Not unique: never imported.
        None => true,
    })
}

/// One usable known-kind entry, as [`crate::canvas::build`] ranks them.
struct Found<'a> {
    src: usize,
    core: &'a str,
    doc: String,
    entry: doc::Entry,
}

/// A region read, with what the import made of it.
struct Src<'a> {
    src: &'a RegionSrc,
    core: &'a str,
    data: Option<RegionData>,
    /// A project's frame: its entries are measured from it in the old
    /// documents, and are absolute in the canvas document.
    frame: Option<Rect>,
    /// `Some(id)`: written (a project or workspace); `None`: `home`, or not imported.
    id: Option<&'a str>,
}

/// Import this client's read of the old documents (`s.regions`, grouped
/// by machine in `docs`; `s.cores.local` is the importing core) into the
/// canvas document. Pure, and safe to apply twice: every key is written
/// only when it doesn't hold its value already.
pub(crate) fn apply(d: &LoroDoc, s: &Snapshot, docs: &BTreeMap<Machine, Docs>) -> Result<(), Error> {
    let me = s.cores.local.as_str();
    let cur = sm::read(d);
    let mut partial: BTreeSet<&str> = BTreeSet::new();

    // 1. Projects and workspaces.
    let mut srcs: Vec<Src> = Vec::new();
    // Ids written in this pass, by core: the first core read keeps one two cores have.
    let mut claimed: BTreeMap<&str, &str> = BTreeMap::new();
    for src in &s.regions {
        let Some(core) = s.cores.core_of(&src.key.machine) else { continue };
        let readable = doc::envelope(Kind::Region, &src.value) != Envelope::Unreadable && !src.value.is_null();
        let data = readable.then(|| RegionData::parse(&src.value));
        let mut out = Src { src, core, data, frame: None, id: None };
        if !src.key.is_home() {
            let id = src.key.id.as_str();
            let mine = |a: &sm::Area| a.core.as_deref() == Some(core);
            match &out.data {
                Some(data) => {
                    let project = data.meta.get(META_KIND).is_some_and(|k| k == KIND_PROJECT);
                    let (same, other) = if project { (&cur.projects, &cur.regions) } else { (&cur.regions, &cur.projects) };
                    let taken = other.get(id).is_some_and(|a| a.created.is_some() || a.deleted) || same.get(id).is_some_and(|a| a.deleted || (a.created.is_some() && !mine(a)));
                    let clash = claimed.get(id).is_some_and(|c| *c != core);
                    if taken || clash || !keys::valid_region_id(id) {
                        partial.insert(core);
                    } else {
                        if project {
                            out.frame = Some(data.rect.unwrap_or(sm::DEFAULT_RECT));
                        }
                        write_region(d, id, project, data, same.get(id), core, src.ms)?;
                        claimed.insert(id, core);
                        out.id = Some(id);
                    }
                }
                // Deleted: its document reads `null` (a read, not a listing).
                None if src.value.is_null() && src.version > 0 => {
                    for (map, areas) in [(sm::PROJECTS, &cur.projects), (sm::REGIONS, &cur.regions)] {
                        if areas.get(id).is_some_and(|a| a.live() && mine(a)) {
                            sm::set(&d.get_map(map), &format!("{id}/deleted"), sm::ms_value(src.ms.max(1)))?;
                        }
                    }
                }
                None => {}
            }
        }
        srcs.push(out);
    }
    // A project's entries, made absolute.
    let spot = |x: &Src, p: (f64, f64)| x.frame.map_or(p, |r| crate::canvas::abs(r, p));

    // 2. Each node's entries, as `canvas::build` ranks them.
    let mut by_node: BTreeMap<NodeRef, Vec<Found>> = BTreeMap::new();
    let mut unknown: BTreeMap<String, Vec<(usize, Value)>> = BTreeMap::new();
    for (i, x) in srcs.iter().enumerate() {
        let Some(data) = &x.data else { continue };
        for (key, entry) in &data.nodes {
            let r = NodeRef::parse(key);
            match (&r, entry) {
                (NodeRef::Other(_), _) => {
                    let raw = x.src.value.get("nodes").and_then(|n| n.get(key)).cloned().unwrap_or(Value::Null);
                    unknown.entry(key.clone()).or_default().push((i, raw));
                }
                (_, Some(e)) => by_node.entry(r).or_default().push(Found { src: i, core: x.core, doc: x.src.key.doc(), entry: e.clone() }),
                (_, None) => {}
            }
        }
    }
    let place = d.get_map(sm::PLACE);
    let mut done: BTreeSet<String> = BTreeSet::new();
    for (r, found) in &by_node {
        let cands: Vec<Cand> = found.iter().map(|f| Cand { core: f.core, doc: &f.doc, home: srcs[f.src].src.key.is_home(), placed: f.entry.placed }).collect();
        let Some(w) = rank::winner(me, r.core().unwrap_or(""), &cands) else { continue };
        let f = &found[w];
        let x = &srcs[f.src];
        let key = r.key();
        done.insert(key.clone());
        let into = match (x.src.key.is_home(), x.id) {
            (true, _) => None,
            (false, Some(id)) => Some(id),
            // Its region wasn't imported.
            (false, None) => {
                partial.insert(x.core);
                continue;
            }
        };
        let pos = f.entry.pos.map(|p| spot(x, p));
        write_spot(&place, &key, into, pos, f.entry.placed, into.is_none().then_some(x.core))?;
        write_fields(d, &key, &f.entry)?;
    }
    // Unknown kinds: today each entry is drawn; here the first, in drawing order.
    for (key, mut at) in unknown {
        at.sort_by(|a, b| {
            let (x, y) = (&srcs[a.0].src, &srcs[b.0].src);
            (!x.key.is_home(), x.ms, &x.key).cmp(&(!y.key.is_home(), y.ms, &y.key))
        });
        if at.len() > 1 {
            partial.extend(at.iter().map(|(i, _)| srcs[*i].core));
        }
        let Some((i, raw)) = at.into_iter().next() else { continue };
        let x = &srcs[i];
        let into = match (x.src.key.is_home(), x.id) {
            (true, _) => None,
            (false, Some(id)) => Some(id),
            (false, None) => {
                partial.insert(x.core);
                continue;
            }
        };
        done.insert(key.clone());
        let pos = raw.get("x").and_then(Value::as_f64).zip(raw.get("y").and_then(Value::as_f64)).map(|(x, y)| (doc::clamp_pos(x), doc::clamp_pos(y)));
        let pos = pos.map(|p| spot(x, p));
        write_spot(&place, &key, into, pos, 0, into.is_none().then_some(x.core))?;
        let label: Option<String> = raw.get("label").and_then(Value::as_str).map(|l| l.chars().take(doc::MAX_LABEL).collect());
        put(&d.get_map(sm::LAYOUT), &format!("label/{key}"), label.map(LoroValue::from))?;
    }

    // 3. Placements the documents read no longer hold: unplaced.
    let read: BTreeSet<(&str, String)> = srcs.iter().filter(|x| x.data.is_some() || x.src.value.is_null()).map(|x| (x.core, x.src.key.doc())).collect();
    for (key, p) in &cur.place {
        let Some(p) = p.as_ref().filter(|_| !done.contains(key)) else { continue };
        let from = match (&p.r, &p.home) {
            (Some(id), _) => cur.projects.get(id).or_else(|| cur.regions.get(id)).and_then(|a| a.core.as_deref()).map(|c| (c, keys::region_doc(id))),
            (None, Some(h)) => Some((h.as_str(), keys::region_doc(keys::HOME))),
            // Not the import's.
            (None, None) => None,
        };
        if from.is_some_and(|(c, name)| read.contains(&(c, name))) {
            sm::del(&place, key)?;
        }
    }

    // 4. What was read, per core.
    let imported = d.get_map(sm::IMPORTED);
    for (mach, dd) in docs {
        let Some(core) = s.cores.core_of(mach) else { continue };
        let home = srcs.iter().find(|x| x.core == core && x.src.key.is_home()).and_then(|x| x.data.as_ref());
        let mut v: Vec<(String, LoroValue)> =
            vec![("docs".into(), LoroValue::Map(LoroMapValue::from(dd.versions.iter().map(|(k, n)| (k.clone(), sm::ms_value(*n))).collect::<Vec<_>>()))), ("by".into(), me.into())];
        if partial.contains(core) {
            v.push(("partial".into(), true.into()));
        }
        if let Some(h) = home {
            let mut hv: Vec<(String, LoroValue)> =
                vec![("meta".into(), LoroValue::Map(LoroMapValue::from(h.meta.iter().map(|(k, m)| (k.clone(), LoroValue::from(m.as_str()))).collect::<Vec<_>>())))];
            if let Some(c) = &h.color {
                hv.push(("color".into(), c.as_str().into()));
            }
            v.push(("home".into(), LoroValue::Map(LoroMapValue::from(hv))));
        }
        sm::set(&imported, core, LoroValue::Map(LoroMapValue::from(v)))?;
    }
    d.commit();
    Ok(())
}

/// Set a key, or remove it (`None`).
fn put(m: &loro::LoroMap, key: &str, v: Option<LoroValue>) -> Result<(), Error> {
    match v {
        Some(v) => sm::set(m, key, v),
        None => sm::del(m, key),
    }
}

/// A project's or workspace's own keys, as its document has them.
fn write_region(d: &LoroDoc, id: &str, project: bool, data: &RegionData, was: Option<&sm::Area>, core: &str, ms: u64) -> Result<(), Error> {
    let map = d.get_map(if project { sm::PROJECTS } else { sm::REGIONS });
    let k = |f: &str| format!("{id}/{f}");
    sm::set(&map, &k("name"), data.name.as_str())?;
    put(&map, &k("color"), data.color.as_deref().map(LoroValue::from))?;
    put(&map, &k("rect"), data.rect.map(sm::rect_value))?;
    let mut meta = data.meta.clone();
    if project {
        meta.remove(META_KIND);
    } else {
        put(&map, &k("project"), meta.remove(META_PROJECT).map(LoroValue::from))?;
    }
    for old in was.map(|a| a.meta.keys()).into_iter().flatten().filter(|m| !meta.contains_key(*m)) {
        sm::del(&map, &k(&format!("meta/{old}")))?;
    }
    for (mk, mv) in &meta {
        sm::set(&map, &k(&format!("meta/{mk}")), mv.as_str())?;
    }
    put(&map, &k("by"), data.created.by.as_deref().map(LoroValue::from))?;
    put(&map, &k("op"), data.created.op.as_deref().map(LoroValue::from))?;
    sm::set(&map, &k("core"), core)?;
    sm::set(&map, &k("created"), sm::ms_value(ms))
}

/// A node's placement: in `into` (`None`: the Inbox of `home`'s core), at
/// `pos` from its origin, stamped `at`. Fields a newer client wrote stay.
fn write_spot(place: &loro::LoroMap, key: &str, into: Option<&str>, pos: Option<(f64, f64)>, at: u64, home: Option<&str>) -> Result<(), Error> {
    sm::write_place(place, key, |v| {
        for f in ["r", "x", "y", "h"] {
            v.remove(f);
        }
        if let Some(r) = into {
            v.insert("r".into(), r.into());
        }
        if let Some((x, y)) = pos {
            v.insert("x".into(), x.into());
            v.insert("y".into(), y.into());
        }
        if let Some(h) = home {
            v.insert("h".into(), h.into());
        }
        v.insert("at".into(), sm::ms_value(at));
    })
}

/// A node's layout fields, label and pins, as its entry has them.
fn write_fields(d: &LoroDoc, key: &str, e: &doc::Entry) -> Result<(), Error> {
    let layout = d.get_map(sm::LAYOUT);
    let f = |field: &str, v: Option<LoroValue>| put(&layout, &format!("{field}/{key}"), v);
    f("cols", e.cols.map(LoroValue::from))?;
    f("rows", e.rows.map(LoroValue::from))?;
    f("min", e.min.map(LoroValue::from))?;
    f("min_workers", e.min_workers.map(LoroValue::from))?;
    f("lock_workers", e.lock_workers.map(LoroValue::from))?;
    f("font", e.font.map(LoroValue::from))?;
    f("w", e.w.map(LoroValue::from))?;
    f("h", e.h.map(LoroValue::from))?;
    f("filter", e.filter.as_deref().map(LoroValue::from))?;
    f("label", e.label.as_deref().map(LoroValue::from))?;
    let pins = d.get_map(sm::PINS);
    let before = sm::pins_of(&pins, key);
    for (path, (k, _)) in &before {
        if !e.items.contains_key(path) {
            sm::del(&pins, k)?;
        }
    }
    for (path, p) in &e.items {
        let k = before.get(path).map(|(k, _)| k.clone()).unwrap_or_else(|| sm::pin_key(key, path));
        let v = LoroValue::Map(LoroMapValue::from(vec![("x".to_string(), p.x.into()), ("y".to_string(), p.y.into()), ("at".to_string(), sm::ms_value(p.at))]));
        sm::set(&pins, &k, v)?;
    }
    Ok(())
}

// ----- the app's import -----

/// The app's import, at the start of each relay round: when what this
/// client read of the old documents isn't what this core's copy says it
/// imported, import it into that copy. A failure is logged when it
/// changes, and tried again on the next round.
pub(crate) async fn round(inner: &Inner) {
    let model = sync_model(inner);
    let (old, cores) = {
        let st = inner.lock();
        (old(&st), st.cores.clone())
    };
    // Nothing was ever written: nothing to import.
    if old.docs.values().all(|d| d.versions.values().all(|v| *v == 0)) {
        return;
    }
    let snap = Snapshot { cores, regions: old.srcs.iter().collect(), terminals: Vec::new(), cards: BTreeMap::new() };
    if model.as_deref().is_some_and(|m| current(m, &snap, &old.docs)) {
        return;
    }
    let r = inner.update_sync(&Machine::Local, |d| apply(d, &snap, &old.docs)).await;
    let now = r.err();
    let before = std::mem::replace(&mut inner.lock().import, now.clone());
    if now != before {
        match &now {
            Some(e) => eprintln!("bg import: {}", crate::clean(&e.to_string())),
            None => eprintln!("bg import: the old documents are imported again"),
        }
    }
}

/// This core's `bg-sync`, parsed, if it was read and loads; kept per
/// version, so it is decoded once.
pub(crate) fn sync_model(inner: &Inner) -> Option<std::sync::Arc<Model>> {
    let (value, version, peer) = {
        let st = inner.lock();
        let c = st.docs.get(&(Machine::Local, syncstore::NAME.to_string()))?;
        if let Some((v, m)) = &st.sync_model
            && *v == c.version
        {
            return m.clone();
        }
        (c.value.clone(), c.version, syncstore::peer_of(&st.cores.local)?)
    };
    // A newer schema may mean something else by the same keys: not read.
    let m = (doc::envelope(Kind::Sync, &value) == Envelope::Ok)
        .then(|| syncstore::load(&syncstore::what(&Machine::Local), &value, peer).ok())
        .flatten()
        .map(|d| std::sync::Arc::new(sm::read(&d)));
    inner.lock().sync_model = Some((version, m.clone()));
    m
}

#[cfg(test)]
mod tests;
