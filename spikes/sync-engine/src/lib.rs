//! Sync-engine spike (plan S0): the canvas model of `docs/plans/sync-engine.md` in Yrs and in
//! Loro, behind one trait, so every test runs the same operations against both.
//!
//! The model is four root maps with flat keys:
//!
//! ```text
//! projects  <pid>/name | <pid>/created | <pid>/deleted
//! regions   <rid>/name | <rid>/color | <rid>/rect | <rid>/project | <rid>/created | <rid>/deleted
//! place     <node>      -> {r?, x, y}   one value per node: a move is one write
//! layout    <node>/<f>  -> int          one key per layout field
//! ```
//!
//! Flat keys in both libraries (the research note suggested Loro's mergeable child maps; flat
//! keys give the same merge behavior without depending on them, and keep the two comparable).

pub mod loro_impl;
pub mod store;
pub mod workload;
pub mod yrs_impl;

use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// The four root maps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Root {
    Projects,
    Regions,
    Place,
    Layout,
}

impl Root {
    pub const ALL: [Root; 4] = [Root::Projects, Root::Regions, Root::Place, Root::Layout];
    pub fn name(self) -> &'static str {
        match self {
            Root::Projects => "projects",
            Root::Regions => "regions",
            Root::Place => "place",
            Root::Layout => "layout",
        }
    }
}

/// A value the model stores. Each library maps it to its own value type (never a nested
/// shared container: a value is replaced whole, which is what makes `place` atomic).
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Str(String),
    Int(i64),
    Bool(bool),
    Rect([i64; 4]),
    Place { r: Option<String>, x: i64, y: i64 },
}

impl Val {
    pub fn to_json(&self) -> Value {
        match self {
            Val::Str(s) => json!(s),
            Val::Int(i) => json!(i),
            Val::Bool(b) => json!(b),
            Val::Rect(r) => json!(r),
            Val::Place { r: Some(r), x, y } => json!({"r": r, "x": x, "y": y}),
            Val::Place { r: None, x, y } => json!({"x": x, "y": y}),
        }
    }
}

/// The layout fields of a node, one key each.
pub const LAYOUT_FIELDS: [&str; 7] = ["cols", "rows", "min", "min_workers", "lock_workers", "font", "label"];

/// The region fields a user edits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RegionField {
    Name,
    Color,
    Rect,
    Project,
}

/// The model's operations. Deletes of projects and regions are a `deleted` field, never a
/// removed key; only `Forget` (a terminal proved gone) removes keys.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    CreateProject {
        id: String,
        name: String,
        at: i64,
    },
    RenameProject {
        id: String,
        name: String,
    },
    DeleteProject {
        id: String,
        at: i64,
    },
    CreateRegion {
        id: String,
        project: String,
        name: String,
        rect: [i64; 4],
        at: i64,
    },
    SetRegion {
        id: String,
        field: RegionField,
        value: Val,
    },
    DeleteRegion {
        id: String,
        at: i64,
    },
    Place {
        node: String,
        r: Option<String>,
        x: i64,
        y: i64,
    },
    SetLayout {
        node: String,
        field: usize,
        value: Val,
    },
    Forget {
        node: String,
    },
    /// One raw key (what an importer or a compaction writes).
    Put(Root, String, Val),
}

/// One primitive write.
#[derive(Clone, Debug, PartialEq)]
pub enum Write {
    Set(Root, String, Val),
    Del(Root, String),
}

impl Op {
    /// The primitive writes of one operation, applied in one transaction.
    pub fn writes(&self) -> Vec<Write> {
        use Write::*;
        match self {
            Op::CreateProject { id, name, at } => {
                vec![Set(Root::Projects, format!("{id}/name"), Val::Str(name.clone())), Set(Root::Projects, format!("{id}/created"), Val::Int(*at))]
            }
            Op::RenameProject { id, name } => vec![Set(Root::Projects, format!("{id}/name"), Val::Str(name.clone()))],
            Op::DeleteProject { id, at } => vec![Set(Root::Projects, format!("{id}/deleted"), Val::Int(*at))],
            Op::CreateRegion { id, project, name, rect, at } => vec![
                Set(Root::Regions, format!("{id}/name"), Val::Str(name.clone())),
                Set(Root::Regions, format!("{id}/project"), Val::Str(project.clone())),
                Set(Root::Regions, format!("{id}/rect"), Val::Rect(*rect)),
                Set(Root::Regions, format!("{id}/created"), Val::Int(*at)),
            ],
            Op::SetRegion { id, field, value } => {
                let f = match field {
                    RegionField::Name => "name",
                    RegionField::Color => "color",
                    RegionField::Rect => "rect",
                    RegionField::Project => "project",
                };
                vec![Set(Root::Regions, format!("{id}/{f}"), value.clone())]
            }
            Op::DeleteRegion { id, at } => vec![Set(Root::Regions, format!("{id}/deleted"), Val::Int(*at))],
            Op::Place { node, r, x, y } => vec![Set(Root::Place, node.clone(), Val::Place { r: r.clone(), x: *x, y: *y })],
            Op::SetLayout { node, field, value } => {
                let f = LAYOUT_FIELDS.get(*field).copied().unwrap_or("cols");
                vec![Set(Root::Layout, format!("{node}/{f}"), value.clone())]
            }
            Op::Put(root, key, value) => vec![Set(*root, key.clone(), value.clone())],
            Op::Forget { node } => {
                let mut w = vec![Del(Root::Place, node.clone())];
                w.extend(LAYOUT_FIELDS.iter().map(|f| Del(Root::Layout, format!("{node}/{f}"))));
                w
            }
        }
    }
}

/// One copy of the canvas document with a fixed peer id.
pub trait Replica: Sized {
    /// What the `bg-sync` envelope's `lib` would record.
    const LIB: &'static str;
    fn new(peer: u64) -> Self;
    /// Load a snapshot and make this copy's edits as `peer`.
    fn load(peer: u64, snap: &[u8]) -> Result<Self, String>;
    /// Apply one operation as one transaction.
    fn apply(&mut self, op: &Op);
    /// The whole document: what `bg-sync` stores.
    fn save(&self) -> Vec<u8>;
    /// This copy's version (state vector / version vector), encoded.
    fn version(&self) -> Vec<u8>;
    /// What this copy has that a copy at `version` lacks.
    fn delta_since(&self, version: &[u8]) -> Result<Vec<u8>, String>;
    /// Merge bytes from another copy (a snapshot or a delta).
    fn import(&mut self, bytes: &[u8]) -> Result<(), String>;
    /// Whether imported changes wait for something missing.
    fn has_pending(&self) -> bool;
    /// The document as canonical JSON: `{root: {key: value}}`, keys sorted.
    fn view(&self) -> Value;
    /// Operation ids (peer -> next counter) this copy has seen.
    fn clocks(&self) -> BTreeMap<u64, u64>;
}

/// Build the canonical view from `(root, key, value)` triples.
pub fn view_of(entries: impl IntoIterator<Item = (Root, String, Value)>) -> Value {
    let mut roots: BTreeMap<&'static str, BTreeMap<String, Value>> = Root::ALL.iter().map(|r| (r.name(), BTreeMap::new())).collect();
    for (root, key, value) in entries {
        roots.entry(root.name()).or_default().insert(key, value);
    }
    let mut out = Map::new();
    for (root, m) in roots {
        out.insert(root.to_string(), Value::Object(m.into_iter().collect()));
    }
    Value::Object(out)
}

/// The size of `bytes` as base64, which is how `bg-sync` stores them.
pub fn b64_len(bytes: &[u8]) -> usize {
    bytes.len().div_ceil(3) * 4
}
