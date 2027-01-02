//! The canvas model in Yrs. `Yrs<true>` encodes with Yjs's update format v2, `Yrs<false>` with v1.

use super::{Replica, Root, Val, Write, view_of};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{Any, ClientID, Doc, Map, MapRef, Options, Out, ReadTxn, StateVector, Transact, Update};

pub struct Yrs<const V2: bool> {
    doc: Doc,
    maps: [MapRef; 4],
}

pub type YrsV1 = Yrs<false>;
pub type YrsV2 = Yrs<true>;

fn doc_with(peer: u64) -> (Doc, [MapRef; 4]) {
    // Garbage collection stays on (the default): overwritten values are dropped.
    let doc = Doc::with_options(Options { client_id: ClientID::new(peer), ..Options::default() });
    let maps = Root::ALL.map(|r| doc.get_or_insert_map(r.name()));
    (doc, maps)
}

fn to_any(v: &Val) -> Any {
    match v {
        Val::Str(s) => Any::from(s.as_str()),
        Val::Int(i) => Any::from(*i),
        Val::Bool(b) => Any::Bool(*b),
        Val::Rect(r) => Any::Array(r.iter().map(|i| Any::from(*i)).collect::<Vec<_>>().into()),
        Val::Place { r, x, y } => {
            let mut m = HashMap::new();
            if let Some(r) = r {
                m.insert("r".to_string(), Any::from(r.as_str()));
            }
            m.insert("x".to_string(), Any::from(*x));
            m.insert("y".to_string(), Any::from(*y));
            Any::Map(Arc::new(m))
        }
    }
}

/// Any value a peer might have written, as JSON. Depth-capped: a peer can nest values
/// arbitrarily deep, and a recursive walk would overflow the stack (`Any::to_json` is one).
pub fn any_json(a: &Any) -> Value {
    any_json_at(a, 0)
}

fn any_json_at(a: &Any, depth: usize) -> Value {
    if depth > 32 {
        return Value::String("<too deep>".into());
    }
    match a {
        Any::Null | Any::Undefined => Value::Null,
        Any::Bool(b) => Value::Bool(*b),
        Any::String(s) => Value::String(s.to_string()),
        Any::Buffer(b) => Value::String(format!("<{} bytes>", b.len())),
        Any::Array(xs) => Value::Array(xs.iter().map(|x| any_json_at(x, depth + 1)).collect()),
        Any::Map(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), any_json_at(v, depth + 1))).collect()),
        // Numbers: their variants differ between releases (0.27: `Number(f64)`, `BigInt`;
        // 0.28: `Number(Number)`). A leaf, so `to_json` does not recurse.
        leaf => {
            let mut s = String::new();
            leaf.to_json(&mut s);
            let v: Value = serde_json::from_str(&s).unwrap_or(Value::Null);
            match v.as_f64() {
                Some(f) if v.is_f64() && f.fract() == 0.0 && f.abs() < 9e15 => Value::from(f as i64),
                _ => v,
            }
        }
    }
}

fn out_json(o: &Out) -> Value {
    match o {
        Out::Any(a) => any_json(a),
        // The model never nests shared types; a hostile peer could.
        other => Value::String(format!("<shared {other:?}>").chars().take(64).collect()),
    }
}

impl<const V2: bool> Yrs<V2> {
    fn decode(bytes: &[u8]) -> Result<Update, String> {
        if V2 { Update::decode_v2(bytes) } else { Update::decode_v1(bytes) }.map_err(|e| format!("decode: {e}"))
    }
    pub fn doc(&self) -> &Doc {
        &self.doc
    }
}

impl<const V2: bool> Replica for Yrs<V2> {
    const LIB: &'static str = if V2 { "yrs-v2" } else { "yrs-v1" };

    fn new(peer: u64) -> Self {
        let (doc, maps) = doc_with(peer);
        Yrs { doc, maps }
    }

    fn load(peer: u64, snap: &[u8]) -> Result<Self, String> {
        let mut me = Self::new(peer);
        me.import(snap)?;
        Ok(me)
    }

    fn apply(&mut self, op: &super::Op) {
        let mut txn = self.doc.transact_mut();
        for w in op.writes() {
            match w {
                Write::Set(root, key, v) => {
                    self.maps[root as usize].insert(&mut txn, key, to_any(&v));
                }
                Write::Del(root, key) => {
                    self.maps[root as usize].remove(&mut txn, &key);
                }
            }
        }
    }

    fn save(&self) -> Vec<u8> {
        let txn = self.doc.transact();
        if V2 { txn.encode_state_as_update_v2(&StateVector::default()) } else { txn.encode_state_as_update_v1(&StateVector::default()) }
    }

    fn version(&self) -> Vec<u8> {
        self.doc.transact().state_vector().encode_v1()
    }

    fn delta_since(&self, version: &[u8]) -> Result<Vec<u8>, String> {
        let sv = StateVector::decode_v1(version).map_err(|e| format!("state vector: {e}"))?;
        let txn = self.doc.transact();
        Ok(if V2 { txn.encode_diff_v2(&sv) } else { txn.encode_diff_v1(&sv) })
    }

    fn import(&mut self, bytes: &[u8]) -> Result<(), String> {
        let update = Self::decode(bytes)?;
        let mut txn = self.doc.transact_mut();
        txn.apply_update(update).map_err(|e| format!("apply: {e}"))
    }

    fn has_pending(&self) -> bool {
        self.doc.transact().has_missing_updates()
    }

    fn view(&self) -> Value {
        let txn = self.doc.transact();
        let mut entries = Vec::new();
        for (i, root) in Root::ALL.iter().enumerate() {
            for (k, v) in self.maps[i].iter(&txn) {
                entries.push((*root, k.to_string(), out_json(&v)));
            }
        }
        view_of(entries)
    }

    fn clocks(&self) -> BTreeMap<u64, u64> {
        self.doc.transact().state_vector().iter().map(|(c, k)| (c.get(), u64::from(*k))).collect()
    }
}
