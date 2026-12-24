//! Embeds the programs of `.local/computer/out`, made by `build-programs.sh`. Without a complete
//! set the crate still builds, and computers say that their programs are missing.
use std::{env, fs, path::PathBuf};
const FILES: [&str; 6] = [
    "dash.wasm",
    "toybox.wasm",
    "luau.wasm",
    "vim.wasm",
    "toybox.names",
    "system.pack",
];
fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let from = root.join("../../.local/computer/out");
    // Written last, and removed when a build begins.
    let manifest = from.join("manifest");
    println!("cargo::rerun-if-changed={}", manifest.display());
    let listed = fs::read_to_string(&manifest).unwrap_or_default();
    println!("cargo::rerun-if-env-changed=FINALITY_REQUIRE_PROGRAMS");
    let read = |name: &&str| {
        let listed = listed.lines().any(|l| l.ends_with(&format!("  {name}")));
        fs::read(from.join(name)).ok().filter(|_| listed)
    };
    let files: Option<Vec<_>> = FILES.iter().map(read).collect();
    if files.is_none() {
        assert!(
            env::var_os("FINALITY_REQUIRE_PROGRAMS").is_none(),
            "no complete set of computer programs in {}",
            from.display()
        );
        println!(
            "cargo::warning=no computer programs: run crates/finality-computer/build-programs.sh"
        );
    }
    let files = files.unwrap_or_else(|| vec![Vec::new(); FILES.len()]);
    for (name, data) in FILES.iter().zip(files) {
        fs::write(out.join(name), data).unwrap();
    }
}
