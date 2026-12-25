//! Server-tick scheduler (`horizon.game_time()`, `horizon.after(ticks, fn)`) and
//! end-of-tick action queue for authoritative writes triggered from read-only goal ticks.

use mlua::RegistryKey;
use std::collections::BTreeSet;

/// One deferred Luau callback scheduled via `horizon.after(ticks, fn)`.
pub struct ScheduledTask {
    pub due_tick: u64,
    pub mod_id: String,
    pub callback: RegistryKey,
}

/// Authoritative server-side actions queued when a Luau callback runs inside a
/// read-only `GoalContext` (or explicitly deferred). Drained at the end of the tick
/// with a real `&mut dyn ServerHost`.
#[derive(Clone, Debug, PartialEq)]
pub enum PendingAction {
    Tell {
        who: String,
        text: String,
    },
    ActionBar {
        who: String,
        text: String,
    },
    Title {
        who: String,
        slot: String,
        text: String,
    },
    Summon {
        dimension: String,
        kind: String,
        pos: [f64; 3],
    },
    GiveItems {
        player: String,
        item_id: String,
        count: u32,
    },
    RunCommand {
        command: String,
    },
    Feedback {
        text: String,
    },
}

/// Holds the current world `game_time`, pending `after()` timers, and deferred actions.
#[derive(Default)]
pub struct Scheduler {
    game_time: u64,
    tasks: Vec<ScheduledTask>,
    actions: Vec<PendingAction>,
}

impl Scheduler {
    pub fn game_time(&self) -> u64 {
        self.game_time
    }

    pub fn set_game_time(&mut self, tick: u64) {
        self.game_time = tick;
    }

    /// Moves the clock to the world's time in the middle of a server tick, so that
    /// callbacks never see it a tick late. `take_due` still runs once a tick, at its
    /// end. Only ever moves forward: a host whose own clock lags the scheduler (a test
    /// fixture driving `tick_scheduler`) must not rewind it.
    pub fn catch_up(&mut self, world_time: Option<i64>) {
        self.game_time = self.game_time.max(world_time.unwrap_or(0).max(0) as u64);
    }

    /// Another world, whose time is `world_time`: timers that wait go on waiting as long as they had left.
    pub fn enter_world(&mut self, world_time: u64) {
        for task in &mut self.tasks {
            task.due_tick = world_time.saturating_add(task.due_tick.saturating_sub(self.game_time));
        }
        self.game_time = world_time;
    }

    pub fn advance_one_tick(&mut self) -> u64 {
        self.game_time = self.game_time.saturating_add(1);
        self.game_time
    }

    pub fn schedule_after(&mut self, delay_ticks: u64, mod_id: String, callback: RegistryKey) {
        let due_tick = self.game_time.saturating_add(delay_ticks);
        self.tasks.push(ScheduledTask {
            due_tick,
            mod_id,
            callback,
        });
    }

    /// Removes and returns all tasks whose `due_tick <= self.game_time`.
    pub fn take_due(&mut self) -> Vec<ScheduledTask> {
        let now = self.game_time;
        let mut due = Vec::new();
        let mut remaining = Vec::with_capacity(self.tasks.len());
        for task in self.tasks.drain(..) {
            if task.due_tick <= now {
                due.push(task);
            } else {
                remaining.push(task);
            }
        }
        self.tasks = remaining;
        due
    }

    pub fn queue_action(&mut self, action: PendingAction) {
        self.actions.push(action);
    }

    pub fn take_actions(&mut self) -> Vec<PendingAction> {
        std::mem::take(&mut self.actions)
    }

    /// Removes the pending timers of `units` and returns their callbacks.
    pub fn take_tasks_of(&mut self, units: &BTreeSet<String>) -> Vec<RegistryKey> {
        self.tasks.extract_if(.., |t| units.contains(&t.mod_id)).map(|t| t.callback).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::Scheduler;

    #[test]
    fn timers_go_on_in_a_younger_and_an_older_world() {
        let lua = mlua::Lua::new();
        let mut clock = Scheduler::default();
        clock.set_game_time(5_000_000);
        clock.schedule_after(20, "mod".into(), lua.create_registry_value(0).unwrap());
        for world in [100, 9_000_000] {
            clock.enter_world(world);
            clock.set_game_time(world + 19);
            assert!(clock.take_due().is_empty(), "in the world of tick {world}");
            clock.set_game_time(world);
        }
        clock.set_game_time(9_000_020);
        assert_eq!(clock.take_due().len(), 1);
    }

    #[test]
    fn catching_up_never_rewinds_the_clock() {
        let mut clock = Scheduler::default();
        clock.set_game_time(10);
        for (world, expected) in [(Some(11), 11), (Some(11), 11), (Some(4), 11), (Some(-1), 11), (None, 11)] {
            clock.catch_up(world);
            assert_eq!(clock.game_time(), expected);
        }
    }
}
