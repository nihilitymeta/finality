//! Finality-owned: fetches the newest Finality game build from this repository's GitHub releases, so the Versions
//! page can offer it (the player still has to trust it, as for any imported build: `build_import`).
use std::io::Read;
use std::path::PathBuf;

/// The repository whose releases hold Finality builds.
pub const REPO: &str = "whos-carmen/finality";

/// The release file this platform imports.
#[cfg(windows)]
pub const ASSET: &str = "horizon-finality-windows-x64.zip";
#[cfg(not(windows))]
pub const ASSET: &str = "horizon-finality-linux-x86_64.tar.gz";

/// The most a release listing or a build may be.
const MAX_LIST: u64 = 4 << 20;
const MAX_BUILD: u64 = 1 << 30;

/// The https address of this platform's file in the newest release that has one, from the releases listing `json`.
fn newest_asset_url(json: &[u8]) -> Result<String, String> {
    let releases: serde_json::Value =
        serde_json::from_slice(json).map_err(|e| format!("GitHub's releases list is unreadable: {e}"))?;
    let prefix = format!("https://github.com/{REPO}/releases/download/");
    releases
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["draft"].as_bool() != Some(true))
        .flat_map(|r| r["assets"].as_array().into_iter().flatten())
        .find(|a| a["name"].as_str() == Some(ASSET))
        .and_then(|a| a["browser_download_url"].as_str())
        .filter(|url| url.starts_with(&prefix))
        .map(str::to_owned)
        .ok_or_else(|| format!("No Finality release with {ASSET} was found in {REPO}."))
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

/// Downloads the newest Finality build for this platform into a scratch folder and returns its path, named as
/// released (`horizon-finality-…`) so the import shows it as Finality.
pub fn download_latest() -> Result<PathBuf, String> {
    let list_url = format!("https://api.github.com/repos/{REPO}/releases?per_page=20");
    let listing = crate::dist::open(&list_url)?
        .ok_or_else(|| format!("{REPO} has no releases that can be read (is the repository public?)."))?;
    let url = newest_asset_url(&read_limited(listing, MAX_LIST, "The releases list")?)?;
    let build = crate::dist::open(&url)?.ok_or_else(|| format!("{url} was not found."))?;
    let bytes = read_limited(build, MAX_BUILD, ASSET)?;
    let dir = std::env::temp_dir().join(format!("finality-download-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(ASSET);
    std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_release_with_this_platforms_file_is_chosen() {
        let url = format!("https://github.com/{REPO}/releases/download/finality-dev-2/{ASSET}");
        let json = serde_json::json!([
            { "draft": true, "assets": [{ "name": ASSET, "browser_download_url": "https://github.com/x/y/releases/download/t/a" }] },
            { "draft": false, "assets": [{ "name": "other.zip", "browser_download_url": "https://github.com/x/y/z" }] },
            { "draft": false, "assets": [{ "name": ASSET, "browser_download_url": url }] },
            { "draft": false, "assets": [{ "name": ASSET, "browser_download_url": "https://example.com/older" }] },
        ]);
        assert_eq!(newest_asset_url(json.to_string().as_bytes()).unwrap(), url);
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
