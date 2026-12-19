use finality_lua::{
    CommandSpec, EntityAiState, LuauRuntime, ScriptPackage, WorldView, has_line_of_sight,
    load_bundle, raycast_blocks,
};
use mlua::Value;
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
    }])
    .unwrap();
    assert_eq!(bundle.entries.len(), 1);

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

    assert!(!rt.reload_if_changed().unwrap());

    write_script(&mod_dir, "scripts/init.luau", r#"horizon.log("v2")"#);
    assert!(rt.reload_if_changed().unwrap());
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
    let (matched, feedback, _) = rt.dispatch_command(&inv, None);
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
    let (matched, feedback, _) = rt.dispatch_command(&inv, None);
    assert!(matched);
    assert_eq!(feedback, vec!["true:true:65".to_owned()]);
}
