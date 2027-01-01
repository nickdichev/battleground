//! Loro: 1,000 terminals' layout as flat keys (`<node>/<field>`) against one mergeable child
//! map per terminal (`layout[node].field`). Same values; prints the snapshot sizes.
use loro::{ExportMode, LoroDoc, LoroValue};
use sync_engine_spike::b64_len;
use sync_engine_spike::workload::Rng;
fn main() {
    let mut rng = Rng::new(1);
    let core = rng.hex(32);
    let fields = ["cols", "rows", "min", "min_workers", "lock_workers", "font", "label"];
    let (flat, nested) = (LoroDoc::new(), LoroDoc::new());
    let (fm, nm) = (flat.get_map("layout"), nested.get_map("layout"));
    for n in 0..1000 {
        let node = format!("t/{core}/t{n:x}");
        let child = nm.ensure_mergeable_map(&node).unwrap();
        for f in fields {
            let v = LoroValue::from(rng.range(0, 300));
            fm.insert(&format!("{node}/{f}"), v.clone()).unwrap();
            child.insert(f, v).unwrap();
        }
    }
    flat.commit();
    nested.commit();
    for (name, d) in [("flat keys", &flat), ("mergeable child maps", &nested)] {
        let full = d.export(ExportMode::Snapshot).unwrap();
        let state = d.export(ExportMode::StateOnly(None)).unwrap();
        println!("loro {name:22}: snapshot {} B base64, state only {} B base64", b64_len(&full), b64_len(&state));
    }
}
