//! The canvas model in Loro, with the same flat keys as the Yrs one.

use super::{Replica, Root, Val, Write, view_of};
use loro::{ContainerTrait, ExportMode, LoroDoc, LoroMap, LoroValue, ValueOrContainer, VersionVector};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};

pub struct Loro {
    doc: LoroDoc,
    maps: [LoroMap; 4],
}

fn to_value(v: &Val) -> LoroValue {
    match v {
        Val::Str(s) => LoroValue::from(s.as_str()),
        Val::Int(i) => LoroValue::from(*i),
        Val::Bool(b) => LoroValue::Bool(*b),
        Val::Rect(r) => LoroValue::from(r.iter().map(|i| LoroValue::from(*i)).collect::<Vec<_>>()),
        Val::Place { r, x, y } => {
            let mut m: HashMap<String, LoroValue> = HashMap::new();
            if let Some(r) = r {
                m.insert("r".into(), LoroValue::from(r.as_str()));
            }
            m.insert("x".into(), LoroValue::from(*x));
            m.insert("y".into(), LoroValue::from(*y));
            LoroValue::from(m)
        }
    }
}

/// A value as JSON, depth-capped (a peer can nest values arbitrarily deep).
pub fn value_json(v: &LoroValue) -> Value {
    value_json_at(v, 0)
}

fn value_json_at(v: &LoroValue, depth: usize) -> Value {
    if depth > 32 {
        return Value::String("<too deep>".into());
    }
    match v {
        LoroValue::Null => Value::Null,
        LoroValue::Bool(b) => json!(b),
        LoroValue::Double(d) => json!(d),
        LoroValue::I64(i) => json!(i),
        LoroValue::Binary(b) => json!(b.to_vec()),
        LoroValue::String(s) => json!(s.to_string()),
        LoroValue::List(l) => Value::Array(l.iter().map(|x| value_json_at(x, depth + 1)).collect()),
        LoroValue::Map(m) => Value::Object(m.iter().map(|(k, v)| (k.to_string(), value_json_at(v, depth + 1))).collect::<Map<_, _>>()),
        // The model never nests containers; a hostile peer could.
        LoroValue::Container(id) => Value::String(format!("<container {id}>").chars().take(64).collect()),
    }
}

impl Loro {
    pub fn doc(&self) -> &LoroDoc {
        &self.doc
    }
    fn wrap(doc: LoroDoc) -> Self {
        let maps = Root::ALL.map(|r| doc.get_map(r.name()));
        Loro { doc, maps }
    }
    /// Load with `from_snapshot`, then take `peer` (the order Loro's docs ask for).
    pub fn from_snapshot(peer: u64, snap: &[u8]) -> Result<Self, String> {
        let doc = LoroDoc::from_snapshot(snap).map_err(|e| format!("from_snapshot: {e}"))?;
        doc.set_peer_id(peer).map_err(|e| format!("peer: {e}"))?;
        Ok(Self::wrap(doc))
    }
}

impl Replica for Loro {
    const LIB: &'static str = "loro";

    fn new(peer: u64) -> Self {
        let doc = LoroDoc::new();
        doc.set_peer_id(peer).expect("fresh doc takes a peer id");
        Self::wrap(doc)
    }

    fn load(peer: u64, snap: &[u8]) -> Result<Self, String> {
        let mut me = Self::new(peer);
        me.import(snap)?;
        Ok(me)
    }

    fn apply(&mut self, op: &super::Op) {
        for w in op.writes() {
            // Errors here are only "detached" or "wrong container": neither can happen in the model.
            let _ = match w {
                Write::Set(root, key, v) => self.maps[root as usize].insert(&key, to_value(&v)),
                // Loro records a delete of an absent key as an operation (Yrs does not): skip it.
                Write::Del(root, key) if self.maps[root as usize].get(&key).is_some() => self.maps[root as usize].delete(&key),
                Write::Del(..) => Ok(()),
            };
        }
        self.doc.commit();
    }

    fn save(&self) -> Vec<u8> {
        self.doc.export(ExportMode::Snapshot).expect("snapshot export")
    }

    fn version(&self) -> Vec<u8> {
        self.doc.oplog_vv().encode()
    }

    fn delta_since(&self, version: &[u8]) -> Result<Vec<u8>, String> {
        let vv = VersionVector::decode(version).map_err(|e| format!("vv: {e}"))?;
        self.doc.export(ExportMode::updates(&vv)).map_err(|e| format!("export: {e}"))
    }

    fn import(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.doc.import(bytes).map(|_| ()).map_err(|e| format!("import: {e}"))
    }

    fn has_pending(&self) -> bool {
        // Pending changes sit in the oplog but are not in its version vector; the state then
        // lags what was received. Loro exposes no direct flag: compare the imported bytes'
        // ranges in tests instead. Here: whether the state matches the oplog.
        self.doc.oplog_vv() != self.doc.state_vv()
    }

    fn view(&self) -> Value {
        let mut entries = Vec::new();
        for (i, root) in Root::ALL.iter().enumerate() {
            self.maps[i].for_each(|k, v| {
                let j = match v {
                    ValueOrContainer::Value(v) => value_json(&v),
                    ValueOrContainer::Container(c) => Value::String(format!("<container {:?}>", c.id()).chars().take(64).collect()),
                };
                entries.push((*root, k.to_string(), j));
            });
        }
        view_of(entries)
    }

    fn clocks(&self) -> BTreeMap<u64, u64> {
        self.doc.oplog_vv().iter().map(|(p, c)| (*p, u64::try_from(*c).unwrap_or(0))).collect()
    }
}
