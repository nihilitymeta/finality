//! Goal-local senses. Game events are evidence of disturbances, not entity lookups.
use crate::runtime::{value_to_vec3, vec3_to_lua};
use crate::sight::{BUDGET_MESSAGE, SightScan};
use crate::world_api::{is_opaque_block_id, raycast_blocks};
use mlua::{Error, Result, Scope, Table, Value};
use mod_api::{BlockKey, Host, LevelRef};
use std::sync::Arc;

type Pos = [f64; 3];

pub(crate) struct Noise {
    pub level: LevelRef,
    pub tick: u64,
    pub kind: String,
    pub position: Pos,
    pub cause: Option<u32>,
    pub radius: f64,
}

impl crate::LuauRuntime {
    /// Queue a server game event for the next population snapshot.
    pub fn observe_game_event(
        &self,
        level: LevelRef,
        kind: &str,
        position: Pos,
        cause: Option<u32>,
    ) {
        let Some(radius) = radius(kind) else { return };
        if !position.iter().all(|v| v.is_finite()) {
            return;
        }
        let mut bridge = self.bridge().lock().unwrap_or_else(|e| e.into_inner());
        let tick = bridge.scheduler.game_time();
        bridge.social.record(Noise {
            level,
            tick,
            radius,
            kind: kind.to_owned(),
            position,
            cause,
        });
    }
}

fn radius(kind: &str) -> Option<f64> {
    Some(match kind.strip_prefix("minecraft:")? {
        "step" | "swim" | "eat" | "drink" => 12.,
        "splash" | "hit_ground" | "block_open" | "block_close" | "block_place" => 16.,
        "block_destroy" | "projectile_shoot" | "projectile_land" | "entity_damage"
        | "entity_die" => 24.,
        "explode" | "lightning_strike" => 64.,
        _ => return None,
    })
}

fn distance(a: Pos, b: Pos) -> f64 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f64>().sqrt()
}

fn in_cone(eyes: Pos, facing: Pos, target: Pos, range: f64, fov: f64) -> bool {
    let d = distance(eyes, target);
    if d > range {
        return false;
    }
    let dot = (0..3)
        .map(|i| facing[i] * (target[i] - eyes[i]))
        .sum::<f64>();
    dot + 1e-6 >= d * (fov.to_radians() * 0.5).cos()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mod_api::{DimensionKey, WorldEpoch};

    #[test]
    fn sight_respects_pitch_edges_and_distance() {
        let sees = |target, fov| in_cone([0.; 3], [0., 1., 0.], target, 5., fov);
        assert!(sees([0., 5., 0.], 0.));
        assert!(!sees([0., 5.1, 0.], 360.));
        assert!(sees([2., 2., 0.], 90.));
        assert!(!sees([2., 2., 0.], 89.));
        assert!(sees([1., 0., 0.], 270.));
        assert!(!sees([0., -1., 0.], 270.));
    }

    #[test]
    fn noise_history_is_bounded_local_and_expires() {
        let rt = crate::LuauRuntime::new(vec![]).unwrap();
        let a = LevelRef::new(WorldEpoch::new(1), DimensionKey::OVERWORLD);
        let b = LevelRef::new(WorldEpoch::new(1), DimensionKey::NETHER);
        let read = |level| rt.bridge().lock().unwrap().social.population(Some(level));
        let publish = || rt.publish_population(vec![(a, vec![], vec![]), (b, vec![], vec![])]);
        rt.tick_scheduler(Some(42));
        for id in 0..513 {
            rt.observe_game_event(a, "minecraft:step", [1.; 3], Some(id));
        }
        rt.observe_game_event(a, "minecraft:unknown", [0.; 3], None);
        assert!(read(a).noises.is_empty());
        for _ in 0..10 {
            publish();
            let pop = read(a);
            assert_eq!(pop.noises.len(), 512);
            assert_eq!(pop.noises[0].tick, 42);
            assert_eq!(pop.noises[0].cause, Some(512));
            assert_eq!(pop.noises[511].cause, Some(1));
            assert!(read(b).noises.is_empty());
        }
        publish();
        assert!(read(a).noises.is_empty());
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Listener<'a> {
    pub id: u32,
    pub eyes: Pos,
    pub facing: Option<Pos>,
    pub noises: &'a [Arc<Noise>],
    pub level: Option<LevelRef>,
    pub host: &'a dyn Host,
    /// Ray budget and read caches shared with `mob:has_line_of_sight`.
    pub sight: &'a SightScan<BlockKey>,
}

impl Listener<'_> {
    /// Whether terrain blocks the straight line from the eyes to `target`,
    /// counted against the callback's ray budget.
    fn sight_blocked(&self, target: Pos) -> Result<bool> {
        let Some(level) = self.level else {
            return Ok(true);
        };
        self.sight
            .cast(
                self.eyes,
                target,
                |pos| level.block(self.host, pos),
                |block| is_opaque_block_id(&block.id(self.host)),
            )
            .map(|hit| hit.is_some())
            .map_err(|_| Error::runtime(BUDGET_MESSAGE))
    }

    fn blocked(&self, target: Pos, mut sound_cache: Option<&mut SoundCache>) -> bool {
        let Some(level) = self.level else { return true };
        let end = target.map(|v| v.floor() as i32);
        let mut last = None;
        raycast_blocks(self.eyes, target, |x, y, z| {
            let pos = [x, y, z];
            // Breaking or placing a block often puts the sound inside that block.
            if sound_cache.is_some() && pos == end {
                return false;
            }
            // Only cache clear cells. Collisions simply cause another host read.
            let slot =
                (x as usize ^ (y as usize).wrapping_mul(37) ^ (z as usize).wrapping_mul(17)) & 127;
            if sound_cache
                .as_ref()
                .is_some_and(|cells| cells[slot] == Some(pos))
            {
                return false;
            }
            let blocked = level.block(self.host, pos).is_none_or(|block| {
                // Consecutive air cells share a key; resolve its name once.
                if last == Some(block) {
                    return false;
                }
                last = Some(block);
                let id = block.id(self.host);
                is_opaque_block_id(&id)
                    || (sound_cache.is_some()
                        && matches!(id.as_str(), "minecraft:glass" | "minecraft:glass_pane"))
            });
            if !blocked && let Some(cells) = sound_cache.as_mut() {
                cells[slot] = Some(pos);
            }
            blocked
        })
        .is_some()
    }
}

// Shared only by the rays of one heard() call, never across world edits.
type SoundCache = [Option<[i32; 3]>; 128];

pub(crate) fn install<'s, 'env: 's>(
    scope: &'s Scope<'s, 'env>,
    mob: &Table,
    listener: Listener<'s>,
) -> Result<()> {
    mob.set("eye_position", vec3_to_lua(listener.eyes))?;
    let sight = listener;
    mob.set(
        "can_see",
        scope.create_function(
            move |_, (_, point, range, fov): (Table, Value, Option<f64>, Option<f64>)| {
                let point = value_to_vec3(&point)?;
                let range = range.unwrap_or(24.);
                let fov = fov.unwrap_or(120.);
                if !point.iter().all(|n| n.is_finite())
                    || !(0.0..=64.0).contains(&range)
                    || !(0.0..=360.0).contains(&fov)
                {
                    return Err(Error::runtime(
                        "expected finite point, range 0..64 and field of view 0..360 degrees",
                    ));
                }
                // Only a point inside the cone costs a ray.
                if !sight
                    .facing
                    .is_some_and(|dir| in_cone(sight.eyes, dir, point, range, fov))
                {
                    return Ok(false);
                }
                Ok(!sight.sight_blocked(point)?)
            },
        )?,
    )?;
    mob.set(
        "heard",
        scope.create_function(
            move |lua, (_, kind, sensitivity): (Table, Option<String>, Option<f64>)| {
                let sensitivity = sensitivity.unwrap_or(1.);
                if !(0.0..=2.0).contains(&sensitivity) {
                    return Err(Error::runtime("sensitivity must be 0..2"));
                }
                let out = lua.create_table_with_capacity(listener.noises.len().min(16), 0)?;
                if sensitivity == 0. || listener.noises.is_empty() {
                    return Ok(out);
                }
                let mut cells = [None; 128];
                for n in listener.noises {
                    if n.cause == Some(listener.id) || kind.as_ref().is_some_and(|k| k != &n.kind) {
                        continue;
                    }
                    let range = (n.radius * sensitivity).min(64.);
                    if (listener.eyes[0] - n.position[0]).abs() >= range {
                        continue;
                    }
                    let d = distance(listener.eyes, n.position);
                    if d >= range {
                        continue;
                    }
                    let muffled = listener.blocked(n.position, Some(&mut cells));
                    let strength = (1. - d / range) * if muffled { 0.25 } else { 1. };
                    let t = lua.create_table_with_capacity(0, 5)?;
                    t.set("kind", n.kind.as_str())?;
                    t.set("tick", n.tick)?;
                    t.set("position", vec3_to_lua(n.position))?;
                    t.set("strength", strength)?;
                    t.set("muffled", muffled)?;
                    out.raw_push(t)?;
                    if out.raw_len() == 16 {
                        break;
                    }
                }
                Ok(out)
            },
        )?,
    )
}
