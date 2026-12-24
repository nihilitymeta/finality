//! A bounded, host-filesystem-independent virtual file store.
//!
//! Each instance is an independent namespace. Persistence is an explicitly
//! versioned byte snapshot; the embedding application owns storage, access
//! control, durability and concurrency. Writing a file creates its directories
//! implicitly; those vanish with their last file, unlike ones made by `mkdir`. Paths are absolute virtual paths, never host
//! paths. Failed operations leave the store unchanged.

use std::collections::{BTreeMap, BTreeSet};

/// Maximum number of files and made directories in one store.
pub const MAX_FILES: usize = 256;
/// Maximum UTF-8 path length in bytes, including the leading slash.
pub const MAX_PATH: usize = 512;
/// Maximum bytes in one file.
pub const MAX_FILE_BYTES: usize = 64 * 1024;
/// Maximum combined file content bytes.
pub const MAX_TOTAL_BYTES: usize = 1024 * 1024;
/// Maximum encoded snapshot size, including metadata.
pub const MAX_SNAPSHOT_BYTES: usize = 10 + MAX_FILES * (2 + MAX_PATH + 4) + MAX_TOTAL_BYTES;
const MAGIC: &[u8; 4] = b"FVFS";
/// Version 1 has files only; version 2 appends made directories and is written only with some.
const VERSION: u16 = 1;
const VERSION_DIRS: u16 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidPath,
    Exists,
    NotEmpty,
    NotFound,
    IsDirectory,
    NotDirectory,
    LimitExceeded,
    InvalidSnapshot,
    UnsupportedVersion,
}

/// A self-contained namespace. Clones are independent copies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filesystem {
    files: BTreeMap<String, Vec<u8>>,
    dirs: BTreeSet<String>,
    total: usize,
}

fn valid_path(path: &str, root: bool) -> bool {
    if path == "/" {
        return root;
    }
    path.len() <= MAX_PATH
        && path.starts_with('/')
        && !path.ends_with('/')
        && path[1..].split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.chars().any(|c| c.is_control() || c == '\\')
        })
}

impl Filesystem {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn directory(&self, path: &str) -> bool {
        path == "/" || self.dirs.contains(path) || self.occupied(path)
    }

    fn occupied(&self, dir: &str) -> bool {
        self.files.keys().chain(&self.dirs).any(|p| {
            p.strip_prefix(dir)
                .is_some_and(|tail| tail.starts_with('/'))
        })
    }

    /// Make a directory that stays when empty, in an existing directory.
    pub fn mkdir(&mut self, path: &str) -> Result<(), Error> {
        if !valid_path(path, false) {
            return Err(Error::InvalidPath);
        }
        if self.has_file_ancestor(path) {
            return Err(Error::NotDirectory);
        }
        if self.files.contains_key(path) || self.directory(path) {
            return Err(Error::Exists);
        }
        let parent = &path[..path.rfind('/').unwrap_or(0)];
        if !parent.is_empty() && !self.directory(parent) {
            return Err(Error::NotFound);
        }
        if self.files.len() + self.dirs.len() >= MAX_FILES {
            return Err(Error::LimitExceeded);
        }
        self.dirs.insert(path.to_owned());
        Ok(())
    }

    /// Remove an empty directory.
    pub fn rmdir(&mut self, path: &str) -> Result<(), Error> {
        if !valid_path(path, false) {
            return Err(Error::InvalidPath);
        }
        if self.files.contains_key(path) || self.has_file_ancestor(path) {
            return Err(Error::NotDirectory);
        }
        if self.occupied(path) {
            return Err(Error::NotEmpty);
        }
        if self.dirs.remove(path) {
            Ok(())
        } else {
            Err(Error::NotFound)
        }
    }

    fn has_file_ancestor(&self, path: &str) -> bool {
        path.match_indices('/')
            .skip(1)
            .any(|(i, _)| self.files.contains_key(&path[..i]))
    }

    /// Replace or create a file, creating implicit parent directories.
    pub fn write(&mut self, path: &str, data: &[u8]) -> Result<(), Error> {
        if !valid_path(path, false) {
            return Err(Error::InvalidPath);
        }
        if self.directory(path) {
            return Err(Error::IsDirectory);
        }
        if self.has_file_ancestor(path) {
            return Err(Error::NotDirectory);
        }
        let old = self.files.get(path).map_or(0, Vec::len);
        if data.len() > MAX_FILE_BYTES
            || self.total - old + data.len() > MAX_TOTAL_BYTES
            || (!self.files.contains_key(path) && self.files.len() + self.dirs.len() >= MAX_FILES)
        {
            return Err(Error::LimitExceeded);
        }
        self.files.insert(path.to_owned(), data.to_vec());
        self.total = self.total - old + data.len();
        Ok(())
    }

    pub fn read(&self, path: &str) -> Result<&[u8], Error> {
        if !valid_path(path, true) {
            return Err(Error::InvalidPath);
        }
        if self.has_file_ancestor(path) {
            return Err(Error::NotDirectory);
        }
        if let Some(data) = self.files.get(path) {
            return Ok(data);
        }
        if self.directory(path) {
            Err(Error::IsDirectory)
        } else {
            Err(Error::NotFound)
        }
    }

    pub fn remove(&mut self, path: &str) -> Result<(), Error> {
        if !valid_path(path, true) {
            return Err(Error::InvalidPath);
        }
        if self.has_file_ancestor(path) {
            return Err(Error::NotDirectory);
        }
        if let Some(data) = self.files.remove(path) {
            self.total -= data.len();
            return Ok(());
        }
        if self.directory(path) {
            Err(Error::IsDirectory)
        } else {
            Err(Error::NotFound)
        }
    }

    /// Move a file, replacing a file at `to`, or a directory with all it holds, replacing an
    /// empty directory. The directory `to` is in must exist.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), Error> {
        if !valid_path(from, false) || !valid_path(to, false) {
            return Err(Error::InvalidPath);
        }
        let parent = &to[..to.rfind('/').unwrap_or(0)];
        self.list(if parent.is_empty() { "/" } else { parent })?;
        if self.files.contains_key(from) {
            if self.directory(to) {
                return Err(Error::IsDirectory);
            }
            if from != to
                && let Some(data) = self.files.remove(from)
            {
                let old = self.files.insert(to.to_owned(), data);
                self.total -= old.map_or(0, |d| d.len());
            }
            return Ok(());
        }
        if self.has_file_ancestor(from) {
            return Err(Error::NotDirectory);
        }
        if !self.directory(from) {
            return Err(Error::NotFound);
        }
        if from == to {
            return Ok(());
        }
        let inside = |p: &str| p.strip_prefix(from).is_some_and(|t| t.starts_with('/'));
        if inside(to) {
            return Err(Error::InvalidPath);
        }
        if self.files.contains_key(to) {
            return Err(Error::NotDirectory);
        }
        if self.occupied(to) {
            return Err(Error::NotEmpty);
        }
        let moved = |p: &str| format!("{to}{}", &p[from.len()..]);
        let files = self.files.keys().filter(|p| inside(p));
        let files: Vec<String> = files.cloned().collect();
        let dirs = self.dirs.iter().filter(|p| *p == from || inside(p));
        let dirs: Vec<String> = dirs.cloned().collect();
        if files.iter().chain(&dirs).any(|p| moved(p).len() > MAX_PATH) {
            return Err(Error::LimitExceeded);
        }
        for path in files {
            if let Some(data) = self.files.remove(&path) {
                self.files.insert(moved(&path), data);
            }
        }
        for path in dirs {
            self.dirs.remove(&path);
            self.dirs.insert(moved(&path));
        }
        Ok(())
    }

    /// Files and their combined bytes.
    #[must_use]
    pub fn usage(&self) -> (usize, usize) {
        (self.files.len(), self.total)
    }

    /// Copy everything `from` holds into the existing directory `dir`. Never replaces a file;
    /// changes nothing if anything is in the way or does not fit.
    pub fn copy_in(&mut self, from: &Self, dir: &str) -> Result<(), Error> {
        self.list(dir)?;
        let base = if dir == "/" { "" } else { dir };
        let mut next = self.clone();
        for (path, data) in &from.files {
            let to = format!("{base}{path}");
            if to.len() > MAX_PATH {
                return Err(Error::LimitExceeded);
            }
            if next.files.contains_key(&to) {
                return Err(Error::Exists);
            }
            next.write(&to, data)?;
        }
        for path in &from.dirs {
            let to = format!("{base}{path}");
            if to.len() > MAX_PATH {
                return Err(Error::LimitExceeded);
            }
            if next.files.contains_key(&to) || next.has_file_ancestor(&to) {
                return Err(Error::NotDirectory);
            }
            next.dirs.insert(to);
        }
        if next.files.len() + next.dirs.len() > MAX_FILES {
            return Err(Error::LimitExceeded);
        }
        *self = next;
        Ok(())
    }

    /// Sorted names of immediate children, not host paths.
    pub fn list(&self, path: &str) -> Result<Vec<String>, Error> {
        if !valid_path(path, true) {
            return Err(Error::InvalidPath);
        }
        if self.has_file_ancestor(path) {
            return Err(Error::NotDirectory);
        }
        if self.files.contains_key(path) {
            return Err(Error::NotDirectory);
        }
        if !self.directory(path) {
            return Err(Error::NotFound);
        }
        let prefix = if path == "/" {
            "/".to_owned()
        } else {
            format!("{path}/")
        };
        let names: BTreeSet<_> = self
            .files
            .keys()
            .chain(&self.dirs)
            .filter_map(|p| p.strip_prefix(&prefix))
            .filter_map(|p| p.split('/').next())
            .map(str::to_owned)
            .collect();
        Ok(names.into_iter().collect())
    }

    /// Encode a deterministic snapshot for the host to persist.
    #[must_use]
    pub fn snapshot(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        let version = if self.dirs.is_empty() {
            VERSION
        } else {
            VERSION_DIRS
        };
        out.extend_from_slice(&version.to_le_bytes());
        out.extend_from_slice(&(self.files.len() as u16).to_le_bytes());
        for (path, data) in &self.files {
            out.extend_from_slice(&(path.len() as u16).to_le_bytes());
            out.extend_from_slice(path.as_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(data);
        }
        if !self.dirs.is_empty() {
            out.extend_from_slice(&(self.dirs.len() as u16).to_le_bytes());
            for path in &self.dirs {
                out.extend_from_slice(&(path.len() as u16).to_le_bytes());
                out.extend_from_slice(path.as_bytes());
            }
        }
        out
    }

    /// Decode an untrusted snapshot, rejecting malformed or over-limit input.
    pub fn from_snapshot(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > MAX_SNAPSHOT_BYTES {
            return Err(Error::LimitExceeded);
        }
        let mut input = bytes;
        fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8], Error> {
            if input.len() < n {
                return Err(Error::InvalidSnapshot);
            }
            let (head, tail) = input.split_at(n);
            *input = tail;
            Ok(head)
        }
        fn u16le(input: &mut &[u8]) -> Result<u16, Error> {
            let b = take(input, 2)?;
            Ok(u16::from_le_bytes([b[0], b[1]]))
        }
        if take(&mut input, 4)? != MAGIC {
            return Err(Error::InvalidSnapshot);
        }
        let version = u16le(&mut input)?;
        if version != VERSION && version != VERSION_DIRS {
            return Err(Error::UnsupportedVersion);
        }
        let count = usize::from(u16le(&mut input)?);
        if count > MAX_FILES {
            return Err(Error::LimitExceeded);
        }
        let mut fs = Self::new();
        for _ in 0..count {
            let n = usize::from(u16le(&mut input)?);
            if n > MAX_PATH {
                return Err(Error::LimitExceeded);
            }
            let path =
                std::str::from_utf8(take(&mut input, n)?).map_err(|_| Error::InvalidSnapshot)?;
            let b = take(&mut input, 4)?;
            let size = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
            if size > MAX_FILE_BYTES {
                return Err(Error::LimitExceeded);
            }
            let data = take(&mut input, size)?;
            if fs.files.contains_key(path) {
                return Err(Error::InvalidSnapshot);
            }
            fs.write(path, data).map_err(|e| {
                if e == Error::LimitExceeded {
                    e
                } else {
                    Error::InvalidSnapshot
                }
            })?;
        }
        if version == VERSION_DIRS {
            // Sorted, so a parent comes before its children.
            for _ in 0..u16le(&mut input)? {
                let n = usize::from(u16le(&mut input)?);
                let path = std::str::from_utf8(take(&mut input, n)?)
                    .map_err(|_| Error::InvalidSnapshot)?;
                if !valid_path(path, false)
                    || fs.has_file_ancestor(path)
                    || fs.files.contains_key(path)
                    || fs.files.len() + fs.dirs.len() >= MAX_FILES
                    || !fs.dirs.insert(path.to_owned())
                {
                    return Err(Error::InvalidSnapshot);
                }
            }
        }
        if !input.is_empty() {
            return Err(Error::InvalidSnapshot);
        }
        Ok(fs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copying_in_is_all_or_nothing() {
        let mut from = Filesystem::new();
        from.write("/a/x", b"1").unwrap();
        from.mkdir("/a/e").unwrap();
        let mut to = Filesystem::new();
        assert_eq!(to.copy_in(&from, "/d"), Err(Error::NotFound));
        to.mkdir("/d").unwrap();
        to.copy_in(&from, "/d").unwrap();
        assert_eq!(to.list("/d/a").unwrap(), ["e", "x"]);
        assert_eq!(to.usage(), (1, 1));
        assert_eq!(Filesystem::from_snapshot(&to.snapshot()).unwrap(), to);
        let before = to.clone();
        assert_eq!(to.copy_in(&from, "/d"), Err(Error::Exists));
        to.write("/f/a/e", b"in the way").unwrap();
        assert_eq!(to.copy_in(&from, "/f"), Err(Error::NotDirectory));
        to.remove("/f/a/e").unwrap();
        assert_eq!(to, before);
        // Limits hold for files, directories and paths.
        let long = format!("/{}", "x".repeat(MAX_PATH - 1));
        let mut deep = Filesystem::new();
        deep.mkdir(&long).unwrap();
        assert_eq!(to.copy_in(&deep, "/d"), Err(Error::LimitExceeded));
        let mut many = Filesystem::new();
        for n in 0..MAX_FILES {
            many.mkdir(&format!("/{n}")).unwrap();
        }
        assert_eq!(to.copy_in(&many, "/d"), Err(Error::LimitExceeded));
        assert_eq!(to, before);
        let mut empty = Filesystem::new();
        empty.copy_in(&many, "/").unwrap();
        assert_eq!(empty, many);
    }
    #[test]
    fn round_trip_and_isolation() {
        let mut a = Filesystem::new();
        a.write("/bin/run", b"hello\0world").unwrap();
        a.write("/etc/config", b"value").unwrap();
        assert_eq!(a.list("/").unwrap(), ["bin", "etc"]);
        assert_eq!(a.list("/bin").unwrap(), ["run"]);
        let bytes = a.snapshot();
        let mut b = Filesystem::from_snapshot(&bytes).unwrap();
        assert_eq!(b.snapshot(), bytes);
        b.remove("/bin/run").unwrap();
        assert_eq!(b.list("/bin"), Err(Error::NotFound));
        assert_eq!(a.read("/bin/run"), Ok(&b"hello\0world"[..]));
    }

    #[test]
    fn paths_and_conflicts() {
        let mut fs = Filesystem::new();
        for path in [
            "", "relative", "/", "/a/", "/a//b", "/../x", "/a/./b", "/a\\b", "/a\0b",
        ] {
            assert_eq!(fs.write(path, b"x"), Err(Error::InvalidPath), "{path:?}");
        }
        fs.write("/a/b", b"x").unwrap();
        assert_eq!(fs.write("/a", b"x"), Err(Error::IsDirectory));
        assert_eq!(fs.write("/a/b/c", b"x"), Err(Error::NotDirectory));
        assert_eq!(fs.read("/a"), Err(Error::IsDirectory));
        assert_eq!(fs.remove("/a"), Err(Error::IsDirectory));
        assert_eq!(fs.list("/a/b"), Err(Error::NotDirectory));
        assert_eq!(fs.read("/a/b/c"), Err(Error::NotDirectory));
        assert_eq!(fs.remove("/a/b/c"), Err(Error::NotDirectory));
        assert_eq!(fs.list("/a/b/c"), Err(Error::NotDirectory));
    }

    #[test]
    fn made_directories_persist_and_old_snapshots_still_load() {
        let mut fs = Filesystem::new();
        fs.write("/a/f", b"x").unwrap();
        assert_eq!(fs.snapshot()[4], 1);
        assert_eq!(fs.mkdir("/a"), Err(Error::Exists));
        assert_eq!(fs.mkdir("/a/f/x"), Err(Error::NotDirectory));
        assert_eq!(fs.mkdir("/no/x"), Err(Error::NotFound));
        fs.mkdir("/d").unwrap();
        fs.mkdir("/d/e").unwrap();
        let bytes = fs.snapshot();
        let mut fs = Filesystem::from_snapshot(&bytes).unwrap();
        assert_eq!(fs.snapshot(), bytes);
        assert_eq!(fs.list("/d").unwrap(), ["e"]);
        assert_eq!(fs.read("/d/e"), Err(Error::IsDirectory));
        assert_eq!(fs.write("/d", b""), Err(Error::IsDirectory));
        assert_eq!(fs.rmdir("/d"), Err(Error::NotEmpty));
        fs.rmdir("/d/e").unwrap();
        fs.rmdir("/d").unwrap();
        assert_eq!(fs.rmdir("/d"), Err(Error::NotFound));
        for n in 8..bytes.len() {
            assert!(Filesystem::from_snapshot(&bytes[..n]).is_err());
        }
    }

    #[test]
    fn rename_keeps_contents_and_quotas() {
        let mut fs = Filesystem::new();
        fs.mkdir("/a").unwrap();
        for i in 0..MAX_FILES - 1 {
            fs.write(&format!("/a/{i}"), b"xy").unwrap();
        }
        fs.rename("/a", "/b").unwrap();
        assert_eq!(fs.list("/").unwrap(), ["b"]);
        assert_eq!(fs.list("/b").unwrap().len(), MAX_FILES - 1);
        fs.rename("/b/1", "/b/2").unwrap();
        assert_eq!(fs.total, 2 * (MAX_FILES - 2));
        assert_eq!(fs.rename("/b", "/b/c"), Err(Error::InvalidPath));
        assert_eq!(fs.rename("/b/2", "/no/x"), Err(Error::NotFound));
        assert_eq!(fs.rename("/no", "/x"), Err(Error::NotFound));
        assert_eq!(fs.rename("/b/2", "/b"), Err(Error::IsDirectory));
        assert_eq!(fs.rename("/b", "/b/2"), Err(Error::InvalidPath));
        fs.mkdir("/c").unwrap();
        assert_eq!(fs.rename("/c", "/b"), Err(Error::NotEmpty));
        assert_eq!(fs.rename("/c", "/b/3"), Err(Error::NotDirectory));
        let long = format!("/{}", "x".repeat(MAX_PATH - 3));
        assert_eq!(fs.rename("/b", &long), Err(Error::LimitExceeded));
        let same = Filesystem::from_snapshot(&fs.snapshot()).unwrap();
        assert_eq!(same, fs);
    }

    #[test]
    fn bounds_are_atomic() {
        let mut fs = Filesystem::new();
        for i in 0..MAX_FILES {
            fs.write(&format!("/{i}"), b"x").unwrap();
        }
        let before = fs.snapshot();
        assert_eq!(fs.write("/extra", b"x"), Err(Error::LimitExceeded));
        assert_eq!(
            fs.write("/0", &vec![0; MAX_FILE_BYTES + 1]),
            Err(Error::LimitExceeded)
        );
        assert_eq!(fs.snapshot(), before);
        let mut fs = Filesystem::new();
        for i in 0..MAX_TOTAL_BYTES / MAX_FILE_BYTES {
            fs.write(&format!("/{i}"), &vec![0; MAX_FILE_BYTES])
                .unwrap();
        }
        let before = fs.snapshot();
        assert_eq!(fs.write("/other", b"x"), Err(Error::LimitExceeded));
        assert_eq!(fs.snapshot(), before);
        fs.write("/0", b"x").unwrap();
        fs.write("/other", b"x").unwrap();
    }

    #[test]
    fn snapshots_reject_invalid_paths_and_file_directory_conflicts() {
        fn snapshot(paths: &[&[u8]]) -> Vec<u8> {
            let mut bytes = b"FVFS\x01\x00".to_vec();
            bytes.extend_from_slice(&(paths.len() as u16).to_le_bytes());
            for path in paths {
                bytes.extend_from_slice(&(path.len() as u16).to_le_bytes());
                bytes.extend_from_slice(path);
                bytes.extend_from_slice(&0_u32.to_le_bytes());
            }
            bytes
        }
        for paths in [
            vec![&b"/../escape"[..]],
            vec![&b"/\xff"[..]],
            vec![&b"/a"[..], &b"/a/b"[..]],
            vec![&b"/a/b"[..], &b"/a"[..]],
        ] {
            assert_eq!(
                Filesystem::from_snapshot(&snapshot(&paths)),
                Err(Error::InvalidSnapshot)
            );
        }
    }

    #[test]
    fn snapshot_bounds_and_unordered_entries() {
        let mut count = b"FVFS\x01\x00".to_vec();
        count.extend_from_slice(&((MAX_FILES + 1) as u16).to_le_bytes());
        assert_eq!(Filesystem::from_snapshot(&count), Err(Error::LimitExceeded));
        let mut path = b"FVFS\x01\x00\x01\x00".to_vec();
        path.extend_from_slice(&((MAX_PATH + 1) as u16).to_le_bytes());
        assert_eq!(Filesystem::from_snapshot(&path), Err(Error::LimitExceeded));
        let mut data = b"FVFS\x01\x00\x01\x00\x02\x00/x".to_vec();
        data.extend_from_slice(&((MAX_FILE_BYTES + 1) as u32).to_le_bytes());
        assert_eq!(Filesystem::from_snapshot(&data), Err(Error::LimitExceeded));

        let mut unordered = b"FVFS\x01\x00\x02\x00".to_vec();
        for path in [b"/z", b"/a"] {
            unordered.extend_from_slice(&2_u16.to_le_bytes());
            unordered.extend_from_slice(path);
            unordered.extend_from_slice(&0_u32.to_le_bytes());
        }
        let fs = Filesystem::from_snapshot(&unordered).unwrap();
        assert_eq!(fs.list("/"), Ok(vec!["a".into(), "z".into()]));
        assert_ne!(fs.snapshot(), unordered);
        assert_eq!(Filesystem::from_snapshot(&fs.snapshot()), Ok(fs));
    }

    #[test]
    fn corrupt_snapshots_are_rejected() {
        let mut fs = Filesystem::new();
        fs.write("/x", b"data").unwrap();
        let good = fs.snapshot();
        for n in 0..good.len() {
            assert!(Filesystem::from_snapshot(&good[..n]).is_err());
        }
        let mut bad = good.clone();
        bad.push(0);
        assert_eq!(Filesystem::from_snapshot(&bad), Err(Error::InvalidSnapshot));
        let mut bad = good.clone();
        bad[4] = 3;
        assert_eq!(
            Filesystem::from_snapshot(&bad),
            Err(Error::UnsupportedVersion)
        );
        let mut duplicate = good.clone();
        duplicate[6] = 2;
        duplicate.extend_from_slice(&good[8..]);
        assert_eq!(
            Filesystem::from_snapshot(&duplicate),
            Err(Error::InvalidSnapshot)
        );
        assert_eq!(
            Filesystem::from_snapshot(&vec![0; MAX_SNAPSHOT_BYTES + 1]),
            Err(Error::LimitExceeded)
        );
    }
}

/// World-scoped, capability-based persistence for whole VFS snapshots.
pub mod volume;
