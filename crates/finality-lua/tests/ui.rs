//! `horizon.ui` against a recording UI host. One test: the op handler is process-wide.

use finality_lua::{LuauRuntime, ScriptPackage, read_package_asset, register_packages, set_panel_op_handler};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::sync::Mutex;

static OPS: Mutex<Vec<Value>> = Mutex::new(Vec::new());

fn take_ops() -> Vec<Value> {
    std::mem::take(&mut OPS.lock().unwrap())
}

fn write(root: &Path, rel: &str, content: impl AsRef<[u8]>) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn event(rt: &LuauRuntime, id: &str, kind: &str, value: Value) {
    rt.dispatch_panel_action(id, &json!({ "panel_id": id, "widget_id": "canvas", "kind": kind, "value": value }));
}

fn of<'a>(ops: &'a [Value], op: &str) -> Vec<&'a Value> {
    ops.iter().filter(|o| o["op"] == op).collect()
}

#[test]
fn windows_draw_react_and_survive_reload() {
    set_panel_op_handler(|json| OPS.lock().unwrap().push(serde_json::from_str(&json).unwrap()));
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

    let ops = take_ops();
    let spec = of(&ops, "upsert")[1];
    assert_eq!(spec["default_size"], json!([300, 200]));
    assert_eq!(spec["style"]["fill"], "#102030");
    assert_eq!(spec["elements"][0]["type"], "canvas");
    assert_eq!(spec["elements"][0]["keyboard"], true);
    assert!(of(&ops, "set_canvas").is_empty(), "nothing is drawn before the size is known");

    event(&rt, "w", "canvas_resize", json!({ "width": 280, "height": 150 }));
    let ops = take_ops();
    let draw = &of(&ops, "set_canvas")[0]["draw"];
    assert_eq!(draw[0], json!({ "op": "rect", "x": 0, "y": 0, "w": 280, "h": 150, "fill": "#fff" }));
    assert_eq!(draw[1]["text"], "hi");

    // A failing draw shows its error instead of a stale or blank window.
    event(&rt, "w", "canvas_resize", json!({ "width": 13, "height": 150 }));
    let shown = take_ops()[0]["draw"].to_string();
    assert!(shown.contains("unlucky"), "{shown}");

    // Game actions from a UI event stay queued for the server tick.
    event(&rt, "w", "canvas_key", json!({ "key": "A", "pressed": true }));
    let actions = rt.tick_scheduler(Some(1));
    assert_eq!(actions, vec![finality_lua::PendingAction::RunCommand { command: "say A".into() }]);

    event(&rt, "w", "close", Value::Null);
    assert_eq!(take_ops(), vec![json!({ "op": "set_rect", "id": "w", "pos": [5, 6] })]);

    // Only the window the new scripts no longer declare goes away.
    write(&root, "scripts/init.luau", script.replace(r#"horizon.ui.window({ id = "gone" })"#, ""));
    rt.reload(None, None).unwrap();
    let ops = take_ops();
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
    for id in ["finality_custom_ui:terminal", "finality_custom_ui:clock"] {
        event(&rt, id, "canvas_resize", json!({ "width": 400, "height": 240 }));
    }
    for key in ["h", "e", "l", "p"] {
        event(&rt, "finality_custom_ui:terminal", "canvas_text", json!({ "text": key }));
    }
    event(&rt, "finality_custom_ui:terminal", "canvas_key", json!({ "key": "Enter", "pressed": true }));
    let ops = take_ops();
    let last = of(&ops, "set_canvas").last().unwrap().to_string();
    assert!(last.contains("commands: help"), "{last}");
    assert_eq!(rt.bridge().lock().unwrap().last_error, None);
}
