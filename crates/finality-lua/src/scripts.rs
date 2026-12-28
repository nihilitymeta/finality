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
    load_bundle_cached(packages, &mut ArchiveCache::default())
}

/// Snapshots belong to a runtime, not the live bundle: failed scripts must also be remembered.
#[derive(Default)]
pub(crate) struct ArchiveCache(BTreeMap<PathBuf, (FileStamp, Vec<ScriptFile>)>);

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: u128,
    identity: FileIdentity,
}

#[cfg(unix)]
type FileIdentity = (u64, u64, i64, i64);
#[cfg(windows)]
type FileIdentity = (u32, u64);
#[cfg(not(any(unix, windows)))]
type FileIdentity = ();

#[cfg(not(windows))]
fn package_metadata(path: &Path) -> Option<(bool, bool, Option<FileStamp>)> {
    let metadata = fs::metadata(path).ok()?;
    #[cfg(unix)]
    let stamp = {
        use std::os::unix::fs::MetadataExt;
        metadata.modified().ok().and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|modified| FileStamp {
                len: metadata.len(), modified: modified.as_nanos(),
                identity: (metadata.dev(), metadata.ino(), metadata.ctime(), metadata.ctime_nsec()),
            })
    };
    #[cfg(not(unix))]
    let stamp = None; // No reliable replacement identity on this platform.
    Some((metadata.is_dir(), metadata.is_file(), stamp))
}

#[cfg(windows)]
fn package_metadata(path: &Path) -> Option<(bool, bool, Option<FileStamp>)> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS,
        GetFileInformationByHandle,
    };
    // A zero-access handle can query files and folders, sharing deletes with mod installers.
    let file = fs::File::options().read(true).access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path).ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // The handle stays open for the query; all fields describe the same file.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut info) } == 0 {
        return None;
    }
    let is_dir = info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
    let stamp = FileStamp {
        len: (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
        modified: u128::from((u64::from(info.ftLastWriteTime.dwHighDateTime) << 32)
            | u64::from(info.ftLastWriteTime.dwLowDateTime)),
        identity: (info.dwVolumeSerialNumber,
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow)),
    };
    Some((is_dir, !is_dir, Some(stamp)))
}

pub(crate) fn load_bundle_cached(packages: &[ScriptPackage], cache: &mut ArchiveCache) -> ScriptBundle {
    let mut bundle = ScriptBundle::default();
    for pkg in packages {
        let files = match package_metadata(&pkg.path) {
            Some((true, _, _)) => {
                cache.0.remove(&pkg.path);
                read_folder_scripts(&pkg.path)
            }
            Some((_, true, stamp)) => {
                if let Some((_, files)) = cache.0.get(&pkg.path).filter(|(old, _)| Some(old) == stamp.as_ref()) {
                    Ok(files.clone())
                } else {
                    cache.0.remove(&pkg.path);
                    let files = read_zip_scripts(&pkg.path);
                    // Do not cache partial reads or a file replaced while it was being read.
                    if let (Some(stamp), Ok(files)) = (stamp, &files) {
                        if files.iter().all(|(_, source)| source.is_ok())
                            && package_metadata(&pkg.path).and_then(|(_, _, stamp)| stamp).as_ref() == Some(&stamp)
                        {
                            cache.0.insert(pkg.path.clone(), (stamp, files.clone()));
                        }
                    }
                    files
                }
            }
            _ => {
                cache.0.remove(&pkg.path);
                continue;
            }
        };
        let files = files.unwrap_or_else(|err| vec![("scripts/init.luau".to_owned(), Err(err))]);
        for (rel_path, source) in files {
            let Some(module_name) = script_module_name(&rel_path) else { continue };
            let key = format!("{}:{module_name}", pkg.mod_id);
            let (source, unreadable) = match source {
                Ok(source) => (source, None),
                Err(err) => (String::new(), Some(err)),
            };
            bundle.modules.insert(key, LoadedScript {
                mod_id: pkg.mod_id.clone(), module_name, archive_path: rel_path, source, unreadable,
            });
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
        let name = zip.name_for_index(i).expect("index is in range")
            .map_err(|e| format!("{}: {e}", path.display()))?.replace('\\', "/");
        if !name.starts_with("scripts/") {
            continue;
        }
        let is_script = name.ends_with(".luau") || name.ends_with(".lua");
        if !is_script {
            continue;
        }
        let mut entry = zip.by_index(i).map_err(|e| format!("{}: {e}", path.display()))?;
        if entry.is_dir() { continue; }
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

#[cfg(test)]
mod archive_cache_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn unchanged_archive_uses_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mod.hmod");
        let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        zip.start_file("scripts/init.luau", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"return 1").unwrap();
        zip.finish().unwrap();
        let packages = [ScriptPackage { mod_id: "test".into(), path: path.clone() }];
        let mut cache = ArchiveCache::default();
        assert_eq!(load_bundle_cached(&packages, &mut cache).modules["test:init"].source, "return 1");
        // A sentinel in the snapshot proves the unchanged path does not reread the archive.
        cache.0.get_mut(&path).unwrap().1[0].1 = Ok("cached".into());
        assert_eq!(load_bundle_cached(&packages, &mut cache).modules["test:init"].source, "cached");
    }

    #[test]
    fn ignores_broken_local_headers_outside_scripts() {
        use std::io::{Seek, SeekFrom};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mod.hmod");
        let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        zip.start_file("assets/ignored.bin", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"irrelevant").unwrap();
        zip.start_file("scripts/init.luau", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"return 2").unwrap();
        zip.finish().unwrap();
        let mut file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(b"bad!").unwrap();
        drop(file);
        let files = read_zip_scripts(&path).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].1.as_deref(), Ok("return 2"));
    }

}
