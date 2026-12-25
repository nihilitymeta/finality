//! `horizon.ui` as two players on a server see it.

use finality_lua::{LuauRuntime, PendingAction, PlayerSnapshot, ScriptPackage, read_package_asset, register_packages};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn join(rt: &LuauRuntime, name: &str) {
    rt.bridge().lock().unwrap().ui.join(name, name);
}

/// What was sent to a player since the last call.
fn sent(rt: &LuauRuntime, name: &str) -> Vec<Value> {
    rt.bridge().lock().unwrap().ui.take_outbox(name)
}

fn write(root: &Path, rel: &str, content: impl AsRef<[u8]>) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn player(name: &str) -> PlayerSnapshot {
    PlayerSnapshot {
        entity_id: 1,
        name: name.into(),
        uuid: name.into(),
        position: [0.0; 3],
        yaw: 0.0,
        pitch: 0.0,
        dimension: String::new(),
        game_mode: 0,
        held_item: None,
        effects: Vec::new(),
        armor: Vec::new(),
    }
}

/// A UI event from a player's client.
fn event(rt: &LuauRuntime, name: &str, id: &str, kind: &str, value: Value) {
    rt.dispatch_player_action(&player(name), json!({ "panel_id": id, "widget_id": "canvas", "kind": kind, "value": value }));
}

fn of<'a>(ops: &'a [Value], op: &str) -> Vec<&'a Value> {
    ops.iter().filter(|o| o["op"] == op).collect()
}

#[test]
fn windows_draw_react_and_survive_reload() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("demo");
    let script = r##"
        local win = horizon.ui.window({ id = "w", size = { 300, 200 }, style = { fill = "#102030" } })
        win:canvas(function(g)
            if g.width == 13 then error("unlucky") end
            g:rect(0, 0, g.width, g.height, "#fff")
            g:text(1, 2, "hi", { color = "#000" })
        end, { keyboard = true })
        win:on("key", function(e) horizon.run_command("say " .. e.key) end)
        win:on("close", function() win:set_pos(5, 6) end)
        horizon.ui.window({ id = "gone" })
    "##;
    write(&root, "scripts/init.luau", script);
    let package = ScriptPackage { mod_id: "demo".into(), path: root.clone() };
    let mut rt = LuauRuntime::new(vec![package.clone()]).unwrap();
    join(&rt, "ann");

    let ops = sent(&rt, "ann");
    assert_eq!(ops[0]["op"], "clear");
    let spec = of(&ops, "upsert")[0];
    assert_eq!(spec["default_size"], json!([300, 200]));
    assert_eq!(spec["style"]["fill"], "#102030");
    assert_eq!(spec["elements"][0]["type"], "canvas");
    assert_eq!(spec["elements"][0]["keyboard"], true);
    assert!(of(&ops, "set_canvas").is_empty(), "nothing is drawn before the size is known");

    event(&rt, "ann", "w", "canvas_resize", json!({ "width": 280, "height": 150 }));
    let ops = sent(&rt, "ann");
    let draw = &of(&ops, "set_canvas")[0]["draw"];
    assert_eq!(draw[0], json!({ "op": "rect", "x": 0, "y": 0, "w": 280, "h": 150, "fill": "#fff" }));
    assert_eq!(draw[1]["text"], "hi");

    // A failing draw shows its error instead of a stale or blank window.
    event(&rt, "ann", "w", "canvas_resize", json!({ "width": 13, "height": 150 }));
    let shown = sent(&rt, "ann")[0]["draw"].to_string();
    assert!(shown.contains("unlucky"), "{shown}");

    // Game actions from a UI event stay queued for the server tick.
    event(&rt, "ann", "w", "canvas_key", json!({ "key": "A", "pressed": true }));
    let actions = rt.tick_scheduler(Some(1));
    assert_eq!(actions, vec![PendingAction::RunCommand { command: "say A".into() }]);

    event(&rt, "ann", "w", "close", Value::Null);
    assert_eq!(sent(&rt, "ann"), vec![json!({ "op": "set_rect", "id": "w", "pos": [5, 6] })]);

    // Only the window the new scripts no longer declare goes away.
    write(&root, "scripts/init.luau", script.replace(r#"horizon.ui.window({ id = "gone" })"#, ""));
    rt.reload(None, None).unwrap();
    let ops = sent(&rt, "ann");
    assert_eq!(of(&ops, "remove"), vec![&json!({ "op": "remove", "id": "gone" })]);
    assert!(!of(&ops, "sync").is_empty(), "the kept window asks for its size again");

    write(&root, "assets/demo/font/mono.ttf", b"font");
    write(dir.path(), "secret.ttf", b"secret");
    register_packages(vec![package]);
    assert_eq!(read_package_asset("assets/demo/font/mono.ttf").as_deref(), Some(&b"font"[..]));
    assert_eq!(read_package_asset("assets/demo/../../../secret.ttf"), None);
    assert_eq!(read_package_asset("assets/other/font/mono.ttf"), None);

    // The shipped example loads, opens from its command's window handle and draws.
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../finality/examples/custom_ui");
    let rt = LuauRuntime::new(vec![ScriptPackage { mod_id: "finality_custom_ui".into(), path: example }]).unwrap();
    for name in ["ann", "bo"] {
        join(&rt, name);
    }
    // Closed until the command opens it, so nothing a client claims about it counts.
    event(&rt, "ann", "finality_custom_ui:terminal", "canvas_resize", json!({ "width": 400, "height": 240 }));
    assert!(of(&sent(&rt, "ann"), "set_canvas").is_empty());
    let open = r#"horizon.panel.open("finality_custom_ui:terminal", "ann") horizon.panel.open("finality_custom_ui:clock", "ann")"#;
    rt.lua().load(open).exec().unwrap();
    for id in ["finality_custom_ui:terminal", "finality_custom_ui:clock"] {
        event(&rt, "ann", id, "canvas_resize", json!({ "width": 400, "height": 240 }));
    }
    for key in ["h", "e", "l", "p"] {
        event(&rt, "ann", "finality_custom_ui:terminal", "canvas_text", json!({ "text": key }));
    }
    event(&rt, "ann", "finality_custom_ui:terminal", "canvas_key", json!({ "key": "Enter", "pressed": true }));
    let ops = sent(&rt, "ann");
    let last = of(&ops, "set_canvas").last().unwrap().to_string();
    assert!(last.contains("commands: help"), "{last}");
    assert!(of(&sent(&rt, "bo"), "set_canvas").is_empty(), "ann's terminal is hers");
    assert_eq!(rt.bridge().lock().unwrap().last_error, None);
}

#[test]
fn each_player_has_their_own_view() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "scripts/init.luau",
        r##"
        win = horizon.ui.window({ id = "w", open = false })
        win:canvas(function(g) g:text(0, 0, `{g.player.name} {g.width}`) end)
        win:on("click", function(e) horizon.feedback(`{e.player.name} {e.x} of {e.width}`) end)
        horizon.panel.on_action("p", function(a) horizon.log(`{a.player.name} {a.widget_id}`) end)
        horizon.on("open", function(who) win:open(who) end)
        horizon.on("redraw", function(who) win:redraw(who) end)
        horizon.on("panel", function(who) horizon.panel.set({ id = "p", title = "p", elements = {} }, who) end)
        "##,
    );
    let rt = LuauRuntime::new(vec![ScriptPackage { mod_id: "m".into(), path: dir.path().into() }]).unwrap();
    join(&rt, "ann");
    join(&rt, "bo");
    let texts = |name: &str| -> Vec<String> {
        let ops = sent(&rt, name);
        of(&ops, "set_canvas").iter().map(|op| op["draw"][0]["text"].as_str().unwrap().to_owned()).collect()
    };
    let size = |name: &str, width: Value| event(&rt, name, "w", "canvas_resize", json!({ "width": width, "height": 50 }));

    rt.dispatch_event("open", None, "ann");
    size("ann", json!(100));
    size("bo", json!(200));
    assert_eq!((texts("ann"), texts("bo")), (vec!["ann 100".to_owned()], vec![]), "bo doesn't have it open");

    rt.dispatch_event("open", None, "bo");
    size("bo", json!(200));
    rt.dispatch_event("redraw", None, ());
    assert_eq!((texts("ann"), texts("bo")), (vec!["ann 100".to_owned()], vec!["bo 200".to_owned()]));
    rt.dispatch_event("redraw", None, "bo");
    assert_eq!((texts("ann").len(), texts("bo").len()), (0, 1));

    // Feedback from a UI event answers whoever caused it.
    event(&rt, "bo", "w", "canvas_click", json!({ "x": 7, "y": 1 }));
    let tell = PendingAction::Tell { who: "bo".into(), text: "bo 7 of 200".into() };
    assert_eq!(rt.tick_scheduler(None), [tell]);

    // Nonsense from a client is ignored.
    for width in [json!("wide"), json!(-1), json!(1e12), json!(null)] {
        size("bo", width);
    }
    event(&rt, "bo", "w", "canvas_click", json!("x"));
    assert!(texts("bo").is_empty());
    size("bo", json!(90000));
    assert_eq!(texts("bo"), ["bo 8192"], "no more than any screen has");
    size("bo", json!(200));
    assert_eq!(texts("bo"), ["bo 200"]);

    // Closing a window is each player's own business.
    event(&rt, "ann", "w", "close", Value::Null);
    rt.dispatch_event("redraw", None, ());
    assert_eq!((texts("ann").len(), texts("bo").len()), (0, 1));

    // A panel sent to one player can only be used by that player.
    rt.dispatch_event("panel", None, "ann");
    assert!(sent(&rt, "bo").is_empty());
    event(&rt, "bo", "p", "click", Value::Null);
    event(&rt, "ann", "p", "click", Value::Null);
    let b = rt.bridge().lock().unwrap();
    assert_eq!(b.logs, ["ann canvas"]);
    assert_eq!(b.last_error, None);
}

#[test]
fn an_empty_table_in_a_panel_is_an_empty_list() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("demo");
    let script = r#"
        horizon.panel.set({ id = "p", title = "P", style = {}, elements = {
            { type = "table", id = "t", columns = { "A" }, rows = {} },
            { type = "row", children = {} },
        } })
    "#;
    write(&root, "scripts/init.luau", script);
    let rt = LuauRuntime::new(vec![ScriptPackage { mod_id: "demo".into(), path: root }]).unwrap();
    join(&rt, "ann");
    let ops = sent(&rt, "ann");
    let panel = of(&ops, "upsert")[0];
    assert_eq!(panel["elements"][0]["rows"], json!([]));
    assert_eq!(panel["elements"][1]["children"], json!([]));
    assert_eq!(panel["style"], json!({}));
}

#[test]
fn the_computer_example_shows_and_closes_its_window() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../finality/examples/computer");
    let rt = LuauRuntime::new(vec![ScriptPackage { mod_id: "finality_example_computer".into(), path }]).unwrap();
    let id = "finality_example_computer:computer";
    join(&rt, "ann");
    sent(&rt, "ann");
    let raise = |name: &str, block: &str, screen: Value| {
        let lua = rt.lua();
        let player = lua.create_table_from([("uuid", "ann"), ("name", "ann")]).unwrap();
        let screen = mlua::LuaSerdeExt::to_value(lua, &screen).unwrap();
        rt.dispatch_event(name, Some(block), (player, screen, block));
    };
    raise("computer_use", "other:computer", json!({ "rows": [] }));
    assert!(sent(&rt, "ann").is_empty());
    raise("computer_use", id, json!({ "rows": [[{ "at": 0, "width": 2, "text": "$ " }]] }));
    event(&rt, "ann", id, "canvas_resize", json!({ "width": 656, "height": 426 }));
    assert!(of(&sent(&rt, "ann"), "set_canvas").last().unwrap().to_string().contains("$ "));
    // Its keys belong to the computer.
    event(&rt, "ann", id, "canvas_key", json!({ "key": "a", "pressed": true }));
    raise("computer_close", id, Value::Null);
    assert_eq!(of(&sent(&rt, "ann"), "set_open").last().unwrap()["open"], false);
    assert_eq!(rt.bridge().lock().unwrap().last_error, None);
}

#[test]
fn a_computer_must_be_a_block_of_the_mod_itself() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"
        local win = horizon.ui.window({ id = "demo:w", open = false })
        local fine = { window = win, cell = { 8, 16 }, inset = { 0, 0, 0, 0 } }
        horizon.computer("demo:pc", fine)
        -- Reading the options may call back.
        horizon.computer("demo:pd", setmetatable({}, { __index = function(_, k) horizon.ticks() return fine[k] end }))
        for block, options in {
            ["minecraft:stone"] = fine, ["other:pc"] = fine, ["pc"] = fine, ["demo:"] = fine,
            ["demo:a"] = {}, ["demo:b"] = { window = win, cell = { 0, 0 / 0 }, inset = { 0, 0, 0, 0 } },
            ["demo:c"] = { window = win, cell = { 8, 16 }, inset = { 0 } },
        } do
            assert(not pcall(horizon.computer, block, options), block)
        end
    "#;
    write(dir.path(), "scripts/init.luau", script);
    let rt = LuauRuntime::new(vec![ScriptPackage { mod_id: "demo".into(), path: dir.path().into() }]).unwrap();
    assert_eq!(rt.bridge().lock().unwrap().last_error, None);
}

/// A client that sends events without end, to a window whose script is slow, uses up its own time and nobody else's.
#[test]
fn one_player_cannot_hold_up_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"
        local win = horizon.ui.window({ id = "w" })
        local seen = {}
        win:canvas(function(g) for _ = 1, 300000 do end g:text(0, 0, tostring(g.width), {}) end)
        win:on("key", function(e)
            for _ = 1, 300000 do end
            seen[e.player.name] = (seen[e.player.name] or 0) + 1
            horizon.log(`{e.player.name} {e.key}`)
        end)
    "#;
    write(dir.path(), "scripts/init.luau", script);
    let rt = LuauRuntime::new(vec![ScriptPackage { mod_id: "slow".into(), path: dir.path().to_owned() }]).unwrap();
    for name in ["ann", "bo"] {
        join(&rt, name);
        event(&rt, name, "w", "canvas_resize", json!({ "width": 100, "height": 50 }));
        sent(&rt, name);
    }
    let from_client = |kind: &str, value: Value| json!({ "panel_id": "w", "widget_id": "canvas", "kind": kind, "value": value });
    let logs = || std::mem::take(&mut rt.bridge().lock().unwrap().logs);
    let push = |name: &str, events: Vec<Value>| rt.bridge().lock().unwrap().ui.push_events(name, events);

    // Five hundred redraws in one packet are one.
    push("ann", (1..=500).map(|n| from_client("canvas_resize", json!({ "width": n, "height": 50 }))).collect());
    rt.run_player_events(&player("ann"));
    let drawn = sent(&rt, "ann");
    assert_eq!((drawn.len(), &drawn[0]["draw"][0]["text"]), (1, &json!("500")));

    rt.bridge().lock().unwrap().ui.next_tick();
    push("ann", (0..500).map(|n| from_client("canvas_key", json!({ "key": n.to_string() }))).collect());
    rt.run_player_events(&player("ann"));
    let first = logs().len();
    assert!((1..400).contains(&first), "{first} of 500 slow events in one tick");
    // Her time is up until the next tick; his is not.
    rt.run_player_events(&player("ann"));
    assert!(logs().is_empty());
    push("bo", vec![from_client("canvas_key", json!({ "key": "a" }))]);
    rt.run_player_events(&player("bo"));
    assert_eq!(logs(), ["bo a"]);
    assert_eq!(rt.bridge().lock().unwrap().ui.next_tick(), ["ann"]);
    rt.run_player_events(&player("ann"));
    assert_eq!(logs()[0], format!("ann {first}"), "nothing is lost or out of order");
}
