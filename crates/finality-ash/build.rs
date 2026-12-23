//! Embeds `.local/ash/ash.wasm`, made by `build-wasm.sh`. Without it the crate still builds, and
//! computers say that the shell is missing.
use std::{env, fs, path::PathBuf};
fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let source = root.join("../../.local/ash/ash.wasm");
    println!("cargo::rerun-if-changed={}", source.display());
    let wasm = fs::read(&source).unwrap_or_else(|_| {
        println!("cargo::warning=no ash.wasm: run crates/finality-ash/build-wasm.sh for the computer shell");
        Vec::new()
    });
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("ash.wasm"),
        wasm,
    )
    .unwrap();
}
