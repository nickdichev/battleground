//! Replays a blob the fuzz kept (tests/hostile.rs, HOSTILE_KEEP) against Yrs v1 and shows what
//! differs between the document that accepted it and the same document saved and reloaded.
use sync_engine_spike::yrs_impl::YrsV1;
use sync_engine_spike::{Replica, workload::golden};
fn show(label: &str, r: &YrsV1) {
    let v = r.view();
    let saved = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| r.save()));
    let Ok(saved) = saved else {
        println!("{label}: accepted (pending: {}), then save panicked", r.has_pending());
        return;
    };
    let again = YrsV1::load(6, &saved).map(|x| x.view());
    let Ok(again) = again else {
        println!("{label}: accepted, saved, reload failed: {:?}", again.err());
        return;
    };
    let mut diff = vec![];
    for root in ["projects", "regions", "place", "layout"] {
        let (a, b) = (v[root].as_object().unwrap(), again[root].as_object().unwrap());
        for k in a.keys().chain(b.keys()) {
            if a.get(k) != b.get(k) && !diff.iter().any(|(r, kk, _, _): &(_, String, _, _)| *r == root && kk == k) {
                diff.push((root, k.clone(), a.get(k).cloned(), b.get(k).cloned()));
            }
        }
    }
    println!("{label}: accepted (pending: {}), {} keys differ after save and reload", r.has_pending(), diff.len());
    for d in diff.iter().take(5) {
        println!("    {d:?}");
    }
}
fn main() {
    let bad = std::fs::read(std::env::args().nth(1).unwrap()).unwrap();
    let good = golden::<YrsV1>();
    let mut r = YrsV1::load(5, &good).unwrap();
    match r.import(&bad) {
        Ok(()) => show("imported into the good copy", &r),
        Err(e) => println!("imported into the good copy: {e}"),
    }
    match YrsV1::load(5, &bad) {
        Ok(r) => show("loaded alone", &r),
        Err(e) => println!("loaded alone: {e}"),
    }
}
