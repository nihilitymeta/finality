//! Mod-bundled Luau script discovery and loading.
//!
//! Each enabled mod may ship scripts under `scripts/` (`.luau` or `.lua`) inside
//! either an unpacked mod folder (hot-reloadable via mtime/hash checks) or a `.hmod`
//! zip archive (reloaded from disk on `/scripts reload`).

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// One installed mod package supplying bundled scripts.
#[derive(Clone, Debug)]
pub struct ScriptPackage {
    pub mod_id: String,
    pub path: PathBuf,
}

/// One discovered script file, keyed by its normalized module path relative to `scripts/`
/// without extension (e.g. `"init"`, `"finality/senses"`, `"finality/goals/avoidance"`).
#[derive(Clone, Debug)]
pub struct LoadedScript {
    pub mod_id: String,
    pub module_name: String,
    pub archive_path: String,
    pub source: String,
    /// Why the file could not be read. Only whoever loads it is told.
    pub unreadable: Option<String>,
}

impl LoadedScript {
    /// The script's key in [`ScriptBundle::modules`].
    pub fn key(&self) -> String {
        format!("{}:{}", self.mod_id, self.module_name)
    }

    /// The name error messages show.
    pub fn chunk_name(&self) -> String {
        format!("@{}/{}", self.mod_id, self.archive_path)
    }
}

/// All scripts discovered across enabled mod packages.
#[derive(Clone, Debug, Default)]
pub struct ScriptBundle {
    /// All modules by `<mod_id>:<module_name>`. `init` is a mod's entry script.
    pub modules: BTreeMap<String, LoadedScript>,
    /// Mod ids in load order.
    pub package_order: Vec<String>,
}

impl ScriptBundle {
    /// Takes the scripts that `pick` selects from `next`, leaving the others as they are.
    pub fn replace(&mut self, next: &ScriptBundle, pick: impl Fn(&LoadedScript) -> bool) {
        self.modules.retain(|_, script| !pick(script));
        let new = next.modules.iter().filter(|(_, script)| pick(script));
        self.modules.extend(new.map(|(key, script)| (key.clone(), script.clone())));
    }

    /// Resolves a module name from `require(...)` (supporting `@<mod_id>/<path>` and `@<path>`).
    pub fn resolve(&self, current_mod: Option<&str>, raw: &str) -> Option<&LoadedScript> {
        let stripped = raw.strip_prefix('@').unwrap_or(raw);
        let normalized = stripped
            .trim_start_matches('/')
            .strip_suffix(".luau")
            .or_else(|| stripped.trim_start_matches('/').strip_suffix(".lua"))
            .unwrap_or(stripped.trim_start_matches('/'))
            .replace('\\', "/");

        // Exact key `<mod_id>:<path>` if caller specified `@<mod_id>/<path>`.
        if let Some((prefix, rest)) = normalized.split_once('/') {
            let scoped = format!("{prefix}:{rest}");
            if let Some(script) = self.modules.get(&scoped) {
                return Some(script);
            }
        }
        // Prefer same mod's namespace.
        if let Some(mod_id) = current_mod {
            let scoped = format!("{mod_id}:{normalized}");
            if let Some(script) = self.modules.get(&scoped) {
                return Some(script);
            }
        }
        // Fallback: first matching bare module name across loaded mods.
        self.modules
            .values()
            .find(|s| s.module_name == normalized || s.module_name == format!("{normalized}/init"))
    }
}

/// Loads all `scripts/*.luau` and `scripts/*.lua` files from each package. What can't be read becomes an error of the
/// script it is, or of the mod's `init` for a whole package, and stops no other mod.
pub fn load_bundle(packages: &[ScriptPackage]) -> ScriptBundle {
    let mut bundle = ScriptBundle::default();

    for pkg in packages {
        let files = if pkg.path.is_dir() {
            read_folder_scripts(&pkg.path)
        } else if pkg.path.is_file() {
            read_zip_scripts(&pkg.path)
        } else {
            continue;
        };
        let files = files.unwrap_or_else(|err| vec![("scripts/init.luau".to_owned(), Err(err))]);

        for (rel_path, source) in files {
            let Some(module_name) = script_module_name(&rel_path) else {
                continue;
            };
            let key = format!("{}:{module_name}", pkg.mod_id);
            let (source, unreadable) = match source {
                Ok(source) => (source, None),
                Err(err) => (String::new(), Some(err)),
            };
            bundle.modules.insert(
                key,
                LoadedScript { mod_id: pkg.mod_id.clone(), module_name, archive_path: rel_path, source, unreadable },
            );
        }

        bundle.package_order.push(pkg.mod_id.clone());
    }

    bundle
}

/// A script's path in its package, and its text or why it could not be read.
type ScriptFile = (String, Result<String, String>);

/// Converts `"scripts/foo/bar.luau"` -> `Some("foo/bar")`.
fn script_module_name(rel_path: &str) -> Option<String> {
    let normalized = rel_path.replace('\\', "/");
    let inner = normalized.strip_prefix("scripts/")?;
    let stem = inner
        .strip_suffix(".luau")
        .or_else(|| inner.strip_suffix(".lua"))?;
    if stem.is_empty() || stem.contains("..") {
        return None;
    }
    Some(stem.to_owned())
}

fn read_folder_scripts(root: &Path) -> Result<Vec<ScriptFile>, String> {
    let scripts_dir = root.join("scripts");
    if !scripts_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    walk_scripts(root, &scripts_dir, &mut out)?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn walk_scripts(root: &Path, dir: &Path, out: &mut Vec<ScriptFile>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if meta.is_dir() {
            walk_scripts(root, &path, out)?;
        } else if meta.is_file() {
            let ext_ok = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("luau") || e.eq_ignore_ascii_case("lua"));
            if !ext_ok {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            let source = fs::read_to_string(&path).map_err(|e| format!("{rel}: {e}"));
            out.push((rel, source));
        }
    }
    Ok(())
}

fn read_zip_scripts(path: &Path) -> Result<Vec<ScriptFile>, String> {
    let file = fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = Vec::new();
    for i in 0..zip.len() {
        let mut entry = zip
            .by_index(i)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().map_err(|e| format!("{}: {e}", path.display()))?.replace('\\', "/");
        if !name.starts_with("scripts/") {
            continue;
        }
        let is_script = name.ends_with(".luau") || name.ends_with(".lua");
        if !is_script {
            continue;
        }
        let mut source = String::new();
        let read = entry.read_to_string(&mut source).map_err(|e| format!("{name}: {e}"));
        out.push((name, read.map(|_| source)));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Largest font or image read from a package.
const MAX_ASSET_BYTES: u64 = 32 * 1024 * 1024;

/// Reads one file by its package-relative path from an unpacked mod folder or a `.hmod`.
pub fn read_package_file(package: &Path, rel_path: &str) -> Option<Vec<u8>> {
    let plain = Path::new(rel_path)
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)));
    if !plain {
        return None;
    }
    let mut bytes = Vec::new();
    if package.is_dir() {
        let file = fs::File::open(package.join(rel_path)).ok()?;
        file.take(MAX_ASSET_BYTES + 1).read_to_end(&mut bytes).ok()?;
    } else {
        let mut zip = zip::ZipArchive::new(fs::File::open(package).ok()?).ok()?;
        let entry = zip.by_name(rel_path).ok()?;
        entry.take(MAX_ASSET_BYTES + 1).read_to_end(&mut bytes).ok()?;
    }
    (bytes.len() as u64 <= MAX_ASSET_BYTES).then_some(bytes)
}
