//! Read-only files every computer has, such as Vim's. `build-programs.sh` packs them.
use std::collections::BTreeMap;
use std::sync::OnceLock;

static PACK: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/system.pack"));

fn files() -> &'static BTreeMap<&'static str, &'static [u8]> {
    static FILES: OnceLock<BTreeMap<&str, &[u8]>> = OnceLock::new();
    FILES.get_or_init(|| {
        let (mut files, mut rest) = (BTreeMap::new(), PACK);
        // Each: "path size\n", then its contents.
        while let Some(end) = rest.iter().position(|&b| b == b'\n') {
            let (head, body) = (&rest[..end], &rest[end + 1..]);
            let head = std::str::from_utf8(head)
                .ok()
                .and_then(|h| h.rsplit_once(' '));
            let Some((path, size)) = head else { break };
            let Some((data, next)) = size.parse().ok().and_then(|n| body.split_at_checked(n))
            else {
                break;
            };
            files.insert(path, data);
            rest = next;
        }
        files
    })
}
pub enum Found {
    File(&'static [u8]),
    Directory,
}
/// Everything below `/usr` is the system's.
pub fn owns(path: &str) -> bool {
    path == "/usr" || path.starts_with("/usr/")
}
pub fn find(path: &str) -> Option<Found> {
    if let Some(data) = files().get(path) {
        return Some(Found::File(data));
    }
    (path == "/usr" || !list(path).is_empty()).then_some(Found::Directory)
}
/// The names in a directory.
pub fn list(path: &str) -> Vec<String> {
    let dir = format!("{}/", path.trim_end_matches('/'));
    let below = files().range(dir.as_str()..);
    let below = below.map_while(|(p, _)| p.strip_prefix(dir.as_str()));
    let mut names: Vec<String> = below
        .filter_map(|p| p.split('/').next())
        .map(String::from)
        .collect();
    names.dedup();
    names
}
