//! Finality-owned: the launcher updates itself from this repository's releases (`finality_build::REPO`), where upstream's
//! signed update route (`backend::self_update_allowed`, off in Finality builds) would install upstream's launcher.
//!
//! A Finality launcher is built with the release's tag in `FINALITY_LAUNCHER_TAG`. At start, in the background, it
//! reads the releases list; when a release with this platform's launcher archive came out after its own it
//! downloads it and puts it in place of this launcher (the running process keeps working; the next start is the new
//! launcher, `backend::place_staged`). The version line says which build runs and which one waits for a restart.
//! Unsigned: the archive comes over https from this repository's own release downloads, nothing signs it.
use crate::backend::{self, Staged};
use std::io::Read;
use std::sync::Mutex;

/// This launcher's release tag (`finality-dev-12`), set when it was built by `finality-windows.yml`.
pub fn own_tag() -> Option<&'static str> {
    option_env!("FINALITY_LAUNCHER_TAG").filter(|t| !t.is_empty())
}

/// The launcher archive of this platform in a release, and the file in it that is the launcher.
#[cfg(windows)]
const ARCHIVE: (&str, &str) = ("horizon-launcher-windows-x64.zip", "horizon-launcher.exe");
#[cfg(not(windows))]
const ARCHIVE: (&str, &str) = ("horizon-launcher-linux-x86_64.tar.gz", "horizon-launcher");

/// The AppImage release file, which an AppImage launcher is replaced by whole.
#[cfg(not(windows))]
const APPIMAGE: &str = "horizon-launcher-linux-x86_64.AppImage";

/// The release file this launcher installs from, and the file in it that is the launcher (the file itself for an
/// AppImage, which is replaced as a whole).
fn archive() -> (&'static str, &'static str) {
    #[cfg(not(windows))]
    if backend::appimage_path().is_some() {
        return (APPIMAGE, APPIMAGE);
    }
    ARCHIVE
}

/// What the last check found: the tag now in place, once an update was put there.
static PLACED: Mutex<Option<String>> = Mutex::new(None);
static NOTE: Mutex<Option<String>> = Mutex::new(None);

/// `backend::VERSION`, with the Finality build it is: `0.2.0 · Finality finality-dev-12`, and when a newer one was
/// installed meanwhile `… · finality-dev-14 after restart`.
pub fn version_label() -> String {
    let Some(own) = own_tag() else {
        return backend::VERSION.to_owned();
    };
    let mut label = format!("{} · Finality {own}", backend::VERSION);
    if let Some(placed) = PLACED.lock().unwrap_or_else(|e| e.into_inner()).as_deref() {
        label.push_str(&format!(" · {placed} after restart"));
    } else if let Some(note) = NOTE.lock().unwrap_or_else(|e| e.into_inner()).as_deref() {
        label.push_str(&format!(" · {note}"));
    }
    label
}

fn note(text: impl Into<String>) {
    *NOTE.lock().unwrap_or_else(|e| e.into_inner()) = Some(text.into());
}

/// Whether this launcher may replace itself from the releases: a Finality build, not a debug build, not owned by a
/// package manager or an AppImage (their files aren't ours to swap), `HORIZON_LAUNCHER_NO_SELF_UPDATE` unset.
fn allowed() -> bool {
    own_tag().is_some()
        && !cfg!(debug_assertions)
        && std::env::var_os("HORIZON_LAUNCHER_NO_SELF_UPDATE").is_none()
        && !std::path::Path::new("/.flatpak-info").exists()
        && !backend::package_managed_launcher()
        && !backend::cannot_replace_itself()
        && !cfg!(not(any(windows, all(target_os = "linux", target_arch = "x86_64"))))
}

/// The launcher binary inside the downloaded archive.
fn extract(
    (name, binary): (&str, &str),
    archive: &[u8],
    to: &std::path::Path,
) -> Result<(), String> {
    let mut found = Vec::new();
    if name == binary {
        // An AppImage: the file is the launcher.
        found.extend_from_slice(archive);
    } else if name.ends_with(".zip") {
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(archive))
            .map_err(|e| format!("{name}: {e}"))?;
        zip.by_name(binary)
            .map_err(|e| format!("{name} holds no {binary}: {e}"))?
            .take(backend_limit())
            .read_to_end(&mut found)
            .map_err(|e| format!("{name}: {e}"))?;
    } else {
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
        let mut entries = tar.entries().map_err(|e| format!("{name}: {e}"))?;
        let mut entry = entries
            .find_map(|e| {
                e.ok()
                    .filter(|e| e.path().is_ok_and(|p| p.file_name() == Some(binary.as_ref())))
            })
            .ok_or_else(|| format!("{name} holds no {binary}"))?;
        entry
            .by_ref()
            .take(backend_limit())
            .read_to_end(&mut found)
            .map_err(|e| format!("{name}: {e}"))?;
    }
    let elf_or_pe = found.starts_with(b"MZ") || found.starts_with(b"\x7fELF");
    if found.len() as u64 >= backend_limit() || found.len() < 1 << 20 || !elf_or_pe {
        return Err(format!("{binary} in {name} is not a launcher."));
    }
    std::fs::write(to, found).map_err(|e| format!("{}: {e}", to.display()))
}

fn backend_limit() -> u64 {
    512 << 20
}

/// Checks the releases and, when a newer launcher is out, installs it. `Ok(Some(tag))` when one was put in place.
pub fn update_now() -> Result<Option<String>, String> {
    let own = own_tag().ok_or("This is not a Finality launcher.")?;
    let release = archive();
    let releases = crate::finality_build::releases_json()?;
    let Some((tag, url)) = crate::finality_build::newer_release_with(&releases, release.0, own)? else {
        return Ok(None);
    };
    let archive = crate::finality_build::download_bytes(
        &url,
        crate::finality_build::MAX_BUILD,
        release.0,
    )?;
    let work = backend::update_work_dir().join(format!("finality-{}", std::process::id()));
    std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    let payload = work.join(release.1);
    let placed = extract(release, &archive, &payload).and_then(|()| {
        let target = backend::update_target();
        let _lock = backend::lock_update(&backend::update_lock_file(&target))?;
        backend::place_staged(&Staged {
            tag: tag.clone(),
            payload: payload.clone(),
            sha256: String::new(),
        })
    });
    let _ = std::fs::remove_dir_all(&work);
    placed.map(|()| Some(tag))
}

/// At start: looks for a newer Finality launcher on a thread and installs it for the next start.
pub fn start_background_update() {
    if !allowed() {
        return;
    }
    std::thread::spawn(|| match update_now() {
        Ok(Some(tag)) => *PLACED.lock().unwrap_or_else(|e| e.into_inner()) = Some(tag),
        Ok(None) => {}
        Err(error) => note(format!("update check failed: {error}")),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_launcher_built_elsewhere_is_not_a_finality_launcher() {
        // Tests are not built by finality-windows.yml: no tag, so the plain version and no update.
        if own_tag().is_none() {
            assert_eq!(version_label(), backend::VERSION);
            assert!(!allowed());
            assert!(update_now().is_err());
        }
    }

    #[test]
    fn a_tiny_file_is_not_a_launcher() {
        let dir = std::env::temp_dir().join(format!("finality-extract-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut zip = Vec::new();
        {
            use std::io::Write;
            let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut zip));
            w.start_file(ARCHIVE.1, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(b"MZ").unwrap();
            w.finish().unwrap();
        }
        if ARCHIVE.0.ends_with(".zip") {
            assert!(extract(ARCHIVE, &zip, &dir.join("x")).is_err());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
