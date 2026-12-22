use finality_lua::{LuauRuntime, ScriptPackage};
use std::path::Path;

#[test]
fn shipped_terminal_registers_its_command_on_first_load() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../finality/examples/terminal_dev");
    let rt = LuauRuntime::new(vec![ScriptPackage { mod_id: "finality_terminal_dev".into(), path }]).unwrap();
    assert!(rt.command_specs().iter().any(|s| s.usage == "terminaldev"));
}
