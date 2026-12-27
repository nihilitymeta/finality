//! Finality-owned: fetches the newest Finality game build from this repository's GitHub releases, so the Versions
//! page can offer it (the player still has to trust it, as for any imported build: `build_import`).
use std::io::Read;
use std::path::{Path, PathBuf};

/// The repository whose releases hold Finality builds.
pub const REPO: &str = "nihilitymeta/finality";

/// The release file this platform imports.
#[cfg(windows)]
pub const ASSET: &str = "horizon-finality-windows-x64.zip";
#[cfg(not(windows))]
pub const ASSET: &str = "horizon-finality-linux-x86_64.tar.gz";

/// The most a release listing or a build may be.
pub(crate) const MAX_LIST: u64 = 16 << 20;
pub(crate) const MAX_BUILD: u64 = 1 << 30;

/// The most recently published release (tag and https address) that has `asset`, from the releases listing `json`.
/// GitHub does not list releases by publish time (`finality-dev-4` comes before `finality-dev-10`), so `published_at`
/// decides. Drafts are skipped and the address must be one of this repository's own release downloads.
pub(crate) fn newest_release_with(json: &[u8], asset: &str) -> Result<(String, String), String> {
    let releases: serde_json::Value = serde_json::from_slice(json)
        .map_err(|e| format!("GitHub's releases list is unreadable: {e}"))?;
    let prefix = format!("https://github.com/{REPO}/releases/download/");
    releases
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["draft"].as_bool() != Some(true))
        .filter_map(|r| {
            let url = r["assets"]
                .as_array()?
                .iter()
                .find(|a| a["name"].as_str() == Some(asset))?["browser_download_url"]
                .as_str()?;
            url.starts_with(&prefix).then_some((
                // RFC 3339 in UTC, so the text orders as the time does.
                r["published_at"].as_str()?,
                r["tag_name"].as_str()?,
                url,
            ))
        })
        .max_by_key(|(published, _, _)| *published)
        .map(|(_, tag, url)| (tag.to_owned(), url.to_owned()))
        .ok_or_else(|| format!("No Finality release with {asset} was found in {REPO}."))
}

/// The newest release with `asset`, if it came out after the release `own`. A launcher whose own release is not listed
/// (far down the list, or withdrawn) takes the newest there is.
pub(crate) fn newer_release_with(json: &[u8], asset: &str, own: &str) -> Result<Option<(String, String)>, String> {
    let releases: serde_json::Value = serde_json::from_slice(json)
        .map_err(|e| format!("GitHub's releases list is unreadable: {e}"))?;
    let published = |tag: &str| {
        let releases = releases.as_array().into_iter().flatten();
        releases.filter(|r| r["draft"].as_bool() != Some(true)).find(|r| r["tag_name"] == tag)?["published_at"].as_str()
    };
    let Ok((tag, url)) = newest_release_with(json, asset) else {
        return Ok(None);
    };
    // RFC 3339 in UTC, so the text orders as the time does.
    let newer = tag != own && published(own).is_none_or(|own| published(&tag) > Some(own));
    Ok(newer.then_some((tag, url)))
}

/// The https address of this platform's game build in the newest release that has one.
fn newest_asset_url(json: &[u8]) -> Result<String, String> {
    newest_release_with(json, ASSET).map(|(_, url)| url)
}

/// The releases listing of [`REPO`], as GitHub's API gives it.
pub(crate) fn releases_json() -> Result<Vec<u8>, String> {
    let list_url = format!("https://api.github.com/repos/{REPO}/releases?per_page=100");
    let listing = crate::dist::open(&list_url)?.ok_or_else(|| {
        format!("{REPO} has no releases that can be read (is the repository public?).")
    })?;
    read_limited(listing, MAX_LIST, "The releases list")
}

/// A file of at most `limit` bytes from `url` (https, through the player's proxy).
pub(crate) fn download_bytes(url: &str, limit: u64, what: &str) -> Result<Vec<u8>, String> {
    let response = crate::dist::open(url)?.ok_or_else(|| format!("{url} was not found."))?;
    read_limited(response, limit, what)
}

fn read_limited(response: ureq::Response, limit: u64, what: &str) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{what}: {e}"))?;
    if bytes.len() as u64 > limit {
        return Err(format!("{what} is larger than expected."));
    }
    Ok(bytes)
}

/// Where a downloaded build waits to be imported. In the launcher's own folder: in the shared one for temporary files
/// someone else could put another build in its place meanwhile.
fn download_dir() -> PathBuf {
    crate::backend::data_dir().join("finality-download")
}

/// Removes a downloaded build, once it is imported or the player said no.
pub fn discard_download() {
    let _ = std::fs::remove_dir_all(download_dir());
}

/// Downloads the newest Finality build for this platform and returns its path, named as released
/// (`horizon-finality-…`) so the import shows it as Finality. Ends with [`discard_download`].
pub fn download_latest() -> Result<PathBuf, String> {
    let url = newest_asset_url(&releases_json()?)?;
    let bytes = download_bytes(&url, MAX_BUILD, ASSET)?;
    discard_download();
    let dir = download_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(ASSET);
    std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// The most a build with all its game files may unpack to.
const MAX_UNPACKED: u64 = 2 << 30;

/// The folder of the build at `path` that holds all its game files, so that it needs no installed base: a Finality
/// release brings along what a Nightly has beside the game. An archive is unpacked into `scratch`; a program is looked
/// at where it lies. None when there are only programs, or files for another Minecraft version than the program's.
pub fn own_files(path: &Path, scratch: &Path, minecraft: Option<&str>) -> Result<Option<PathBuf>, String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
    let error = |e: &dyn std::fmt::Display| format!("{name}: {e}");
    let folders: Vec<PathBuf> = if [".zip", ".tar.gz", ".tgz"].iter().any(|end| name.ends_with(end)) {
        let file = std::fs::File::open(path).map_err(|e| error(&e))?;
        if name.ends_with(".zip") {
            unzip(file, scratch).map_err(|e| error(&e))?;
        } else {
            let unpacked = flate2::read::GzDecoder::new(file).take(MAX_UNPACKED);
            // Keeps to `scratch`, whatever the entries are called.
            tar::Archive::new(unpacked).unpack(scratch).map_err(|e| error(&e))?;
        }
        let inside = std::fs::read_dir(scratch).map_err(|e| error(&e))?.flatten().map(|entry| entry.path());
        std::iter::once(scratch.to_owned()).chain(inside).collect()
    } else {
        // The Flatpak names its game by a link.
        let program = path.canonicalize().map_err(|e| error(&e))?;
        program.parent().map(Path::to_owned).into_iter().collect()
    };
    let version = |folder: &Path| -> Option<String> {
        let lock = std::fs::read(folder.join("research-lock.json")).ok()?;
        let lock: serde_json::Value = serde_json::from_slice(&lock).ok()?;
        lock["minecraft"]["version"].as_str().map(str::to_owned)
    };
    let prepare = format!("horizon-prepare{}", std::env::consts::EXE_SUFFIX);
    Ok(folders.into_iter().find(|folder| {
        folder.join(crate::backend::CLIENT).is_file()
            && folder.join(&prepare).is_file()
            && folder.join("exporters/manifest.json").is_file()
            && version(folder).is_some_and(|version| minecraft.is_none_or(|minecraft| minecraft == version))
    }))
}

fn unzip(file: std::fs::File, to: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let mut zip = horizon_port_pack::zip_intake::open(file)?;
    let mut left = MAX_UNPACKED;
    for i in 0..zip.len() {
        let entry = zip.by_index(i)?;
        let Some(path) = entry.enclosed_name().map(|name| to.join(name)).filter(|_| entry.is_file()) else {
            continue;
        };
        std::fs::create_dir_all(path.parent().unwrap_or(to))?;
        let copied = std::io::copy(&mut entry.take(left), &mut std::fs::File::create(&path)?)?;
        left -= copied;
        if left == 0 {
            return Err("it is larger than expected".into());
        }
    }
    Ok(())
}

/// The Minecraft version the game program `bytes` plays, as it says itself (`--launch-api`); None when it does not
/// start or answer. Only for a program the player trusts: this runs it.
pub fn minecraft_of(bytes: &[u8]) -> Option<String> {
    let dir = tempfile::tempdir().ok()?;
    let program = dir.path().join(crate::backend::CLIENT);
    std::fs::write(&program, bytes).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).ok()?;
    }
    let output = std::process::Command::new(&program)
        .arg("--launch-api")
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    minecraft_in(&output.stdout)
}

/// The Minecraft version a `--launch-api` reply names.
pub fn minecraft_in(reply: &[u8]) -> Option<String> {
    let reply: serde_json::Value = serde_json::from_slice(reply).ok()?;
    reply["minecraft"].as_str().map(str::to_owned)
}

/// Those of `installed` whose game files (`game_version`) are for the Minecraft version `program` plays: the game
/// refuses to start on another version's. All of them when the program does not say.
pub fn fitting(
    installed: Vec<String>,
    program: Option<&str>,
    game_version: impl Fn(&str) -> String,
) -> Vec<String> {
    let Some(program) = program else {
        return installed;
    };
    installed
        .into_iter()
        .filter(|tag| game_version(tag) == program)
        .collect()
}

/// What to tell a player whose build has no installed version with game files for its Minecraft version.
pub fn no_base_for(file: &str, minecraft: &str) -> String {
    format!(
        "{file} plays Minecraft {minecraft}, and no installed version has its game files. Install a Horizon release \
         or Nightly for Minecraft {minecraft} on the Versions page, or get a newer Finality build."
    )
}

/// Why imported build `tag` can't start, if its program (`reply`: its `--launch-api` answer) plays another Minecraft
/// version than the game files it was imported on.
pub fn mismatch(reply: &[u8], game_files: &str) -> Option<String> {
    let minecraft = minecraft_in(reply)?;
    (minecraft != game_files).then(|| {
        format!(
            "This build plays Minecraft {minecraft}, but it was imported on game files of Minecraft {game_files}. \
             Remove it on the Versions page and import it again on a version for Minecraft {minecraft}, or get a \
             newer Finality build."
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_is_only_imported_on_its_own_minecraft_version() {
        let installed = || vec!["v26.3".to_owned(), "nightly".to_owned()];
        let version = |tag: &str| if tag == "nightly" { "26.4.1" } else { "26.3" }.to_owned();
        assert_eq!(fitting(installed(), Some("26.4.1"), version), ["nightly"]);
        assert_eq!(fitting(installed(), Some("26.3"), version), ["v26.3"]);
        assert!(fitting(installed(), Some("26.5"), version).is_empty());
        // A program too old to say keeps the choice it always had.
        assert_eq!(fitting(installed(), None, version), installed());
    }

    #[test]
    fn a_build_on_other_game_files_says_so() {
        let reply = br#"{"launch_api":"0.1.1","minecraft":"26.3"}"#;
        assert_eq!(mismatch(reply, "26.3"), None);
        let why = mismatch(reply, "26.4.1").unwrap();
        assert!(why.contains("26.3") && why.contains("26.4.1"), "{why}");
        assert_eq!(mismatch(b"not json", "26.4.1"), None);
        assert_eq!(mismatch(b"{}", "26.4.1"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_program_is_asked_for_its_minecraft_version() {
        let program = b"#!/bin/sh\n[ \"$1\" = --launch-api ] && echo '{\"minecraft\":\"26.4.1\"}'\n";
        assert_eq!(minecraft_of(program).as_deref(), Some("26.4.1"));
        assert_eq!(minecraft_of(b"#!/bin/sh\nexit 1\n"), None);
        assert_eq!(minecraft_of(b"no program"), None);
    }

    /// The API follows a moved repository, but names its new address in every download.
    #[test]
    fn releases_of_the_repository_as_it_is_called_now_are_taken() {
        let url = "https://github.com/nihilitymeta/finality/releases/download/finality-2026-12-21-2/a.zip";
        let json = serde_json::json!([{ "tag_name": "finality-2026-12-21-2", "published_at": "2026-12-22T00:31:34Z",
            "assets": [{ "name": "a.zip", "browser_download_url": url }] }]);
        let (_, found) = newest_release_with(json.to_string().as_bytes(), "a.zip").unwrap();
        assert_eq!(found, url);
    }

    #[test]
    fn the_newest_release_with_this_platforms_file_is_chosen() {
        let url = format!("https://github.com/{REPO}/releases/download/finality-dev-2/{ASSET}");
        let json = serde_json::json!([
            { "draft": true, "tag_name": "finality-dev-3", "published_at": "2026-12-03T00:00:00Z", "assets": [{ "name": ASSET, "browser_download_url": "https://github.com/x/y/releases/download/t/a" }] },
            { "draft": false, "tag_name": "finality-dev-2", "published_at": "2026-12-02T00:00:00Z", "assets": [{ "name": "other.zip", "browser_download_url": "https://github.com/x/y/z" }] },
            { "draft": false, "tag_name": "finality-dev-2", "published_at": "2026-12-02T00:00:00Z", "assets": [{ "name": ASSET, "browser_download_url": url }] },
            { "draft": false, "tag_name": "finality-dev-1", "published_at": "2026-12-01T00:00:00Z", "assets": [{ "name": ASSET, "browser_download_url": "https://example.com/older" }] },
        ]);
        assert_eq!(newest_asset_url(json.to_string().as_bytes()).unwrap(), url);
    }

    #[test]
    fn the_release_tag_comes_with_the_address() {
        let url = format!("https://github.com/{REPO}/releases/download/finality-dev-9/a.zip");
        let json = serde_json::json!([
            { "draft": false, "tag_name": "finality-dev-9", "published_at": "2026-12-09T00:00:00Z", "assets": [{ "name": "a.zip", "browser_download_url": url }] },
        ]);
        let (tag, found) = newest_release_with(json.to_string().as_bytes(), "a.zip").unwrap();
        assert_eq!((tag.as_str(), found), ("finality-dev-9", url));
    }

    #[test]
    fn publish_time_decides_not_the_listing_order() {
        let release = |tag: &str, published: &str| {
            let url = format!("https://github.com/{REPO}/releases/download/{tag}/a.zip");
            serde_json::json!({ "tag_name": tag, "published_at": published,
                "assets": [{ "name": "a.zip", "browser_download_url": url }] })
        };
        // The order GitHub gives: by tag name, backwards.
        let json = serde_json::json!([
            release("finality-main-linux-1", "2026-12-21T20:05:24Z"),
            release("finality-dev-4", "2026-12-21T20:54:10Z"),
            release("finality-dev-10", "2026-12-23T09:00:00Z"),
        ]);
        let (tag, _) = newest_release_with(json.to_string().as_bytes(), "a.zip").unwrap();
        assert_eq!(tag, "finality-dev-10");
    }

    /// Most releases hold only the game, and a launcher must never go back to an older one.
    #[test]
    fn a_launcher_only_goes_forward() {
        let release = |tag: &str, published: &str, asset: &str| {
            let url = format!("https://github.com/{REPO}/releases/download/{tag}/{asset}");
            serde_json::json!({ "tag_name": tag, "published_at": published,
                "assets": [{ "name": asset, "browser_download_url": url }] })
        };
        let list = |releases: &[serde_json::Value]| serde_json::to_vec(releases).unwrap();
        let old = release("old", "2026-12-01T00:00:00Z", "launcher");
        let own = release("own", "2026-12-10T00:00:00Z", "launcher");
        let game = release("game", "2026-12-20T00:00:00Z", "game");
        let new = release("new", "2026-12-24T00:00:00Z", "launcher");
        let newer = |releases: &[serde_json::Value]| {
            newer_release_with(&list(releases), "launcher", "own").unwrap().map(|(tag, _)| tag)
        };
        assert_eq!(newer(&[old.clone(), own.clone(), game.clone(), new.clone()]).as_deref(), Some("new"));
        assert_eq!(newer(&[game.clone(), own.clone(), old.clone()]), None);
        // The files of its own release were taken down.
        let bare = serde_json::json!({ "tag_name": "own", "published_at": "2026-12-10T00:00:00Z", "assets": [] });
        assert_eq!(newer(&[bare, old]), None);
        assert_eq!(newer(&[game]), None, "nothing to update to is no failure");
        assert_eq!(newer(&[new]).as_deref(), Some("new"));
        assert!(newer_release_with(b"not json", "launcher", "own").is_err());
    }

    #[test]
    fn a_file_from_another_repository_is_refused() {
        let json = serde_json::json!([
            { "draft": false, "assets": [{ "name": ASSET, "browser_download_url": "https://evil.example/releases/download/t/a" }] },
        ]);
        assert!(newest_asset_url(json.to_string().as_bytes()).is_err());
        assert!(newest_asset_url(b"[]").is_err());
        assert!(newest_asset_url(b"not json").is_err());
    }
}
