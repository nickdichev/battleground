//! The import of the old region documents into `bg-sync`
//! (`docs/plans/sync-engine.md`, items S4 and S5).
//!
//! **The import** writes today's region documents, as a client read them,
//! into the canvas document (`bg-sync`, [`crate::syncmodel`]): each
//! project and workspace with its fields, and each node once, where
//! today's canvas shows it ([`crate::rank`] picks among its entries, with
//! the importing core as "here"), with its layout fields, label and pins.
//! It is [`apply`], pure and safe to apply twice.
//!
//! **Only what the copy doesn't have yet.** Since S5 every write goes to
//! `bg-sync`, so the copy may already be newer than the old documents: a
//! project or workspace already in it is left as it is; a node's
//! placement is written only on its core's first import (no record yet),
//! and only when the copy has none or an older one (its `at` below the
//! entry's `placed`); layout fields, labels and pins only where the copy
//! has none. Nothing the copy holds is taken out, with one exception: a
//! project or workspace that an earlier import of its core brought in, and
//! whose own document now reads as deleted (`null`, version above 0, read
//! from its reachable core), is marked deleted. A listing never deletes: a
//! stale or unreadable index leaves every region as it is (AGENTS.md: only
//! a read of the document itself proves it gone).
//!
//! **What it records**, per core, in `imported` (S1's model): the version
//! of each document it imported (`bg-regions`, `home`, each listed region),
//! the importing core, whether something of them couldn't be imported
//! (`partial`: a region id another core has, a region whose kind changed,
//! one unknown-kind key in two regions, a document of a newer schema or not
//! ours), and that core's `home`.
//!
//! **Once per core, by the app.** The app (the client that relays,
//! [`crate::Options::relay`]) imports a machine's old documents into its
//! own core's copy, at the start of a relay round, while its copy has no
//! record for that core or the documents aren't frozen yet ([`round`]); a
//! core whose old documents were never written is left alone. It freezes
//! them first ([`doc::FROZEN`]: `"v": 2`, written at the version read,
//! region documents before the index), then imports what it froze: after
//! the freeze an older client's write is refused loudly. The relay carries
//! the copy to every machine. A machine not reachable yet is imported once
//! it is.
//!
//! **Reading never writes it.** A client reading the canvas applies the
//! import of every machine still to be imported (as above) to its copy in
//! memory, never saved ([`sync_model`]): so `bgr`'s read-only commands
//! stay read-only, and the canvas shows the old documents' content until
//! the app has imported it. **A canvas write carries it** ([`Carry`]):
//! the same import goes into the copy with the write, in one save, so a
//! region `bgr` acts on is there; it freezes nothing (only the app does).
//! What an older client writes to the old documents before the freeze is
//! kept where the rules above allow (a new region; a move, while its core
//! had no record), and lost where they don't (a region's fields, a move
//! once its core was imported, a layout field already there).

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use battleground_hcclient::Machine;
use loro::{LoroDoc, LoroMapValue, LoroValue};
use serde_json::{Value, json};

use crate::canvas::{KIND_PROJECT, META_KIND, META_PROJECT, RegionSrc, Snapshot};
use crate::doc::{self, CardData, Envelope, Kind, Rect, RegionData};
use crate::engine::{Cached, Inner, Shared};
use crate::keys::{self, Cores, NodeRef};
use crate::rank::{self, Cand};
use crate::syncmodel::{self as sm, Model};
use crate::{Error, syncstore};

/// One machine's old documents as read: each that its regions were built
/// from (`bg-regions`, `home`, every listed region read), by name, with
/// its version; and the ids its index lists, when it was read and is a
/// listing this client reads (ours, or frozen).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Docs {
    pub versions: BTreeMap<String, u64>,
    pub listed: Option<BTreeSet<String>>,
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
        let mut d = Docs::default();
        let ix = st.docs.get(&(m.clone(), keys::INDEX.to_string()));
        if let Some(c) = ix {
            d.versions.insert(keys::INDEX.into(), c.version);
            if matches!(doc::envelope(Kind::Regions, &c.value), Envelope::Ok | Envelope::Absent | Envelope::Newer(doc::FROZEN)) {
                let ids = c.value.get("regions").and_then(Value::as_object).map(|r| r.keys().cloned().collect()).unwrap_or_default();
                d.listed = Some(ids);
            }
        }
        let listed: Vec<(String, u64)> = ix.map(|c| doc::index_entries(&c.value)).unwrap_or_default();
        let mut ids: Vec<(String, u64)> = listed.into_iter().filter(|(id, _)| id != keys::HOME).collect();
        ids.push((keys::HOME.to_string(), 0));
        for (id, ms) in ids {
            let name = keys::region_doc(&id);
            if let Some(c) = st.docs.get(&(m.clone(), name.clone())) {
                d.versions.insert(name, c.version);
                out.srcs.push(RegionSrc { key: keys::RegionKey::new(m.clone(), id), version: c.version, value: c.value.clone(), ms });
            }
        }
        // A region an older client deleted reads `null` (written before it
        // is unlisted): read even though the index no longer lists it, so the
        // delete is seen. Never a listing's absence: a live document the
        // index leaves out (a stale index) is not used.
        let listed_names: BTreeSet<String> = d.versions.keys().cloned().collect();
        for ((cm, name), c) in st.docs.iter() {
            let Some(id) = name.strip_prefix("bg-r-") else { continue };
            if cm != m || listed_names.contains(name) || id == keys::HOME || !c.value.is_null() || c.version == 0 {
                continue;
            }
            d.versions.insert(name.clone(), c.version);
            out.srcs.push(RegionSrc { key: keys::RegionKey::new(m.clone(), id.to_string()), version: c.version, value: Value::Null, ms: 0 });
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

/// Whether an index, as read, is frozen ([`doc::FROZEN`]) or isn't one
/// this client can import: nothing more comes from that core's old
/// documents.
pub(crate) fn settled(index: &Value) -> bool {
    matches!(doc::envelope(Kind::Regions, index), Envelope::Newer(_) | Envelope::Unreadable)
}

/// The machines read whose old documents are still to be imported into
/// `m` (no record for their core, or their index isn't frozen), with their
/// core ids. A machine whose core id isn't unique here is never imported.
pub(crate) fn pending(m: Option<&Model>, cores: &Cores, docs: &BTreeMap<Machine, Docs>, index: impl Fn(&Machine) -> Option<Value>) -> BTreeMap<Machine, String> {
    let mut out = BTreeMap::new();
    for (mach, d) in docs {
        let Some(core) = cores.core_of(mach) else { continue };
        // Never written (by an older client): nothing to import or freeze.
        if d.versions.values().all(|v| *v == 0) {
            continue;
        }
        let recorded = m.is_some_and(|m| m.imported.contains_key(core));
        let frozen = index(mach).is_some_and(|v| settled(&v));
        if !(recorded && frozen) {
            out.insert(mach.clone(), core.to_string());
        }
    }
    out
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
    /// `Some(id)`: a project or workspace in the copy (written now, or
    /// already); `None`: `home`, or not imported.
    id: Option<&'a str>,
}

/// Import this client's read of the old documents (`s.regions`, grouped
/// by machine in `docs`; `s.cores.local` is the importing core) into the
/// canvas document: only what the copy doesn't have yet (see the module's
/// notes). Pure, and safe to apply twice: every key is written only when
/// it doesn't hold its value already.
pub(crate) fn apply(d: &LoroDoc, s: &Snapshot, docs: &BTreeMap<Machine, Docs>) -> Result<(), Error> {
    let me = s.cores.local.as_str();
    let cur = sm::read(d);
    let mut partial: BTreeSet<&str> = BTreeSet::new();

    // 1. Projects and workspaces.
    let mut srcs: Vec<Src> = Vec::new();
    // Ids taken in this pass, by core: the first core read keeps one two cores have.
    let mut claimed: BTreeMap<&str, &str> = BTreeMap::new();
    for src in &s.regions {
        let Some(core) = s.cores.core_of(&src.key.machine) else { continue };
        // Ours, or frozen (`null`, unreadable and newer schemas: not imported).
        let readable = matches!(doc::envelope(Kind::Region, &src.value), Envelope::Ok | Envelope::Newer(doc::FROZEN));
        let data = readable.then(|| RegionData::parse(&src.value));
        let mut out = Src { src, core, data, frame: None, id: None };
        // Another machine's, read only to rank its entries (step 2).
        if !docs.contains_key(&src.key.machine) {
            srcs.push(out);
            continue;
        }
        if !src.key.is_home() {
            let id = src.key.id.as_str();
            let mine = |a: &sm::Area| a.core.as_deref() == Some(core);
            match &out.data {
                Some(data) => {
                    let project = data.meta.get(META_KIND).is_some_and(|k| k == KIND_PROJECT);
                    let (same, other) = if project { (&cur.projects, &cur.regions) } else { (&cur.regions, &cur.projects) };
                    let taken = |a: &&sm::Area| a.created.is_some() || a.deleted;
                    let there = same.get(id).filter(taken);
                    let clash =
                        other.get(id).filter(taken).is_some() || there.is_some_and(|a| !mine(a)) || claimed.get(id).is_some_and(|c| *c != core) || !keys::valid_region_id(id);
                    if clash {
                        partial.insert(core);
                    } else {
                        if project {
                            out.frame = Some(data.rect.unwrap_or(sm::DEFAULT_RECT));
                        }
                        // In the copy already (an earlier import, edited since
                        // or not): left as it is.
                        if there.is_none() {
                            write_region(d, id, project, data, core, src.ms)?;
                        }
                        claimed.insert(id, core);
                        out.id = Some(id);
                    }
                }
                // Deleted: its document reads `null` (a read, not a listing).
                None if src.value.is_null() && src.version > 0 => mark_deleted(d, &cur, id, core, src.ms)?,
                None if src.value.is_null() => {}
                // A newer schema, or not ours: not imported.
                None => {
                    partial.insert(core);
                }
            }
        }
        srcs.push(out);
    }
    // A project's entries, made absolute.
    let spot = |x: &Src, p: (f64, f64)| x.frame.map_or(p, |r| crate::canvas::abs(r, p));

    // 2. Each node's entries, ranked as `canvas::build` ranks them (every
    // document read), written only when the winner is on a core imported
    // for the first time (no record yet). After that the copy is where
    // nodes are moved, placed and taken out (a node taken out must stay
    // out), so an older client's moves on the old documents since are not
    // imported (decision 4 of the plan: every machine is updated together).
    let first: BTreeSet<&str> = docs.keys().filter_map(|m| s.cores.core_of(m)).filter(|c| !cur.imported.contains_key(*c)).collect();
    let mut by_node: BTreeMap<NodeRef, Vec<Found>> = BTreeMap::new();
    let mut unknown: BTreeMap<String, Vec<(usize, Value)>> = BTreeMap::new();
    for (i, x) in srcs.iter().enumerate() {
        let Some(data) = &x.data else { continue };
        for (key, entry) in &data.nodes {
            let r = NodeRef::parse(key);
            match (&r, entry) {
                (NodeRef::Other(_), _) => {
                    let raw = x.src.value.get("nodes").and_then(|n| n.get(key)).cloned().unwrap_or(Value::Null);
                    if first.contains(x.core) {
                        unknown.entry(key.clone()).or_default().push((i, raw));
                    }
                }
                (_, Some(e)) => by_node.entry(r).or_default().push(Found { src: i, core: x.core, doc: x.src.key.doc(), entry: e.clone() }),
                (_, None) => {}
            }
        }
    }
    let place = d.get_map(sm::PLACE);
    for (r, found) in &by_node {
        let cands: Vec<Cand> = found.iter().map(|f| Cand { core: f.core, doc: &f.doc, home: srcs[f.src].src.key.is_home(), placed: f.entry.placed }).collect();
        let Some(w) = rank::winner(me, r.core().unwrap_or(""), &cands) else { continue };
        let f = &found[w];
        let x = &srcs[f.src];
        if !first.contains(x.core) {
            continue;
        }
        let key = r.key();
        let into = match (x.src.key.is_home(), x.id) {
            (true, _) => None,
            (false, Some(id)) => Some(id),
            // Its region wasn't imported.
            (false, None) => {
                partial.insert(x.core);
                continue;
            }
        };
        // The copy's placement is as new or newer (a move since, or this import already).
        let newer = |p: &sm::Place| p.at >= f.entry.placed;
        if !cur.place.get(&key).is_some_and(|p| p.as_ref().is_some_and(newer)) {
            let pos = f.entry.pos.map(|p| spot(x, p));
            write_spot(&place, &key, into, pos, f.entry.placed, into.is_none().then_some(x.core))?;
        }
        fill_fields(d, &key, &f.entry)?;
    }
    // Unknown kinds: today each entry is drawn; here the first, in drawing order.
    let layout = d.get_map(sm::LAYOUT);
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
        if cur.place.contains_key(&key) {
            continue;
        }
        let pos = raw.get("x").and_then(Value::as_f64).zip(raw.get("y").and_then(Value::as_f64)).map(|(x, y)| (doc::clamp_pos(x), doc::clamp_pos(y)));
        let pos = pos.map(|p| spot(x, p));
        write_spot(&place, &key, into, pos, 0, into.is_none().then_some(x.core))?;
        let label: Option<String> = raw.get("label").and_then(Value::as_str).map(|l| l.chars().take(doc::MAX_LABEL).collect());
        if let Some(l) = label {
            fill(&layout, &format!("label/{key}"), l.into())?;
        }
    }

    // 3. What was read, per core.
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

/// Mark a live project or workspace made on `core` deleted.
fn mark_deleted(d: &LoroDoc, cur: &Model, id: &str, core: &str, ms: u64) -> Result<(), Error> {
    for (map, areas) in [(sm::PROJECTS, &cur.projects), (sm::REGIONS, &cur.regions)] {
        if areas.get(id).is_some_and(|a| a.live() && a.core.as_deref() == Some(core)) {
            sm::set(&d.get_map(map), &format!("{id}/deleted"), sm::ms_value(ms.max(1)))?;
        }
    }
    Ok(())
}

/// Set a key, or remove it (`None`).
fn put(m: &loro::LoroMap, key: &str, v: Option<LoroValue>) -> Result<(), Error> {
    match v {
        Some(v) => sm::set(m, key, v),
        None => sm::del(m, key),
    }
}

/// Set a key the copy doesn't have.
fn fill(m: &loro::LoroMap, key: &str, v: LoroValue) -> Result<(), Error> {
    if m.get(key).is_none() { sm::set(m, key, v) } else { Ok(()) }
}

/// A project's or workspace's own keys, as its document has them.
fn write_region(d: &LoroDoc, id: &str, project: bool, data: &RegionData, core: &str, ms: u64) -> Result<(), Error> {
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

/// A node's layout fields, label and pins, as its entry has them, where
/// the copy has none.
fn fill_fields(d: &LoroDoc, key: &str, e: &doc::Entry) -> Result<(), Error> {
    let layout = d.get_map(sm::LAYOUT);
    let f = |field: &str, v: Option<LoroValue>| match v {
        Some(v) => fill(&layout, &format!("{field}/{key}"), v),
        None => Ok(()),
    };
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
    for (path, p) in &e.items {
        if before.contains_key(path) {
            continue;
        }
        let v = LoroValue::Map(LoroMapValue::from(vec![("x".to_string(), p.x.into()), ("y".to_string(), p.y.into()), ("at".to_string(), sm::ms_value(p.at))]));
        sm::set(&pins, &sm::pin_key(key, path), v)?;
    }
    Ok(())
}

// ----- the app's import, and the freeze -----

/// The value that freezes an old document, or `None` when there is nothing
/// to freeze: one of our schema gets `"v": 2`; an absent index or `home`
/// gets an empty frozen one (so an older client can't make it either); a
/// deleted region (`null`), one frozen already or newer, and one not ours
/// are left as they are.
pub(crate) fn frozen_value(name: &str, v: &Value) -> Option<Value> {
    let kind = Kind::of_name(name).filter(|k| matches!(k, Kind::Regions | Kind::Region))?;
    match doc::envelope(kind, v) {
        Envelope::Ok => {
            let mut o = doc::begin(kind, v);
            o.insert("v".into(), doc::FROZEN.into());
            Some(Value::Object(o))
        }
        Envelope::Absent if name == keys::INDEX || name == keys::region_doc(keys::HOME) => Some(json!({"bg": kind.as_str(), "v": doc::FROZEN})),
        _ => None,
    }
}

impl Inner {
    /// Freeze one old document at the version read now.
    async fn freeze_doc(&self, m: &Machine, name: &str, started: Instant) -> Result<(), Error> {
        loop {
            let c = self.read(m, name).await?;
            let Some(v) = frozen_value(name, &c.value) else { return Ok(()) };
            if self.set_at(m, name, &v, c.version).await? {
                return Ok(());
            }
            if started.elapsed() >= self.o.conflict_budget {
                return Err(Error::Busy);
            }
        }
    }

    /// Freeze a machine's old documents: each listed region and `home`,
    /// then the index at the version whose listing was frozen (a region an
    /// older client lists meanwhile makes that a conflict: again).
    pub(crate) async fn freeze(&self, m: &Machine) -> Result<(), Error> {
        let started = Instant::now();
        loop {
            self.load_regions(m).await?;
            let ix: Cached = self.cached(m, keys::INDEX).ok_or_else(|| Error::NotFound { what: format!("{} on {m}", keys::INDEX) })?;
            let Some(v) = frozen_value(keys::INDEX, &ix.value) else { return Ok(()) };
            let mut names: Vec<String> = doc::index_entries(&ix.value).into_iter().map(|(id, _)| keys::region_doc(&id)).collect();
            names.push(keys::region_doc(keys::HOME));
            for name in names {
                self.freeze_doc(m, &name, started).await?;
            }
            if self.set_at(m, keys::INDEX, &v, ix.version).await? {
                return Ok(());
            }
            if started.elapsed() >= self.o.conflict_budget {
                return Err(Error::Busy);
            }
        }
    }
}

/// The old documents a client has read, owned: what the import still to
/// be done is applied from ([`Carry::apply`]).
#[derive(Clone)]
pub(crate) struct Carry {
    cores: Cores,
    srcs: Vec<RegionSrc>,
    docs: BTreeMap<Machine, Docs>,
    /// Each machine's index as read.
    indexes: BTreeMap<Machine, Value>,
}

impl Carry {
    /// Everything read, from the cache.
    pub(crate) fn of(st: &Shared) -> Carry {
        let old = old(st);
        let indexes = old.docs.keys().filter_map(|m| Some((m.clone(), st.docs.get(&(m.clone(), keys::INDEX.to_string()))?.value.clone()))).collect();
        Carry { cores: st.cores.clone(), srcs: old.srcs, docs: old.docs, indexes }
    }

    /// Importing only these machines' (every region read still ranks).
    fn only(mut self, keep: &BTreeSet<Machine>) -> Carry {
        self.docs.retain(|m, _| keep.contains(m));
        self
    }

    /// The machines still to be imported into `d` ([`pending`]).
    fn pending(&self, d: &Model) -> BTreeMap<Machine, String> {
        pending(Some(d), &self.cores, &self.docs, |m| self.indexes.get(m).cloned())
    }

    /// Import into `d` the old documents of every machine still to be
    /// imported into it. Pure, safe to apply twice.
    pub(crate) fn apply(&self, d: &LoroDoc) -> Result<(), Error> {
        let todo = self.pending(&sm::read(d));
        self.apply_to(d, |m| todo.contains_key(m))
    }

    /// Import into `d` every machine's old documents held here (the
    /// app's import, of what it just froze: recorded again at the frozen
    /// versions, with what an older client wrote before the freeze).
    fn apply_all(&self, d: &LoroDoc) -> Result<(), Error> {
        self.apply_to(d, |_| true)
    }

    fn apply_to(&self, d: &LoroDoc, take: impl Fn(&Machine) -> bool) -> Result<(), Error> {
        let todo: BTreeSet<&Machine> = self.docs.keys().filter(|m| take(m)).collect();
        if todo.is_empty() {
            return Ok(());
        }
        let docs: BTreeMap<Machine, Docs> = self.docs.iter().filter(|(m, _)| todo.contains(m)).map(|(m, x)| (m.clone(), x.clone())).collect();
        // Every region read ranks (as `canvas::build`); only these machines' are imported.
        let srcs: Vec<&RegionSrc> = self.srcs.iter().collect();
        let snap = Snapshot { cores: self.cores.clone(), regions: srcs, terminals: Vec::new(), cards: BTreeMap::new() };
        apply(d, &snap, &docs)
    }
}

/// This core's copy as stored (no import applied), if it loads.
fn stored(inner: &Inner) -> Option<Model> {
    let (value, peer) = {
        let st = inner.lock();
        let c = st.docs.get(&(Machine::Local, syncstore::NAME.to_string()))?;
        (c.value.clone(), syncstore::peer_of(&st.cores.local)?)
    };
    if !matches!(doc::envelope(Kind::Sync, &value), Envelope::Ok | Envelope::Absent) {
        return None;
    }
    syncstore::load(&syncstore::what(&Machine::Local), &value, peer).ok().map(|d| sm::read(&d))
}

/// Whether `m`'s old documents are to be read: its index isn't frozen, or
/// this core's copy (as stored) has no record of it, or the copy doesn't
/// load (the canvas is then built from them).
pub(crate) fn wanted(inner: &Inner, m: &Machine, index: &Value) -> bool {
    let core = inner.lock().cores.core_of(m).map(String::from);
    let recorded = core.is_some_and(|c| stored(inner).is_some_and(|s| s.imported.contains_key(&c)));
    !(recorded && settled(index))
}

/// The app's import, at the start of each relay round: each usable machine
/// still to be imported ([`pending`]) is frozen, then what was frozen is
/// imported into this core's copy. A failure is logged when it changes,
/// and tried again on the next round.
pub(crate) async fn round(inner: &Inner) {
    let Some(model) = stored(inner) else { return };
    let todo: Vec<Machine> = {
        let st = inner.lock();
        let all = Carry::of(&st);
        all.pending(&model).into_keys().filter(|m| st.cores.reach(m) == keys::Reach::Usable).collect()
    };
    if todo.is_empty() {
        return;
    }
    let mut first: Option<Error> = None;
    let mut frozen: BTreeSet<Machine> = BTreeSet::new();
    for m in todo {
        match inner.freeze(&m).await {
            Ok(()) => {
                frozen.insert(m);
            }
            Err(e) => {
                first.get_or_insert(e);
            }
        }
    }
    if !frozen.is_empty() {
        let carry = Carry::of(&inner.lock()).only(&frozen);
        if let Err(e) = inner.update_sync(&Machine::Local, |d| carry.apply_all(d)).await {
            first.get_or_insert(e);
        }
    }
    let before = std::mem::replace(&mut inner.lock().import, first.clone());
    if first != before {
        match &first {
            Some(e) => eprintln!("bg import: {}", crate::clean(&e.to_string())),
            None => eprintln!("bg import: the old documents are imported"),
        }
    }
}

/// This core's `bg-sync`, parsed, with the import of every machine read
/// that is still to be imported ([`pending`]) applied in memory, never
/// saved; `None` when it wasn't read, or doesn't load (written by a newer
/// schema, another library, bytes that don't decode): the canvas is then
/// built from the old documents. Kept per version of the copy and of the
/// documents read, so it is decoded once.
pub(crate) fn sync_model(inner: &Inner) -> Option<std::sync::Arc<Model>> {
    let (value, key, peer, carry) = {
        let st = inner.lock();
        let c = st.docs.get(&(Machine::Local, syncstore::NAME.to_string()))?;
        let carry = Carry::of(&st);
        let key: crate::engine::SyncKey = (c.version, carry.docs.iter().map(|(m, d)| (m.clone(), d.versions.clone())).collect());
        if let Some((k, m)) = &st.sync_model
            && *k == key
        {
            return m.clone();
        }
        (c.value.clone(), key, syncstore::peer_of(&st.cores.local)?, carry)
    };
    // A newer schema may mean something else by the same keys: not read.
    let m = matches!(doc::envelope(Kind::Sync, &value), Envelope::Ok | Envelope::Absent)
        .then(|| syncstore::load(&syncstore::what(&Machine::Local), &value, peer).ok())
        .flatten()
        .map(|d| {
            // An import that fails shows the copy as it is.
            let _ = syncstore::guarded("the import", "applying it", || carry.apply(&d));
            std::sync::Arc::new(sm::read(&d))
        });
    inner.lock().sync_model = Some((key, m.clone()));
    m
}

#[cfg(test)]
mod tests;
