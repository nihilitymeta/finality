//! Bridge between Luau `modkit.Goal` definitions and Horizon's `EntityPart` / `Goal` /
//! `GoalContext`.
//!
//! Uses `lua.scope` so every `mob:*` world read (`block`, `surface_height`, `nearby`,
//! `nearest`, `raycast_blocks`, `has_line_of_sight`) hits the live `&dyn Host` and
//! `LevelRef` directly with zero `unsafe` and zero stale block caches.

use crate::runtime::{
    LuauRuntime, hit_to_lua, player_to_lua, value_to_vec3, vec3_to_lua,
};
use crate::reload::mod_of;
use crate::state::{EntityAiState, TooLarge, lua_table_to_state, state_to_lua_table};
use crate::sight::{BUDGET_MESSAGE, SightScan};
use crate::world_api::{collect_nearby, collect_players, is_opaque_block_id, merge_nearby, surface_height_at};
use mlua::{Function, Table, Value};
use mod_api::{BlockKey, Goal, GoalContext, GoalFlags};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

/// Snapshot of a goal action buffer flushed into `GoalContext` right after a Luau callback.
#[derive(Default)]
struct GoalCommands {
    jump: bool,
    look_at: Option<[f64; 3]>,
    move_to: Option<([f64; 3], f64)>,
    stop_navigation: bool,
    set_delta_movement: Option<[f64; 3]>,
    add_delta_movement: Option<[f64; 3]>,
    attack: Option<u32>,
}

/// One live mob goal instance driving a Luau goal table on Horizon's `GoalSelector`.
pub struct LuauGoal {
    runtime: Arc<Mutex<LuauRuntime>>,
    mod_id: String,
    entity_kind: String,
    goal_name: String,
    static_name: &'static str,
    flags: GoalFlags,
    /// Instance-local transient state serialized per-mob across ticks (never saved to NBT).
    instance_fields: EntityAiState,
    /// Last runtime generation this instance synced against (enables seamless hot-reload).
    generation: u64,
}

impl LuauGoal {
    pub fn new(
        runtime: Arc<Mutex<LuauRuntime>>,
        mod_id: String,
        entity_kind: String,
        goal_name: String,
        flags: GoalFlags,
    ) -> Self {
        let generation = runtime.lock().unwrap().generation();
        let static_name = interned(&goal_name);
        Self {
            runtime,
            mod_id,
            entity_kind,
            goal_name,
            static_name,
            flags,
            instance_fields: EntityAiState::default(),
            generation,
        }
    }

    fn run_callback(&mut self, cx: &mut GoalContext<'_>, method: &str) -> Option<Value> {
        let rt = self.runtime.lock().unwrap();
        let current_gen = rt.generation();
        if current_gen != self.generation {
            self.generation = current_gen;
        }
        let lua = rt.lua();

        // Look up the current generation's goal definition table.
        let def_table: Table = {
            let b = rt.bridge().lock().unwrap();
            let goals = &b.registry.entities.get(&self.entity_kind)?.goals;
            // A reload may have moved the goal to or from a script set of its mod.
            let named = || goals.iter().filter(|g| g.name == self.goal_name);
            let goal = named().find(|g| g.unit == self.mod_id).or_else(|| named().find(|g| mod_of(&g.unit) == mod_of(&self.mod_id)))?;
            if self.mod_id != goal.unit {
                self.mod_id = goal.unit.clone();
            }
            lua.registry_value::<Table>(&goal.definition).ok()?
        };
        let Ok(func) = def_table.get::<Function>(method) else {
            return None;
        };

        // Build fresh `self` table inheriting methods from the current goal definition,
        // overlaying this goal instance's transient fields.
        let instance_table = state_to_lua_table(lua, &self.instance_fields).ok()?;
        if let Ok(mt) = lua.create_table() {
            let _ = mt.set("__index", def_table.clone());
            let _ = instance_table.set_metatable(Some(mt));
        }

        // Snapshot core mob properties from `GoalContext`.
        let mob_ref = cx.mob();
        let entity = mob_ref.entity();
        let entity_id = entity.id();
        let vel = cx.delta_movement();
        let saved_state = rt
            .bridge()
            .lock()
            .unwrap()
            .entity_states
            .get(&entity_id)
            .cloned()
            .unwrap_or_default();
        let data_table = state_to_lua_table(lua, &saved_state).ok()?;
        let cmds = Arc::new(Mutex::new(GoalCommands::default()));

        let host = cx.host();
        let pos = entity.position(host).unwrap_or([0.0; 3]);
        let rot = entity.rotation(host).unwrap_or([0.0; 2]);
        let rotation_pose = cx.rotation_pose();
        let in_water = entity.is_in_water(host).unwrap_or(false);
        let baby = mob_ref.living().baby(host).unwrap_or(false);
        let nav_done = mob_ref.is_done(host).unwrap_or(false);
        let level_opt = entity.level(host);
        // Goals run inside the tick, before `server_tick` syncs the scheduler. On
        // the first tick after a world load that left `horizon.ticks()` at 0 (and
        // made reports about the past look like they were from the future).
        let now = level_opt.and_then(|lvl| lvl.game_time(host));
        rt.bridge().lock().unwrap().scheduler.catch_up(now);

        // Snapshot fallback lists refreshed each `server_tick`.
        let population = rt.bridge().lock().unwrap().social.population(level_opt);
        let dimension = level_opt.and_then(|lvl| lvl.dimension().id(host));
        let live_players = level_opt
            .map(|lvl| collect_players(host, lvl))
            .unwrap_or_default();
        let nearest_player = {
            let players = if live_players.is_empty() { &population.players } else { &live_players };
            players.iter().min_by(|a, b| {
                let da = dist_sq(a.position, pos);
                let db = dist_sq(b.position, pos);
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            })
        };

        let eyes = entity.eye_position(host).unwrap_or([pos[0], pos[1] + 1.2, pos[2]]);
        let facing = entity.view_vector(host);

        let pop = population.as_ref();
        let neighbors = move |r: f64| {
            if !r.is_finite() || r < 0.0 { return Vec::new(); }
            let live = level_opt.map(|lvl| collect_nearby(host, lvl, entity_id, pos, r)).unwrap_or_default();
            merge_nearby(live, pop.nearby(entity_id, pos, r))
        };
        // One ray budget and one set of read caches per callback; see `sight.rs`.
        let sight = SightScan::<BlockKey>::new();
        let sight = &sight;
        // `lua.scope` safely borrows `host` for the exact duration of this callback.
        let result = lua
            .scope(|scope| {
                crate::live_world::install(scope, rt.live(), host, level_opt)?;
                let mob_table = lua.create_table()?;
                mob_table.set("id", entity_id)?;
                mob_table.set("kind", self.entity_kind.as_str())?;
                mob_table.set("position", vec3_to_lua(pos))?;
                mob_table.set("yaw", rot[0])?;
                mob_table.set("pitch", rot[1])?;
                if let Some([head_yaw, head_pitch, body_yaw]) = rotation_pose {
                    mob_table.set("head_yaw", head_yaw)?;
                    mob_table.set("head_pitch", head_pitch)?;
                    mob_table.set("body_yaw", body_yaw)?;
                }
                mob_table.set("baby", baby)?;
                mob_table.set("in_water", in_water)?;
                mob_table.set("navigation_done", nav_done)?;
                let eye_height = (eyes[1] - pos[1]) as f32;
                crate::navigation::install(
                    scope,
                    &mob_table,
                    |cost, visit| cx.reachable_area(cost, visit),
                    |threat, eye_height, candidates| {
                        cx.cover_visibility(threat, eye_height, candidates)
                    },
                    eye_height,
                )?;
                mob_table.set("data", data_table.clone())?;
                mob_table.set("dimension", dimension.as_deref())?;
                crate::perception::install(scope, &mob_table, crate::perception::Listener {
                    id: entity_id, eyes, facing, noises: &pop.noises, level: level_opt, host, sight,
                })?;
                crate::social::install(scope, &mob_table, crate::social::Observer {
                    id: entity_id, pos, level: level_opt, owner: crate::reload::mod_of(&self.mod_id),
                    data: &data_table, bridge: rt.bridge(), population: pop,
                })?;
                if let Some(np) = nearest_player {
                    mob_table.set("nearest_player", player_to_lua(lua, np)?)?;
                }

                // Live world reads scoped strictly to this tick.
                mob_table.set(
                    "block",
                    scope.create_function(move |_, (_self, x, y, z): (Table, i32, i32, i32)| {
                        Ok(level_opt
                            .and_then(|lvl| lvl.block(host, [x, y, z]).map(|b| b.id(host))))
                    })?,
                )?;
                mob_table.set(
                    "surface_height",
                    scope.create_function(move |_, (_self, x, z): (Table, i32, i32)| {
                        Ok(level_opt.and_then(|lvl| surface_height_at(host, lvl, x, z)))
                    })?,
                )?;
                mob_table.set(
                    "nearby",
                    scope.create_function(move |lua, (_self, range): (Table, Option<f64>)| {
                        let r = range.unwrap_or(16.0);
                        let list = neighbors(r);
                        let out = lua.create_table_with_capacity(list.len(), 0)?;
                        for (i, n) in list.iter().enumerate() {
                            out.set(i + 1, pop.peer_table(lua, n)?)?;
                        }
                        Ok(out)
                    })?,
                )?;
                mob_table.set(
                    "nearest",
                    scope.create_function(
                        move |lua, (_self, kind, range): (Table, String, Option<f64>)| {
                            let r = range.unwrap_or(24.0);
                            let found = neighbors(r).into_iter().find(|n| n.kind == kind);
                            match found {
                                Some(n) => Ok(Value::Table(pop.peer_table(lua, &n)?)),
                                None => Ok(Value::Nil),
                            }
                        },
                    )?,
                )?;
                mob_table.set(
                    "raycast_blocks",
                    scope.create_function(move |lua, (_self, to): (Table, Value)| {
                        let target = value_to_vec3(&to)?;
                        let Some(lvl) = level_opt else { return Ok(Value::Nil) };
                        let hit = sight
                            .cast(
                                eyes,
                                target,
                                |p| lvl.block(host, p),
                                |b| is_opaque_block_id(&b.id(host)),
                            )
                            .map_err(|_| mlua::Error::runtime(BUDGET_MESSAGE))?;
                        match hit {
                            Some(h) => Ok(Value::Table(hit_to_lua(lua, &h)?)),
                            None => Ok(Value::Nil),
                        }
                    })?,
                )?;
                mob_table.set(
                    "has_line_of_sight",
                    scope.create_function(move |_, (_self, to): (Table, Value)| {
                        let target = value_to_vec3(&to)?;
                        let Some(lvl) = level_opt else { return Ok(false) };
                        sight
                            .cast(
                                eyes,
                                target,
                                |p| lvl.block(host, p),
                                |b| is_opaque_block_id(&b.id(host)),
                            )
                            .map(|hit| hit.is_none())
                            .map_err(|_| mlua::Error::runtime(BUDGET_MESSAGE))
                    })?,
                )?;

                // Buffered `GoalContext` write controls.
                let c_jump = cmds.clone();
                mob_table.set(
                    "jump",
                    scope.create_function(move |_, _self: Table| {
                        c_jump.lock().unwrap().jump = true;
                        Ok(())
                    })?,
                )?;
                let c_look = cmds.clone();
                mob_table.set(
                    "look_at",
                    scope.create_function(
                        move |_, (_self, a, b, c): (Table, Value, Option<f64>, Option<f64>)| {
                            let target = parse_pos_args(a, b, c)?;
                            c_look.lock().unwrap().look_at = Some(target);
                            Ok(())
                        },
                    )?,
                )?;
                let c_nav = cmds.clone();
                mob_table.set(
                    "navigate_to",
                    scope.create_function(
                        move |_, (_self, a, b, c, d): (Table, Value, f64, Option<f64>, Option<f64>)| {
                            let (target, speed) = parse_nav_args(a, b, c, d)?;
                            c_nav.lock().unwrap().move_to = Some((target, speed));
                            Ok(true)
                        },
                    )?,
                )?;
                let c_move = cmds.clone();
                mob_table.set(
                    "move_to",
                    scope.create_function(
                        move |_, (_self, a, b, c, d): (Table, Value, f64, Option<f64>, Option<f64>)| {
                            let (target, speed) = parse_nav_args(a, b, c, d)?;
                            c_move.lock().unwrap().move_to = Some((target, speed));
                            Ok(true)
                        },
                    )?,
                )?;
                let c_mt = cmds.clone();
                mob_table.set(
                    "move_toward",
                    scope.create_function(
                        move |_, (_self, a, b, c, d): (Table, Value, f64, Option<f64>, Option<f64>)| {
                            let (target, speed) = parse_nav_args(a, b, c, d)?;
                            c_mt.lock().unwrap().move_to = Some((target, speed));
                            Ok(true)
                        },
                    )?,
                )?;
                let c_stop = cmds.clone();
                mob_table.set(
                    "stop_navigation",
                    scope.create_function(move |_, _self: Table| {
                        c_stop.lock().unwrap().stop_navigation = true;
                        Ok(())
                    })?,
                )?;
                mob_table.set(
                    "delta_movement",
                    scope.create_function(move |_, _self: Table| Ok(vec3_to_lua(vel)))?,
                )?;
                let c_setv = cmds.clone();
                mob_table.set(
                    "set_delta_movement",
                    scope.create_function(
                        move |_, (_self, a, b, c): (Table, Value, Option<f64>, Option<f64>)| {
                            let v = parse_pos_args(a, b, c)?;
                            c_setv.lock().unwrap().set_delta_movement = Some(v);
                            Ok(true)
                        },
                    )?,
                )?;
                let c_addv = cmds.clone();
                mob_table.set(
                    "add_delta_movement",
                    scope.create_function(
                        move |_, (_self, a, b, c): (Table, Value, Option<f64>, Option<f64>)| {
                            let d = parse_pos_args(a, b, c)?;
                            c_addv.lock().unwrap().add_delta_movement = Some(d);
                            Ok(true)
                        },
                    )?,
                )?;

                let c_attack = cmds.clone();
                mob_table.set(
                    "attack",
                    scope.create_function(move |_, (_self, target): (Table, Value)| {
                        c_attack.lock().unwrap().attack = Some(parse_entity_id(&target)?);
                        Ok(())
                    })?,
                )?;

                Ok(rt.call_isolated(
                    &self.mod_id,
                    &format!("{}::{}.{}", self.entity_kind, self.goal_name, method),
                    func,
                    (instance_table.clone(), mob_table),
                ))
            })
            .ok()
            .flatten();
        crate::live_world::clear(rt.live());

        // Persist updated `mob.data` back to bridge state store and mark dirty if changed.
        let updated_state = lua_table_to_state(&data_table).unwrap_or_else(|TooLarge| {
            rt.warn_once(format!("{}: mob.data of a {} is too large to save; what it held before is kept", self.mod_id, self.entity_kind));
            saved_state.clone()
        });
        if updated_state != saved_state {
            let mut b = rt.bridge().lock().unwrap();
            b.social.restore(entity_id, &updated_state);
            b.entity_states.insert(entity_id, updated_state);
            b.dirty_states.insert(entity_id);
        }

        // Persist transient instance fields (`self.*`) across ticks of this goal object.
        match lua_table_to_state(&instance_table) {
            Ok(fields) => self.instance_fields = fields,
            Err(TooLarge) => rt.warn_once(format!(
                "{}: `self` of goal {} is too large to keep; keep large tables in a local of the script",
                self.mod_id, self.goal_name
            )),
        }

        // Apply buffered `GoalContext` commands.
        let pending = cmds.lock().unwrap();
        if pending.jump {
            cx.jump();
        }
        if let Some(target) = pending.look_at {
            cx.look_at(target);
        }
        if pending.stop_navigation {
            cx.stop_navigation();
        }
        if let Some((target, speed)) = pending.move_to {
            cx.move_to(target, speed);
        }
        if let Some(v) = pending.set_delta_movement {
            cx.set_delta_movement(v);
        }
        if let Some(d) = pending.add_delta_movement {
            cx.add_delta_movement(d);
        }
        // The game applies the blow after the goals, so `on_hurt` and `on_death` don't run in here.
        if let Some(target) = pending.attack {
            let target = cx.host().entity(target).and_then(|e| cx.host().living(e));
            if let Some(target) = target {
                cx.attack(target);
            }
        }

        result
    }
}
impl Goal for LuauGoal {
    fn flags(&self) -> GoalFlags {
        self.flags
    }

    fn name(&self) -> &'static str {
        self.static_name
    }

    fn can_use(&mut self, cx: &mut GoalContext<'_>) -> bool {
        matches!(self.run_callback(cx, "can_use"), Some(Value::Boolean(true)))
    }

    fn can_continue(&mut self, cx: &mut GoalContext<'_>) -> bool {
        match self.run_callback(cx, "can_continue") {
            Some(Value::Boolean(b)) => b,
            Some(Value::Nil) | None => self.can_use(cx),
            _ => false,
        }
    }

    fn start(&mut self, cx: &mut GoalContext<'_>) {
        self.run_callback(cx, "start");
    }

    fn tick(&mut self, cx: &mut GoalContext<'_>) {
        self.run_callback(cx, "tick");
    }

    fn stop(&mut self, cx: &mut GoalContext<'_>) {
        self.run_callback(cx, "stop");
    }
}

fn dist_sq(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

/// An entity id, or a table that has one: what `mob:nearby()`, `mob.nearest_player` and events give.
fn parse_entity_id(target: &Value) -> mlua::Result<u32> {
    let id = match target {
        Value::Table(t) => t.get::<Value>("id")?,
        other => other.clone(),
    };
    id.as_u32()
        .ok_or_else(|| mlua::Error::runtime("expected an entity, player or entity id"))
}

/// The first of three numbers. `as_f64` alone refuses whole ones.
fn x_coordinate(value: &Value) -> mlua::Result<f64> {
    let whole = || value.as_i64().map(|x| x as f64);
    value.as_f64().or_else(whole).ok_or_else(|| mlua::Error::runtime("expected number for x coordinate"))
}

/// `name` for as long as the game runs. There are as many as goals in the scripts, not as mobs.
fn interned(name: &str) -> &'static str {
    static NAMES: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(known) = names.get(name) {
        return known;
    }
    let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
    names.insert(leaked);
    leaked
}

fn parse_pos_args(a: Value, b: Option<f64>, c: Option<f64>) -> mlua::Result<[f64; 3]> {
    if let (Some(y), Some(z)) = (b, c) {
        Ok([x_coordinate(&a)?, y, z])
    } else {
        value_to_vec3(&a)
    }
}

fn parse_nav_args(
    a: Value,
    b: f64,
    c: Option<f64>,
    d: Option<f64>,
) -> mlua::Result<([f64; 3], f64)> {
    match (c, d) {
        (Some(z), Some(speed)) => Ok(([x_coordinate(&a)?, b, z], speed)),
        _ => Ok((value_to_vec3(&a)?, b)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinates_may_be_whole_numbers() {
        let lua = mlua::Lua::new();
        for (script, expected) in [("return 10, 64, -3", [10.0, 64.0, -3.0]), ("return 10.5, 64, 3", [10.5, 64.0, 3.0])] {
            let (a, b, c) = lua.load(script).eval::<(Value, Option<f64>, Option<f64>)>().unwrap();
            assert_eq!(parse_pos_args(a.clone(), b, c).unwrap(), expected);
            assert_eq!(parse_nav_args(a, b.unwrap(), c, Some(1.0)).unwrap(), (expected, 1.0));
        }
        assert!(parse_pos_args(Value::Boolean(true), Some(1.0), Some(2.0)).is_err());
    }

    #[test]
    fn a_name_is_kept_once() {
        assert!(std::ptr::eq(interned("graze"), interned(&"graze".to_owned())));
    }
}
