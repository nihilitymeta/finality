//! Embeds the programs of `.local/computer/out`, made by `build-programs.sh`. Without them the
//! crate still builds, and computers say that they are missing.
use std::{env, fs, path::PathBuf};
fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let from = root.join("../../.local/computer/out");
    let mut missing = false;
    for name in ["dash.wasm", "toybox.wasm", "luau.wasm", "toybox.names"] {
        let source = from.join(name);
        println!("cargo::rerun-if-changed={}", source.display());
        let data = fs::read(&source).unwrap_or_else(|_| {
            missing = true;
            Vec::new()
        });
        fs::write(out.join(name), data).unwrap();
    }
    if missing {
        println!(
            "cargo::warning=no computer programs: run crates/finality-computer/build-programs.sh"
        );
    }
}
