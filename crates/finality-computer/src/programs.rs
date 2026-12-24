//! The compiled programs, shared by all computers. `build-programs.sh` makes them.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use wasmtime::{Config, Engine, Module, Result};

macro_rules! embed {
    ($name:literal) => {
        include_bytes!(concat!(env!("OUT_DIR"), "/", $name))
    };
}
static SOURCES: [&[u8]; 5] = [
    embed!("dash.wasm"),
    embed!("toybox.wasm"),
    embed!("luau.wasm"),
    embed!("vim.wasm"),
    embed!("recover.wasm"),
];
static TOYBOX: &str = include_str!(concat!(env!("OUT_DIR"), "/toybox.names"));
static MODULES: [OnceLock<Result<Module, String>>; 5] = [const { OnceLock::new() }; 5];

/// Whether this build contains the programs.
pub fn available() -> bool {
    SOURCES.iter().all(|s| !s.is_empty())
}
/// Which module runs `/bin/<name>`.
pub fn find(name: &str) -> Option<usize> {
    match name {
        "sh" => Some(0),
        "luau" => Some(2),
        "vim" | "vi" => Some(3),
        "recover" => Some(4),
        _ => TOYBOX.lines().any(|n| n == name).then_some(1),
    }
}
pub fn names() -> impl Iterator<Item = &'static str> {
    ["sh", "luau", "vim", "vi", "recover"]
        .into_iter()
        .chain(TOYBOX.lines())
}

pub fn engine() -> Result<&'static Engine, String> {
    static ENGINE: OnceLock<Result<Engine, String>> = OnceLock::new();
    let engine = ENGINE.get_or_init(|| {
        let mut config = Config::new();
        config
            .consume_fuel(true)
            .max_wasm_stack(512 << 10)
            .async_stack_size(1 << 20);
        Engine::new(&config).map_err(|e| e.to_string())
    });
    engine.as_ref().map_err(Clone::clone)
}
pub fn module(which: usize) -> Result<&'static Module, String> {
    let module = MODULES[which].get_or_init(|| {
        if SOURCES[which].is_empty() {
            return Err(
                "this build has no programs: run crates/finality-computer/build-programs.sh".into(),
            );
        }
        Module::new(engine()?, SOURCES[which]).map_err(|e| e.to_string())
    });
    module.as_ref().map_err(Clone::clone)
}
/// Whether `module` answers at once for `/bin/<name>`. Compiling takes up to seconds, so it is
/// done elsewhere.
pub fn ready(name: &str) -> bool {
    let Some(which) = find(name) else { return true };
    if MODULES[which].get().is_none() {
        static STARTED: [AtomicBool; 5] = [const { AtomicBool::new(false) }; 5];
        if !STARTED[which].swap(true, Ordering::Relaxed) {
            let thread = std::thread::Builder::new().name("computer programs".into());
            let compile = move || drop(module(which));
            // Without a thread the caller compiles.
            return thread.spawn(compile).is_err();
        }
    }
    MODULES[which].get().is_some()
}
/// Compile everything in the background, so that no computer waits for it later.
pub fn preload() {
    for name in names().filter(|n| find(n) != Some(1)).chain(["cat"]) {
        ready(name);
    }
}
