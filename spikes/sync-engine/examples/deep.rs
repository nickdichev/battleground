//! Where a deeply nested value overflows the stack: decode, apply, read or drop.
use loro::{ExportMode, LoroDoc, LoroValue};
use yrs::updates::decoder::Decode;
use yrs::{Any, Doc, Map, ReadTxn, StateVector, Transact, Update};
fn big<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new().stack_size(1 << 30).spawn(f).unwrap().join().unwrap()
}
fn main() {
    let lib = std::env::args().nth(1).unwrap();
    let depth: usize = std::env::args().nth(2).unwrap().parse().unwrap();
    if lib == "yrs" {
        let bytes = big(move || {
            let mut v = Any::Null;
            for _ in 0..depth {
                v = Any::Array(vec![v].into());
            }
            let doc = Doc::new();
            let m = doc.get_or_insert_map("place");
            m.insert(&mut doc.transact_mut(), "k", v);
            let b = doc.transact().encode_state_as_update_v2(&StateVector::default());
            std::mem::forget(doc);
            b
        });
        eprintln!("made {} bytes", bytes.len());
        let u = Update::decode_v2(&bytes);
        eprintln!("decoded: {}", u.is_ok());
        let doc = Doc::new();
        doc.transact_mut().apply_update(u.unwrap()).unwrap();
        eprintln!("applied");
        let s = doc.transact().encode_state_as_update_v2(&StateVector::default());
        eprintln!("re-encoded {}", s.len());
        drop(doc);
        eprintln!("dropped");
    } else {
        let bytes = big(move || {
            let mut v = LoroValue::Null;
            for _ in 0..depth {
                v = LoroValue::from(vec![v]);
            }
            let doc = LoroDoc::new();
            doc.get_map("place").insert("k", v).unwrap();
            doc.commit();
            let b = doc.export(ExportMode::all_updates()).unwrap();
            std::mem::forget(doc);
            b
        });
        eprintln!("made {} bytes", bytes.len());
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || {
                let doc = LoroDoc::new();
                let r = doc.import(&bytes);
                eprintln!("imported on a 2 MiB thread: {:?}", r.map(|_| ()));
                let s = doc.export(ExportMode::Snapshot).unwrap();
                eprintln!("snapshot {}", s.len());
                let back = LoroDoc::from_snapshot(&s).unwrap();
                eprintln!("reloaded");
                let v = back.get_map("place").get("k");
                eprintln!("read the value: {}", v.is_some());
                drop(v);
                eprintln!("dropped the value");
                let _ = back.get_deep_value();
                eprintln!("deep value read and dropped");
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
