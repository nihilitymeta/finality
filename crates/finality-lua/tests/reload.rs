//! Reloading one mod or one script set leaves everything else running.

use finality_lua::{LuauRuntime, ReloadReport, ScriptPackage};
use std::fs;
use std::path::{Path, PathBuf};

struct Mods {
    dir: tempfile::TempDir,
}

impl Mods {
    fn new(files: &[(&str, &str)]) -> Self {
        let mods = Self { dir: tempfile::tempdir().unwrap() };
        files.iter().for_each(|(path, source)| mods.write(path, source));
        mods
    }

    /// `path` is `<mod>/<module>`.
    fn write(&self, path: &str, source: &str) {
        let (id, module) = path.split_once('/').unwrap();
        let file = self.root(id).join("scripts").join(format!("{module}.luau"));
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    }

    fn root(&self, id: &str) -> PathBuf {
        self.dir.path().join(id)
    }

    fn start(&self, ids: &[&str]) -> LuauRuntime {
        let package = |id: &&str| ScriptPackage { mod_id: id.to_string(), path: Path::new(&self.root(id)).into() };
        LuauRuntime::new(ids.iter().map(package).collect()).unwrap()
    }
}

/// Everything logged since the last call.
fn logs(rt: &LuauRuntime) -> Vec<String> {
    std::mem::take(&mut rt.bridge().lock().unwrap().logs)
}

fn ok(report: Result<ReloadReport, String>) -> Vec<String> {
    let report = report.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    report.reloaded
}

#[test]
fn other_mods_keep_their_timers_events_and_state() {
    let script = |name: &str| {
        format!(
            r#"count = (count or 0) + 1
            horizon.log("{name} load " .. count)
            horizon.after(5, function() horizon.log("{name} timer") end)
            horizon.on("ping", function() horizon.log("{name} ping") end)
            require("@modkit").mod("{name}"):command("{name}", 0, function() end)"#
        )
    };
    let mods = Mods::new(&[("a/init", &script("a")), ("b/init", &script("b"))]);
    let mut rt = mods.start(&["a", "b"]);
    assert_eq!(logs(&rt), ["a load 1", "b load 1"], "globals are each mod's own");

    rt.tick_scheduler(Some(3));
    assert_eq!(ok(rt.reload(Some("a"), None)), ["a"]);
    assert_eq!(logs(&rt), ["a load 1"], "and start fresh on a reload");
    assert_eq!(rt.command_specs().len(), 2);

    rt.dispatch_event("ping", None, ());
    assert_eq!(logs(&rt), ["b ping", "a ping"]);
    rt.tick_scheduler(Some(5));
    assert_eq!(logs(&rt), ["b timer"], "b's timer was not reset");
    rt.tick_scheduler(Some(8));
    assert_eq!(logs(&rt), ["a timer"]);

    // The automatic reload is as narrow.
    mods.write("b/init", r#"horizon.log("b edited")"#);
    let report = rt.reload_if_changed().unwrap();
    assert_eq!((report.reloaded, report.commands_changed), (vec!["b".to_owned()], true));
    assert_eq!(logs(&rt), ["b edited"]);
    assert!(rt.reload_if_changed().unwrap().reloaded.is_empty());

    let err = rt.reload(Some("c"), None).unwrap_err();
    assert!(err.contains("there are: a, b"), "{err}");
}

#[test]
fn mods_sharing_modules_or_entities_reload_together() {
    let mods = Mods::new(&[
        ("lib/util", r#"horizon.log("util") return { v = 1 }"#),
        ("user/init", r#"horizon.log("user " .. require("@lib/util").v)"#),
        ("mob_a/init", r#"require("@modkit").mod("mob_a"):entity("x:cow"):on_tick(function() end)"#),
        ("mob_b/init", r#"require("@modkit").mod("mob_b"):entity("x:cow"):on_hurt(function() end)"#),
    ]);
    let mut rt = mods.start(&["lib", "user", "mob_a", "mob_b"]);
    logs(&rt);

    mods.write("lib/util", r#"horizon.log("util") return { v = 2 }"#);
    assert_eq!(ok(rt.reload_if_changed()), ["lib", "user"]);
    assert_eq!(logs(&rt), ["util", "user 2"]);
    assert_eq!(ok(rt.reload(Some("user"), None)), ["user"]);
    assert_eq!(logs(&rt), ["user 2"], "a library is not run again for its user");

    assert_eq!(ok(rt.reload(Some("mob_a"), None)), ["mob_a", "mob_b"]);
    let b = rt.bridge().lock().unwrap();
    let cow = &b.registry.entities["x:cow"];
    assert!(!cow.on_tick.is_empty() && !cow.on_hurt.is_empty());
}

const SETS: &[(&str, &str)] = &[
    (
        "m/init",
        r#"horizon.log("init")
        local M = require("@modkit").mod("m")
        M:script_set("ai", { "ai", "goals" })
        M:script_set("panels", "ui/panels")"#,
    ),
    ("m/shared", r#"horizon.log("shared") return { M = require("@modkit").mod("m") }"#),
    (
        "m/ai",
        r#"horizon.log("ai " .. require("goals/flee"))
        require("shared").M:command("ai", 0, function() end)
        horizon.on("ping", function()
            horizon.log("ai ping")
            horizon.after(1, function() horizon.log("ai timer") end)
        end)"#,
    ),
    ("m/goals/flee", r#"return "flee""#),
    (
        "m/ui/panels",
        r#"horizon.log("panels") require("shared")
        horizon.on("ping", function() horizon.log("panels ping") end)"#,
    ),
];

#[test]
fn a_set_reloads_alone() {
    let mods = Mods::new(SETS);
    let mut rt = mods.start(&["m"]);
    assert_eq!(logs(&rt), ["init", "ai flee", "shared", "panels"]);
    assert_eq!(rt.reload_targets(), [("m".to_owned(), vec!["ai".to_owned(), "panels".to_owned()])]);

    rt.dispatch_event("ping", None, ());
    logs(&rt);
    assert_eq!(ok(rt.reload(Some("m"), Some("ai"))), ["m/ai"]);
    assert_eq!(logs(&rt), ["ai flee"], "shared scripts are not run again");
    assert_eq!(rt.command_specs().len(), 1, "a handle from a shared script registers for the set");
    rt.tick_scheduler(Some(10));
    assert!(logs(&rt).is_empty(), "a timer started by one of the set's callbacks went with it");
    rt.dispatch_event("ping", None, ());
    assert_eq!(logs(&rt), ["panels ping", "ai ping"]);

    // Edits reload the set the file is in; shared scripts reload the mod.
    mods.write("m/goals/flee", r#"return "run""#);
    assert_eq!(ok(rt.reload_if_changed()), ["m/ai"]);
    assert_eq!(logs(&rt), ["ai run"]);
    mods.write("m/shared", r#"horizon.log("shared 2") return { M = require("@modkit").mod("m") }"#);
    assert_eq!(ok(rt.reload_if_changed()), ["m"]);
    assert_eq!(logs(&rt), ["init", "ai run", "shared 2", "panels"]);
    mods.write("m/goals/flee", r#"return "hide""#);
    assert_eq!(ok(rt.reload(Some("m"), None)), ["m"]);
    assert_eq!(logs(&rt), ["init", "ai hide", "shared 2", "panels"]);
    assert!(rt.reload_if_changed().unwrap().reloaded.is_empty(), "already picked up");

    let err = rt.reload(Some("m"), Some("nope")).unwrap_err();
    assert!(err.contains("there are: ai, panels"), "{err}");
}

#[test]
fn a_set_added_later_is_known_at_once() {
    let mods = Mods::new(SETS);
    let mut rt = mods.start(&["m"]);
    mods.write("m/extra", r#"horizon.log("extra")"#);
    mods.write("m/init", r#"require("@modkit").mod("m"):script_set("extra", "extra")"#);
    assert_eq!(ok(rt.reload_if_changed()), ["m"]);
    assert_eq!(rt.reload_targets(), [("m".to_owned(), vec!["extra".to_owned()])]);
    logs(&rt);
    assert_eq!(ok(rt.reload(Some("m"), Some("extra"))), ["m/extra"]);
    assert_eq!(logs(&rt), ["extra"]);
}

#[test]
fn broken_scripts_are_contained_and_recover() {
    let mods = Mods::new(SETS);
    let mut rt = mods.start(&["m"]);
    logs(&rt);

    // Doesn't parse: the running version stays, and the error is reported once.
    mods.write("m/ai", "local = ");
    let report = rt.reload_if_changed().unwrap();
    assert!(report.reloaded.is_empty() && report.errors[0].contains("previous version"), "{report:?}");
    assert!(rt.reload_if_changed().unwrap().errors.is_empty());
    rt.dispatch_event("ping", None, ());
    assert_eq!(logs(&rt), ["ai ping", "panels ping"]);

    // Fails while running: only that set is down, and it comes back once fixed.
    mods.write("m/ai", r#"require("missing")"#);
    let report = rt.reload_if_changed().unwrap();
    assert!(report.errors[0].contains("missing"), "{report:?}");
    rt.dispatch_event("ping", None, ());
    assert_eq!(logs(&rt), ["panels ping"]);
    mods.write("m/missing", r#"horizon.log("found")"#);
    assert_eq!(ok(rt.reload_if_changed()), ["m"]);
    assert!(logs(&rt).contains(&"found".to_owned()));
}

#[test]
fn wrong_set_declarations_say_what_is_wrong() {
    for (declare, expected) in [
        (r#"M:script_set("a b", "ai")"#, "may only use"),
        (r#"M:script_set("x", "nope")"#, "there is no scripts/nope.luau"),
        (r#"M:script_set("x", {})"#, "names no scripts"),
        (r#"M:script_set("x", "init")"#, "can't hold init"),
        (r#"require("goals/flee") M:script_set("x", "goals")"#, "already required"),
        (r#"M:script_set("x", "goals") M:script_set("y", "goals/flee")"#, "in both script sets"),
        (r#"M:script_set("x", "goals") M:script_set("x", "ai")"#, "declared twice"),
    ] {
        let mods = Mods::new(SETS);
        mods.write("m/init", &format!(r#"local M = require("@modkit").mod("m") {declare}"#));
        let package = ScriptPackage { mod_id: "m".into(), path: mods.root("m") };
        let rt = LuauRuntime::new(vec![package]).unwrap();
        let err = rt.bridge().lock().unwrap().last_error.clone().unwrap_or_else(|| panic!("{declare} was accepted"));
        assert!(err.contains(expected), "{declare}: {err}");
    }
}

#[test]
fn a_mod_broken_at_launch_stops_only_itself() {
    let command = |id: &str| format!("require('@modkit').mod('{id}'):command('{id}_cmd', 0, function() end)");
    let mods = Mods::new(&[("a/init", "error('broken')"), ("b/init", &command("b"))]);
    let mut rt = mods.start(&["a", "b"]);
    let names = |rt: &LuauRuntime| rt.command_specs().len();
    assert_eq!(names(&rt), 1);

    mods.write("a/init", &command("a"));
    let report = rt.reload_if_changed().unwrap();
    assert!(report.errors.is_empty() && report.commands_changed, "{report:?}");
    assert_eq!(report.reloaded, ["a"]);
    assert_eq!(names(&rt), 2);
}

fn write_archive(path: &Path, source: &str) {
    use std::io::Write;
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    zip.start_file("scripts/init.luau", zip::write::SimpleFileOptions::default()).unwrap();
    zip.write_all(source.as_bytes()).unwrap();
    zip.finish().unwrap();
}

#[test]
fn archives_reload_when_added_replaced_or_removed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("demo.hmod");
    let mut rt = LuauRuntime::new(vec![ScriptPackage { mod_id: "demo".into(), path: path.clone() }]).unwrap();
    assert!(ok(rt.reload_if_changed()).is_empty());

    write_archive(&path, "horizon.log('one')");
    assert_eq!(ok(rt.reload_if_changed()), ["demo"]);
    assert_eq!(logs(&rt), ["one"]);
    assert!(ok(rt.reload_if_changed()).is_empty());

    let metadata = fs::metadata(&path).unwrap();
    let replacement = dir.path().join("replacement.hmod");
    write_archive(&replacement, "horizon.log('two')");
    assert_eq!(fs::metadata(&replacement).unwrap().len(), metadata.len());
    fs::File::options().write(true).open(&replacement).unwrap()
        .set_times(fs::FileTimes::new().set_modified(metadata.modified().unwrap())).unwrap();
    // Removing first also works on Windows, where rename cannot overwrite an open file.
    fs::remove_file(&path).unwrap();
    fs::rename(&replacement, &path).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), metadata.modified().unwrap());
    assert_eq!(ok(rt.reload_if_changed()), ["demo"]);
    assert_eq!(logs(&rt), ["two"]);
    assert!(ok(rt.reload_if_changed()).is_empty());

    fs::remove_file(&path).unwrap();
    let generation = rt.generation();
    let removed = rt.reload_if_changed().unwrap();
    assert!(removed.errors.is_empty());
    assert_eq!(removed.generation, generation + 1);
    assert!(rt.reload_targets().is_empty());
    assert!(ok(rt.reload_if_changed()).is_empty());
    write_archive(&path, "horizon.log('new')");
    assert_eq!(ok(rt.reload_if_changed()), ["demo"]);
    assert_eq!(logs(&rt), ["new"]);
}

#[test]
fn a_mod_whose_archive_is_missing_survives_the_reload_of_another() {
    let dir = tempfile::tempdir().unwrap();
    let path = |id: &str| dir.path().join(format!("{id}.hmod"));
    write_archive(&path("a"), r#"require("@modkit").mod("a"):entity("x:cow"):on_tick(function() end)"#);
    write_archive(&path("b"), r#"require("@modkit").mod("b"):entity("x:cow"):on_hurt(function() end)"#);
    let package = |id: &str| ScriptPackage { mod_id: id.into(), path: path(id) };
    let mut rt = LuauRuntime::new(vec![package("a"), package("b")]).unwrap();

    // Someone replaces a's archive, and reloads b before the new one is there.
    let away = dir.path().join("away");
    fs::rename(path("a"), &away).unwrap();
    assert_eq!(ok(rt.reload(Some("b"), None)), ["a", "b"], "they share an entity");
    fs::rename(&away, path("a")).unwrap();
    assert!(ok(rt.reload_if_changed()).is_empty());
    {
        let b = rt.bridge().lock().unwrap();
        let cow = &b.registry.entities["x:cow"];
        assert!(!cow.on_tick.is_empty() && !cow.on_hurt.is_empty());
    }

    // One that stays away is unloaded by the next check.
    fs::remove_file(path("a")).unwrap();
    rt.reload_if_changed().unwrap();
    assert_eq!(rt.reload_targets(), [("b".to_owned(), vec![])]);
    assert!(rt.bridge().lock().unwrap().registry.entities["x:cow"].on_tick.is_empty());
}
