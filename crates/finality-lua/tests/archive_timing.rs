use finality_lua::{LuauRuntime, ScriptPackage};
use std::{fs::File, io::Write, time::Instant};
#[test]
#[ignore]
fn timing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.hmod");
    let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
    for i in 0..8500 { zip.start_file(format!("assets/test/{i:05}.txt"), zip::write::SimpleFileOptions::default()).unwrap(); zip.write_all(b"content").unwrap(); }
    zip.finish().unwrap();
    let mut rt = LuauRuntime::new(vec![ScriptPackage { mod_id: "test".into(), path }]).unwrap();
    let mut times = Vec::new();
    for _ in 0..30 { let start = Instant::now(); rt.reload_if_changed().unwrap(); times.push(start.elapsed()); }
    times.sort(); println!("reload 8500 entries median {:?}, p95 {:?}", times[15], times[28]);
}
