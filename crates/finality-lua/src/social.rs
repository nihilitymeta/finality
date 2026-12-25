//! Per-level immutable populations and tick-delayed, local animal signals.
use crate::perception::Noise;
use crate::runtime::{SharedBridge, nearby_to_lua, value_to_vec3, vec3_to_lua};
use crate::state::EntityAiState;
use crate::world_api::{NearbyEntitySnapshot as Peer, PlayerSnapshot};
use mlua::{Error, Lua, Result, Scope, Table, Value};
use mod_api::LevelRef;
use std::collections::{BTreeMap, HashMap, HashSet, hash_map::Entry};
use std::sync::{Arc, Mutex};

type Pos = [f64; 3];
type LevelSnapshot = (LevelRef, Vec<PlayerSnapshot>, Vec<Peer>);
const KEY: &str = "__finality_social";
const MAX_GROUPS: usize = 8;
const MAX_SIGNALS: usize = 1024;
/// Relays beyond this many hops are refused (`emit_signal` returns false).
const MAX_HOPS: u64 = 3;
/// A report is neither emitted nor delivered once its observation is older.
const MAX_REPORT_AGE: u64 = 600;
/// Active incident records, so a loop cannot grow the ledger without bound.
const MAX_INCIDENTS: usize = 1024;
const MAX_COORD: f64 = 3.0e7;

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

/// Optional bounded claim about a remembered subject, carried by a signal.
/// Unlike `Signal::position` (the caller), `subject` is where the observer
/// believes the water or danger is.
struct Report {
    subject: Pos,
    observed: u64,
    origin: String,
    incident: String,
    confidence: f64,
    hops: u64,
}

/// Identity of one incident within a mod and level. Different origins or
/// incident IDs are never merged, so conflicting reports stay distinguishable.
#[derive(Clone, PartialEq, Eq, Hash)]
struct IncidentKey {
    level: LevelRef,
    owner: String,
    kind: String,
    origin: String,
    incident: String,
}

/// What the first emission fixed. Relays may not alter it or raise confidence,
/// and each animal may emit an incident once, so no loop can refresh it.
struct Incident {
    subject: Pos,
    observed: u64,
    confidence: f64,
    senders: HashSet<String>,
    until_frame: u64,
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
    report: Option<Report>,
}

#[derive(Default)]
pub(crate) struct SocialWorld {
    noises: std::collections::VecDeque<(u64, Arc<Noise>)>,
    profiles: HashMap<u32, Arc<Profile>>,
    populations: HashMap<LevelRef, Arc<Population>>,
    signals: Vec<Arc<Signal>>,
    incidents: HashMap<IncidentKey, Incident>,
    frame: u64,
}

impl SocialWorld {
    /// Record one emission of a report. False when the incident was already
    /// emitted by this animal (or, for an origin, by anyone), when a relay has
    /// no known origin or alters its subject, observation tick or confidence,
    /// or when the ledger is full. Nothing is recorded on refusal.
    fn admit(&mut self, key: IncidentKey, sender: &str, report: &Report, now: u64) -> bool {
        let (full, frame) = (self.incidents.len() >= MAX_INCIDENTS, self.frame);
        match self.incidents.entry(key) {
            Entry::Occupied(mut known) => {
                let known = known.get_mut();
                let faithful = known.subject == report.subject
                    && known.observed == report.observed
                    && report.confidence <= known.confidence;
                if report.hops == 0 || !faithful || !known.senders.insert(sender.to_owned()) {
                    return false;
                }
            }
            Entry::Vacant(slot) => {
                if report.hops != 0 || full {
                    return false;
                }
                slot.insert(Incident {
                    subject: report.subject,
                    observed: report.observed,
                    confidence: report.confidence,
                    senders: HashSet::from([sender.to_owned()]),
                    until_frame: frame + MAX_REPORT_AGE - (now - report.observed),
                });
            }
        }
        true
    }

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
            && let Ok(mut profile) = serde_json::from_value::<Profile>(value)
        {
            let groups = std::mem::take(&mut profile.groups);
            let slot = |slot: String| crate::state::saved_text_key(&slot).to_owned();
            profile.groups = groups.into_iter().map(|(name, id)| (slot(name), id)).collect();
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
        let frame = self.frame;
        self.incidents.retain(|_, i| frame <= i.until_frame);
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

/// Parse `options.report`. Malformed input raises; a well-formed report that
/// exceeds the hop cap yields `None` so a relay chain simply stops.
fn parse_report(t: &Table, source: &str, now: u64) -> Result<Option<Report>> {
    let bad = |what: &str| Error::runtime(format!("report: {what}"));
    let subject = value_to_vec3(&t.get::<Value>("subject")?)?;
    if subject
        .iter()
        .any(|v| !v.is_finite() || v.abs() > MAX_COORD)
    {
        return Err(bad("subject must be finite within +-3e7"));
    }
    // Lua vectors are f32. Quantize so a relayed copy compares equal.
    let subject = subject.map(|v| v as f32 as f64);
    let whole = |key: &str, default: Option<f64>| -> Result<u64> {
        let v = t.get::<Option<f64>>(key)?.or(default);
        v.filter(|v| v.is_finite() && *v >= 0. && v.fract() == 0. && *v <= 1.0e15)
            .map(|v| v as u64)
            .ok_or_else(|| bad(&format!("{key} must be a non-negative integer")))
    };
    let observed = whole("observed", None)?;
    if observed > now || now - observed > MAX_REPORT_AGE {
        return Err(bad("observed must be a past tick no older than 600"));
    }
    let hops = whole("hops", Some(0.))?;
    let confidence = t.get::<Option<f64>>("confidence")?.unwrap_or(1.);
    if !(0.0..=1.0).contains(&confidence) {
        return Err(bad("confidence must be 0..1"));
    }
    let incident = t.get::<String>("incident")?;
    name(&incident)?;
    let origin = t.get::<Option<String>>("origin")?;
    if let Some(origin) = &origin {
        name(origin)?;
    }
    let origin = origin.unwrap_or_else(|| source.to_owned());
    if (origin == source) != (hops == 0) {
        return Err(bad("hops must be 0 exactly when the sender is the origin"));
    }
    if hops > MAX_HOPS {
        return Ok(None);
    }
    Ok(Some(Report {
        subject,
        observed,
        origin,
        incident,
        confidence,
        hops,
    }))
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
            let tick = bridge.lock().unwrap().scheduler.game_time();
            // Not locked while reading: the report may run code of its own.
            let report = match options.get::<Option<Table>>("report")? {
                Some(t) => match parse_report(&t, &source, tick)? {
                    Some(report) => Some(report),
                    None => return Ok(false),
                },
                None => None,
            };
            let mut b = bridge.lock().unwrap();
            let world = &mut b.social;
            let start = world.frame + 1;
            if world.signals.len() >= MAX_SIGNALS
                || world.signals.iter().any(|s| {
                    s.source == source && s.kind == kind && s.owner == owner && s.start == start
                })
            {
                return Ok(false);
            }
            if let Some(report) = &report {
                let key = IncidentKey {
                    level,
                    owner: owner.to_owned(),
                    kind: kind.clone(),
                    origin: report.origin.clone(),
                    incident: report.incident.clone(),
                };
                if !world.admit(key, &source, report, tick) {
                    return Ok(false);
                }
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
                report,
            }));
            Ok(true)
        })?,
    )?;
    mob.set(
        "signals",
        scope.create_function(move |lua, (_, kind): (Table, Option<String>)| {
            let own = data
                .raw_get::<Option<Table>>(KEY)?
                .map(|t| t.raw_get::<String>("id"))
                .transpose()?;
            // The clock is only needed for reports, so animals using plain signals
            // never take the bridge lock here.
            let mut clock = None;
            let mut now =
                || *clock.get_or_insert_with(|| bridge.lock().unwrap().scheduler.game_time());
            // (signal, distance, received strength)
            let mut heard: Vec<(&Signal, f64, f64)> = Vec::new();
            for s in &population.signals {
                if s.owner != owner
                    || level != Some(s.level)
                    || own.as_ref() == Some(&s.source)
                    || kind.as_ref().is_some_and(|k| *k != s.kind)
                {
                    continue;
                }
                // Our own report coming back around a loop is not news.
                if let Some(r) = &s.report
                    && (own.as_ref() == Some(&r.origin)
                        || now().saturating_sub(r.observed) > MAX_REPORT_AGE)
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
                heard.push((s, distance, s.strength * (1. - distance / s.radius)));
            }
            // One copy per incident: fewest hops, then strongest reception.
            let mut best: HashMap<(&str, &str, &str), usize> = HashMap::new();
            let mut dropped: Vec<bool> = Vec::new();
            for (i, (s, _, strength)) in heard.iter().enumerate() {
                let Some(r) = &s.report else { continue };
                match best.entry((s.kind.as_str(), r.origin.as_str(), r.incident.as_str())) {
                    Entry::Vacant(slot) => {
                        slot.insert(i);
                    }
                    Entry::Occupied(mut slot) => {
                        let j = *slot.get();
                        let rival = &heard[j];
                        let rival_hops = rival.0.report.as_ref().map_or(0, |r| r.hops);
                        if dropped.is_empty() {
                            dropped = vec![false; heard.len()];
                        }
                        if (r.hops, -*strength) < (rival_hops, -rival.2) {
                            dropped[j] = true;
                            slot.insert(i);
                        } else {
                            dropped[i] = true;
                        }
                    }
                }
            }
            let out = lua.create_table()?;
            for (i, (s, distance, strength)) in heard.into_iter().enumerate() {
                if dropped.get(i).copied().unwrap_or(false) {
                    continue;
                }
                let record = lua.create_table()?;
                record.set("kind", s.kind.as_str())?;
                record.set("source", s.source.as_str())?;
                record.set("position", vec3_to_lua(s.position))?;
                record.set("tick", s.tick)?;
                record.set("distance", distance)?;
                record.set("strength", strength)?;
                if let Some(r) = &s.report {
                    let report = lua.create_table()?;
                    report.set("subject", vec3_to_lua(r.subject))?;
                    report.set("observed", r.observed)?;
                    report.set("age", now().saturating_sub(r.observed))?;
                    report.set("origin", r.origin.as_str())?;
                    report.set("incident", r.incident.as_str())?;
                    report.set("confidence", r.confidence)?;
                    report.set("hops", r.hops)?;
                    report.set("relayed", r.hops > 0)?;
                    record.set("report", report)?;
                }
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
        let nbt = lua_table_to_state(&sender).unwrap().encode_nbt().unwrap();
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

    struct Rig {
        lua: Lua,
        bridge: Arc<Mutex<SharedBridge>>,
    }

    impl Rig {
        fn new() -> Self {
            let lua = Lua::new();
            lua.sandbox(true).unwrap();
            Rig {
                lua,
                bridge: Arc::new(Mutex::new(SharedBridge::default())),
            }
        }

        fn animal(&self) -> Table {
            self.lua.create_table().unwrap()
        }

        fn time(&self, tick: u64) {
            self.bridge.lock().unwrap().scheduler.set_game_time(tick);
        }

        fn publish(&self, levels: &[LevelRef]) {
            let levels = levels.iter().map(|l| (*l, vec![], vec![])).collect();
            self.bridge.lock().unwrap().social.publish(levels);
        }

        fn run(
            &self,
            data: &Table,
            level: LevelRef,
            x: f64,
            owner: &str,
            script: &str,
        ) -> Result<()> {
            let population = self.bridge.lock().unwrap().social.population(Some(level));
            self.lua
                .scope(|scope| {
                    let mob = self.lua.create_table()?;
                    install(
                        scope,
                        &mob,
                        Observer {
                            id: 1,
                            pos: [x, 0., 0.],
                            level: Some(level),
                            owner,
                            data,
                            bridge: &self.bridge,
                            population: &population,
                        },
                    )?;
                    self.lua.globals().set("mob", mob)?;
                    self.lua.load(script).exec()
                })
                .map_err(|e| Error::runtime(format!("{e}\n--- script ---{script}")))
        }
    }

    const ORIGIN: &str = r#"
        mob:set_group("herd", "h")
        ORIGIN = mob:social_id()
        SUBJECT = vector.create(40, 64, -12)
        assert(mob:emit_signal("danger", {group="herd", radius=16, duration=20, report={
            subject=SUBJECT, observed=95, confidence=0.9, incident="wolf-1"}}))
    "#;
    // Relay everything heard, one hop further and a little less sure.
    const RELAY: &str = r#"
        mob:set_group("herd", "h")
        local calls = mob:signals("danger")
        assert(#calls == 1, "expected one report, got " .. #calls)
        local r = calls[1].report
        HEARD = r
        RELAYED = mob:emit_signal("danger", {group="herd", radius=16, report={
            subject=r.subject, observed=r.observed, origin=r.origin,
            incident=r.incident, confidence=r.confidence * 0.7, hops=r.hops + 1}})
    "#;

    /// Reading a report may run the script's code, which may ask for the time: that needs the bridge.
    #[test]
    fn a_report_that_runs_code_does_not_wait_for_itself() -> Result<()> {
        let rig = Rig::new();
        rig.time(100);
        let bridge = rig.bridge.clone();
        let ticks = rig.lua.create_function(move |_, ()| Ok(bridge.lock().unwrap().scheduler.game_time()))?;
        rig.lua.globals().set("ticks", ticks)?;
        let script = r#"
            local fields = { subject = vector.create(1, 2, 3), incident = "wolf-1" }
            local report = setmetatable({}, { __index = function(_, key)
                return if key == "observed" then ticks() - 5 else fields[key]
            end })
            assert(mob:emit_signal("danger", { report = report }))
        "#;
        rig.run(&rig.animal(), level(DimensionKey::OVERWORLD), 0., "demo", script)
    }

    #[test]
    fn report_keeps_subject_apart_from_caller_and_validates_fields() -> Result<()> {
        let rig = Rig::new();
        let a = level(DimensionKey::OVERWORLD);
        rig.time(100);
        let (sender, receiver) = (rig.animal(), rig.animal());
        rig.run(&sender, a, 0., "demo", ORIGIN)?;
        rig.run(
            &sender,
            a,
            0.,
            "demo",
            r#"assert(not mob:emit_signal("danger", {group="herd", report={
            subject=SUBJECT, observed=95, incident="wolf-1"}}))"#,
        )?;
        rig.publish(&[a]);
        rig.run(
            &receiver,
            a,
            4.,
            "demo",
            r#"
            mob:set_group("herd", "h")
            local calls = mob:signals("danger")
            assert(#calls == 1 and calls[1].strength == 0.75)
            -- The caller's position stays the caller's; the subject is separate.
            assert(calls[1].position == vector.create(0, 0, 0))
            local r = calls[1].report
            assert(r.subject == SUBJECT and r.observed == 95 and r.age == 5)
            assert(r.origin == ORIGIN and r.incident == "wolf-1")
            assert(r.confidence == 0.9 and r.hops == 0 and not r.relayed)
            assert(calls[1].source == ORIGIN)
            assert(mob:emit_signal("alarm", {group="herd"}))
        "#,
        )?;
        // Reading is not consuming, and plain signals gain no report field.
        rig.publish(&[a]);
        rig.run(
            &receiver,
            a,
            4.,
            "demo",
            r#"assert(#mob:signals("danger") == 1 and mob:signals("alarm")[1] == nil)"#,
        )?;
        rig.run(
            &sender,
            a,
            0.,
            "demo",
            r#"assert(#mob:signals("danger") == 0)"#,
        )?;
        // One emission per origin incident: re-emitting cannot refresh it.
        rig.run(
            &sender,
            a,
            0.,
            "demo",
            r#"assert(not mob:emit_signal("danger", {group="herd", report={
            subject=SUBJECT, observed=95, incident="wolf-1"}}))"#,
        )?;

        let bad = |report: &str| {
            let script = format!(
                r#"assert(not pcall(function() mob:emit_signal("danger", {{report={report}}}) end), "accepted")"#
            );
            rig.run(&sender, a, 0., "demo", &script)
        };
        for report in [
            r#"{observed=95, incident="x"}"#,
            r#"{subject=vector.create(0,0,0), incident="x"}"#,
            r#"{subject=vector.create(0,0,0), observed=95}"#,
            r#"{subject=vector.create(0/0,0,0), observed=95, incident="x"}"#,
            r#"{subject=vector.create(1e9,0,0), observed=95, incident="x"}"#,
            r#"{subject=vector.create(0,0,0), observed=101, incident="x"}"#,
            r#"{subject=vector.create(0,0,0), observed=95.5, incident="x"}"#,
            r#"{subject=vector.create(0,0,0), observed=95, incident=""}"#,
            r#"{subject=vector.create(0,0,0), observed=95, incident="x", confidence=1.5}"#,
            r#"{subject=vector.create(0,0,0), observed=95, incident="x", hops=1}"#,
            r#"{subject=vector.create(0,0,0), observed=95, incident="x", origin="o"}"#,
        ] {
            bad(report)?;
        }
        rig.time(1000);
        bad(r#"{subject=vector.create(0,0,0), observed=300, incident="old"}"#)
    }

    #[test]
    fn chain_is_hop_capped_and_loops_cannot_refresh_or_forge() -> Result<()> {
        let rig = Rig::new();
        let a = level(DimensionKey::OVERWORLD);
        rig.time(100);
        let herd: Vec<(Table, f64)> = (0..5).map(|i| (rig.animal(), i as f64 * 10.)).collect();
        rig.run(&herd[0].0, a, 0., "demo", ORIGIN)?;
        for (i, (animal, x)) in herd.iter().enumerate().skip(1) {
            rig.publish(&[a]);
            rig.run(animal, a, *x, "demo", RELAY)?;
            // Hops 1, 2, 3 relay; the fourth hop is refused, not raised.
            let hops = i as u64;
            rig.run(
                animal,
                a,
                *x,
                "demo",
                &format!(
                    "assert(HEARD.hops == {} and HEARD.relayed == {}); assert(RELAYED == {})
                     assert(HEARD.subject == SUBJECT and HEARD.observed == 95 and HEARD.origin == ORIGIN)
                     assert(math.abs(HEARD.confidence - 0.9 * 0.7 ^ {}) < 1e-9)",
                    hops - 1,
                    hops > 1,
                    hops <= 3,
                    hops - 1
                ),
            )?;
        }
        rig.publish(&[a]);
        // The origin ignores its own report coming back round the loop.
        rig.run(
            &herd[0].0,
            a,
            0.,
            "demo",
            "assert(#mob:signals('danger') == 0)",
        )?;
        // B hears the origin and later relays; it keeps the fewest-hop copy
        // and cannot relay the incident a second time.
        rig.run(
            &herd[1].0,
            a,
            10.,
            "demo",
            r#"
            local calls = mob:signals("danger")
            assert(#calls == 1 and calls[1].report.hops == 0 and calls[1].source == ORIGIN)
            assert(not mob:emit_signal("danger", {group="herd", report={
                subject=SUBJECT, observed=95, origin=ORIGIN, incident="wolf-1", hops=1}}))
        "#,
        )?;
        // A middle animal cannot move the subject, backdate it or add confidence.
        let forged = |fields: &str| {
            format!(
                r#"assert(not mob:emit_signal("danger", {{group="herd", report={{
                    origin=ORIGIN, incident="wolf-1", hops=1, {fields}}}}}))"#
            )
        };
        let fresh = rig.animal();
        for fields in [
            "subject=vector.create(41,64,-12), observed=95, confidence=0.5",
            "subject=SUBJECT, observed=96, confidence=0.5",
            "subject=SUBJECT, observed=95, confidence=0.95",
        ] {
            rig.run(
                &fresh,
                a,
                5.,
                "demo",
                &format!("mob:set_group('herd','h') {}", forged(fields)),
            )?;
        }
        // An unknown origin cannot be relayed, nor a known one in another mod.
        rig.run(
            &fresh,
            a,
            5.,
            "demo",
            r#"assert(not mob:emit_signal("danger", {report={subject=SUBJECT, observed=95,
                origin="ghost", incident="wolf-1", hops=1}}))"#,
        )?;
        rig.run(
            &fresh,
            a,
            5.,
            "other",
            &format!(
                "mob:set_group('herd','h') {}",
                forged("subject=SUBJECT, observed=95, confidence=0.5")
            ),
        )
    }

    #[test]
    fn conflicts_membership_isolation_and_expiry() -> Result<()> {
        let rig = Rig::new();
        let (a, b) = (level(DimensionKey::OVERWORLD), level(DimensionKey::NETHER));
        rig.time(100);
        let (west, east, rover) = (rig.animal(), rig.animal(), rig.animal());
        let report = |name: &str, x: i32, incident: &str| {
            format!(
                r#"mob:set_group("herd", "h"); {name} = mob:social_id()
                assert(mob:emit_signal("danger", {{group="herd", radius=30, duration=30, report={{
                    subject=vector.create({x}, 64, 0), observed=90, incident="{incident}"}}}}))"#
            )
        };
        rig.run(&west, a, -10., "demo", &report("WEST", -50, "wolf-west"))?;
        rig.run(&east, a, 10., "demo", &report("EAST", 50, "wolf-east"))?;
        rig.publish(&[a, b]);
        let join = r#"mob:set_group("herd", "h")"#;
        rig.run(
            &rover,
            a,
            0.,
            "demo",
            &format!(
                r#"{join}
                local calls = mob:signals("danger")
                -- Conflicting reports stay separate with their own provenance.
                assert(#calls == 2)
                local by = {{}}
                for _, c in ipairs(calls) do by[c.report.incident] = c.report end
                assert(by["wolf-west"].subject.x == -50 and by["wolf-west"].origin == WEST)
                assert(by["wolf-east"].subject.x == 50 and by["wolf-east"].origin == EAST)"#
            ),
        )?;
        let count = |data: &Table, level, x, owner, expect: usize| {
            rig.run(
                data,
                level,
                x,
                owner,
                &format!("assert(#mob:signals('danger') == {expect})"),
            )
        };
        // Loss of contact: out of range means nothing is delivered; no group
        // membership is lost and nothing is remembered by the engine.
        count(&rover, a, 35., "demo", 1)?; // only the east caller is within 30
        count(&rover, a, 100., "demo", 0)?;
        // Isolation by level and by mod.
        count(&rover, b, 0., "demo", 0)?;
        count(&rover, a, 0., "other", 0)?;
        // Departure: leaving the herd stops delivery; a departed animal cannot
        // address the herd either. Rejoining the same key sees live reports
        // again, a different key does not.
        rig.run(&rover, a, 0., "demo", r#"mob:set_group("herd", nil)"#)?;
        count(&rover, a, 0., "demo", 0)?;
        rig.run(
            &rover,
            a,
            0.,
            "demo",
            r#"assert(not mob:emit_signal("danger", {group="herd", report={
            subject=vector.create(0,0,0), observed=90, incident="late"}}))"#,
        )?;
        rig.run(&rover, a, 0., "demo", r#"mob:set_group("herd", "other")"#)?;
        count(&rover, a, 0., "demo", 0)?;
        rig.run(&rover, a, 0., "demo", join)?;
        count(&rover, a, 0., "demo", 2)?;
        // Past the signal's own duration it is gone for everyone.
        for _ in 0..30 {
            rig.publish(&[a, b]);
        }
        count(&rover, a, 0., "demo", 0)
    }

    #[test]
    fn report_expires_at_delivery_and_ledger_is_bounded() -> Result<()> {
        let rig = Rig::new();
        let a = level(DimensionKey::OVERWORLD);
        rig.time(600);
        let (sender, receiver) = (rig.animal(), rig.animal());
        rig.run(
            &sender,
            a,
            0.,
            "demo",
            r#"assert(mob:emit_signal("water", {duration=200, report={
                subject=vector.create(5,63,5), observed=20, incident="pond"}}))"#,
        )?;
        rig.publish(&[a]);
        let seen = |expect: usize| {
            rig.run(
                &receiver,
                a,
                1.,
                "demo",
                &format!("assert(#mob:signals('water') == {expect})"),
            )
        };
        seen(1)?; // age 580
        rig.time(630); // age 610: the signal is live, the observation is not
        seen(0)?;
        assert_eq!(rig.bridge.lock().unwrap().social.incidents.len(), 1);
        for _ in 0..700 {
            rig.publish(&[a]);
        }
        assert!(rig.bridge.lock().unwrap().social.incidents.is_empty());
        // Several kinds per frame so incidents (live 600 frames) outnumber
        // signals (live 20): the ledger, not the signal queue, must say no.
        let animal = rig.animal();
        rig.time(1000);
        let mut accepted = 0;
        for n in 0..MAX_INCIDENTS + 16 {
            if n % 4 == 0 {
                rig.publish(&[a]);
            }
            let script = format!(
                r#"OK = mob:emit_signal("k{}", {{radius=1, report={{
                    subject=vector.create(0,0,0), observed=1000, incident="p{n}"}}}})"#,
                n % 4
            );
            rig.run(&animal, a, 0., "demo", &script)?;
            accepted += usize::from(rig.lua.globals().get::<bool>("OK")?);
        }
        assert_eq!(accepted, MAX_INCIDENTS);
        assert_eq!(
            rig.bridge.lock().unwrap().social.incidents.len(),
            MAX_INCIDENTS
        );
        Ok(())
    }

    /// Engine and `memory.luau` together: firsthand sighting, relayed rumors,
    /// the hop cap, and the loop back to the origin.
    #[test]
    fn memory_helper_shares_and_relays_reports_end_to_end() -> Result<()> {
        let rig = Rig::new();
        let a = level(DimensionKey::OVERWORLD);
        let memory = rig
            .lua
            .load(include_str!(
                "../../../finality/examples/herding/memory.luau"
            ))
            .eval::<Table>()?;
        rig.lua.globals().set("Memory", memory)?;
        rig.time(100);
        let herd: Vec<(Table, f64)> = (0..5).map(|i| (rig.animal(), i as f64 * 10.)).collect();
        let hear = r#"
            mob:set_group("herd", "h")
            STATES = STATES or {}
            STATES[mob:social_id()] = STATES[mob:social_id()] or Memory.new()
            STATE = STATES[mob:social_id()] -- one memory per animal
            local now = horizon_now
            LAST = nil
            for _, call in ipairs(mob:signals("danger")) do
                local record, is_new, status = Memory.observe_report(
                    STATE, now, call, {dimension = "minecraft:overworld"})
                assert(record and status == "new", tostring(status))
                assert(call.position ~= call.report.subject)
                LAST = record
            end
            if LAST then
                local report, why = Memory.report_for(STATE, now, LAST, {origin = mob:social_id()})
                SHARED = report and mob:emit_signal("danger",
                    {group = "herd", radius = 16, report = report})
                WHY = why
            end
        "#;
        // The origin saw the wolf itself and shares it as its own report.
        rig.run(
            &herd[0].0,
            a,
            0.,
            "demo",
            r#"
            mob:set_group("herd", "h")
            local state = Memory.new()
            local record = Memory.observe(state, 100, {
                sense = "sight", kind = "wolf", tick = 97, danger = true,
                position = vector.create(40, 64, -12), dimension = "minecraft:overworld"})
            assert(record.provenance == "witnessed")
            local report = Memory.report_for(state, 100, Memory.recall(state, 100)[1],
                {origin = mob:social_id()})
            assert(report.hops == 0 and report.observed == 97 and report.origin == mob:social_id())
            assert(mob:emit_signal("danger", {group = "herd", radius = 16, report = report}))
            -- Bare alarms carry no subject, so there is nothing to relay.
            Memory.observe(state, 100, {sense = "report", kind = "alarm", tick = 99,
                position = vector.create(1, 2, 3), source = "x"})
            local bare = Memory.recall(state, 100, {channel = "report"})[1]
            local none, why = Memory.report_for(state, 100, bare, {origin = mob:social_id()})
            assert(none == nil and why == "unattributed")
        "#,
        )?;
        let expect = [("reported", 0), ("rumor", 1), ("rumor", 2), ("rumor", 3)];
        for (i, (provenance, hops)) in expect.iter().enumerate() {
            rig.publish(&[a]);
            rig.lua.globals().set("horizon_now", 100)?;
            let (animal, x) = &herd[i + 1];
            rig.run(animal, a, *x, "demo", hear)?;
            rig.run(
                animal,
                a,
                *x,
                "demo",
                &format!(
                    r#"
                    assert(LAST.provenance == "{provenance}" and LAST.hops == {hops})
                    assert(LAST.tick == 97 and LAST.direct == false)
                    assert(LAST.x == 40 and LAST.z == -12) -- never the caller's position
                    local view = Memory.assess(STATE, 100, {{dimension = "minecraft:overworld"}})
                    assert(view.threat == nil, "a report is not a threat")
                    assert(view.reported.position == vector.create(40, 64, -12))
                    assert(view.reported.hops == {hops} and view.reported.provenance == "{provenance}")
                    -- Each hop is discounted, and the report is capped at three hops.
                    assert(math.abs(LAST.strength - 0.7 ^ {hops}) < 1e-6)
                    assert(SHARED == {}, tostring(WHY)) -- nil: capped, nothing was emitted
                    assert({hops} < 3 or WHY == "hops")"#,
                    if *hops < 3 { "true" } else { "nil" }
                ),
            )?;
        }
        // The loop closes: the origin hears its own report back and ignores it.
        rig.publish(&[a]);
        rig.run(
            &herd[0].0,
            a,
            0.,
            "demo",
            r#"assert(#mob:signals("danger") == 0)"#,
        )
    }

    /// Cost of `signals()` for a 100-animal herd with live alarms, the shape of
    /// the documented populated-goals fixture (no reports, no group churn). Run:
    /// `cargo test --release -p finality-lua --lib signals_cost -- --ignored --nocapture`
    #[test]
    #[ignore = "timing probe"]
    fn signals_cost_with_a_populated_herd() -> Result<()> {
        let rig = Rig::new();
        let a = level(DimensionKey::OVERWORLD);
        rig.time(100);
        let herd: Vec<Table> = (0..100).map(|_| rig.animal()).collect();
        for (i, animal) in herd.iter().enumerate() {
            let script = format!(
                r#"mob:set_group("family", "f{}")
                   if {i} % 5 == 0 then mob:emit_signal("alarm", {{group="family", radius=24, duration=40}}) end"#,
                i % 10
            );
            rig.run(animal, a, i as f64 * 0.3, "demo", &script)?;
        }
        rig.publish(&[a]);
        let mut samples = Vec::new();
        for _ in 0..41 {
            let start = std::time::Instant::now();
            for (i, animal) in herd.iter().enumerate() {
                rig.run(
                    animal,
                    a,
                    i as f64 * 0.3,
                    "demo",
                    r#"for _, call in ipairs(mob:signals("alarm")) do local _ = call.strength end"#,
                )?;
            }
            samples.push(start.elapsed().as_secs_f64() * 1000.);
        }
        samples.sort_by(f64::total_cmp);
        println!(
            "SIGNALS_COST 100 callbacks: median {:.3} ms, p95 {:.3} ms",
            samples[20], samples[38]
        );
        Ok(())
    }
}
