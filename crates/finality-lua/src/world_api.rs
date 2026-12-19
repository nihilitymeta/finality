//! World read snapshots, live `LevelRef` / `Host` readers, and native 3D
//! Amanatides-Woo DDA voxel raycast / LOS helpers.

use mod_api::{
    EquipmentSlot, GameMode, Heightmap, Host, LevelRef, MobCategory, PlayerRef,
};
use std::collections::HashMap;

/// Result of a voxel raycast hitting a solid/opaque block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RaycastHit {
    /// Block coordinates hit.
    pub block: [i32; 3],
    /// Exact world-space hit position along the ray.
    pub position: [f64; 3],
    /// Outward face normal of the struck block face (`-1`/`0`/`1`).
    pub normal: [i32; 3],
    /// Distance from ray origin to hit point in blocks.
    pub distance: f64,
}

/// Snapshot of one nearby entity passed to Luau `mob:nearby()` / `mob:nearest()`.
#[derive(Clone, Debug, PartialEq)]
pub struct NearbyEntitySnapshot {
    pub id: u32,
    pub velocity: [f64; 3],
    pub kind: String,
    pub position: [f64; 3],
    pub distance: f64,
    pub hostile: bool,
}

/// Snapshot of one online player passed to Luau `horizon.players()` / `mob.nearest_player`.
#[derive(Clone, Debug, PartialEq)]
pub struct PlayerSnapshot {
    pub entity_id: u32,
    pub name: String,
    pub uuid: String,
    pub position: [f64; 3],
    pub yaw: f32,
    pub pitch: f32,
    pub dimension: String,
    pub game_mode: u8,
    pub held_item: Option<String>,
    pub effects: Vec<String>,
    pub armor: Vec<String>,
}

/// Minimal read-only world interface used by Luau `horizon.*` world helpers.
pub trait WorldView {
    fn block_id(&self, x: i32, y: i32, z: i32) -> Option<String>;
    fn is_opaque(&self, x: i32, y: i32, z: i32) -> bool {
        self.block_id(x, y, z)
            .as_deref()
            .is_some_and(is_opaque_block_id)
    }
    fn surface_height(&self, x: i32, z: i32) -> Option<i32>;
    fn players(&self) -> Vec<PlayerSnapshot>;
    fn player_raycast(&self, _player_key: &str, _range: f64) -> Option<RaycastHit> {
        None
    }
}

/// Shared opacity check used by both live `LevelRef` raycasts and snapshot views.
pub fn is_opaque_block_id(id: &str) -> bool {
    !matches!(
        id,
        "minecraft:air"
            | "minecraft:cave_air"
            | "minecraft:void_air"
            | "minecraft:water"
            | "minecraft:glass"
            | "minecraft:glass_pane"
    )
}

/// Empty world view used when no level snapshot is active.
pub struct EmptyWorldView;

impl WorldView for EmptyWorldView {
    fn block_id(&self, _x: i32, _y: i32, _z: i32) -> Option<String> {
        None
    }
    fn is_opaque(&self, _x: i32, _y: i32, _z: i32) -> bool {
        false
    }
    fn surface_height(&self, _x: i32, _z: i32) -> Option<i32> {
        None
    }
    fn players(&self) -> Vec<PlayerSnapshot> {
        Vec::new()
    }
}

/// Snapshot-backed world view refreshed on `server_tick` for global `horizon.*` reads
/// (`horizon.players()`, `horizon.block()`, `horizon.surface_height()`, etc.).
#[derive(Clone, Debug, Default)]
pub struct SnapshotWorldView {
    pub players: Vec<PlayerSnapshot>,
    pub entities: Vec<NearbyEntitySnapshot>,
    pub blocks: HashMap<(i32, i32, i32), String>,
    pub surfaces: HashMap<(i32, i32), i32>,
}

impl WorldView for SnapshotWorldView {
    fn block_id(&self, x: i32, y: i32, z: i32) -> Option<String> {
        self.blocks.get(&(x, y, z)).cloned()
    }
    fn surface_height(&self, x: i32, z: i32) -> Option<i32> {
        self.surfaces.get(&(x, z)).copied()
    }
    fn players(&self) -> Vec<PlayerSnapshot> {
        self.players.clone()
    }
}

/// Maps Horizon's `GameMode` enum to vanilla numeric ids (`0`..`3`).
pub fn game_mode_to_u8(mode: GameMode) -> u8 {
    match mode {
        GameMode::Survival => 0,
        GameMode::Creative => 1,
        GameMode::Adventure => 2,
        GameMode::Spectator => 3,
    }
}

/// Formats a `u128` UUID as lowercase hyphenated hex.
pub fn format_uuid(uuid: u128) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        (uuid >> 96) as u32,
        (uuid >> 80) as u16,
        (uuid >> 64) as u16,
        (uuid >> 48) as u16,
        uuid & 0xFFFF_FFFF_FFFF,
    )
}

/// Builds a rich `PlayerSnapshot` from a live `PlayerRef` and `&dyn Host`.
pub fn snapshot_player(host: &dyn Host, player: PlayerRef, dimension: &str) -> PlayerSnapshot {
    let entity = player.entity();
    let position = entity.position(host).unwrap_or([0.0; 3]);
    let rot = entity.rotation(host).unwrap_or([0.0; 2]);
    let name = player.name(host).unwrap_or_default();
    let uuid = entity
        .known_uuid(host)
        .map(format_uuid)
        .unwrap_or_default();
    let game_mode = player.game_mode(host).map_or(0, game_mode_to_u8);
    let living = host.living(entity);
    let held_item = living
        .and_then(|l| l.equipment(host, EquipmentSlot::MainHand))
        .map(|stack| stack.item().id(host));
    let effects = living
        .and_then(|l| l.effects(host))
        .map(|list| list.into_iter().map(|e| e.id.id(host)).collect())
        .unwrap_or_default();
    let armor = living
        .map(|l| {
            [
                EquipmentSlot::Head,
                EquipmentSlot::Chest,
                EquipmentSlot::Legs,
                EquipmentSlot::Feet,
            ]
            .into_iter()
            .filter_map(|slot| l.equipment(host, slot).map(|stack| stack.item().id(host)))
            .collect()
        })
        .unwrap_or_default();

    PlayerSnapshot {
        entity_id: entity.id(),
        name,
        uuid,
        position,
        yaw: rot[0],
        pitch: rot[1],
        dimension: dimension.to_owned(),
        game_mode,
        held_item,
        effects,
        armor,
    }
}

/// Collects snapshots for all online players in `level`.
pub fn collect_players(host: &dyn Host, level: LevelRef, dimension: &str) -> Vec<PlayerSnapshot> {
    level
        .online_players(host)
        .unwrap_or_default()
        .into_iter()
        .map(|p| snapshot_player(host, p, dimension))
        .collect()
}

/// Collects nearby entities around `origin` within `range` blocks, excluding `self_id`,
/// sorted by ascending distance.
pub fn collect_nearby(
    host: &dyn Host,
    level: LevelRef,
    self_id: u32,
    origin: [f64; 3],
    range: f64,
) -> Vec<NearbyEntitySnapshot> {
    let min = [origin[0] - range, origin[1] - range, origin[2] - range];
    let max = [origin[0] + range, origin[1] + range, origin[2] + range];
    let range_sq = range * range;
    let mut out = Vec::new();
    for entity in level.entities_in(host, min, max).unwrap_or_default() {
        let id = entity.id();
        if id == self_id {
            continue;
        }
        let Some(pos) = entity.position(host) else {
            continue;
        };
        let dx = pos[0] - origin[0];
        let dy = pos[1] - origin[1];
        let dz = pos[2] - origin[2];
        let dist_sq = dx * dx + dy * dy + dz * dz;
        if dist_sq > range_sq {
            continue;
        }
        let kind = entity
            .kind(host)
            .map(|k| k.id(host))
            .unwrap_or_default();
        let hostile = matches!(entity.classification(host), Some(MobCategory::Monster));
        out.push(NearbyEntitySnapshot {
            id,
            velocity: entity.velocity(host).unwrap_or_default(),
            kind,
            position: pos,
            distance: dist_sq.sqrt(),
            hostile,
        });
    }
    out.sort_by(|a, b| {
        a.distance
            .partial_cmp(&b.distance)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// Reads the column's motion-blocking surface height in O(1) via the chunk heightmap.
pub fn surface_height_at(host: &dyn Host, level: LevelRef, x: i32, z: i32) -> Option<i32> {
    let chunk = host.chunk(level, [x >> 4, z >> 4])?;
    let map = chunk.heightmap(host, Heightmap::MotionBlocking)?;
    let lx = (x & 15) as usize;
    let lz = (z & 15) as usize;
    let idx = lz * 16 + lx;
    // Horizon's `chunk_heightmap` already returns world-space Y.
    map.get(idx).map(|&raw| i32::from(raw))
}

/// Collects all resident entity snapshots in `level` (used on `server_tick` because
/// `GoalContext::host()` does not forward `level_entities_in`).
pub fn collect_all_entities(host: &dyn Host, level: LevelRef) -> Vec<NearbyEntitySnapshot> {
    level
        .all_entities(host)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entity| {
            let pos = entity.position(host)?;
            let kind = entity.kind(host).map(|k| k.id(host)).unwrap_or_default();
            let hostile = matches!(entity.classification(host), Some(MobCategory::Monster));
            Some(NearbyEntitySnapshot {
                id: entity.id(),
                velocity: entity.velocity(host).unwrap_or_default(),
                kind,
                position: pos,
                distance: 0.0,
                hostile,
            })
        })
        .collect()
}

/// 3D Amanatides-Woo DDA voxel raycast from `from` to `to`.
pub fn raycast_blocks(
    from: [f64; 3],
    to: [f64; 3],
    mut is_opaque: impl FnMut(i32, i32, i32) -> bool,
) -> Option<RaycastHit> {
    if !from.iter().chain(to.iter()).all(|c| c.is_finite()) {
        return None;
    }
    let dir = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
    let max_dist = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
    if max_dist <= 1e-9 {
        let bx = from[0].floor() as i32;
        let by = from[1].floor() as i32;
        let bz = from[2].floor() as i32;
        return is_opaque(bx, by, bz).then_some(RaycastHit {
            block: [bx, by, bz],
            position: from,
            normal: [0, 0, 0],
            distance: 0.0,
        });
    }
    let inv_len = 1.0 / max_dist;
    let ndir = [dir[0] * inv_len, dir[1] * inv_len, dir[2] * inv_len];

    let mut voxel = [
        from[0].floor() as i32,
        from[1].floor() as i32,
        from[2].floor() as i32,
    ];
    let end_voxel = [
        to[0].floor() as i32,
        to[1].floor() as i32,
        to[2].floor() as i32,
    ];

    let mut step = [0i32; 3];
    let mut t_max = [f64::INFINITY; 3];
    let mut t_delta = [f64::INFINITY; 3];

    for axis in 0..3 {
        if ndir[axis] > 0.0 {
            step[axis] = 1;
            let next_boundary = (voxel[axis] + 1) as f64;
            t_max[axis] = (next_boundary - from[axis]) / ndir[axis];
            t_delta[axis] = 1.0 / ndir[axis];
        } else if ndir[axis] < 0.0 {
            step[axis] = -1;
            let next_boundary = voxel[axis] as f64;
            t_max[axis] = (next_boundary - from[axis]) / ndir[axis];
            t_delta[axis] = -1.0 / ndir[axis];
        }
    }

    let mut normal = [0i32; 3];
    let mut t = 0.0;
    const MAX_STEPS: usize = 512;
    for _ in 0..MAX_STEPS {
        if is_opaque(voxel[0], voxel[1], voxel[2]) {
            return Some(RaycastHit {
                block: voxel,
                position: [
                    from[0] + ndir[0] * t,
                    from[1] + ndir[1] * t,
                    from[2] + ndir[2] * t,
                ],
                normal,
                distance: t,
            });
        }
        if voxel == end_voxel || t > max_dist {
            break;
        }
        let axis = if t_max[0] <= t_max[1] && t_max[0] <= t_max[2] {
            0
        } else if t_max[1] <= t_max[2] {
            1
        } else {
            2
        };
        t = t_max[axis];
        if t > max_dist {
            break;
        }
        voxel[axis] += step[axis];
        t_max[axis] += t_delta[axis];
        normal = [0, 0, 0];
        normal[axis] = -step[axis];
    }
    None
}

/// Returns `true` when the segment from `from` to `to` intersects no opaque block.
pub fn has_line_of_sight(
    from: [f64; 3],
    to: [f64; 3],
    is_opaque: impl FnMut(i32, i32, i32) -> bool,
) -> bool {
    raycast_blocks(from, to, is_opaque).is_none()
}
