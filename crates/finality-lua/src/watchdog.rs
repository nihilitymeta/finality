//! Limits on what one script may take: time and memory for each call from the game.

use mlua::Lua;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Longest a callback, or a script that is loading, may run. Far more than a server tick has, so that only a script
/// that would never end meets it.
const TIME: Duration = Duration::from_secs(5);
/// Most memory it may take meanwhile. Checked here and not with `Lua::set_memory_limit`, which guards every single
/// use of the VM and makes a goal's callback three times as long.
const MEMORY: usize = 256 << 20;

/// Why a call was stopped.
const TIME_UP: u8 = 1;
const TOO_LARGE: u8 = 2;

pub(crate) struct Watchdog {
    start: Instant,
    limit: AtomicU64,
    /// Nanoseconds after `start` at which the running call is stopped; 0 while none runs.
    until: AtomicU64,
    /// Bytes the scripts may hold until it ends.
    room: AtomicUsize,
    checks: AtomicU32,
    stopped: AtomicU8,
}

impl Watchdog {
    pub fn install(lua: &Lua) -> Arc<Self> {
        let dog = Arc::new(Self {
            start: Instant::now(),
            limit: AtomicU64::new(TIME.as_nanos() as u64),
            until: AtomicU64::new(0),
            room: AtomicUsize::new(usize::MAX),
            checks: AtomicU32::new(0),
            stopped: AtomicU8::new(0),
        });
        let watching = dog.clone();
        // Luau asks at every call and every turn of a loop. Looking each time would be slow; but once a call is
        // stopped every answer is no, or a `pcall` around the endless part would only begin it again.
        lua.set_interrupt(move |lua| {
            if watching.stopped.load(Relaxed) == 0 {
                if watching.checks.fetch_add(1, Relaxed) % 64 != 0 {
                    return Ok(mlua::VmState::Continue);
                }
                watching.look(lua);
            }
            match watching.stopped.load(Relaxed) {
                0 => Ok(mlua::VmState::Continue),
                TOO_LARGE => Err(mlua::Error::runtime(format!("stopped after taking more than {} MiB of memory", MEMORY >> 20))),
                _ => {
                    let limit = Duration::from_nanos(watching.limit.load(Relaxed));
                    Err(mlua::Error::runtime(format!("stopped after running for {limit:?} without an end")))
                }
            }
        });
        dog
    }

    pub fn set_limit(&self, limit: Duration) {
        self.limit.store(limit.as_nanos() as u64, Relaxed);
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64
    }

    fn look(&self, lua: &Lua) {
        let until = self.until.load(Relaxed);
        if until == 0 {
            return;
        }
        if self.now() > until {
            self.stopped.store(TIME_UP, Relaxed);
        } else if lua.used_memory() > self.room.load(Relaxed) {
            self.stopped.store(TOO_LARGE, Relaxed);
        }
    }

    /// Runs `call` within the limits. A call within another shares them. Answers whether it was stopped.
    pub fn watch<R>(&self, lua: &Lua, call: impl FnOnce() -> R) -> (R, bool) {
        if self.until.load(Relaxed) != 0 {
            return (call(), false);
        }
        self.room.store(lua.used_memory().saturating_add(MEMORY), Relaxed);
        self.until.store(self.now() + self.limit.load(Relaxed), Relaxed);
        let result = call();
        self.until.store(0, Relaxed);
        let stopped = self.stopped.swap(0, Relaxed);
        if stopped == TOO_LARGE {
            let _ = lua.gc_collect();
        }
        (result, stopped != 0)
    }
}
