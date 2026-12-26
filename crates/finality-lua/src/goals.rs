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
use crate::state::{lua_table_to_state, state_to_lua_table};
use crate::sight::{BUDGET_MESSAGE, SightScan};
use crate::world_api::{collect_nearby, is_opaque_block_id, merge_nearby, snapshot_player, surface_height_at};
use mlua::{FromLuaMulti, Function, IntoLuaMulti, Lua, MultiValue, Table, Value};
use mod_api::{Goal, GoalContext, GoalFlags};
use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

/// The table factory is shared by all goals. Every method on a new table closes over just
/// one Rust callback, tied to that table's scope, not to the currently running goal.
pub(crate) fn mob_factory(lua: &Lua) -> mlua::Result<Function> {
    lua.load(include_str!("goal_mob.luau")).set_name("=goal mob").eval()
}

pub(crate) struct Call<'a> {
    pub lua: &'a Lua,
    pub args: MultiValue,
}

impl Call<'_> {
    pub fn invoke<A: FromLuaMulti, R: IntoLuaMulti>(self, f: impl FnOnce(&Lua, A) -> mlua::Result<R>) -> mlua::Result<MultiValue> {
        f(self.lua, A::from_lua_multi(self.args, self.lua)?)?.into_lua_multi(self.lua)
    }
}

/// Snapshot of a goal action buffer flushed into `GoalContext` right after a Luau callback.
#[derive(Default)]
struct GoalCommands {
    jump: bool,
    look_at: Option<[f64; 3]>,
    move_to: Option<Trip>,
    stop_navigation: bool,
    set_delta_movement: Option<[f64; 3]>,
    add_delta_movement: Option<[f64; 3]>,
    attack: Option<u32>,
    body: Option<crate::body::Order>,
}

#[derive(Debug, PartialEq)]
struct Trip {
    to: [f64; 3],
    speed: f64,
    straight: bool,
}

/// One live mob goal instance driving a Luau goal table on Horizon's `GoalSelector`.
pub struct LuauGoal {
    runtime: Arc<Mutex<LuauRuntime>>,
    mod_id: String,
    entity_kind: String,
    goal_name: String,
    static_name: &'static str,
    flags: GoalFlags,
    /// `self`: what this mob's goal keeps between callbacks, never saved. None before the first.
    instance: Option<Table>,
    /// The definition this instance inherits from. A partial reload may leave it unchanged.
    definition: Option<Table>,
}

impl LuauGoal {
    pub fn new(
        runtime: Arc<Mutex<LuauRuntime>>,
        mod_id: String,
        entity_kind: String,
        goal_name: String,
        flags: GoalFlags,
    ) -> Self {
        let static_name = interned(&goal_name);
        Self {
            runtime,
            mod_id,
            entity_kind,
            goal_name,
            static_name,
            flags,
            instance: None,
            definition: None,
        }
    }

    fn instance(&mut self, lua: &mlua::Lua, definition: Option<Table>) -> mlua::Result<Table> {
        if let Some(table) = &self.instance
            && self.definition.as_ref().map(Table::to_pointer) == definition.as_ref().map(Table::to_pointer)
        {
            return Ok(table.clone());
        }
        let old = self.instance.take().and_then(|table| lua_table_to_state(&table).ok());
        let table = match old {
            Some(fields) => state_to_lua_table(lua, &fields)?,
            None => lua.create_table()?,
        };
        if let Some(definition) = &definition {
            let mt = lua.create_table()?;
            mt.raw_set("__index", definition)?;
            table.set_metatable(Some(mt))?;
        }
        self.definition = definition;
        self.instance = Some(table.clone());
        Ok(table)
    }

    fn run_callback(&mut self, cx: &mut GoalContext<'_>, method: &str) -> Option<Value> {
        let runtime = Arc::clone(&self.runtime);
        let rt = runtime.lock().unwrap();
        let lua = rt.lua();

        // A reload may have moved the goal to or from a script set of its mod.
        let definition = (|| {
            let b = rt.bridge().lock().unwrap();
            let goals = &b.registry.entities.get(&self.entity_kind)?.goals;
            let named = || goals.iter().filter(|g| g.name == self.goal_name);
            let goal = named().find(|g| g.unit == self.mod_id).or_else(|| named().find(|g| mod_of(&g.unit) == mod_of(&self.mod_id)))?;
            self.mod_id.clone_from(&goal.unit);
            lua.registry_value::<Table>(&goal.definition).ok()
        })();
        if definition.is_none() && self.instance.is_none() {
            return None;
        }
        // Even when this method or goal disappeared, drop references to its old definition and closures.
        let instance_table = self.instance(lua, definition.clone()).ok()?;
        let func = definition?.raw_get::<Function>(method).ok()?;

        // Snapshot core mob properties from `GoalContext`.
        let mob_ref = cx.mob();
        let entity = mob_ref.entity();
        let entity_id = entity.id();
        let vel = cx.delta_movement();
        let data_table = rt.mob_data(entity_id).ok()?;
        let cmds = RefCell::new(GoalCommands::default());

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
        let population = {
            let mut bridge = rt.bridge().lock().unwrap();
            bridge.scheduler.catch_up(now);
            // Fallback lists refreshed each `server_tick`.
            bridge.social.population(level_opt)
        };
        let dimension = level_opt.and_then(|lvl| lvl.dimension().id(host));
        let distance = |p| dist_sq(p, pos);
        let nearer = |a: f64, b: f64| a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal);
        let live = level_opt.and_then(|lvl| lvl.online_players(host)).unwrap_or_default();
        let nearest_player = if live.is_empty() {
            population.players.iter().min_by(|a, b| nearer(distance(a.position), distance(b.position)))
                .map(Cow::Borrowed)
        } else {
            // Read the gear, effects and other properties of only the player the table will name.
            let nearest = if live.len() == 1 {
                live.first().copied()
            } else {
                live.into_iter().map(|p| (p, distance(p.entity().position(host).unwrap_or([0.0; 3]))))
                    .min_by(|a, b| nearer(a.1, b.1)).map(|(player, _)| player)
            };
            nearest.map(|p| Cow::Owned(snapshot_player(host, p)))
        };

        let eyes = entity.eye_position(host).unwrap_or([pos[0], pos[1] + 1.2, pos[2]]);
        // Only directional sight needs this. Goal commands cannot change the pose until the call returns.
        let facing = OnceCell::new();
        let facing = || *facing.get_or_init(|| entity.view_vector(host));

        let pop = population.as_ref();
        let neighbors = move |r: f64| {
            if !r.is_finite() || r < 0.0 { return Vec::new(); }
            let live = level_opt.map(|lvl| collect_nearby(host, lvl, entity_id, pos, r)).unwrap_or_default();
            merge_nearby(live, pop.nearby(entity_id, pos, r))
        };
        // One ray budget and one set of read caches per callback; see `sight.rs`.
        let sight = OnceCell::new();
        let sight = &sight;
        // `lua.scope` safely borrows `host` for the exact duration of this callback.
        let result = lua
            .scope(|scope| {
                let _live = crate::live_world::install(scope, rt.live(), host, level_opt)?;
                let used = RefCell::new(false);
                let listener = crate::perception::Listener {
                    id: entity_id, eyes, facing: &facing, noises: &pop.noises, level: level_opt, host, sight,
                };
                let observer = crate::social::Observer {
                    id: entity_id, pos, level: level_opt, owner: mod_of(&self.mod_id),
                    data: &data_table, bridge: rt.bridge(), population: pop,
                };
                let cx = &*cx;
                let cmds = &cmds;
                let dispatch = scope.create_function(move |lua, (name, args): (mlua::LuaString, MultiValue)| {
                    let name = name.as_bytes();
                    let call = Call { lua, args };
                    match &*name {
                        b"block" => call.invoke(|_, (_self, x, y, z): (Table, i32, i32, i32)| {
                            Ok(level_opt
                                .and_then(|lvl| lvl.block(host, [x, y, z]).map(|b| b.id(host))))
                        }),
                        b"surface_height" => call.invoke(|_, (_self, x, z): (Table, i32, i32)| {
                            Ok(level_opt.and_then(|lvl| surface_height_at(host, lvl, x, z)))
                        }),
                        b"nearby" => call.invoke(|lua, (_self, range): (Table, Option<f64>)| {
                            let r = range.unwrap_or(16.0);
                            let list = neighbors(r);
                            let out = lua.create_table_with_capacity(list.len(), 0)?;
                            for (i, n) in list.iter().enumerate() {
                                out.set(i + 1, pop.peer_table(lua, n)?)?;
                            }
                            Ok(out)
                        }),
                        b"nearest" => call.invoke(|lua, (_self, kind, range): (Table, String, Option<f64>)| {
                            let r = range.unwrap_or(24.0);
                            let found = neighbors(r).into_iter().find(|n| n.kind == kind);
                            match found {
                                Some(n) => Ok(Value::Table(pop.peer_table(lua, &n)?)),
                                None => Ok(Value::Nil),
                            }
                        }),
                        b"raycast_blocks" => call.invoke(|lua, (_self, to): (Table, Value)| {
                            let target = value_to_vec3(&to)?;
                            let Some(lvl) = level_opt else { return Ok(Value::Nil) };
                            let hit = sight.get_or_init(SightScan::new)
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
                        }),
                        b"has_line_of_sight" => call.invoke(|_, (_self, to): (Table, Value)| {
                            let target = value_to_vec3(&to)?;
                            let Some(lvl) = level_opt else { return Ok(false) };
                            sight.get_or_init(SightScan::new)
                                .cast(
                                    eyes,
                                    target,
                                    |p| lvl.block(host, p),
                                    |b| is_opaque_block_id(&b.id(host)),
                                )
                                .map(|hit| hit.is_none())
                                .map_err(|_| mlua::Error::runtime(BUDGET_MESSAGE))
                        }),
                        b"jump" => call.invoke(|_, _self: Table| {
                            cmds.borrow_mut().jump = true;
                            Ok(())
                        }),
                        b"look_at" => call.invoke(|_, (_self, a, b, c): (Table, Value, Option<f64>, Option<f64>)| {
                            let target = parse_pos_args(a, b, c)?;
                            cmds.borrow_mut().look_at = Some(target);
                            Ok(())
                        }),
                        b"navigate_to" | b"move_to" | b"move_toward" => call.invoke(
                            |_, (_, a, b, c, d, e): (Table, Value, f64, Value, Option<f64>, Option<Table>)| {
                                let trip = parse_nav_args(&a, b, &c, d, e)?;
                                cmds.borrow_mut().move_to = Some(trip);
                                Ok(true)
                            },
                        ),
                        b"stop_navigation" => call.invoke(|_, _self: Table| {
                            cmds.borrow_mut().stop_navigation = true;
                            Ok(())
                        }),
                        b"delta_movement" => call.invoke(|_, _self: Table| Ok(vec3_to_lua(vel))),
                        b"set_delta_movement" => call.invoke(|_, (_self, a, b, c): (Table, Value, Option<f64>, Option<f64>)| {
                            let v = parse_pos_args(a, b, c)?;
                            cmds.borrow_mut().set_delta_movement = Some(v);
                            Ok(true)
                        }),
                        b"add_delta_movement" => call.invoke(|_, (_self, a, b, c): (Table, Value, Option<f64>, Option<f64>)| {
                            let d = parse_pos_args(a, b, c)?;
                            cmds.borrow_mut().add_delta_movement = Some(d);
                            Ok(true)
                        }),
                        b"attack" => call.invoke(|_, (_self, target): (Table, Value)| {
                            let id = parse_entity_id(&target)?;
                            cmds.borrow_mut().attack = Some(id);
                            Ok(())
                        }),
                        b"turn_body" => call.invoke(|_, (_, toward, step): (Table, f32, Option<f32>)| {
                            let order = crate::body::turn(toward, step)?;
                            cmds.borrow_mut().body = Some(order);
                            Ok(())
                        }),
                        b"hold_body" => call.invoke(|_, _: Table| {
                            cmds.borrow_mut().body = Some(crate::body::Order::Hold);
                            Ok(())
                        }),
                        b"can_see" | b"heard" => listener.call(&name, call),
                        b"social_id" | b"group" | b"set_group" | b"group_neighbors" | b"emit_signal" | b"signals" => {
                            crate::social::call(&observer, &name, call)
                        }
                        b"reachable_area" => crate::navigation::reachable_area(
                            call, &used,
                            |cost, visit| cx.reachable_area(cost, visit),
                            |threat, height, candidates| cx.cover_visibility(threat, height, candidates),
                            (eyes[1] - pos[1]) as f32,
                        ),
                        _ => Err(mlua::Error::runtime("unknown goal method")),
                    }
                })?;
                let [head_yaw, head_pitch, body_yaw] = rotation_pose.map(|pose| pose.map(Some)).unwrap_or([None; 3]);
                let nearest_player = nearest_player.as_deref().map(|np| player_to_lua(lua, np)).transpose()?;
                let mob_table: Table = rt.goal_mob.call((
                    dispatch, entity_id, self.entity_kind.as_str(), vec3_to_lua(pos), rot[0], rot[1],
                    head_yaw, head_pitch, body_yaw, baby, in_water, nav_done, &data_table,
                    dimension.as_deref(), vec3_to_lua(eyes), nearest_player,
                ))?;

                Ok(rt.call_isolated(
                    &self.mod_id,
                    &format!("{}::{}.{}", self.entity_kind, self.goal_name, method),
                    func,
                    (instance_table.clone(), mob_table),
                ))
            })
            .ok()
            .flatten();

        rt.touched(entity_id);
        drop(rt);

        // Apply buffered `GoalContext` commands.
        let pending = cmds.into_inner();
        if pending.jump {
            cx.jump();
        }
        if let Some(target) = pending.look_at {
            cx.look_at(target);
        }
        if pending.stop_navigation {
            cx.stop_navigation();
        }
        if let Some(Trip { to, speed, straight }) = pending.move_to {
            if straight { cx.move_straight(to, speed) } else { cx.move_to(to, speed) };
        }
        if let Some(v) = pending.set_delta_movement {
            cx.set_delta_movement(v);
        }
        if let Some(d) = pending.add_delta_movement {
            cx.add_delta_movement(d);
        }
        if let Some(order) = pending.body {
            let (toward, step) = match order {
                crate::body::Order::Hold => (None, 0.0),
                crate::body::Order::Turn { toward, step } => (Some(toward), step),
            };
            cx.order_body(toward, step);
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
    value.as_f64().or_else(whole).ok_or_else(|| mlua::Error::runtime("expected a number as coordinate"))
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

/// `(position, speed, options?)` or `(x, y, z, speed, options?)`.
fn parse_nav_args(a: &Value, b: f64, c: &Value, d: Option<f64>, e: Option<Table>) -> mlua::Result<Trip> {
    let (to, speed, options) = match (d, c) {
        (Some(speed), z) => ([x_coordinate(a)?, b, x_coordinate(z)?], speed, e),
        (None, Value::Table(options)) => (value_to_vec3(a)?, b, Some(options.clone())),
        (None, _) => (value_to_vec3(a)?, b, None),
    };
    let straight = options.map_or(Ok(None), |options| options.get::<Option<bool>>("straight"))?.unwrap_or(false);
    Ok(Trip { to, speed, straight })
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
            let trip = parse_nav_args(&a, b.unwrap(), &Value::Number(c.unwrap()), Some(1.0), None).unwrap();
            assert_eq!(trip, Trip { to: expected, speed: 1.0, straight: false });
        }
        assert!(parse_pos_args(Value::Boolean(true), Some(1.0), Some(2.0)).is_err());
    }

    #[test]
    fn a_trip_may_have_options() {
        let lua = mlua::Lua::new();
        let trip = |script: &str| {
            let (a, b, c, d, e) = lua.load(script).eval::<(Value, f64, Value, Option<f64>, Option<Table>)>().unwrap();
            parse_nav_args(&a, b, &c, d, e)
        };
        let to = |straight| Trip { to: [1.0, 2.0, 3.0], speed: 0.5, straight };
        assert_eq!(trip("return {x=1,y=2,z=3}, 0.5").unwrap(), to(false));
        assert_eq!(trip("return {x=1,y=2,z=3}, 0.5, {straight=true}").unwrap(), to(true));
        assert_eq!(trip("return {x=1,y=2,z=3}, 0.5, {}").unwrap(), to(false));
        assert_eq!(trip("return 1, 2, 3, 0.5, {straight=true}").unwrap(), to(true));
    }

    #[test]
    fn a_kept_mob_and_its_methods_expire_even_on_error_and_reload() -> mlua::Result<()> {
        let mut rt = LuauRuntime::new(Vec::new()).unwrap();
        let lua = rt.lua();
        let callback: Function = lua.load(r#"
            return function(mob)
                local found = {}
                mob.extra = 41
                for k, v in pairs(mob) do found[k] = v end
                assert(found.id == 1 and found.extra == 41 and found.block == mob.block)
                assert(rawget(mob, "block") == mob.block and mob:block(0, 0, 0) == 1)
                error("inside the goal")
            end
        "#).eval()?;
        let kept: Table = lua.scope(|scope| {
            let dispatch = scope.create_function(|_, (_name, _args): (mlua::LuaString, MultiValue)| Ok(1))?;
            let mob: Table = rt.goal_mob.call((dispatch, 1))?;
            assert!(rt.call_isolated("test", "goal", callback, &mob).is_none());
            Ok(mob)
        })?;
        assert!(rt.bridge().lock().unwrap().last_error.as_deref().unwrap().contains("inside the goal"));
        let saved_method: Function = kept.get("block")?;
        assert!(saved_method.call::<Value>(&kept).is_err());
        rt.reload(None, None).unwrap();
        let lua = rt.lua();
        lua.scope(|scope| {
            let dispatch = scope.create_function(|_, (_name, _args): (mlua::LuaString, MultiValue)| Ok(2))?;
            let fresh: Table = rt.goal_mob.call((dispatch, 2))?;
            lua.load(r#"
                local old, method, fresh = ...
                assert(old.id == 1 and old.extra == 41)
                assert(not pcall(old.block, old, 0, 0, 0))
                assert(not pcall(method, fresh, 0, 0, 0))
                assert(fresh:block(0, 0, 0) == 2)
            "#).call((kept, saved_method, fresh))
        })
    }

    #[test]
    fn a_reentrant_callback_keeps_both_mobs_bound_to_their_own_scope() -> mlua::Result<()> {
        let rt = LuauRuntime::new(Vec::new()).unwrap();
        let lua = rt.lua();
        let factory = &rt.goal_mob;
        lua.scope(|outer| {
            let dispatch = outer.create_function(|lua, (name, args): (mlua::LuaString, MultiValue)| {
                if name == "block" {
                    return Ok(Value::Integer(1));
                }
                lua.scope(|inner| {
                    let dispatch = inner.create_function(|_, (_name, _args): (mlua::LuaString, MultiValue)| Ok(2))?;
                    let second: Table = factory.call((dispatch, 2))?;
                    lua.load(r#"
                        local a, b = ...
                        assert(a:block(0, 0, 0) == 1 and b:block(0, 0, 0) == 2)
                        assert(a.block(b, 0, 0, 0) == 1)
                    "#).call::<()>((args.front(), &second))?;
                    Ok(Value::Table(second))
                })
            })?;
            let first: Table = factory.call((dispatch, 1))?;
            lua.load(r#"
                local a = ...
                local b = a:look_at()
                assert(a:block(0, 0, 0) == 1)
                assert(not pcall(b.block, b, 0, 0, 0))
            "#).call(first)
        })
    }

    #[test]
    fn a_name_is_kept_once() {
        assert!(std::ptr::eq(interned("graze"), interned(&"graze".to_owned())));
    }

    #[test]
    fn goal_instance_keeps_live_fields_until_its_definition_changes() {
        let runtime = Arc::new(Mutex::new(LuauRuntime::new(Vec::new()).unwrap()));
        let mut goal = LuauGoal::new(runtime.clone(), "a".into(), "minecraft:cow".into(), "test".into(), GoalFlags::NONE);
        let rt = runtime.lock().unwrap();
        let lua = rt.lua();
        let def = lua.load("return {base = 1}").eval::<Table>().unwrap();
        let instance = goal.instance(lua, Some(def.clone())).unwrap();
        lua.load("local self = ...; self.n = 42; self.v = vector.create(1, 2, 3); self.old = function() end")
            .call::<()>(instance).unwrap();
        lua.load("local self = ...; assert(self.n == 42 and type(self.v) == 'vector' and self.base == 1 and self.old)")
            .call::<()>(goal.instance(lua, Some(def)).unwrap()).unwrap();
        let new = lua.load("return {base = 2}").eval::<Table>().unwrap();
        lua.load("local self = ...; assert(self.n == 42 and type(self.v) == 'table' and self.v.y == 2 and self.base == 2 and not self.old)")
            .call::<()>(goal.instance(lua, Some(new)).unwrap()).unwrap();
    }
}
