//! Sandboxed Luau VM (`mlua` with `luau` + `vendored` + `serialize`), shared `package.loaded`
//! caching, `@alias` module resolution, native Luau `vector` helpers, and hot-reload.

use crate::commands::CommandSpec;
use crate::scheduler::{PendingAction, Scheduler};
use crate::scripts::{ScriptBundle, ScriptPackage, load_bundle};
use crate::state::EntityAiState;
use crate::world_api::{EmptyWorldView, NearbyEntitySnapshot, PlayerSnapshot, WorldView};
use mlua::{Function, Lua, RegistryKey, Table, Value, Vector};
use mod_api::GoalFlags;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// One goal registered by `E:goals({ { priority, goal_def }, ... })`.
pub struct RegisteredGoal {
    pub priority: i32,
    pub name: String,
    pub flags: GoalFlags,
    pub definition: RegistryKey,
}

/// All registrations attached to a single entity type via `M:entity(kind)`.
#[derive(Default)]
pub struct EntityScriptDef {
    pub mod_id: String,
    pub kind: String,
    pub goals: Vec<RegisteredGoal>,
    pub on_spawned: Option<RegistryKey>,
    pub on_tick: Option<RegistryKey>,
    pub on_hurt: Option<RegistryKey>,
    pub on_interact: Option<RegistryKey>,
    pub on_death: Option<RegistryKey>,
}

/// One registered `M:command(...)` entry paired with its Luau handler.
pub struct RegisteredCommand {
    pub spec: CommandSpec,
    pub handler: RegistryKey,
}

/// One `horizon.on(event_name, cb [, filter])` subscription.
pub struct EventListener {
    pub mod_id: String,
    pub filter: Option<String>,
    pub callback: RegistryKey,
}

/// Everything registered by all loaded mod scripts for the current generation.
#[derive(Default)]
pub struct AiRegistry {
    pub generation: u64,
    pub entities: BTreeMap<String, EntityScriptDef>,
    pub commands: Vec<RegisteredCommand>,
    pub events: HashMap<String, Vec<EventListener>>,
    pub panel_listeners: HashMap<String, Vec<(String, RegistryKey)>>,
    /// Ids of windows declared through `horizon.ui`, whose handles live only as long as this
    /// generation of scripts.
    pub ui_windows: HashSet<String>,
}

impl AiRegistry {
    pub fn entity_kinds(&self) -> Vec<String> {
        self.entities.keys().cloned().collect()
    }
}

/// Active per-call world snapshot installed temporarily while invoking Luau callbacks.
pub struct CallContext {
    pub world: Box<dyn WorldView + Send>,
    pub mod_id: String,
    pub feedback: Vec<String>,
}

impl Default for CallContext {
    fn default() -> Self {
        Self {
            world: Box::new(EmptyWorldView),
            mod_id: "finality_lua".to_owned(),
            feedback: Vec::new(),
        }
    }
}

/// Shared state bridged between Rust host calls and Luau closures.
#[derive(Default)]
pub struct SharedBridge {
    pub scheduler: Scheduler,
    pub registry: AiRegistry,
    pub call_context: CallContext,
    pub last_fingerprint: u64,
    pub last_error: Option<String>,
    /// Per-entity live cache (UUID or entity id -> `EntityAiState`) for headless tests
    /// and fallback lookups outside `EntityPartState` edit scopes.
    pub entity_states: HashMap<u32, EntityAiState>,
    /// Latest log lines emitted via `horizon.log(...)` (useful for tests & diagnostics).
    pub logs: Vec<String>,
    pub(crate) social: crate::social::SocialWorld,
    /// Entity IDs whose `EntityAiState` changed in memory and need committing to NBT.
    pub dirty_states: HashSet<u32>,
}

/// The sandboxed Luau runtime owning the VM, loaded packages, and registry generation.
pub struct LuauRuntime {
    lua: Lua,
    bridge: Arc<Mutex<SharedBridge>>,
    packages: Vec<ScriptPackage>,
    bundle: ScriptBundle,
}

// `mlua::Lua` is `Send` (without `send` feature it is !Send, so wrap carefully).
// Wait: we use `LuauRuntime` behind a `Mutex<LuauRuntime>` and `mlua::Lua` in 0.12
// requires either the `send` feature or thread affinity. We'll keep `LuauRuntime`
// on a single owner thread or enable `send` feature if needed!
// (See `Cargo.toml` note in `lib.rs`.)

impl LuauRuntime {
    /// Creates a new sandboxed Luau runtime for the given mod script packages.
    pub fn new(packages: Vec<ScriptPackage>) -> Result<Self, String> {
        let lua = Lua::new();

        let bridge = Arc::new(Mutex::new(SharedBridge::default()));
        let bundle = load_bundle(&packages)?;
        bridge.lock().unwrap().last_fingerprint = bundle.fingerprint;

        let runtime = Self {
            lua,
            bridge,
            packages,
            bundle,
        };
        runtime.install_globals()?;
        runtime.lua.sandbox(true).map_err(|e| format!("luau sandbox: {e}"))?;
        runtime.run_entries()?;
        Ok(runtime)
    }

    pub fn lua(&self) -> &Lua {
        &self.lua
    }

    pub fn bridge(&self) -> &Arc<Mutex<SharedBridge>> {
        &self.bridge
    }

    pub fn generation(&self) -> u64 {
        self.bridge.lock().unwrap().registry.generation
    }

    pub fn entity_kinds(&self) -> Vec<String> {
        self.bridge.lock().unwrap().registry.entity_kinds()
    }

    pub fn command_specs(&self) -> Vec<CommandSpec> {
        self.bridge
            .lock()
            .unwrap()
            .registry
            .commands
            .iter()
            .map(|c| c.spec.clone())
            .collect()
    }

    pub fn bundle_fingerprint(&self) -> u64 {
        self.bundle.fingerprint
    }

    /// Re-reads bundled scripts from disk; returns `Ok(true)` if scripts changed and reloaded.
    pub fn reload_if_changed(&mut self) -> Result<bool, String> {
        let next = load_bundle(&self.packages)?;
        if next.fingerprint == self.bundle.fingerprint {
            return Ok(false);
        }
        self.reload_with_bundle(next)?;
        Ok(true)
    }

    /// Force-reloads all bundled scripts from disk while preserving every entity's saved state.
    pub fn reload(&mut self) -> Result<u64, String> {
        let next = load_bundle(&self.packages)?;
        self.reload_with_bundle(next)
    }

    fn reload_with_bundle(&mut self, next: ScriptBundle) -> Result<u64, String> {
        // Clear pending timers and old registry keys so stale closures cannot linger.
        let old_windows = {
            let mut bridge = self.bridge.lock().unwrap();
            bridge.scheduler.clear_tasks(&self.lua);
            let mut old = std::mem::take(&mut bridge.registry);
            let old_windows = std::mem::take(&mut old.ui_windows);
            let next_gen = old.generation + 1;
            self.release_registry_keys(old);
            bridge.registry.generation = next_gen;
            bridge.last_fingerprint = next.fingerprint;
            bridge.last_error = None;
            old_windows
        };
        crate::emit_panel_op_json(r#"{"op":"reload_assets"}"#.to_owned());
        self.bundle = next;
        // Briefly unlock globals to reinstall fresh package.loaded/API tables, then re-sandbox.
        self.lua.sandbox(false).map_err(|e| format!("luau unsandbox: {e}"))?;
        self.install_globals()?;
        self.lua.sandbox(true).map_err(|e| format!("luau sandbox: {e}"))?;
        let ran = self.run_entries();
        // A window the new scripts did not declare again has nobody left to draw it.
        let kept = self.bridge.lock().unwrap().registry.ui_windows.clone();
        for id in old_windows.difference(&kept) {
            crate::emit_panel_op_json(serde_json::json!({ "op": "remove", "id": id }).to_string());
        }
        ran?;
        Ok(self.generation())
    }

    fn release_registry_keys(&self, old: AiRegistry) {
        for (_, def) in old.entities {
            for g in def.goals {
                let _ = self.lua.remove_registry_value(g.definition);
            }
            for k in [
                def.on_spawned,
                def.on_tick,
                def.on_hurt,
                def.on_interact,
                def.on_death,
            ]
            .into_iter()
            .flatten()
            {
                let _ = self.lua.remove_registry_value(k);
            }
        }
        for cmd in old.commands {
            let _ = self.lua.remove_registry_value(cmd.handler);
        }
        for (_, listeners) in old.events {
            for listener in listeners {
                let _ = self.lua.remove_registry_value(listener.callback);
            }
        }
        for (_, callback) in old.panel_listeners.into_values().flatten() {
            let _ = self.lua.remove_registry_value(callback);
        }
    }

    fn install_globals(&self) -> Result<(), String> {
        let lua = &self.lua;
        let globals = lua.globals();

        // Remove `loadstring` (and `dofile`/`loadfile` if present) before locking the sandbox.
        globals.raw_set("loadstring", Value::Nil).map_err(|e| e.to_string())?;
        globals.raw_set("dofile", Value::Nil).map_err(|e| e.to_string())?;
        globals.raw_set("loadfile", Value::Nil).map_err(|e| e.to_string())?;

        let package_loaded = lua.create_table().map_err(|e| e.to_string())?;
        let modkit_table = self.build_modkit_table().map_err(|e| e.to_string())?;
        package_loaded
            .raw_set("@modkit", modkit_table.clone())
            .map_err(|e| e.to_string())?;
        package_loaded
            .raw_set("modkit", modkit_table.clone())
            .map_err(|e| e.to_string())?;

        // Build custom `require` with single shared `package.loaded` cache + `@alias` lookup.
        let bundle_arc = Arc::new(self.bundle.clone());
        let loaded_for_req = package_loaded.clone();
        let bridge_for_req = self.bridge.clone();
        let require_fn = lua
            .create_function(move |lua, raw_name: String| {
                let current_mod = Some(bridge_for_req.lock().unwrap().call_context.mod_id.clone());
                if raw_name == "@modkit" || raw_name == "modkit" {
                    return loaded_for_req.get::<Value>("@modkit");
                }
                let script = bundle_arc
                    .resolve(current_mod.as_deref(), &raw_name)
                    .ok_or_else(|| {
                        mlua::Error::runtime(format!("module {raw_name:?} not found in scripts/"))
                    })?
                    .clone();
                let cache_key = format!("{}:{}", script.mod_id, script.module_name);
                if let Ok(cached) = loaded_for_req.get::<Value>(cache_key.as_str()) {
                    if !matches!(cached, Value::Nil) {
                        return Ok(cached);
                    }
                }
                // Cycle guard before execution.
                let prev_mod = {
                    let mut b = bridge_for_req.lock().unwrap();
                    std::mem::replace(&mut b.call_context.mod_id, script.mod_id.clone())
                };
                let chunk = lua
                    .load(&script.source)
                    .set_name(format!("@{}/{}", script.mod_id, script.archive_path));
                let result = chunk.eval::<Value>();
                bridge_for_req.lock().unwrap().call_context.mod_id = prev_mod;
                let value = result?;
                let stored = if matches!(value, Value::Nil) {
                    Value::Boolean(true)
                } else {
                    value
                };
                loaded_for_req.raw_set(cache_key.as_str(), stored.clone())?;
                Ok(stored)
            })
            .map_err(|e| e.to_string())?;

        // Build `horizon` global API table.
        let horizon_table = self.build_horizon_table().map_err(|e| e.to_string())?;

        globals
            .raw_set("modkit", modkit_table)
            .map_err(|e| e.to_string())?;
        globals
            .raw_set("horizon", horizon_table)
            .map_err(|e| e.to_string())?;
        globals
            .raw_set("require", require_fn)
            .map_err(|e| e.to_string())?;
        let pkg_tbl = lua.create_table().map_err(|e| e.to_string())?;
        pkg_tbl
            .raw_set("loaded", package_loaded)
            .map_err(|e| e.to_string())?;
        globals
            .raw_set("package", pkg_tbl)
            .map_err(|e| e.to_string())?;

        Ok(())
    }

    fn build_modkit_table(&self) -> mlua::Result<Table> {
        let lua = &self.lua;
        let modkit = lua.create_table()?;

        // modkit.mod(mod_id) -> mod handle
        let bridge_for_mod = self.bridge.clone();
        modkit.set(
            "mod",
            lua.create_function(move |lua, mod_id: String| {
                let handle = lua.create_table()?;
                handle.set("id", mod_id.clone())?;

                // M:entity(kind) -> entity builder
                let b_ent = bridge_for_mod.clone();
                let m_id_ent = mod_id.clone();
                handle.set(
                    "entity",
                    lua.create_function(move |lua, (_self, kind): (Table, String)| {
                        {
                            let mut b = b_ent.lock().unwrap();
                            b.registry
                                .entities
                                .entry(kind.clone())
                                .or_insert_with(|| EntityScriptDef {
                                    mod_id: m_id_ent.clone(),
                                    kind: kind.clone(),
                                    ..Default::default()
                                });
                        }
                        let e_tbl = lua.create_table()?;
                        e_tbl.set("kind", kind.clone())?;

                        // E:goals({ { priority, goal_def }, ... })
                        let b_g = b_ent.clone();
                        let k_g = kind.clone();
                        e_tbl.set(
                            "goals",
                            lua.create_function(move |lua, (_self, list): (Table, Table)| {
                                let mut goals = Vec::new();
                                for pair in list.sequence_values::<Table>() {
                                    let entry = pair?;
                                    let priority: i32 = entry.get(1)?;
                                    let def: Table = entry.get(2)?;
                                    let name: String =
                                        def.get::<Option<String>>("name")?.unwrap_or_else(|| {
                                            format!("luau_goal_{priority}")
                                        });
                                    let flags = parse_goal_flags(def.get::<Option<Table>>("flags")?);
                                    let definition = lua.create_registry_value(def)?;
                                    goals.push(RegisteredGoal {
                                        priority,
                                        name,
                                        flags,
                                        definition,
                                    });
                                }
                                let mut b = b_g.lock().unwrap();
                                let ent = b.registry.entities.entry(k_g.clone()).or_default();
                                for old in ent.goals.drain(..) {
                                    let _ = lua.remove_registry_value(old.definition);
                                }
                                ent.goals = goals;
                                Ok(())
                            })?,
                        )?;

                        // Lifecycle callbacks on E.
                        macro_rules! register_cb {
                            ($lua_name:literal, $field:ident) => {{
                                let b_cb = b_ent.clone();
                                let k_cb = kind.clone();
                                e_tbl.set(
                                    $lua_name,
                                    lua.create_function(
                                        move |lua, (_self, cb): (Table, Function)| {
                                            let key = lua.create_registry_value(cb)?;
                                            let mut b = b_cb.lock().unwrap();
                                            let ent =
                                                b.registry.entities.entry(k_cb.clone()).or_default();
                                            if let Some(old) = ent.$field.replace(key) {
                                                let _ = lua.remove_registry_value(old);
                                            }
                                            Ok(())
                                        },
                                    )?,
                                )?;
                            }};
                        }
                        register_cb!("on_spawned", on_spawned);
                        register_cb!("on_tick", on_tick);
                        register_cb!("on_hurt", on_hurt);
                        register_cb!("on_interact", on_interact);
                        register_cb!("on_death", on_death);

                        Ok(e_tbl)
                    })?,
                )?;

                // M:command(spec, perm_level, handler)
                let b_cmd = bridge_for_mod.clone();
                let m_id_cmd = mod_id.clone();
                handle.set(
                    "command",
                    lua.create_function(
                        move |lua,
                              (_self, spec_str, perm_level, handler): (
                            Table,
                            String,
                            u8,
                            Function,
                        )| {
                            let spec = CommandSpec::parse(&m_id_cmd, &spec_str, perm_level)
                                .map_err(mlua::Error::runtime)?;
                            let key = lua.create_registry_value(handler)?;
                            b_cmd.lock().unwrap().registry.commands.push(
                                RegisteredCommand {
                                    spec,
                                    handler: key,
                                },
                            );
                            Ok(())
                        },
                    )?,
                )?;

                Ok(handle)
            })?,
        )?;

        // modkit.Goal(def_table) -> def_table with `every(timer_name, interval_ticks)` attached.
        let bridge_for_goal = self.bridge.clone();
        modkit.set(
            "Goal",
            lua.create_function(move |lua, def: Table| {
                let b_ev = bridge_for_goal.clone();
                if def.get::<Value>("every")?.is_nil() {
                    def.set(
                        "every",
                        lua.create_function(
                            move |lua, (this, name, interval): (Table, String, u64)| {
                                if interval == 0 {
                                    return Ok(true);
                                }
                                let now = b_ev.lock().unwrap().scheduler.game_time();
                                let timers: Table = match this.get::<Option<Table>>("_timers")? {
                                    Some(t) => t,
                                    None => {
                                        let t = lua.create_table()?;
                                        this.set("_timers", t.clone())?;
                                        t
                                    }
                                };
                                let next_due: Option<u64> = timers.get(name.as_str())?;
                                if next_due.is_none_or(|due| now >= due) {
                                    timers.set(name.as_str(), now.saturating_add(interval))?;
                                    Ok(true)
                                } else {
                                    Ok(false)
                                }
                            },
                        )?,
                    )?;
                }
                Ok(def)
            })?,
        )?;

        // modkit.tell(who, text)
        let bridge_for_tell = self.bridge.clone();
        modkit.set(
            "tell",
            lua.create_function(move |_, (who, text): (String, String)| {
                bridge_for_tell
                    .lock()
                    .unwrap()
                    .scheduler
                    .queue_action(PendingAction::Tell { who, text });
                Ok(())
            })?,
        )?;

        Ok(modkit)
    }

    fn build_horizon_table(&self) -> mlua::Result<Table> {
        let lua = &self.lua;
        let h = lua.create_table()?;

        // horizon.on(event_name, callback [, filter])
        let b_on = self.bridge.clone();
        h.set(
            "on",
            lua.create_function(
                move |lua, (event, callback, filter): (String, Function, Option<String>)| {
                    let key = lua.create_registry_value(callback)?;
                    let mut b = b_on.lock().unwrap();
                    let mod_id = b.call_context.mod_id.clone();
                    b.registry
                        .events
                        .entry(event)
                        .or_default()
                        .push(EventListener {
                            mod_id,
                            filter,
                            callback: key,
                        });
                    Ok(())
                },
            )?,
        )?;

        // horizon.game_time() -> number (persistent world ticks)
        let b_time = self.bridge.clone();
        h.set(
            "game_time",
            lua.create_function(move |_, ()| {
                Ok(b_time.lock().unwrap().scheduler.game_time() as mlua::Number)
            })?,
        )?;
        // horizon.ticks() alias backed by persistent world game_time.
        let b_ticks = self.bridge.clone();
        h.set(
            "ticks",
            lua.create_function(move |_, ()| {
                Ok(b_ticks.lock().unwrap().scheduler.game_time() as mlua::Number)
            })?,
        )?;

        // horizon.after(ticks, fn)
        let b_after = self.bridge.clone();
        h.set(
            "after",
            lua.create_function(move |lua, (ticks, cb): (u64, Function)| {
                let key = lua.create_registry_value(cb)?;
                let mut b = b_after.lock().unwrap();
                let mod_id = b.call_context.mod_id.clone();
                b.scheduler.schedule_after(ticks, mod_id, key);
                Ok(())
            })?,
        )?;

        // horizon.block(x, y, z) -> string?
        let b_block = self.bridge.clone();
        h.set(
            "block",
            lua.create_function(move |_, (x, y, z): (i32, i32, i32)| {
                Ok(b_block.lock().unwrap().call_context.world.block_id(x, y, z))
            })?,
        )?;

        // horizon.surface_height(x, z) -> number?
        let b_surf = self.bridge.clone();
        h.set(
            "surface_height",
            lua.create_function(move |_, (x, z): (i32, i32)| {
                Ok(b_surf
                    .lock()
                    .unwrap()
                    .call_context
                    .world
                    .surface_height(x, z))
            })?,
        )?;

        // horizon.players() -> { PlayerInfo } (positions as native Luau `vector`)
        let b_players = self.bridge.clone();
        h.set(
            "players",
            lua.create_function(move |lua, ()| {
                let players = b_players.lock().unwrap().call_context.world.players();
                let out = lua.create_table_with_capacity(players.len(), 0)?;
                for (i, p) in players.iter().enumerate() {
                    out.set(i + 1, player_to_lua(lua, p)?)?;
                }
                Ok(out)
            })?,
        )?;

        // horizon.raycast(player_key, range) -> hit?
        let b_ray = self.bridge.clone();
        h.set(
            "raycast",
            lua.create_function(move |lua, (player_key, range): (String, f64)| {
                let hit = b_ray
                    .lock()
                    .unwrap()
                    .call_context
                    .world
                    .player_raycast(&player_key, range);
                match hit {
                    Some(hit) => Ok(Value::Table(hit_to_lua(lua, &hit)?)),
                    None => Ok(Value::Nil),
                }
            })?,
        )?;

        // horizon.raycast_blocks(from, to) -> hit? (native Amanatides-Woo DDA)
        let b_rblk = self.bridge.clone();
        h.set(
            "raycast_blocks",
            lua.create_function(move |lua, (from, to): (Value, Value)| {
                let from = value_to_vec3(&from)?;
                let to = value_to_vec3(&to)?;
                let b = b_rblk.lock().unwrap();
                let hit =
                    crate::world_api::raycast_blocks(from, to, |x, y, z| b.call_context.world.is_opaque(x, y, z));
                match hit {
                    Some(hit) => Ok(Value::Table(hit_to_lua(lua, &hit)?)),
                    None => Ok(Value::Nil),
                }
            })?,
        )?;

        // horizon.has_line_of_sight(from, to) -> boolean
        let b_los = self.bridge.clone();
        h.set(
            "has_line_of_sight",
            lua.create_function(move |_, (from, to): (Value, Value)| {
                let from = value_to_vec3(&from)?;
                let to = value_to_vec3(&to)?;
                let b = b_los.lock().unwrap();
                Ok(crate::world_api::has_line_of_sight(from, to, |x, y, z| {
                    b.call_context.world.is_opaque(x, y, z)
                }))
            })?,
        )?;

        // Output / deferred server action helpers.
        let b_ab = self.bridge.clone();
        h.set(
            "action_bar",
            lua.create_function(move |_, (who, text): (String, String)| {
                b_ab.lock()
                    .unwrap()
                    .scheduler
                    .queue_action(PendingAction::ActionBar { who, text });
                Ok(())
            })?,
        )?;

        let b_title = self.bridge.clone();
        h.set(
            "title",
            lua.create_function(move |_, (who, slot, text): (String, String, String)| {
                b_title
                    .lock()
                    .unwrap()
                    .scheduler
                    .queue_action(PendingAction::Title { who, slot, text });
                Ok(())
            })?,
        )?;

        let b_sum = self.bridge.clone();
        h.set(
            "summon",
            lua.create_function(
                move |_, (dim, kind, a, b, c): (String, String, Value, Option<f64>, Option<f64>)| {
                    let pos = if let (Some(y), Some(z)) = (b, c) {
                        let x = a
                            .as_f64()
                            .ok_or_else(|| mlua::Error::runtime("expected number for x coordinate"))?;
                        [x, y, z]
                    } else {
                        value_to_vec3(&a)?
                    };
                    b_sum
                        .lock()
                        .unwrap()
                        .scheduler
                        .queue_action(PendingAction::Summon {
                            dimension: dim,
                            kind,
                            pos,
                        });
                    Ok(())
                },
            )?,
        )?;

        let b_give = self.bridge.clone();
        h.set(
            "give_items",
            lua.create_function(move |_, (player, item_id, count): (String, String, u32)| {
                b_give
                    .lock()
                    .unwrap()
                    .scheduler
                    .queue_action(PendingAction::GiveItems {
                        player,
                        item_id,
                        count,
                    });
                Ok(())
            })?,
        )?;

        let b_cmd = self.bridge.clone();
        h.set(
            "run_command",
            lua.create_function(move |_, command: String| {
                b_cmd
                    .lock()
                    .unwrap()
                    .scheduler
                    .queue_action(PendingAction::RunCommand { command });
                Ok(())
            })?,
        )?;

        let b_fb = self.bridge.clone();
        h.set(
            "feedback",
            lua.create_function(move |_, text: String| {
                let mut b = b_fb.lock().unwrap();
                b.call_context.feedback.push(text);
                Ok(())
            })?,
        )?;

        let panel_tbl = lua.create_table()?;
        panel_tbl.set(
            "set",
            lua.create_function(|lua, spec: Value| {
                let json_val = crate::state::lua_value_to_json(&spec).ok_or_else(|| mlua::Error::runtime("horizon.panel.set expects serializable values"))?;
                let mut obj = match json_val {
                    serde_json::Value::Object(m) => m,
                    _ => return Err(mlua::Error::runtime("horizon.panel.set expects a table")),
                };
                obj.insert("op".to_owned(), serde_json::Value::String("upsert".to_owned()));
                let _ = lua;
                crate::emit_panel_op_json(serde_json::Value::Object(obj).to_string());
                Ok(())
            })?,
        )?;
        panel_tbl.set(
            "open",
            lua.create_function(|_, id: String| {
                let payload = serde_json::json!({ "op": "set_open", "id": id, "open": true });
                crate::emit_panel_op_json(payload.to_string());
                Ok(())
            })?,
        )?;
        panel_tbl.set(
            "close",
            lua.create_function(|_, id: String| {
                let payload = serde_json::json!({ "op": "set_open", "id": id, "open": false });
                crate::emit_panel_op_json(payload.to_string());
                Ok(())
            })?,
        )?;
        panel_tbl.set(
            "toggle",
            lua.create_function(|_, id: String| {
                let payload = serde_json::json!({ "op": "toggle", "id": id });
                crate::emit_panel_op_json(payload.to_string());
                Ok(())
            })?,
        )?;
        panel_tbl.set(
            "remove",
            lua.create_function(|_, id: String| {
                let payload = serde_json::json!({ "op": "remove", "id": id });
                crate::emit_panel_op_json(payload.to_string());
                Ok(())
            })?,
        )?;
        let b_panel = self.bridge.clone();
        panel_tbl.set(
            "on_action",
            lua.create_function(move |lua, (panel_id, cb): (String, Function)| {
                let key = lua.create_registry_value(cb)?;
                let mut b = b_panel.lock().unwrap();
                let mod_id = b.call_context.mod_id.clone();
                b.registry
                    .panel_listeners
                    .entry(panel_id)
                    .or_default()
                    .push((mod_id, key));
                Ok(())
            })?,
        )?;
        h.set("ui", self.build_ui_table()?)?;
        h.set("panel", panel_tbl)?;
        h.set(
            "inspect_entity",
            lua.create_function(|_, (id, label): (u32, Option<String>)| {
                crate::request_inspect_entity(id, label.unwrap_or_else(|| "entity".to_owned()));
                Ok(())
            })?,
        )?;
        let b_log = self.bridge.clone();
        h.set(
            "log",
            lua.create_function(move |_, text: String| {
                log::info!("[finality_lua] {text}");
                b_log.lock().unwrap().logs.push(text);
                Ok(())
            })?,
        )?;

        Ok(h)
    }

    fn run_entries(&self) -> Result<(), String> {
        let entries = self.bundle.entries.clone();
        for (mod_id, key) in entries {
            let Some(script) = self.bundle.modules.get(&key) else {
                continue;
            };
            let prev = {
                let mut b = self.bridge.lock().unwrap();
                std::mem::replace(&mut b.call_context.mod_id, mod_id.clone())
            };
            let res = self
                .lua
                .load(&script.source)
                .set_name(format!("@{}/{}", mod_id, script.archive_path))
                .exec();
            self.bridge.lock().unwrap().call_context.mod_id = prev;
            if let Err(err) = res {
                let msg = format!("{mod_id}:{} failed to load: {err}", script.archive_path);
                self.bridge.lock().unwrap().last_error = Some(msg.clone());
                return Err(msg);
            }
        }
        Ok(())
    }

    /// Advances `game_time` by 1 (or sets it explicitly), runs all due `after()` tasks
    /// with error isolation, and returns queued `PendingAction`s to drain against `ServerHost`.
    pub fn tick_scheduler(&self, game_time: Option<u64>) -> Vec<PendingAction> {
        let due = {
            let mut b = self.bridge.lock().unwrap();
            match game_time {
                Some(t) => b.scheduler.set_game_time(t),
                None => {
                    b.scheduler.advance_one_tick();
                }
            }
            b.scheduler.take_due()
        };
        for task in due {
            if let Ok(func) = self.lua.registry_value::<Function>(&task.callback) {
                self.call_isolated(&task.mod_id, "after", func, ());
            }
            let _ = self.lua.remove_registry_value(task.callback);
        }
        self.bridge.lock().unwrap().scheduler.take_actions()
    }

    /// Calls a Luau function with full error containment (never panics the server thread).
    pub fn call_isolated<A: mlua::IntoLuaMulti>(
        &self,
        mod_id: &str,
        context: &str,
        func: Function,
        args: A,
    ) -> Option<Value> {
        let prev = {
            let mut b = self.bridge.lock().unwrap();
            std::mem::replace(&mut b.call_context.mod_id, mod_id.to_owned())
        };
        let result = func.call::<Value>(args);
        self.bridge.lock().unwrap().call_context.mod_id = prev;
        match result {
            Ok(v) => Some(v),
            Err(err) => {
                let msg = format!("[finality_lua] {mod_id}:{context}: {err}");
                log::warn!("{msg}");
                self.bridge.lock().unwrap().last_error = Some(msg);
                None
            }
        }
    }

    /// Dispatches a registered command invocation by matching `CommandSpec`.
    pub fn dispatch_command(
        &self,
        invocation: &mod_api::CommandInvocation,
        player_table: Option<Table>,
    ) -> (bool, Vec<String>, Vec<PendingAction>) {
        let matched = {
            let b = self.bridge.lock().unwrap();
            b.registry
                .commands
                .iter()
                .find(|c| c.spec.matches(invocation))
                .and_then(|c| {
                    self.lua
                        .registry_value::<Function>(&c.handler)
                        .ok()
                        .map(|f| (c.spec.mod_id.clone(), c.spec.usage.clone(), f))
                })
        };
        let Some((mod_id, usage, func)) = matched else {
            return (false, Vec::new(), Vec::new());
        };
        let args_table = match crate::commands::invocation_args_to_lua(&self.lua, invocation) {
            Ok(t) => t,
            Err(err) => {
                log::warn!("[finality_lua] {mod_id}:command({usage}): {err}");
                return (true, Vec::new(), Vec::new());
            }
        };
        let player_val = player_table.map(Value::Table).unwrap_or(Value::Nil);
        self.bridge.lock().unwrap().call_context.feedback.clear();
        self.call_isolated(&mod_id, &format!("command({usage})"), func, (player_val, args_table));
        let mut b = self.bridge.lock().unwrap();
        let feedback = std::mem::take(&mut b.call_context.feedback);
        let actions = b.scheduler.take_actions();
        (true, feedback, actions)
    }

    /// Builds `horizon.ui` from `ui.luau`.
    fn build_ui_table(&self) -> mlua::Result<Table> {
        let bridge = self.bridge.clone();
        let emit = self.lua.create_function(move |_, op: Value| {
            let json = crate::state::lua_value_to_json(&op)
                .ok_or_else(|| mlua::Error::runtime("horizon.ui expects serializable values"))?;
            if let Some(id) = json.get("id").and_then(|id| id.as_str()) {
                let windows = &mut bridge.lock().unwrap().registry.ui_windows;
                match json.get("op").and_then(|op| op.as_str()) {
                    Some("upsert") => _ = windows.insert(id.to_owned()),
                    Some("remove") => _ = windows.remove(id),
                    _ => {}
                }
            }
            crate::emit_panel_op_json(json.to_string());
            Ok(())
        })?;
        // One window per id: declaring it again replaces its listener too.
        let bridge = self.bridge.clone();
        let on_action = self.lua.create_function(move |lua, (id, cb): (String, Function)| {
            let key = lua.create_registry_value(cb)?;
            let mut b = bridge.lock().unwrap();
            let mod_id = b.call_context.mod_id.clone();
            let old = b.registry.panel_listeners.insert(id, vec![(mod_id, key)]);
            drop(b);
            for (_, key) in old.into_iter().flatten() {
                lua.remove_registry_value(key)?;
            }
            Ok(())
        })?;
        let log = self.lua.create_function({
            let bridge = self.bridge.clone();
            move |_, text: String| {
                log::warn!("[finality_lua] {text}");
                bridge.lock().unwrap().last_error = Some(text);
                Ok(())
            }
        })?;
        self.lua
            .load(include_str!("ui.luau"))
            .set_name("=horizon.ui")
            .call((emit, on_action, log))
    }

    /// Runs the `horizon.panel.on_action` listeners of a panel. Game actions they queue
    /// (`run_command`, `summon`, ...) stay queued for the next server tick.
    pub fn dispatch_panel_action(&self, panel_id: &str, payload: &serde_json::Value) {
        let listeners = {
            let b = self.bridge.lock().unwrap();
            b.registry
                .panel_listeners
                .get(panel_id)
                .into_iter()
                .flatten()
                .filter_map(|(mod_id, key)| {
                    self.lua
                        .registry_value::<Function>(key)
                        .ok()
                        .map(|f| (mod_id.clone(), f))
                })
                .collect::<Vec<_>>()
        };
        if listeners.is_empty() {
            return;
        }
        let Ok(arg) = crate::state::json_to_lua_value(&self.lua, payload) else {
            return;
        };
        for (mod_id, func) in listeners {
            let _ = self.call_isolated(
                &mod_id,
                &format!("panel_action({panel_id})"),
                func,
                arg.clone(),
            );
        }
    }

    /// Dispatches `horizon.on(event_name, ...)` listeners matching `filter`.
    pub fn dispatch_event<A: mlua::IntoLuaMulti + Clone>(
        &self,
        event_name: &str,
        filter: Option<&str>,
        args: A,
    ) -> Vec<PendingAction> {
        let listeners = {
            let b = self.bridge.lock().unwrap();
            b.registry
                .events
                .get(event_name)
                .into_iter()
                .flatten()
                .filter(|l| match (&l.filter, filter) {
                    (None, _) => true,
                    (Some(expected), Some(actual)) => expected == actual,
                    (Some(_), None) => false,
                })
                .filter_map(|l| {
                    self.lua
                        .registry_value::<Function>(&l.callback)
                        .ok()
                        .map(|f| (l.mod_id.clone(), f))
                })
                .collect::<Vec<_>>()
        };
        for (mod_id, func) in listeners {
            self.call_isolated(&mod_id, event_name, func, args.clone());
        }
        self.bridge.lock().unwrap().scheduler.take_actions()
    }
}

/// Converts a Luau `vector` value (or legacy `{x, y, z}` table) into `[f64; 3]`.
pub fn value_to_vec3(value: &Value) -> mlua::Result<[f64; 3]> {
    match value {
        Value::Vector(v) => Ok([v.x() as f64, v.y() as f64, v.z() as f64]),
        Value::Table(t) => {
            let x = t
                .get::<Option<f64>>("x")?
                .or_else(|| t.get::<Option<f64>>(1).ok().flatten())
                .ok_or_else(|| mlua::Error::runtime("expected vector with x/y/z"))?;
            let y = t
                .get::<Option<f64>>("y")?
                .or_else(|| t.get::<Option<f64>>(2).ok().flatten())
                .ok_or_else(|| mlua::Error::runtime("expected vector with x/y/z"))?;
            let z = t
                .get::<Option<f64>>("z")?
                .or_else(|| t.get::<Option<f64>>(3).ok().flatten())
                .ok_or_else(|| mlua::Error::runtime("expected vector with x/y/z"))?;
            Ok([x, y, z])
        }
        other => Err(mlua::Error::runtime(format!(
            "expected Luau vector, got {}",
            other.type_name()
        ))),
    }
}

/// Converts `[f64; 3]` to a native Luau `vector`.
pub fn vec3_to_lua(v: [f64; 3]) -> Vector {
    Vector::new(v[0] as f32, v[1] as f32, v[2] as f32)
}

pub fn hit_to_lua(lua: &Lua, hit: &crate::world_api::RaycastHit) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set(
        "block",
        vec3_to_lua([hit.block[0] as f64, hit.block[1] as f64, hit.block[2] as f64]),
    )?;
    t.set("position", vec3_to_lua(hit.position))?;
    t.set(
        "normal",
        vec3_to_lua([
            hit.normal[0] as f64,
            hit.normal[1] as f64,
            hit.normal[2] as f64,
        ]),
    )?;
    t.set("distance", hit.distance)?;
    Ok(t)
}

pub fn player_to_lua(lua: &Lua, p: &PlayerSnapshot) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set("id", p.entity_id)?;
    t.set("name", p.name.as_str())?;
    t.set("uuid", p.uuid.as_str())?;
    t.set("position", vec3_to_lua(p.position))?;
    t.set("yaw", p.yaw)?;
    t.set("pitch", p.pitch)?;
    t.set("dimension", p.dimension.as_str())?;
    t.set("game_mode", p.game_mode)?;
    if let Some(item) = &p.held_item {
        let held = lua.create_table()?;
        held.set("item", item.as_str())?;
        t.set("held", held)?;
    }
    let effects = lua.create_table_with_capacity(p.effects.len(), 0)?;
    for (i, eff) in p.effects.iter().enumerate() {
        effects.set(i + 1, eff.as_str())?;
    }
    t.set("effects", effects)?;
    let armor = lua.create_table_with_capacity(p.armor.len(), 0)?;
    for (i, a) in p.armor.iter().enumerate() {
        armor.set(i + 1, a.as_str())?;
    }
    t.set("armor", armor)?;
    Ok(t)
}

pub fn nearby_to_lua(lua: &Lua, n: &NearbyEntitySnapshot) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set("id", n.id)?;
    t.set("velocity", vec3_to_lua(n.velocity))?;
    t.set("kind", n.kind.as_str())?;
    t.set("position", vec3_to_lua(n.position))?;
    t.set("distance", n.distance)?;
    t.set("hostile", n.hostile)?;
    Ok(t)
}

fn parse_goal_flags(table: Option<Table>) -> GoalFlags {
    let Some(table) = table else {
        return GoalFlags::NONE;
    };
    let mut flags = GoalFlags::NONE;
    for flag in table.sequence_values::<String>().flatten() {
        flags = match flag.to_ascii_lowercase().as_str() {
            "move" => flags.union(GoalFlags::MOVE),
            "look" => flags.union(GoalFlags::LOOK),
            "jump" => flags.union(GoalFlags::JUMP),
            "target" => flags.union(GoalFlags::TARGET),
            _ => flags,
        };
    }
    flags
}
