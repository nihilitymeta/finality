//! `horizon.block`, `horizon.surface_height`, `horizon.raycast`, `horizon.raycast_blocks` and
//! `horizon.has_line_of_sight`: the world as it is, readable while the game runs a callback.
//!
//! The functions scripts hold are permanent and look for a reader that [`install`] leaves in a table for the length
//! of one callback, so nothing borrowed from the game outlives it.

use crate::runtime::{SharedBridge, hit_to_lua, value_to_vec3};
use crate::world_api::{RaycastHit, WorldView, is_opaque_block_id, raycast_blocks, surface_height_at};
use mlua::{Error, FromLuaMulti, Function, IntoLua, Lua, MultiValue, Result, Scope, Table, Value};
use mod_api::{BlockKey, Host, LevelRef};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub(crate) const FUNCTIONS: [&str; 5] = ["block", "surface_height", "raycast", "raycast_blocks", "has_line_of_sight"];
const READER: &str = "read";
/// Longest ray, in blocks: `finality_nav::raycast_voxels` walks no more than 512 cells, and a slanted ray crosses
/// almost two a block.
const MAX_RAY: f64 = 256.0;

/// Lets scripts read `host`'s world until `scope` ends, `level` unless they name another dimension.
pub(crate) fn install<'scope, 'env, 'table>(
    scope: &'scope Scope<'scope, 'env>,
    live: &'table Table,
    host: &'env dyn Host,
    level: Option<LevelRef>,
) -> Result<RestoreReader<'table>> {
    let read = scope.create_function(move |lua, (name, args): (String, MultiValue)| {
        read(lua, host, level, &name, args)
    })?;
    let previous = live.raw_get(READER)?;
    live.raw_set(READER, read)?;
    Ok(RestoreReader { live, previous })
}

/// Restore the outer callback's reader on nested calls, including on errors.
pub(crate) struct RestoreReader<'a> {
    live: &'a Table,
    previous: Value,
}

impl Drop for RestoreReader<'_> {
    fn drop(&mut self) {
        let _ = self.live.raw_set(READER, std::mem::replace(&mut self.previous, Value::Nil));
    }
}

/// The permanent function `horizon.<name>`.
pub(crate) fn function(lua: &Lua, live: Table, bridge: Arc<Mutex<SharedBridge>>, name: &'static str) -> Result<Function> {
    lua.create_function(move |lua, mut args: MultiValue| {
        if let Some(read) = live.raw_get::<Option<Function>>(READER)? {
            if name == "raycast" {
                // Where the player was when the last tick ended, in case it is not the callback's own level.
                let who = args.front().and_then(|who| who.as_string()).map(|who| who.to_string_lossy());
                let players = bridge.lock().unwrap().call_context.world.players();
                let player = players.into_iter().find(|p| who.as_ref().is_some_and(|who| p.is(who)));
                args.push_back(player.map(|p| p.dimension).into_lua(lua)?);
            }
            args.push_front(name.into_lua(lua)?);
            return read.call::<Value>(args);
        }
        let b = bridge.lock().unwrap();
        let world = &b.call_context.world;
        if !world.has_blocks() {
            return Err(Error::runtime(format!(
                "horizon.{name} reads the world, which is not there while scripts load or in on_hurt"
            )));
        }
        from_view(lua, world.as_ref(), name, args)
    })
}

fn read(lua: &Lua, host: &dyn Host, level: Option<LevelRef>, name: &str, args: MultiValue) -> Result<Value> {
    // The game closes dimensions nobody is in: reading one of those is like reading a chunk that is not loaded.
    let level_of = |dimension: Option<String>| match dimension {
        Some(id) => host.level(&id),
        None => level.or_else(|| host.level("minecraft:overworld")),
    };
    match name {
        "block" => {
            let (x, y, z, dimension) = <(i32, i32, i32, Option<String>)>::from_lua_multi(args, lua)?;
            level_of(dimension).and_then(|level| level.block(host, [x, y, z])).map(|b| b.id(host)).into_lua(lua)
        }
        "surface_height" => {
            let (x, z, dimension) = <(i32, i32, Option<String>)>::from_lua_multi(args, lua)?;
            level_of(dimension).and_then(|level| surface_height_at(host, level, x, z)).into_lua(lua)
        }
        "raycast" => {
            let (who, range, dimension) = <(String, f64, Option<String>)>::from_lua_multi(args, lua)?;
            let levels = [level, dimension.and_then(|id| host.level(&id))];
            let found = levels.into_iter().flatten().find_map(|level| {
                let players = level.online_players(host).unwrap_or_default();
                let player = players.into_iter().find(|player| {
                    let uuid = || player.entity().known_uuid(host).map(crate::world_api::format_uuid);
                    player.name(host).is_some_and(|name| name.eq_ignore_ascii_case(&who)) || uuid().as_deref() == Some(&who)
                })?;
                Some((level, player.entity().eye_position(host)?, player.entity().view_vector(host)?))
            });
            let Some((level, eyes, facing)) = found else {
                return Ok(Value::Nil);
            };
            if range.is_nan() || range <= 0.0 {
                return Ok(Value::Nil);
            }
            let range = range.min(MAX_RAY);
            let to = [0, 1, 2].map(|axis| eyes[axis] + facing[axis] * range);
            hit(lua, cast(host, Some(level), eyes, to)?)
        }
        _ => {
            let (from, to, dimension) = <(Value, Value, Option<String>)>::from_lua_multi(args, lua)?;
            let found = cast(host, level_of(dimension), value_to_vec3(&from)?, value_to_vec3(&to)?)?;
            if name == "has_line_of_sight" { found.is_none().into_lua(lua) } else { hit(lua, found) }
        }
    }
}

/// A block that is not loaded stops the ray, as it does for `mob:has_line_of_sight`.
fn cast(host: &dyn Host, level: Option<LevelRef>, from: [f64; 3], to: [f64; 3]) -> Result<Option<RaycastHit>> {
    let length = (0..3).map(|axis| (to[axis] - from[axis]).powi(2)).sum::<f64>().sqrt();
    if length > MAX_RAY {
        return Err(Error::runtime(format!("a ray of {length:.0} blocks is longer than {MAX_RAY}")));
    }
    let mut opaque: HashMap<BlockKey, bool> = HashMap::new();
    Ok(raycast_blocks(from, to, |x, y, z| match level.and_then(|level| level.block(host, [x, y, z])) {
        None => true,
        Some(block) => *opaque.entry(block).or_insert_with(|| is_opaque_block_id(&block.id(host))),
    }))
}

fn hit(lua: &Lua, found: Option<RaycastHit>) -> Result<Value> {
    found.map(|found| hit_to_lua(lua, &found)).transpose()?.into_lua(lua)
}

/// The same from a world a test made up.
fn from_view(lua: &Lua, world: &(dyn WorldView + Send), name: &str, args: MultiValue) -> Result<Value> {
    match name {
        "block" => {
            let (x, y, z) = <(i32, i32, i32)>::from_lua_multi(args, lua)?;
            world.block_id(x, y, z).into_lua(lua)
        }
        "surface_height" => {
            let (x, z) = <(i32, i32)>::from_lua_multi(args, lua)?;
            world.surface_height(x, z).into_lua(lua)
        }
        "raycast" => {
            let (who, range) = <(String, f64)>::from_lua_multi(args, lua)?;
            hit(lua, world.player_raycast(&who, range))
        }
        _ => {
            let (from, to) = <(Value, Value)>::from_lua_multi(args, lua)?;
            let found = raycast_blocks(value_to_vec3(&from)?, value_to_vec3(&to)?, |x, y, z| world.is_opaque(x, y, z));
            if name == "has_line_of_sight" { found.is_none().into_lua(lua) } else { hit(lua, found) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_inner_callback_restores_the_outer_world_reader() -> Result<()> {
        struct EmptyHost;
        impl Host for EmptyHost {}
        mod_api::impl_host_areas!(EmptyHost);
        let lua = Lua::new();
        let live = lua.create_table()?;
        lua.scope(|scope| {
            let _outer = install(scope, &live, &EmptyHost, None)?;
            let outer: Function = live.raw_get(READER)?;
            let error = lua.scope::<()>(|scope| {
                let _inner = install(scope, &live, &EmptyHost, None)?;
                let inner: Function = live.raw_get(READER)?;
                assert_ne!(inner.to_pointer(), outer.to_pointer());
                Err(Error::runtime("inside a nested callback"))
            });
            assert!(error.is_err());
            assert_eq!(live.raw_get::<Function>(READER)?.to_pointer(), outer.to_pointer());
            Ok(())
        })?;
        assert!(live.raw_get::<Value>(READER)?.is_nil());
        Ok(())
    }
}
