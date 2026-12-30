//! Embeds the programs of `.local/computer/out`, made by `build-programs.sh`. Without a complete
//! set the crate still builds, and computers say that their programs are missing.
//! `FINALITY_PROGRAMS` names another folder: `tools/prebuilt_game.py` builds from a copy of the
//! tracked files alone, which has no `.local`.
use sha2::{Digest, Sha256};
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
    println!("cargo::rerun-if-env-changed=FINALITY_PROGRAMS");
    let from = env::var_os("FINALITY_PROGRAMS")
        .map_or_else(|| root.join("../../.local/computer/out"), PathBuf::from);
    // Written last, and removed when a build begins.
    let manifest = from.join("manifest");
    println!("cargo::rerun-if-changed={}", manifest.display());
    let listed = fs::read_to_string(&manifest).unwrap_or_default();
    println!("cargo::rerun-if-env-changed=FINALITY_REQUIRE_PROGRAMS");
    // As `sha256sum` writes it.
    let intact = |name: &str, data: &[u8]| {
        let hash: String = Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        listed.lines().any(|l| l == format!("{hash}  {name}"))
    };
    let read = |name: &&str| {
        let path = from.join(name);
        println!("cargo::rerun-if-changed={}", path.display());
        let data = fs::read(path).ok()?;
        let intact = intact(name, &data);
        if !intact {
            println!("cargo::warning={name} is not the one the manifest lists");
        }
        intact.then_some(data)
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
