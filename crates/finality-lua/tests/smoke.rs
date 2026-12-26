use finality_lua::{
    CommandSpec, EntityAiState, LuauRuntime, ScriptPackage, WorldView, has_line_of_sight,
    load_bundle, raycast_blocks,
};
use finality_lua::state::{lua_table_to_state, state_to_lua_table};
use mlua::{Function, Table, Value};
use mod_api::{CommandArgument, CommandArgumentValue, CommandInvocation, DimensionKey};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use tempfile::tempdir;

struct TestWorld {
    blocks: HashMap<(i32, i32, i32), String>,
}

#[test]
fn herd_example_respects_bonds_alarm_expiry_and_return_distance() {
    let dir = tempdir().unwrap();
    write_script(
        dir.path(),
        "scripts/herd.luau",
        include_str!("../../../finality/examples/herding/herd.luau"),
    );
    write_script(
        dir.path(),
        "scripts/init.luau",
        r#"
local herd = require("@social/herd")
local profile = {spacing=2, rejoin=3, leash=9, alertTicks=10, memoryTicks=30}
local state = {}
local function at(x) return vector.create(x,0,0) end
local parent = {position=at(12), bond=4, heading=at(1)}
local neighbor = {position=at(2), bond=1}
local obs = {peers={parent,neighbor}, interest=at(-6)}
local function decide(t, x) return herd.decide(state,t,at(x),obs,profile) end
local mode, prefs = decide(0,0)
assert(mode == "regroup" and prefs.toward == at(10))
assert(decide(1,5) == "regroup") -- inside leash, still returning
assert(decide(2,8) == "stray")
obs.interest = nil
assert(decide(3,8) == "follow")
assert(decide(4,11) == "space")
parent.alarm = {tick=5}
assert(decide(5,8) == "watch")
assert(decide(6,5) == "regroup")
obs.threat = at(20)
local action, escape = decide(7,8)
assert(action == "flee" and escape.away == at(20))
obs.threat = nil
assert(decide(16,8) == "watch")
assert(decide(17,8) == "follow")
obs.peers = {}
assert(decide(18,0) == "regroup")
assert(decide(47,0) == "graze" and state.lastCenter == nil)
obs.peers = {{position=at(16), bond=0, alarm={tick=48}}}
assert(decide(48,0) == "graze")
horizon.log("herd ok")
"#,
    );
    let rt = LuauRuntime::new(vec![ScriptPackage {
        mod_id: "social".into(),
        path: dir.path().to_owned(),
    }])
    .unwrap();
    assert_eq!(rt.bridge().lock().unwrap().logs, ["herd ok"]);
}

#[test]
fn stimulus_memory_dedupes_habituates_and_round_trips() {
    let dir = tempdir().unwrap();
    write_script(
        dir.path(),
        "scripts/herd.luau",
        include_str!("../../../finality/examples/herding/herd.luau"),
    );
    write_script(
        dir.path(),
        "scripts/memory.luau",
        include_str!("../../../finality/examples/herding/memory.luau"),
    );
    write_script(
        dir.path(),
        "scripts/init.luau",
        r#"
local Memory = require("@social/memory")
local Herd = require("@social/herd")
local DIM = "minecraft:overworld"
local function at(x, y, z) return vector.create(x, y or 64, z or 0) end
local function close(a, b) return math.abs(a - b) < 1e-6 end

local state = Memory.new({
    capacity = 8, halfLife = 40, expireBelow = 0.05,
    recoveryTicks = 80, habituationStep = 0.25,
})
local step = {
    sense = "hearing", kind = "minecraft:step", tick = 10,
    position = at(5), dimension = DIM, strength = 0.8,
    source = "must-not-be-used",
}
local record, is_new, status = Memory.observe(state, 10, step)
assert(is_new and status == "new" and record.channel == "disturbance")
assert(record.source == nil and record.direct)
local recalled = Memory.recall(state, 10, {dimension = DIM})
assert(#recalled == 1 and close(recalled[1].confidence, 0.8))
assert(recalled[1].position == at(5))
local assessment = Memory.assess(state, 10, {dimension = DIM})
assert(assessment.interest == at(5))
assert(assessment.alert.tick == 10 and assessment.threat == nil)

-- Re-reading the same ten-tick event must not refresh or re-expose it.
local _, _, repeat_status = Memory.observe(state, 20, step)
assert(repeat_status == "duplicate")
assert(#state.records == 1)
assert(state.records[1].tick == 10 and state.records[1].exposures == 1)
assert(Memory.recall(state, 20, {dimension = DIM})[1].confidence < 0.8)

-- A new occurrence at the same key is a real incident and habituates.
local second = {}
for key, value in pairs(step) do second[key] = value end
second.tick = 30
local _, _, incident_status = Memory.observe(state, 30, second)
assert(incident_status == "incident")
assert(state.records[1].tick == 30)
assert(state.records[1].exposures == 2)
assert(close(state.records[1].novelty, 0.75))
local _, _, stale_status = Memory.observe(state, 40, step) -- older snapshot
assert(stale_status == "stale")
assert(state.records[1].tick == 30 and state.records[1].exposures == 2)
assert(close(state.records[1].novelty, 0.75))

-- Same-tick sounds at one coarse key coalesce; distant incidents stay separate.
local same_tick = Memory.new()
local a = {
    sense = "hearing", kind = "minecraft:step", tick = 5,
    position = at(1), dimension = DIM, strength = 0.4,
}
local b = {}
for key, value in pairs(a) do b[key] = value end
b.strength = 0.6
Memory.observe(same_tick, 5, a)
local _, _, same_tick_status = Memory.observe(same_tick, 5, b)
assert(same_tick_status == "duplicate")
assert(#same_tick.records == 1 and same_tick.records[1].exposures == 1)
assert(same_tick.records[1].strength == 0.6)
local far = {}
for key, value in pairs(a) do far[key] = value end
far.position = at(100)
Memory.observe(same_tick, 5, far)
assert(#same_tick.records == 2)

-- Quiet restores novelty; pain and confirmed danger override habituation.
local habit = Memory.new({
    halfLife = 1000, expireBelow = 0.001,
    recoveryTicks = 80, habituationStep = 0.25,
})
local function noise(tick)
    return {
        sense = "hearing", kind = "minecraft:step", tick = tick,
        position = at(8), dimension = DIM, strength = 1,
    }
end
Memory.observe(habit, 0, noise(0))
Memory.observe(habit, 10, noise(10))
local first = habit.records[1].novelty
Memory.observe(habit, 20, noise(20))
local repeated = habit.records[1].novelty
assert(repeated < first)
Memory.observe(habit, 200, noise(200))
assert(habit.records[1].novelty > repeated)
local pain = {
    sense = "pain", kind = "hurt", tick = 210,
    position = at(8), dimension = DIM, strength = 1,
}
Memory.observe(habit, 210, pain)
local pain_assessment = Memory.assess(habit, 210, {dimension = DIM})
assert(pain_assessment.threat == at(8) and pain_assessment.threat_tick == 210)
assert(pain_assessment.threat_record.novelty == 1)

-- Reports are secondhand and never become a threat position.
local social = Memory.new()
Memory.observe(social, 12, {
    sense = "sight", kind = "minecraft:wolf", tick = 12,
    position = at(3, 64, 4), dimension = DIM, strength = 1,
    source = "wolf-social-id", danger = true,
})
Memory.observe(social, 14, {
    sense = "report", kind = "alarm", tick = 14,
    position = at(9, 64, 9), dimension = DIM, strength = 0.8,
    source = "herd-social-id",
})
local social_assessment = Memory.assess(social, 20, {dimension = DIM})
assert(social_assessment.threat == at(3, 64, 4))
assert(social_assessment.threat_tick == 12)
local reports = Memory.recall(social, 20, {channel = "report"})
assert(#reports == 1 and not reports[1].direct)
assert(reports[1].source == "herd-social-id")
assert(Memory.assess(social, 20, {dimension = "minecraft:the_nether"}).threat == nil)

-- Capacity and lazy expiry are bounded.
local capped = Memory.new({capacity = 3, expireBelow = 0})
for index = 1, 6 do
    Memory.observe(capped, index, {
        sense = "hearing", kind = "minecraft:step", tick = index,
        position = at(index * 10), dimension = DIM, strength = index / 10,
    })
end
assert(#capped.records == 3)
for _, entry in ipairs(capped.records) do assert(entry.tick >= 4) end
local expiring = Memory.new({halfLife = 40, expireBelow = 0.1})
local old = {
    sense = "hearing", kind = "minecraft:step", tick = 0,
    position = at(2), dimension = DIM, strength = 1,
}
Memory.observe(expiring, 0, old)
Memory.observe(expiring, 200, old)
assert(#expiring.records == 0)
Memory.observe(expiring, 200, old)
assert(#expiring.records == 0) -- the stale snapshot cannot resurrect it

-- Feed original observation ticks into the herd helper. Re-reading the same
-- assessment does not extend the alert; a new danger can interrupt grazing.
local herd_state = {}
local profile = {spacing = 2, rejoin = 3, leash = 9, alertTicks = 10, memoryTicks = 30}
local input = {peers = {}, alert = {tick = 10}, interest = at(5)}
assert(Herd.decide(herd_state, 10, at(0), input, profile) == "watch")
input.interest = nil
assert(Herd.decide(herd_state, 19, at(0), input, profile) == "watch")
input.alert = nil
assert(Herd.decide(herd_state, 20, at(0), input, profile) == "graze")
local flee_state = {}
local threat = {position = at(20), tick = 5}
assert(Herd.decide(flee_state, 4, at(0), {peers = {}}, profile) == "graze")
local mode, escape = Herd.decide(flee_state, 5, at(0),
    {peers = {}, threat = threat}, profile)
assert(mode == "flee" and escape.away == at(20) and flee_state.alertUntil == 15)
Herd.decide(flee_state, 14, at(0), {peers = {}, threat = threat}, profile)
assert(flee_state.alertUntil == 15)

local fake_area = {cover = function()
    return {
        {position = at(4), cost = 3, cover = true},
        {position = at(1), cost = 0.5, cover = false, visible = false, unknown = true},
        {position = at(2), cost = 1, cover = false, visible = true},
        {position = at(3), cost = 2, cover = true},
    }
end}
local cover_target, cover_evidence = Herd.cover_target(fake_area)
assert(cover_target == at(3) and cover_evidence.cost == 2)
assert(Herd.cover_target(nil) == nil)
assert(Herd.cover_target({cover = function() return {} end}) == nil)
horizon.log("memory ok")
"#,
    );
    let rt = LuauRuntime::new(vec![ScriptPackage {
        mod_id: "social".into(),
        path: dir.path().to_owned(),
    }])
    .unwrap();
    assert_eq!(rt.bridge().lock().unwrap().logs, ["memory ok"]);

    // The state stored in mob.data must survive the real NBT codec. Vectors are
    // reconstructed by recall(), not saved inside the memory records.
    let make = rt
        .lua()
        .load(
            r#"
local Memory = require("@social/memory")
return function()
    local state = Memory.new()
    Memory.observe(state, 12, {
        sense = "sight", kind = "minecraft:wolf", tick = 12,
        position = vector.create(3, 64, 4), dimension = "minecraft:overworld",
        strength = 1, source = "wolf-social-id", danger = true,
    })
    Memory.observe(state, 14, {
        sense = "report", kind = "alarm", tick = 14,
        position = vector.create(9, 64, 9), dimension = "minecraft:overworld",
        strength = 0.8, source = "herd-social-id",
    })
    return state
end
"#,
        )
        .eval::<Function>()
        .unwrap();
    let state = make.call::<Table>(()).unwrap();
    let saved = lua_table_to_state(&state).unwrap().encode_nbt().unwrap();
    let restored = EntityAiState::decode_nbt(&saved).unwrap();
    let loaded = state_to_lua_table(rt.lua(), &restored).unwrap();
    let verify = rt
        .lua()
        .load(
            r#"
local Memory = require("@social/memory")
return function(state)
    assert(type(state.records[1].x) == "number")
    assert(state.records[1].position == nil)
    local records = Memory.recall(state, 20, {dimension = "minecraft:overworld"})
    assert(#records == 2)
    for _, record in ipairs(records) do
        assert(type(record.x) == "number" and type(record.position) == "vector")
    end
    local assessment = Memory.assess(state, 20, {dimension = "minecraft:overworld"})
    assert(assessment.threat == vector.create(3, 64, 4))
    assert(assessment.threat_tick == 12)
    return true
end
"#,
        )
        .eval::<Function>()
        .unwrap();
    assert!(verify.call::<bool>(loaded).unwrap());
}

#[test]
fn collective_reports_stay_distinct_expire_and_survive_reload() {
    let dir = tempdir().unwrap();
    write_script(
        dir.path(),
        "scripts/memory.luau",
        include_str!("../../../finality/examples/herding/memory.luau"),
    );
    write_script(dir.path(), "scripts/init.luau", "");
    let rt = LuauRuntime::new(vec![ScriptPackage {
        mod_id: "social".into(),
        path: dir.path().to_owned(),
    }])
    .unwrap();
    let prelude = r#"
local Memory = require("@social/memory")
local DIM = {dimension = "minecraft:overworld"}
-- Shaped exactly like an entry of mob:signals(); `position` is the CALLER.
local function call(origin, incident, x, hops, confidence, observed, strength)
    return {
        kind = "danger", source = "relayer", position = vector.create(0, 64, 0),
        tick = 99, distance = 3, strength = strength or 0.5,
        report = {
            subject = vector.create(x, 64, 0), observed = observed or 95,
            age = 0, origin = origin, incident = incident,
            confidence = confidence, hops = hops, relayed = hops > 0,
        },
    }
end
"#;
    let make = rt
        .lua()
        .load(format!(
            r#"{prelude}
return function()
    local state = Memory.new()
    -- Own firsthand evidence, kept apart from what the herd says.
    Memory.observe(state, 100, {{sense = "sight", kind = "danger", tick = 98,
        position = vector.create(3, 64, 4), dimension = DIM.dimension, danger = true}})
    local east = call("east-id", "wolf-east", 50, 0, 0.9)
    local west = call("west-id", "wolf-west", -50, 2, 0.8, 96)
    local r1, new1, s1 = Memory.observe_report(state, 100, east, DIM)
    local r2, new2, s2 = Memory.observe_report(state, 100, west, DIM)
    assert(new1 and s1 == "new" and new2 and s2 == "new")
    assert(r1.x == 50 and r1.z == 0, "subject, not the caller")
    assert(r1.provenance == "reported" and r1.hops == 0 and not r1.direct)
    assert(r2.provenance == "rumor" and r2.hops == 2 and r2.origin == "west-id")
    assert(math.abs(r1.strength - 0.9) < 1e-9 and math.abs(r2.strength - 0.8 * 0.49) < 1e-9)
    assert(r1.tick == 95 and r2.tick == 96, "ages from the original observation")

    -- Conflicting reports remain two records with their own provenance.
    local clash = Memory.conflicts(state, 100, {{kind = "danger", dimension = DIM.dimension}})
    assert(#clash == 1 and math.abs(clash[1].distance - 100) < 1e-4)
    assert(clash[1].a.incident ~= clash[1].b.incident)
    assert(#Memory.recall(state, 100, {{channel = "report"}}) == 2)
    local view = Memory.assess(state, 100, DIM)
    assert(view.threat == vector.create(3, 64, 4), "only firsthand evidence is a threat")
    assert(view.reported.provenance == "reported" and view.reported.position == vector.create(50, 64, 0))

    -- Hearing the same incident again, even via a shorter path or a loop, never
    -- refreshes the original tick or the strength; it only improves provenance.
    local again = Memory.observe_report(state, 130, call("west-id", "wolf-west", -50, 2, 0.8, 96), DIM)
    local _, was_new, status = Memory.observe_report(state, 130,
        call("west-id", "wolf-west", -50, 1, 0.8, 96), DIM)
    assert(not was_new and status == "duplicate" and again.tick == 96)
    assert(r2.hops == 1 and r2.provenance == "rumor" and r2.tick == 96)
    assert(Memory.observe_report(state, 130, call("west-id", "wolf-west", -50, 0, 0.8, 96), DIM).provenance == "reported")
    -- A copy that is further along (a loop) changes nothing at all.
    local _, _, loop = Memory.observe_report(state, 140, call("west-id", "wolf-west", -50, 3, 0.8, 96), DIM)
    assert(loop == "duplicate" and r2.hops == 0 and r2.tick == 96)
    assert(#state.records == 3 and math.abs(r2.strength - 0.8) < 1e-9)

    -- Bad reports are refused and leave the memory alone.
    for _, bad in ipairs({{
        call("a", "i", 1, 4, 0.9), -- beyond the hop cap
        call("a", "i", 1, 0, 0), -- no confidence
        call("a", "i", 1, 0, 0.9, 101), -- observed in the future
        call("a", "i", 1, 0, 0.9, -600), -- observed too long ago
        {{kind = "danger", position = vector.create(1, 2, 3), strength = 1}}, -- no report
    }}) do
        local record, _, why = Memory.observe_report(state, 100, bad, DIM)
        assert(record == nil and why == "invalid")
    end
    local _, _, faint = Memory.observe_report(state, 100, call("a", "i", 1, 0, 0.9, 95, 0.05), DIM)
    assert(faint == "faint" and #state.records == 3)

    -- Sharing: relay is one hop further with the origin's claim unchanged.
    local rec = Memory.recall(state, 100, {{channel = "report", source = "east-id"}})[1]
    local out = Memory.report_for(state, 100, rec, {{origin = "me"}})
    assert(out.hops == 1 and out.origin == "east-id" and out.incident == "wolf-east")
    assert(out.observed == 95 and out.confidence == 0.9 and out.subject == vector.create(50, 64, 0))
    local _, why = Memory.report_for(state, 100, rec, {{origin = "east-id"}})
    assert(why == "own")
    local mine = Memory.recall(state, 100, {{direct = true}})[1]
    local own = Memory.report_for(state, 100, mine, {{origin = "me"}})
    assert(own.hops == 0 and own.origin == "me" and own.observed == 98 and #own.incident <= 96)
    local capped = Memory.recall(state, 100, {{source = "west-id"}})[1]
    capped.hops = 3
    assert(select(2, Memory.report_for(state, 100, capped, {{origin = "me"}})) == "hops")
    assert(select(2, Memory.report_for(state, 800, mine, {{origin = "me"}})) == "old")
    assert(select(2, Memory.report_for(state, 10, mine, {{origin = "me"}})) == "future")
    assert(select(2, Memory.report_for(state, 100, rec, {{origin = "me", min_confidence = 0.95}})) == "faded")
    return state
end
"#
        ))
        .set_name("=make_state")
        .eval::<Function>()
        .unwrap();
    let state = make.call::<Table>(()).unwrap();

    // Reload: only what the animal itself remembers is saved; signals are not.
    let saved = lua_table_to_state(&state).unwrap().encode_nbt().unwrap();
    let restored = EntityAiState::decode_nbt(&saved).unwrap();
    let loaded = state_to_lua_table(rt.lua(), &restored).unwrap();
    let verify = rt
        .lua()
        .load(format!(
            r#"{prelude}
return function(state)
    local reports = Memory.recall(state, 100, {{channel = "report"}})
    assert(#reports == 2)
    for _, r in ipairs(reports) do
        assert(type(r.origin) == "string" and type(r.incident) == "string")
        assert(type(r.hops) == "number" and type(r.reported) == "number")
        assert(r.position.x == 50 or r.position.x == -50)
    end
    local east = Memory.recall(state, 100, {{source = "east-id"}})[1]
    assert(east.provenance == "reported" and east.tick == 95)
    -- Re-delivery after the reload is still a duplicate, not fresh news.
    local _, was_new, status = Memory.observe_report(state, 140,
        call("east-id", "wolf-east", 50, 0, 0.9), DIM)
    assert(not was_new and status == "duplicate")
    assert(Memory.recall(state, 140, {{source = "east-id"}})[1].tick == 95)
    -- Leaving the herd keeps what the animal saw; the herd's word is forgotten.
    assert(Memory.forget(state, {{channel = "report"}}) == 2)
    local left = Memory.recall(state, 140)
    assert(#left == 1 and left[1].direct and left[1].provenance == "witnessed")
    -- Rejoining delivers new reports, never the forgotten ones' old confidence.
    local back, was_back = Memory.observe_report(state, 150,
        call("east-id", "wolf-east", 50, 0, 0.9), DIM)
    assert(was_back and back.tick == 95 and back.provenance == "reported")
    -- Everything fades below the floor and goes: no permanent knowledge.
    assert(#Memory.recall(state, 400) == 0 and #state.records == 0)
    return true
end
"#
        ))
        .set_name("=verify_state")
        .eval::<Function>()
        .unwrap();
    assert!(verify.call::<bool>(loaded).unwrap());
}

impl WorldView for TestWorld {
    fn block_id(&self, x: i32, y: i32, z: i32) -> Option<String> {
        self.blocks.get(&(x, y, z)).cloned()
    }
    fn surface_height(&self, x: i32, z: i32) -> Option<i32> {
        self.blocks
            .keys()
            .filter(|&&(bx, _, bz)| bx == x && bz == z)
            .map(|&(_, by, _)| by)
            .max()
    }
    fn players(&self) -> Vec<finality_lua::PlayerSnapshot> {
        Vec::new()
    }
}

fn write_script(root: &std::path::Path, rel: &str, content: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

#[test]
fn sandbox_hides_loadstring_and_shares_package_loaded_and_uses_native_vectors() {
    let dir = tempdir().unwrap();
    let mod_dir = dir.path().join("demo_mod");
    write_script(
        &mod_dir,
        "scripts/shared.luau",
        r#"
return { counter = 0 }
"#,
    );
    write_script(
        &mod_dir,
        "scripts/helper.luau",
        r#"
local shared = require("@demo_mod/shared")
shared.counter += 1
return {
    bump = function()
        shared.counter += 1
        return shared.counter
    end
}
"#,
    );
    write_script(
        &mod_dir,
        "scripts/init.luau",
        r#"
assert(loadstring == nil, "loadstring must be removed by sandbox")
local shared = require("@demo_mod/shared")
local helper = require("@demo_mod/helper")
assert(shared.counter == 1, "shared module must run once and stay cached")
assert(helper.bump() == 2, "package.loaded must share tables across modules")

-- Native Luau vector math
local a = vector.create(1, 2, 3)
local b = vector.create(4, 5, 6)
local c = a + b
assert(c.x == 5 and c.y == 7 and c.z == 9, "native Luau vector math works")

local modkit = require("@modkit")
local M = modkit.mod("demo_mod")
local E = M:entity("minecraft:zombie")
E:goals({
    {
        3,
        modkit.Goal({
            name = "sense_goal",
            flags = { "move", "look" },
            can_use = function(self, mob)
                return self:every("check", 5)
            end,
        }),
    },
})
M:command("demo ping <who:word> [count:number]", 0, function(player, args)
    horizon.feedback("pong:" .. tostring(args.who) .. ":" .. tostring(args.count))
end)
horizon.log("loaded_ok:" .. tostring(c.x))
"#,
    );

    let rt = LuauRuntime::new(vec![ScriptPackage {
        mod_id: "demo_mod".to_owned(),
        path: mod_dir,
    }])
    .expect("Luau runtime should initialize cleanly");

    assert_eq!(rt.entity_kinds(), vec!["minecraft:zombie"]);
    assert_eq!(rt.command_specs().len(), 1);
    assert_eq!(
        rt.bridge().lock().unwrap().logs,
        vec!["loaded_ok:5".to_owned()]
    );
    // Confirm native Luau vector values round-trip cleanly from Lua into Rust state.
    let vec_val = rt
        .lua()
        .load("return vector.create(3, 4, 5)")
        .eval::<Value>()
        .unwrap();
    let json = finality_lua::state::lua_value_to_json(&vec_val).unwrap();
    assert_eq!(json["x"], 3.0);
    assert_eq!(json["y"], 4.0);
    assert_eq!(json["z"], 5.0);
}

#[test]
fn loads_scripts_from_hmod_zip_archive() {
    let dir = tempdir().unwrap();
    let zip_path = dir.path().join("packed_mod.hmod");
    {
        let file = fs::File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("scripts/init.luau", opts).unwrap();
        zip.write_all(br#"horizon.log("from_zip")"#).unwrap();
        zip.finish().unwrap();
    }

    let bundle = load_bundle(&[ScriptPackage {
        mod_id: "packed_mod".to_owned(),
        path: zip_path.clone(),
    }]);
    assert!(bundle.modules.values().any(|s| s.module_name == "init"));

    let rt = LuauRuntime::new(vec![ScriptPackage {
        mod_id: "packed_mod".to_owned(),
        path: zip_path,
    }])
    .unwrap();
    assert_eq!(
        rt.bridge().lock().unwrap().logs,
        vec!["from_zip".to_owned()]
    );
}

#[test]
fn hot_reload_updates_script_and_preserves_entity_state() {
    let dir = tempdir().unwrap();
    let mod_dir = dir.path().join("hot_mod");
    write_script(&mod_dir, "scripts/init.luau", r#"horizon.log("v1")"#);

    let mut rt = LuauRuntime::new(vec![ScriptPackage {
        mod_id: "hot_mod".to_owned(),
        path: mod_dir.clone(),
    }])
    .unwrap();
    assert_eq!(rt.generation(), 0);

    // Seed saved entity state.
    let mut map = serde_json::Map::new();
    map.insert("fear".to_owned(), serde_json::json!(42));
    rt.bridge()
        .lock()
        .unwrap()
        .entity_states
        .insert(7, EntityAiState::from_map(map));

    assert!(rt.reload_if_changed().unwrap().reloaded.is_empty());

    write_script(&mod_dir, "scripts/init.luau", r#"horizon.log("v2")"#);
    assert_eq!(rt.reload_if_changed().unwrap().reloaded, ["hot_mod"]);
    assert_eq!(rt.generation(), 1);
    assert_eq!(
        rt.bridge().lock().unwrap().logs,
        vec!["v1".to_owned(), "v2".to_owned()]
    );
    // Saved entity state must survive hot-reload.
    let persisted = rt
        .bridge()
        .lock()
        .unwrap()
        .entity_states
        .get(&7)
        .unwrap()
        .to_map();
    assert_eq!(persisted["fear"], 42);
}

#[test]
fn entity_ai_state_round_trips_native_nested_nbt() {
    let mut inner = serde_json::Map::new();
    inner.insert("avoidance".to_owned(), serde_json::json!(0.75));
    inner.insert("alert".to_owned(), serde_json::json!(true));
    inner.insert("last_seen_tick".to_owned(), serde_json::json!(123456));
    inner.insert("tags".to_owned(), serde_json::json!(["loud", "fast"]));

    let mut root = serde_json::Map::new();
    root.insert("psychology".to_owned(), serde_json::Value::Object(inner));

    let state = EntityAiState::from_map(root);
    let nbt = state.encode_nbt().unwrap();
    let decoded = EntityAiState::decode_nbt(&nbt).unwrap();
    let out = decoded.to_map();

    assert_eq!(out["psychology"]["avoidance"], 0.75);
    assert_eq!(out["psychology"]["alert"], true);
    assert_eq!(out["psychology"]["last_seen_tick"], 123456);
    assert_eq!(out["psychology"]["tags"], serde_json::json!(["loud", "fast"]));
}

#[test]
fn scheduler_after_and_error_isolation_and_command_dispatch() {
    let dir = tempdir().unwrap();
    let mod_dir = dir.path().join("sched_mod");
    write_script(
        &mod_dir,
        "scripts/init.luau",
        r#"
local modkit = require("@modkit")
local M = modkit.mod("sched_mod")

horizon.after(3, function()
    horizon.log("fired_at_" .. tostring(horizon.game_time()))
    modkit.tell("Steve", "hi!")
end)

horizon.after(1, function()
    error("boom_isolated")
end)

M:command("sched greet <name:word> [n:number]", 0, function(_player, args)
    horizon.feedback("hello " .. args.name .. " #" .. tostring(args.n))
end)
"#,
    );

    let rt = LuauRuntime::new(vec![ScriptPackage {
        mod_id: "sched_mod".to_owned(),
        path: mod_dir,
    }])
    .unwrap();

    // Tick 1: failing callback is isolated and must not panic or abort later timers.
    let _ = rt.tick_scheduler(Some(1));
    assert!(
        rt.bridge()
            .lock()
            .unwrap()
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("boom_isolated"))
    );

    // Tick 2: nothing due yet.
    assert!(rt.tick_scheduler(Some(2)).is_empty());

    // Tick 3: timer fires and queues Tell action.
    let actions = rt.tick_scheduler(Some(3));
    assert_eq!(actions.len(), 1);
    assert_eq!(
        rt.bridge().lock().unwrap().logs,
        vec!["fired_at_3".to_owned()]
    );

    // Command dispatch.
    let spec = CommandSpec::parse("sched_mod", "sched greet <name:word> [n:number]", 0).unwrap();
    assert_eq!(spec.literals, vec!["sched", "greet"]);
    let mut inv = CommandInvocation::new(
        vec!["sched".to_owned(), "greet".to_owned()],
        vec![
            CommandArgument::new("name".to_owned(), CommandArgumentValue::String("Alex".into())),
            CommandArgument::new("n".to_owned(), CommandArgumentValue::Number(7.0)),
        ],
        DimensionKey::OVERWORLD,
        [0.0, 64.0, 0.0],
    );
    let _ = &mut inv;
    let (matched, feedback, _) = rt.dispatch_command(&inv, 4, None);
    assert!(matched);
    assert_eq!(feedback, vec!["hello Alex #7".to_owned()]);
}

#[test]
fn native_raycast_blocks_and_line_of_sight_and_world_reads() {
    let mut blocks = HashMap::new();
    blocks.insert((5, 64, 0), "minecraft:stone".to_owned());
    blocks.insert((5, 65, 0), "minecraft:stone".to_owned());
    blocks.insert((2, 70, 2), "minecraft:glass".to_owned());

    let world = TestWorld { blocks };
    assert_eq!(
        world.block_id(5, 64, 0).as_deref(),
        Some("minecraft:stone")
    );
    assert_eq!(world.surface_height(5, 0), Some(65));

    // Blocked by stone wall at x = 5.
    let hit = raycast_blocks([0.5, 64.5, 0.5], [10.5, 64.5, 0.5], |x, y, z| {
        world.is_opaque(x, y, z)
    })
    .expect("should hit stone wall");
    assert_eq!(hit.block, [5, 64, 0]);
    assert_eq!(hit.normal, [-1, 0, 0]);
    assert!(!has_line_of_sight(
        [0.5, 64.5, 0.5],
        [10.5, 64.5, 0.5],
        |x, y, z| world.is_opaque(x, y, z),
    ));

    // Clear ray through glass.
    assert!(has_line_of_sight(
        [0.5, 70.5, 0.5],
        [5.5, 70.5, 5.5],
        |x, y, z| world.is_opaque(x, y, z),
    ));
}

#[test]
fn snapshot_world_view_exposes_players_and_los_to_luau() {
    let dir = tempdir().unwrap();
    let mod_dir = dir.path().join("sense_mod");
    write_script(
        &mod_dir,
        "scripts/init.luau",
        r#"
local modkit = require("@modkit")
local M = modkit.mod("sense_mod")
M:command("sense check", 0, function(_player, _args)
    local players = horizon.players()
    assert(#players == 1, "expected 1 online player")
    local p = players[1]
    assert(p.name == "Alex", "player name mismatch")
    assert(p.position.x == 1 and p.position.y == 64 and p.position.z == 1, "expected Luau vector pos")
    assert(p.x == 1 and p.y == 64 and p.z == 1, "expected x, y and z on the player")
    assert(p.held.item == "minecraft:stick" and p.effects[1] == "minecraft:speed" and #p.armor == 0)
    p.held.item = "changed"
    p.effects[1] = "changed"
    local fresh = horizon.players()[1]
    assert(fresh.held.item == "minecraft:stick" and fresh.effects[1] == "minecraft:speed")
    local blocked = not horizon.has_line_of_sight(p.position, vector.create(10, 64, 1))
    local clear = horizon.has_line_of_sight(p.position, vector.create(1, 64, 10))
    horizon.feedback(tostring(blocked) .. ":" .. tostring(clear) .. ":" .. tostring(horizon.surface_height(5, 1)))
end)
"#,
    );

    let rt = LuauRuntime::new(vec![ScriptPackage {
        mod_id: "sense_mod".to_owned(),
        path: mod_dir,
    }])
    .unwrap();

    let mut snap = finality_lua::SnapshotWorldView::default();
    snap.players.push(finality_lua::PlayerSnapshot {
        entity_id: 99,
        name: "Alex".to_owned(),
        uuid: "00000000-0000-0000-0000-000000000099".to_owned(),
        position: [1.0, 64.0, 1.0],
        yaw: 0.0,
        pitch: 0.0,
        dimension: "minecraft:overworld".to_owned(),
        game_mode: 0,
        held_item: Some("minecraft:stick".to_owned()),
        effects: vec!["minecraft:speed".to_owned()],
        armor: vec![],
    });
    snap.blocks.insert((5, 64, 1), "minecraft:stone".to_owned());
    snap.surfaces.insert((5, 1), 65);
    rt.bridge().lock().unwrap().call_context.world = Box::new(snap);

    let inv = CommandInvocation::new(
        vec!["sense".to_owned(), "check".to_owned()],
        vec![],
        DimensionKey::OVERWORLD,
        [0.0, 64.0, 0.0],
    );
    let (matched, feedback, _) = rt.dispatch_command(&inv, 4, None);
    assert!(matched);
    assert_eq!(feedback, vec!["true:true:65".to_owned()]);
}

/// Usages may share their words. The game lets a player through who may use one of them; the handler of that one must
/// run, never a neighbour's meant for operators.
#[test]
fn a_command_runs_the_usage_that_was_typed() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("scripts")).unwrap();
    let script = r#"
        local kit = require("@modkit")
        local mod = kit.mod("homes")
        mod:command("home set <name:word> <who:word>", 2, function(_, args) horizon.feedback(`op {args.name} {args.who}`) end)
        mod:command("home set <name:word> [note:word]", 0, function(_, args) horizon.feedback(`own {args.name} {args.note}`) end)
        mod:command("home wipe <name:word>", 3, function() horizon.feedback("wiped") end)
    "#;
    fs::write(dir.path().join("scripts/init.luau"), script).unwrap();
    let package = ScriptPackage { mod_id: "homes".into(), path: dir.path().to_owned() };
    let rt = LuauRuntime::new(vec![package]).unwrap();
    let run = |words: [&str; 2], args: &[(&str, &str)], permission: u8| {
        let args = args.iter().map(|(name, value)| {
            CommandArgument::new((*name).to_owned(), CommandArgumentValue::String((*value).to_owned()))
        });
        let literals = words.map(str::to_owned).to_vec();
        let typed = CommandInvocation::new(literals, args.collect(), DimensionKey::OVERWORLD, [0.0; 3]);
        rt.dispatch_command(&typed, permission, None).1
    };
    let set = ["home", "set"];
    assert_eq!(run(set, &[("name", "den")], 0), ["own den nil"]);
    assert_eq!(run(set, &[("name", "den")], 4), ["own den nil"]);
    assert_eq!(run(set, &[("name", "den"), ("note", "n")], 0), ["own den n"]);
    assert_eq!(run(set, &[("name", "den"), ("who", "ann")], 2), ["op den ann"]);
    assert!(run(set, &[("name", "den"), ("who", "ann")], 1).is_empty());
    assert!(run(["home", "wipe"], &[("name", "den")], 2).is_empty());
    assert_eq!(run(["home", "wipe"], &[("name", "den")], 3), ["wiped"]);
}

fn runtime_of(mods: &[(&str, &[(&str, &[u8])])]) -> (tempfile::TempDir, LuauRuntime) {
    let dir = tempfile::tempdir().unwrap();
    let packages = mods.iter().map(|(mod_id, scripts)| {
        for (name, source) in *scripts {
            let path = dir.path().join(mod_id).join("scripts").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, source).unwrap();
        }
        ScriptPackage { mod_id: (*mod_id).into(), path: dir.path().join(mod_id) }
    });
    let rt = LuauRuntime::new(packages.collect()).unwrap();
    (dir, rt)
}

fn logs(rt: &LuauRuntime) -> Vec<String> {
    std::mem::take(&mut rt.bridge().lock().unwrap().logs)
}

#[test]
fn a_script_that_cannot_be_read_stops_only_what_needs_it() {
    let latin1: &[u8] = b"-- caf\xe9\nreturn 1";
    let (_dir, rt) = runtime_of(&[
        ("bad", &[("init.luau", latin1)]),
        ("half", &[("init.luau", b"horizon.log('half runs') horizon.log(tostring(pcall(require, 'old')))"), ("old.lua", latin1)]),
        ("good", &[("init.luau", b"horizon.log('good runs')")]),
    ]);
    let b = rt.bridge().lock().unwrap();
    assert_eq!(b.logs, ["half runs", "false", "good runs"]);
    assert_eq!(b.failed.keys().collect::<Vec<_>>(), ["bad"]);
    assert!(b.failed["bad"].contains("scripts/init.luau") && b.failed["bad"].contains("UTF-8"), "{}", b.failed["bad"]);
}

#[test]
fn a_broken_archive_stops_only_its_mod() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("broken.hmod"), b"not a zip").unwrap();
    fs::create_dir_all(dir.path().join("good/scripts")).unwrap();
    fs::write(dir.path().join("good/scripts/init.luau"), "horizon.log('good runs')").unwrap();
    let package = |mod_id: &str, file: &str| ScriptPackage { mod_id: mod_id.into(), path: dir.path().join(file) };
    let rt = LuauRuntime::new(vec![package("broken", "broken.hmod"), package("good", "good")]).unwrap();
    assert_eq!(logs(&rt), ["good runs"]);
    assert!(rt.bridge().lock().unwrap().failed.contains_key("broken"));
}

/// Two mods may script the same type of mob: each has its own goals and callbacks, and runs as itself.
#[test]
fn two_mods_script_the_same_mob() {
    let script = |name: &str| {
        format!(
            r#"local goal = require("@modkit").Goal
            local cow = require("@modkit").mod("{name}"):entity("minecraft:cow")
            cow:goals({{ {{ 1, goal({{ name = "old" }}) }} }})
            cow:goals({{ {{ 1, goal({{ name = "walk" }}) }}, {{ 5, goal({{}}) }}, {{ 5, goal({{}}) }} }})
            cow:on_tick(function() error("replaced") end)
            cow:on_tick(function() end)"#
        )
    };
    let (a, b) = (script("a"), script("b"));
    let (_dir, mut rt) = runtime_of(&[("a", &[("init.luau", a.as_bytes())]), ("b", &[("init.luau", b.as_bytes())])]);
    let registered = |rt: &LuauRuntime| {
        let b = rt.bridge().lock().unwrap();
        let cow = &b.registry.entities["minecraft:cow"];
        let goals: Vec<_> = cow.goals.iter().map(|goal| format!("{}:{}", goal.unit, goal.name)).collect();
        let on_tick: Vec<_> = cow.on_tick.iter().map(|(unit, _)| unit.clone()).collect();
        (goals.join(" "), on_tick)
    };
    let expected = (
        "a:walk a:luau_goal_5 a:luau_goal_5#3 b:walk b:luau_goal_5 b:luau_goal_5#3".to_owned(),
        vec!["a".to_owned(), "b".to_owned()],
    );
    assert_eq!(registered(&rt), expected);
    rt.reload(Some("a"), None).unwrap();
    assert_eq!(registered(&rt), expected);
}

#[test]
fn a_script_without_end_is_stopped_until_it_is_reloaded() {
    let script = br#"
        horizon.on("hang", function() while true do pcall(function() while true do end end) end end)
        horizon.on("ping", function() horizon.log("stuck answers") end)
    "#;
    let other = br#"horizon.on("ping", function() horizon.log("other answers") end)"#;
    let (_dir, mut rt) = runtime_of(&[("stuck", &[("init.luau", script)]), ("other", &[("init.luau", other)])]);
    rt.set_time_limit(std::time::Duration::from_millis(50));
    let start = std::time::Instant::now();
    rt.dispatch_event("hang", None, ());
    assert!(start.elapsed() < std::time::Duration::from_secs(1), "{:?}", start.elapsed());
    let error = rt.bridge().lock().unwrap().last_error.clone().unwrap();
    assert!(error.contains("stopped after running for 50ms"), "{error}");
    rt.dispatch_event("ping", None, ());
    assert_eq!(logs(&rt), ["other answers"]);
    rt.reload(Some("stuck"), None).unwrap();
    rt.dispatch_event("ping", None, ());
    let mut answers = logs(&rt);
    answers.sort();
    assert_eq!(answers, ["other answers", "stuck answers"]);
}

#[test]
fn a_script_that_never_finishes_loading_does_not_stop_the_game() {
    // As a test would wait five seconds: the limit of a call is the same, only the default is not changed here.
    let (_dir, rt) = runtime_of(&[
        ("endless", &[("init.luau", b"while true do end")]),
        ("good", &[("init.luau", b"horizon.log('good runs')")]),
    ]);
    assert_eq!(logs(&rt), ["good runs"]);
    assert!(rt.bridge().lock().unwrap().failed["endless"].contains("without an end"));
}

#[test]
fn memory_and_logs_have_a_limit() {
    let script = br#"
        horizon.on("eat", function()
            local all = {}
            while true do pcall(function() table.insert(all, string.rep("x", 2^20) .. #all) end) end
        end)
        horizon.on("talk", function() for n = 1, 1000 do horizon.log(tostring(n)) end end)
    "#;
    let (_dir, rt) = runtime_of(&[("hungry", &[("init.luau", script)])]);
    rt.dispatch_event("talk", None, ());
    let kept = logs(&rt);
    assert!(kept.len() <= 256 && kept.last().unwrap() == "1000", "{}", kept.len());
    rt.dispatch_event("eat", None, ());
    let error = rt.bridge().lock().unwrap().last_error.clone().unwrap();
    assert!(error.contains("more than 256 MiB"), "{error}");
    assert!(rt.lua().used_memory() < 50 << 20, "what it took is free again");
}

#[test]
fn reading_the_world_without_one_is_an_error() {
    let script = br#"
        for _, name in { "block", "surface_height", "raycast", "raycast_blocks", "has_line_of_sight" } do
            local ok, err = pcall(horizon[name], 1, 2, 3)
            horizon.log(`{ok} {string.find(tostring(err), "while scripts load", 1, true) ~= nil}`)
        end
    "#;
    let (_dir, rt) = runtime_of(&[("early", &[("init.luau", script)])]);
    assert_eq!(logs(&rt), ["false true"; 5]);
}
