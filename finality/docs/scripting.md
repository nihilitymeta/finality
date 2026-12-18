# `finality-lua` (Luau Scripting Runtime)

`crates/finality-lua/` is Finality's built-in sandboxed **Luau** runtime (`mlua` 0.12.3 with `luau`, `vendored`, `serialize`, `send`) for hot-reloadable mod scripts, custom mob AI goals, senses, events, and commands without recompiling Rust.

It stays **headless** (no `egui`, `wgpu`, or `winit` dependency). For the UI/dev-tools crate, see [`ui-devtools.md`](ui-devtools.md).

> **Single source of truth for the scripting API:** [`crates/finality-lua/types.luau`](../../crates/finality-lua/types.luau). Keep it updated alongside code changes and drop it into mod workspaces for Luau LSP autocomplete.

## Registration & lifecycle

- Registered as built-in mod `finality_lua` (`side = "both"`, `builtin = true`, `default_enabled = true`) in `crates/horizon-mod-host/src/loading.rs`.
- `finality_lua::register_packages(...)` collects all loaded content mod packages (unpacked folders and `.hmod` zip archives).
- Bundled scripts under `scripts/*.luau` and `scripts/*.lua` load into a single sandboxed Luau VM with shared `package.loaded` caching.
- `loadstring`, `dofile`, and `loadfile` are stripped **before** calling `lua.sandbox(true)`.
- Hot reload: `/ai_reload` (re-reads scripts, resets sandbox cleanly via `sandbox(false)` -> reinstall -> `sandbox(true)`).
- Optional UI bridges (registered once in `crates/horizon-game/src/lib.rs`, keeping `finality-lua` independent of `finality-ui`):
  - `horizon.inspect_entity(id, label?)` forwards to `set_inspect_entity_handler`. When called inside an `entity_interact` handler, `finality-lua` returns `InteractionResult::Success` so vanilla entity menus (e.g. Wandering Trader) do not also open.
  - `horizon.panel.{set, open, close, toggle, remove, on_action}` serializes declarative `PanelOp` JSON messages to `finality-ui` via `set_panel_op_handler` and receives `PanelAction` payloads back via `dispatch_panel_action_json`.

## Module layout

| File | Responsibility |
| --- | --- |
| `src/lib.rs` | Built-in manifest (`MANIFEST_TOML`), `FinalityLua` `Hooks`, `LuauEntityPart`, `/ai_reload`, action/dirty-state flushing, optional `inspect_entity` callback |
| `src/runtime.rs` | `LuauRuntime`, sandboxing, `require` alias resolution (`@modkit`, `@<mod_id>/<path>`), `modkit` & `horizon` globals, `AiRegistry`, `call_isolated`, reload |
| `src/goals.rs` | `LuauGoal` implementing `mod_api::Goal`, `mob` proxy (`data`, `jump`, `look_at`, `navigate_to`, `delta_movement`, senses, raycasting) |
| `src/world_api.rs` | `WorldView` / `SnapshotWorldView`, `surface_height_at` (world-space Y from `Heightmap::MotionBlocking`), 3D Amanatides-Woo DDA `raycast_blocks` & `has_line_of_sight` |
| `src/state.rs` | `EntityAiState` (`Wire`) and `AI_STATE_ATTACHMENT` (`finality_lua:state`) with native nested NBT <-> JSON <-> Luau conversion |
| `src/scripts.rs` | Script discovery/loading from mod folders and `.hmod` archives, FNV-1a bundle fingerprinting |
| `src/scheduler.rs` | Persistent `game_time`, `horizon.after(ticks, fn)`, end-of-tick `PendingAction` queue |
| `src/commands.rs` | `CommandSpec` parser/matcher bridging mod command syntax to `mod_api::Command` |
| `tests/smoke.rs` | Unit/smoke tests (`cargo test -p finality-lua`) |

## Persistence & runtime quirks

- **Per-mob persistent state (`mob.data`):** stored in native nested NBT under `finality_lua:state` (`copy_on_death = false`, `sync = false`). Functions, threads, userdata, and buffers are stripped on encode.
- **Dirty-state flushing:** `general_entity_tick` only fires for mod/content entity types, not vanilla mobs. `dirty_states` are flushed on `server_tick` and hydrated on `entity_join_level` so vanilla mob state persists across server restarts too.
- **Goal vs. tick ordering:** on mod entity types, `Goal` callbacks run before `general_entity_tick` in the same tick; `general_entity_tick` must not overwrite `entity_states` if the entity is already loaded in memory.
- **Nearby/nearest fallback:** `GoalContext::host()` does not forward `level_entities_in`, so `server_tick` snapshots entities and online players into `SnapshotWorldView` for `mob:nearby()`, `mob:nearest()`, and `mob.nearest_player`.
- **`_G` is read-only:** Luau sandboxing freezes globals; share state across scripts via returned module tables, not `rawset(_G, ...)`.
- **`entity_interact` argument order:** listeners receive `(dimension, mob, player, held)`.
- **`horizon.ticks()`:** alias for `horizon.game_time()` backed by persistent world game time.
