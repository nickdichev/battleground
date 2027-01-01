//! Point 4: the same fixture script under every library release. Each release's build of this
//! file (the main crate, and each crate under `compat/`) can write the fixture, read any
//! snapshot as canonical JSON, and add edits to a snapshot. `compat/run.sh` exchanges bytes
//! between releases in both directions.
//!
//! compat write <lib> <out>          the golden document, as <out>.bin and <out>.json
//! compat read <lib> <in>            print the document's canonical JSON
//! compat more <lib> <in> <out>      load <in>, add edits, write <out>.bin (snapshot),
//!                                   <out>.delta (only the new edits) and <out>.json
//! compat merge <lib> <a> <b>        load <a>, import <b>, print the canonical JSON

#[allow(dead_code, unused_imports)]
#[path = "../lib.rs"]
mod spike;

use spike::Replica;
use spike::loro_impl::Loro;
use spike::workload::{golden, golden_more};
use spike::yrs_impl::{YrsV1, YrsV2};
use std::fs;

fn json<R: Replica>(r: &R) -> String {
    serde_json::to_string_pretty(&r.view()).unwrap()
}

fn run<R: Replica>(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("write") => {
            let out = &args[1];
            let snap = golden::<R>();
            let r = R::load(50, &snap)?;
            fs::write(format!("{out}.bin"), &snap).map_err(|e| e.to_string())?;
            fs::write(format!("{out}.json"), json(&r)).map_err(|e| e.to_string())
        }
        Some("read") => {
            let bytes = fs::read(&args[1]).map_err(|e| e.to_string())?;
            let mut r = R::new(51);
            r.import(&bytes)?;
            if r.has_pending() {
                return Err("imported with changes still pending".into());
            }
            println!("{}", json(&r));
            Ok(())
        }
        Some("more") => {
            let bytes = fs::read(&args[1]).map_err(|e| e.to_string())?;
            let out = &args[2];
            let mut r = R::load(52, &bytes)?;
            let v = r.version();
            golden_more(&mut r);
            fs::write(format!("{out}.bin"), r.save()).map_err(|e| e.to_string())?;
            fs::write(format!("{out}.delta"), r.delta_since(&v)?).map_err(|e| e.to_string())?;
            fs::write(format!("{out}.json"), json(&r)).map_err(|e| e.to_string())
        }
        Some("merge") => {
            let a = fs::read(&args[1]).map_err(|e| e.to_string())?;
            let b = fs::read(&args[2]).map_err(|e| e.to_string())?;
            let mut r = R::load(53, &a)?;
            r.import(&b)?;
            if r.has_pending() {
                return Err("merged with changes still pending".into());
            }
            println!("{}", json(&r));
            Ok(())
        }
        _ => Err("usage: compat write|read|more|merge <lib> ...".into()),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (lib, rest) = match args.split_first() {
        Some((cmd, rest)) if !rest.is_empty() => (rest[0].clone(), [vec![cmd.clone()], rest[1..].to_vec()].concat()),
        _ => (String::new(), vec![]),
    };
    let r = match lib.as_str() {
        "yrs-v1" => run::<YrsV1>(&rest),
        "yrs-v2" => run::<YrsV2>(&rest),
        "loro" => run::<Loro>(&rest),
        _ => Err("lib: yrs-v1 | yrs-v2 | loro".into()),
    };
    if let Err(e) = r {
        eprintln!("compat: {e}");
        std::process::exit(1);
    }
}
