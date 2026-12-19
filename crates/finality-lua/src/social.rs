//! Per-level immutable populations and tick-delayed, local animal signals.
use crate::perception::Noise;
use crate::runtime::{SharedBridge, nearby_to_lua, vec3_to_lua};
use crate::state::EntityAiState;
use crate::world_api::{NearbyEntitySnapshot as Peer, PlayerSnapshot};
use mlua::{Error, Lua, Result, Scope, Table};
use mod_api::LevelRef;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

type Pos = [f64; 3];
type LevelSnapshot = (LevelRef, Vec<PlayerSnapshot>, Vec<Peer>);
const KEY: &str = "__finality_social";
const MAX_GROUPS: usize = 8;
const MAX_SIGNALS: usize = 1024;

#[derive(serde::Deserialize)]
struct Profile {
    id: String,
    #[serde(default)]
    groups: BTreeMap<String, String>,
}

#[derive(Default)]
pub(crate) struct Population {
    pub noises: Vec<Arc<Noise>>,
    pub players: Vec<PlayerSnapshot>,
    cells: HashMap<[i32; 3], Vec<Peer>>,
    profiles: HashMap<u32, Arc<Profile>>,
    signals: Vec<Arc<Signal>>,
}

fn cell(p: Pos) -> [i32; 3] {
    p.map(|n| (n / 16.0).floor() as i32)
}

fn distance_sq(a: Pos, b: Pos) -> f64 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum()
}

impl Population {
    pub fn nearby(&self, id: u32, pos: Pos, range: f64) -> Vec<Peer> {
        self.matching(id, pos, range, |_| true)
    }

    fn matching(&self, id: u32, pos: Pos, range: f64, include: impl Fn(u32) -> bool) -> Vec<Peer> {
        let mut result = Vec::new();
        let mut visit = |peers: &Vec<Peer>| {
            for peer in peers {
                let d = distance_sq(pos, peer.position);
                if peer.id != id && d <= range * range && include(peer.id) {
                    let mut p = peer.clone();
                    p.distance = d.sqrt();
                    result.push(p);
                }
            }
        };
        // Keep legacy wide queries bounded by the number of occupied cells.
        if range > 64.0 {
            self.cells.values().for_each(visit);
        } else {
            let lo = cell(pos.map(|v| v - range));
            let hi = cell(pos.map(|v| v + range));
            for x in lo[0]..=hi[0] {
                for y in lo[1]..=hi[1] {
                    for z in lo[2]..=hi[2] {
                        if let Some(peers) = self.cells.get(&[x, y, z]) {
                            visit(peers);
                        }
                    }
                }
            }
        }
        result.sort_by(|a, b| a.distance.total_cmp(&b.distance).then(a.id.cmp(&b.id)));
        result
    }

    pub fn peer_table(&self, lua: &Lua, peer: &Peer) -> Result<Table> {
        let t = nearby_to_lua(lua, peer)?;
        if let Some(profile) = self.profiles.get(&peer.id) {
            t.set("social_id", profile.id.as_str())?;
        }
        Ok(t)
    }

    fn group(
        &self,
        lua: &Lua,
        id: u32,
        pos: Pos,
        slot: &str,
        key: &str,
        range: f64,
    ) -> Result<Table> {
        let members = lua.create_table()?;
        let mut center = [0.; 3];
        let mut velocity = [0.; 3];
        let mut positions = Vec::new();
        for p in self.matching(id, pos, range, |other| {
            self.profiles
                .get(&other)
                .is_some_and(|s| s.groups.get(slot).is_some_and(|g| g == key))
        }) {
            positions.push(p.position);
            members.set(positions.len(), self.peer_table(lua, &p)?)?;
            for i in 0..3 {
                center[i] += p.position[i];
                velocity[i] += p.velocity[i];
            }
        }
        let out = lua.create_table()?;
        out.set("members", members)?;
        out.set("count", positions.len())?;
        if !positions.is_empty() {
            let count = positions.len() as f64;
            let center = center.map(|v| v / count);
            out.set("center", vec3_to_lua(center))?;
            out.set("velocity", vec3_to_lua(velocity.map(|v| v / count)))?;
            let spread = positions
                .iter()
                .map(|&p| distance_sq(p, center))
                .sum::<f64>()
                / count;
            out.set("spread", spread.sqrt())?;
        }
        Ok(out)
    }
}

struct Signal {
    level: LevelRef,
    owner: String,
    source: String,
    position: Pos,
    kind: String,
    group: Option<(String, String)>,
    radius: f64,
    strength: f64,
    tick: u64,
    start: u64,
    duration: u64,
}

#[derive(Default)]
pub(crate) struct SocialWorld {
    noises: std::collections::VecDeque<(u64, Arc<Noise>)>,
    profiles: HashMap<u32, Arc<Profile>>,
    populations: HashMap<LevelRef, Arc<Population>>,
    signals: Vec<Arc<Signal>>,
    frame: u64,
}

impl SocialWorld {
    pub fn record(&mut self, noise: Noise) {
        if self.noises.len() >= 512 {
            self.noises.pop_front();
        }
        self.noises.push_back((self.frame + 10, Arc::new(noise)));
    }

    pub fn restore(&mut self, id: u32, state: &EntityAiState) {
        self.remove(id);
        if state.json.contains(KEY)
            && let Some(value) = state.to_map().remove(KEY)
            && let Ok(profile) = serde_json::from_value::<Profile>(value)
        {
            self.profiles.insert(id, Arc::new(profile));
        }
    }

    pub fn remove(&mut self, id: u32) {
        self.profiles.remove(&id);
    }

    pub fn population(&self, level: Option<LevelRef>) -> Arc<Population> {
        level
            .and_then(|l| self.populations.get(&l))
            .cloned()
            .unwrap_or_default()
    }

    fn publish(&mut self, levels: Vec<LevelSnapshot>) {
        self.frame += 1;
        self.noises.retain(|(until, _)| self.frame <= *until);
        self.populations.clear();
        self.signals.retain(|s| self.frame < s.start + s.duration);
        for (level, players, peers) in levels {
            let mut pop = Population {
                noises: self
                    .noises
                    .iter()
                    .rev()
                    .filter(|(_, n)| n.level == level)
                    .map(|(_, n)| n.clone())
                    .collect(),
                players,
                signals: self
                    .signals
                    .iter()
                    .filter(|s| s.level == level)
                    .cloned()
                    .collect(),
                ..Default::default()
            };
            for peer in peers {
                if let Some(profile) = self.profiles.get(&peer.id) {
                    pop.profiles.insert(peer.id, profile.clone());
                }
                pop.cells.entry(cell(peer.position)).or_default().push(peer);
            }
            self.populations.insert(level, Arc::new(pop));
        }
        self.signals
            .retain(|s| self.populations.contains_key(&s.level));
        self.noises
            .retain(|(_, n)| self.populations.contains_key(&n.level));
    }
}

impl crate::LuauRuntime {
    /// Publish the loaded levels once per running server tick. Existing
    /// callbacks retain an immutable view of their original population.
    pub fn publish_population(&self, levels: Vec<LevelSnapshot>) {
        self.bridge().lock().unwrap().social.publish(levels);
    }
}

fn name(s: &str) -> Result<()> {
    if s.is_empty() || s.len() > 96 || s.contains('\0') {
        return Err(Error::runtime("expected a name of 1..96 bytes without NUL"));
    }
    Ok(())
}

fn profile(lua: &Lua, data: &Table) -> Result<Table> {
    if let Some(t) = data.raw_get::<Option<Table>>(KEY)? {
        return Ok(t);
    }
    let t = lua.create_table()?;
    t.raw_set("id", uuid::Uuid::new_v4().to_string())?;
    data.raw_set(KEY, t.clone())?;
    Ok(t)
}

fn group_id(data: &Table, slot: &str) -> Result<Option<String>> {
    name(slot)?;
    if let Some(t) = data.raw_get::<Option<Table>>(KEY)?
        && let Some(groups) = t.raw_get::<Option<Table>>("groups")?
    {
        return groups.raw_get(slot);
    }
    Ok(None)
}

pub(crate) struct Observer<'a> {
    pub id: u32,
    pub pos: Pos,
    pub level: Option<LevelRef>,
    pub owner: &'a str,
    pub data: &'a Table,
    pub bridge: &'a Arc<Mutex<SharedBridge>>,
    pub population: &'a Population,
}

pub(crate) fn install<'s, 'env: 's>(
    scope: &'s Scope<'s, 'env>,
    mob: &Table,
    observer: Observer<'s>,
) -> Result<()> {
    let Observer {
        id,
        pos,
        level,
        owner,
        data,
        bridge,
        population,
    } = observer;
    mob.set(
        "social_id",
        scope.create_function(move |lua, _: Table| profile(lua, data)?.raw_get::<String>("id"))?,
    )?;
    mob.set(
        "group",
        scope.create_function(move |_, (_, slot): (Table, String)| group_id(data, &slot))?,
    )?;
    mob.set(
        "set_group",
        scope.create_function(
            move |lua, (_, slot, key): (Table, String, Option<String>)| {
                name(&slot)?;
                if let Some(key) = &key {
                    name(key)?;
                }
                if group_id(data, &slot)? == key {
                    return Ok(());
                }
                let t = profile(lua, data)?;
                let groups = match t.raw_get::<Option<Table>>("groups")? {
                    Some(groups) => groups,
                    None => lua.create_table()?,
                };
                if key.is_some()
                    && !groups.contains_key(slot.as_str())?
                    && groups.clone().pairs::<String, String>().count() >= MAX_GROUPS
                {
                    return Err(Error::runtime("at most eight group slots per animal"));
                }
                groups.raw_set(slot, key)?;
                t.raw_set("groups", groups)
            },
        )?,
    )?;
    mob.set(
        "group_neighbors",
        scope.create_function(move |lua, (_, slot, range): (Table, String, Option<f64>)| {
            let range = range.unwrap_or(24.);
            if !(0.0..=64.0).contains(&range) {
                return Err(Error::runtime("group range must be 0..64"));
            }
            let Some(key) = group_id(data, &slot)? else {
                return Ok(None);
            };
            population.group(lua, id, pos, &slot, &key, range).map(Some)
        })?,
    )?;
    mob.set(
        "emit_signal",
        scope.create_function(move |lua, (_, kind, options): (Table, String, Table)| {
            name(&kind)?;
            let Some(level) = level else { return Ok(false) };
            let radius = options.get::<Option<f64>>("radius")?.unwrap_or(16.);
            let strength = options.get::<Option<f64>>("strength")?.unwrap_or(1.);
            let duration = options.get::<Option<f64>>("duration")?.unwrap_or(20.);
            if !(radius > 0. && radius <= 64.)
                || !(0.0..=1.0).contains(&strength)
                || !(1.0..=200.0).contains(&duration)
                || duration.fract() != 0.
            {
                return Err(Error::runtime(
                    "expected radius (0,64], strength [0,1], duration 1..200 ticks",
                ));
            }
            let group = if let Some(slot) = options.get::<Option<String>>("group")? {
                let Some(key) = group_id(data, &slot)? else {
                    return Ok(false);
                };
                Some((slot, key))
            } else {
                None
            };
            let source = profile(lua, data)?.raw_get::<String>("id")?;
            let mut b = bridge.lock().unwrap();
            let tick = b.scheduler.game_time();
            let world = &mut b.social;
            let start = world.frame + 1;
            if world.signals.len() >= MAX_SIGNALS
                || world.signals.iter().any(|s| {
                    s.source == source && s.kind == kind && s.owner == owner && s.start == start
                })
            {
                return Ok(false);
            }
            world.signals.push(Arc::new(Signal {
                level,
                owner: owner.to_owned(),
                source,
                position: pos,
                kind,
                group,
                radius,
                strength,
                tick,
                start,
                duration: duration as u64,
            }));
            Ok(true)
        })?,
    )?;
    mob.set(
        "signals",
        scope.create_function(move |lua, (_, kind): (Table, Option<String>)| {
            let out = lua.create_table()?;
            let own = data
                .raw_get::<Option<Table>>(KEY)?
                .map(|t| t.raw_get::<String>("id"))
                .transpose()?;
            for s in &population.signals {
                if s.owner != owner
                    || own.as_ref() == Some(&s.source)
                    || kind.as_ref().is_some_and(|k| *k != s.kind)
                {
                    continue;
                }
                let distance = distance_sq(pos, s.position).sqrt();
                if distance >= s.radius {
                    continue;
                }
                if let Some((slot, key)) = &s.group
                    && group_id(data, slot)?.as_ref() != Some(key)
                {
                    continue;
                }
                let record = lua.create_table()?;
                record.set("kind", s.kind.as_str())?;
                record.set("source", s.source.as_str())?;
                record.set("position", vec3_to_lua(s.position))?;
                record.set("tick", s.tick)?;
                record.set("distance", distance)?;
                record.set("strength", s.strength * (1. - distance / s.radius))?;
                out.raw_push(record)?;
            }
            Ok(out)
        })?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{lua_table_to_state, state_to_lua_table};
    use mod_api::{DimensionKey, WorldEpoch};

    fn level(dimension: DimensionKey) -> LevelRef {
        LevelRef::new(WorldEpoch::new(1), dimension)
    }

    fn peer(id: u32, x: f64) -> Peer {
        Peer {
            id,
            position: [x, 0., 0.],
            velocity: [1., 0., 0.],
            distance: 0.,
            kind: "minecraft:cow".into(),
            hostile: false,
        }
    }

    #[test]
    fn snapshot_boundaries_and_old_readers() {
        let mut world = SocialWorld::default();
        let a = level(DimensionKey::OVERWORLD);
        let b = level(DimensionKey::NETHER);
        world.publish(vec![
            (
                a,
                vec![],
                vec![peer(4, -16.), peer(3, -17.), peer(5, -15.), peer(1, 40.)],
            ),
            (b, vec![], vec![peer(2, -16.)]),
        ]);
        let pop = world.population(Some(a));
        assert!(Arc::ptr_eq(&pop, &world.population(Some(a))));
        let ids = |p: &Population| {
            p.nearby(4, [-16., 0., 0.], 1.)
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&pop), [3, 5]);
        assert_eq!(ids(&world.population(Some(b))), [2]);
        world.publish(vec![]);
        assert!(ids(&world.population(Some(a))).is_empty());
        assert_eq!(ids(&pop), [3, 5]);
    }

    #[test]
    fn groups_survive_nbt_and_signals_are_scoped() -> Result<()> {
        let lua = Lua::new();
        lua.sandbox(true)?;
        let bridge = Arc::new(Mutex::new(SharedBridge::default()));
        let a = level(DimensionKey::OVERWORLD);
        let b = level(DimensionKey::NETHER);
        let run = |data: &Table, id: u32, level: LevelRef, x: f64, owner: &str, script: &str| {
            let population = bridge.lock().unwrap().social.population(Some(level));
            lua.scope(|scope| {
                let mob = lua.create_table()?;
                install(
                    scope,
                    &mob,
                    Observer {
                        id,
                        pos: [x, 0., 0.],
                        level: Some(level),
                        owner,
                        data,
                        bridge: &bridge,
                        population: &population,
                    },
                )?;
                lua.globals().set("mob", mob)?;
                lua.load(script).exec()
            })
        };
        let sender = lua.create_table()?;
        run(
            &sender,
            1,
            a,
            0.,
            "demo",
            r#"
            mob:set_group("family","oak")
            saved = mob:social_id()
            assert(mob:emit_signal("alarm",{group="family",radius=8,duration=1}))
            assert(not mob:emit_signal("alarm",{}))
            assert(not mob:emit_signal("help",{group="missing"}))
            assert(#mob:signals()==0)
            assert(not pcall(function() mob:emit_signal("bad",{duration=1.5}) end))
            assert(not pcall(function() mob:group_neighbors("family",65) end))
        "#,
        )?;
        let nbt = lua_table_to_state(&sender).encode_nbt().unwrap();
        let restored = EntityAiState::decode_nbt(&nbt).unwrap();
        let loaded = state_to_lua_table(&lua, &restored)?;
        let publish = || {
            bridge
                .lock()
                .unwrap()
                .social
                .publish(vec![(a, vec![], vec![peer(9, 0.)]), (b, vec![], vec![])])
        };
        bridge.lock().unwrap().social.restore(9, &restored);
        publish();
        run(
            &loaded,
            9,
            a,
            0.,
            "demo",
            r#"assert(mob:social_id()==saved and mob:group("family")=="oak" and #mob:signals()==0)"#,
        )?;
        let receiver = lua.create_table()?;
        run(
            &receiver,
            2,
            a,
            4.,
            "demo",
            r#"
            assert(#mob:signals()==0)
            mob:set_group("family","oak")
            local peers = mob:group_neighbors("family")
            assert(peers.count==1 and peers.members[1].social_id==saved)
            assert(peers.center.x==0 and peers.velocity.x==1 and peers.spread==0)
            local calls = mob:signals("alarm")
            assert(#calls==1 and calls[1].source==saved and calls[1].strength==0.5)
        "#,
        )?;
        for (level, x, owner) in [(b, 4., "demo"), (a, 8., "demo"), (a, 4., "other")] {
            run(&receiver, 2, level, x, owner, "assert(#mob:signals()==0)")?;
        }
        publish();
        run(
            &receiver,
            2,
            a,
            4.,
            "demo",
            r#"
            assert(#mob:signals()==0)
            mob:set_group("family",nil)
            assert(mob:group_neighbors("family")==nil)
        "#,
        )
    }
}
