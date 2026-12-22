//! Experimental, unwired player VM. Not an isolation boundary; see player-programs.md.
#![allow(dead_code)]

use mlua::{Lua, LuaOptions, StdLib, VmState, chunk::ChunkMode};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

/// Per-invocation cooperative limits, not process-wide resource guarantees.
#[derive(Clone, Copy)]
struct Limits {
    source_bytes: usize,
    heap_bytes: usize,
    interrupts: usize,
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Complete,
    Rejected,
    Cancelled,
    Failed,
}

/// Runs once in a fresh state. No player input, output, host callbacks or capabilities.
/// The caller must not use this to execute untrusted code in the game process.
fn run(source: &[u8], limits: Limits, cancel: Arc<AtomicBool>) -> Outcome {
    if source.len() > limits.source_bytes || limits.heap_bytes == 0 || limits.interrupts == 0 {
        return Outcome::Rejected;
    }
    if cancel.load(Ordering::Acquire) {
        return Outcome::Cancelled;
    }
    let result = (|| -> mlua::Result<()> {
        // Base globals still exist; execute in an empty environment instead of globals.
        let lua = Lua::new_with(StdLib::NONE, LuaOptions::default())?;
        lua.set_memory_limit(limits.heap_bytes)?;
        let ticks = Arc::new(AtomicUsize::new(0));
        let stopped = cancel.clone();
        lua.set_interrupt(move |_| {
            if stopped.load(Ordering::Acquire)
                || ticks
                    .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                        Some(n.saturating_add(1))
                    })
                    .unwrap_or(usize::MAX)
                    >= limits.interrupts
            {
                return Err(mlua::Error::runtime("execution stopped"));
            }
            Ok(VmState::Continue)
        });
        let env = lua.create_table()?;
        // Source mode forbids loading precompiled bytecode. Compiler allocations and time are
        // not covered by the VM heap or interrupt limit.
        let function = lua
            .load(source)
            .set_mode(ChunkMode::Text)
            .set_environment(env)
            .into_function()?;
        if cancel.load(Ordering::Acquire) {
            return Err(mlua::Error::runtime("cancelled"));
        }
        function.call::<()>(())
    })();
    if cancel.load(Ordering::Acquire) {
        Outcome::Cancelled
    } else if result.is_ok() {
        Outcome::Complete
    } else {
        Outcome::Failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn limits() -> Limits {
        Limits {
            source_bytes: 4096,
            heap_bytes: 1024 * 1024,
            interrupts: 1000,
        }
    }
    fn execute(s: &str) -> Outcome {
        run(s.as_bytes(), limits(), Arc::new(AtomicBool::new(false)))
    }
    #[test]
    fn basic_and_separate_states() {
        assert_eq!(execute("secret = 42"), Outcome::Complete);
        assert_eq!(
            execute("if secret ~= nil then error() end"),
            Outcome::Complete
        );
        assert_eq!(execute("local x = 1 + 2"), Outcome::Complete);
    }
    #[test]
    fn no_authority_or_standard_globals() {
        for name in [
            "horizon",
            "modkit",
            "require",
            "loadstring",
            "os",
            "io",
            "debug",
            "print",
            "_G",
            "getfenv",
            "setfenv",
            "pcall",
            "xpcall",
            "coroutine",
            "string",
            "table",
            "getmetatable",
            "setmetatable",
        ] {
            assert_eq!(
                execute(&format!("if {name} ~= nil then missing() end")),
                Outcome::Complete,
                "{name}"
            );
        }
    }
    #[test]
    fn limits_and_errors() {
        assert_eq!(
            run(
                &vec![b'a'; 4097],
                limits(),
                Arc::new(AtomicBool::new(false))
            ),
            Outcome::Rejected
        );
        assert_eq!(execute("while true do end"), Outcome::Failed);
        assert_eq!(
            execute("local t = {}; while true do t[#t+1] = 'abcdefgh' end"),
            Outcome::Failed
        );
        assert_eq!(execute("local ="), Outcome::Failed);
        assert_eq!(execute("missing()"), Outcome::Failed);
        assert_eq!(
            run(b"", limits(), Arc::new(AtomicBool::new(true))),
            Outcome::Cancelled
        );
        assert_eq!(execute("local x = 1"), Outcome::Complete);
    }
    #[test]
    fn bytecode_rejected() {
        let bytecode = mlua::chunk::Compiler::new().compile("local x = 1").unwrap();
        assert_ne!(
            run(&bytecode, limits(), Arc::new(AtomicBool::new(false))),
            Outcome::Complete
        );
    }
}
