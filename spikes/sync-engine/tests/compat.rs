//! Point 4, offline half: snapshots written by the previous releases (`fixtures/`, made by
//! `compat/run.sh`) load in the current release to the same document. The reverse direction
//! needs the old releases built, so it lives in `compat/run.sh`.

use sync_engine_spike::Replica;
use sync_engine_spike::loro_impl::Loro;
use sync_engine_spike::yrs_impl::{YrsV1, YrsV2};

fn load<R: Replica>(bin: &[u8]) -> serde_json::Value {
    let mut r = R::new(60);
    r.import(bin).unwrap();
    assert!(!r.has_pending());
    r.view()
}

#[test]
fn old_release_fixtures_load() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    let mut seen = 0;
    for e in std::fs::read_dir(&dir).unwrap() {
        let p = e.unwrap().path();
        if p.extension().and_then(|x| x.to_str()) != Some("bin") {
            continue;
        }
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        let bin = std::fs::read(&p).unwrap();
        let want: serde_json::Value = serde_json::from_slice(&std::fs::read(p.with_extension("json")).unwrap()).unwrap();
        let got = if name.ends_with(".yrs-v1.bin") {
            load::<YrsV1>(&bin)
        } else if name.ends_with(".yrs-v2.bin") {
            load::<YrsV2>(&bin)
        } else {
            load::<Loro>(&bin)
        };
        assert_eq!(got, want, "{name}");
        println!("{name}: loads in the current release");
        seen += 1;
    }
    assert!(seen >= 6, "fixtures missing: run compat/run.sh");
}
