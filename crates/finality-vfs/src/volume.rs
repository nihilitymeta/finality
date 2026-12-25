//! Persistent volume primitives. See `finality/docs/vfs-volumes.md` for the
//! lifecycle and durability contract; this module does not integrate a block entity.
pub mod dimensions;
pub mod ownership;
use crate::{Filesystem, MAX_SNAPSHOT_BYTES};
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, OpenOptions};
use std::{
    fmt,
    io::{self, Read, Write},
    str::FromStr,
};

/// A server-generated opaque reference, suitable for storing as a small NBT string.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct VolumeId([u8; 16]);

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    InvalidId,
    Snapshot(crate::Error),
    Random,
    Collision,
    Conflict,
    /// No room for another volume in this world.
    Full,
    CommitUncertain(io::Error),
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}
impl fmt::Display for VolumeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}
impl FromStr for VolumeId {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Error> {
        if s.len() != 32
            || !s
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Error::InvalidId);
        }
        let mut out = [0; 16];
        for (i, chunk) in s.as_bytes().chunks_exact(2).enumerate() {
            let digit = |b: u8| if b <= b'9' { b - b'0' } else { b - b'a' + 10 };
            out[i] = digit(chunk[0]) * 16 + digit(chunk[1]);
        }
        Ok(Self(out))
    }
}
fn random_id() -> Result<VolumeId, Error> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| Error::Random)?;
    Ok(VolumeId(bytes))
}
fn filename(id: VolumeId) -> String {
    format!("{id}.fvfs")
}

/// Makes new and renamed names in a directory durable. Windows cannot do that for a directory and
/// needs no call for it: NTFS keeps names in its journal.
fn sync_directory(dir: &Dir) -> io::Result<()> {
    if cfg!(windows) {
        return Ok(());
    }
    dir.open(".")?.sync_all()
}

/// A store inside a trusted world directory, held by an OS directory capability.
pub struct VolumeStore {
    dir: Dir,
    _lock: std::fs::File,
    writes: std::sync::Mutex<()>,
    ownership_uncertain: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    ownership_fail_after_rename: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    ownership_init_failure: std::sync::atomic::AtomicU8,
}
// Unlock explicitly: a child forked by another thread shares the lock until it execs.
impl Drop for VolumeStore {
    fn drop(&mut self) {
        let _ = self._lock.unlock();
    }
}

impl VolumeStore {
    /// Opens/creates the fixed store directory in a trusted world directory.
    /// The caller must ensure the world directory and its ownership are trusted.
    pub fn open(world: &Dir) -> Result<Self, Error> {
        Self::open_with_sync(world, sync_directory)
    }

    fn open_with_sync(
        world: &Dir,
        sync_world: impl FnOnce(&Dir) -> io::Result<()>,
    ) -> Result<Self, Error> {
        match world.create_dir("finality-volumes") {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let dir = world.open_dir_nofollow("finality-volumes")?;
        // Even an existing directory may be from a prior failed parent sync.
        sync_world(world)?;
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create(true)
            .follow(FollowSymlinks::No);
        let lock = dir.open_with(".lock", &options)?.into_std();
        if !lock.metadata()?.is_file() {
            return Err(
                io::Error::new(io::ErrorKind::InvalidData, "lock is not a regular file").into(),
            );
        }
        lock.try_lock()
            .map_err(|e| io::Error::other(e.to_string()))?;
        // A prior initialization may have failed after writing a complete but
        // unsynced ledger. Sync its contents before syncing the directory.
        let mut index_options = OpenOptions::new();
        // Windows syncs only what may be written.
        index_options
            .read(true)
            .write(true)
            .follow(FollowSymlinks::No);
        match dir.open_with("owners-v1", &index_options) {
            Ok(index) => {
                if !index.metadata()?.is_file() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "ownership index is not a regular file",
                    )
                    .into());
                }
                index.sync_all()?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        // Resolve any prior uncertain directory-entry commit before access.
        sync_directory(&dir)?;
        Ok(Self {
            dir,
            _lock: lock,
            writes: std::sync::Mutex::new(()),
            ownership_uncertain: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            ownership_fail_after_rename: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            ownership_init_failure: std::sync::atomic::AtomicU8::new(0),
        })
    }
    /// Create an empty volume using exclusive creation; collisions never overwrite.
    pub fn create(&self) -> Result<VolumeId, Error> {
        self.create_with(&Filesystem::new())
    }
    fn create_with(&self, fs: &Filesystem) -> Result<VolumeId, Error> {
        for _ in 0..16 {
            let id = random_id()?;
            match self.create_at(id, fs) {
                Ok(()) => return Ok(id),
                Err(Error::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(Error::Collision)
    }
    fn create_at(&self, id: VolumeId, fs: &Filesystem) -> Result<(), Error> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        let mut file = self.dir.open_with(filename(id), &options)?;
        file.write_all(&fs.snapshot())?;
        file.sync_all()?;
        self.sync_dir()?;
        Ok(())
    }
    fn sync_dir(&self) -> Result<(), Error> {
        sync_directory(&self.dir)?;
        Ok(())
    }
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, ()>, Error> {
        let guard = self.writes.lock();
        Ok(guard.map_err(|_| io::Error::other("volume write lock poisoned"))?)
    }
    /// Atomically write a file of the store itself. The caller holds `writes`.
    fn replace(&self, name: &str, bytes: &[u8]) -> Result<(), Error> {
        let temp = format!(".{name}-{}.tmp", random_id()?);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        let mut file = self.dir.open_with(&temp, &options)?;
        let written = file
            .write_all(bytes)
            .and_then(|()| file.sync_all())
            .and_then(|()| self.dir.rename(&temp, &self.dir, name));
        if let Err(e) = written {
            let _ = self.dir.remove_file(&temp);
            return Err(e.into());
        }
        sync_directory(&self.dir).map_err(Error::CommitUncertain)
    }
    /// When a volume was last saved, and whether it holds anything. Does not read it.
    pub fn glance(&self, id: VolumeId) -> Result<(std::time::SystemTime, bool), Error> {
        let meta = self.dir.symlink_metadata(filename(id))?;
        let empty = Filesystem::new().snapshot().len() as u64;
        Ok((meta.modified()?.into_std(), meta.len() != empty))
    }
    /// Load and validate a bounded snapshot; missing or corrupt volumes are errors.
    pub fn load(&self, id: VolumeId) -> Result<Filesystem, Error> {
        let meta = self.dir.symlink_metadata(filename(id))?;
        if !meta.is_file() {
            return Err(
                io::Error::new(io::ErrorKind::InvalidData, "volume is not a regular file").into(),
            );
        }
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No);
        let file = self.dir.open_with(filename(id), &options)?;
        if !file.metadata()?.is_file() {
            return Err(
                io::Error::new(io::ErrorKind::InvalidData, "volume is not a regular file").into(),
            );
        }
        let mut bytes = Vec::new();
        file.take((MAX_SNAPSHOT_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        Filesystem::from_snapshot(&bytes).map_err(Error::Snapshot)
    }
    /// Atomically replace an existing volume. An error after rename can mean the
    /// new snapshot is visible but its directory entry was not durably synced.
    pub fn save(&self, id: VolumeId, expected: &Filesystem, fs: &Filesystem) -> Result<(), Error> {
        let _guard = self
            .writes
            .lock()
            .map_err(|_| io::Error::other("volume write lock poisoned"))?;
        self.save_locked(id, expected, fs)
    }
    // Caller holds writes, also used by ownership-bound saves.
    fn save_locked(
        &self,
        id: VolumeId,
        expected: &Filesystem,
        fs: &Filesystem,
    ) -> Result<(), Error> {
        // Never silently replace a missing or corrupt volume with an empty one.
        if &self.load(id)? != expected {
            return Err(Error::Conflict);
        }
        let mut temp = None;
        for _ in 0..16 {
            let name = format!(".{}.tmp", random_id()?);
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            match self.dir.open_with(&name, &options) {
                Ok(file) => {
                    temp = Some((name, file));
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        let (name, mut file) = temp.ok_or(Error::Collision)?;
        let result = (|| -> Result<(), Error> {
            file.write_all(&fs.snapshot())?;
            file.sync_all()?;
            self.dir.rename(&name, &self.dir, filename(id))?;
            self.sync_dir().map_err(|e| match e {
                Error::Io(e) => Error::CommitUncertain(e),
                other => other,
            })?;
            Ok(())
        })();
        if result.is_err() {
            let _ = self.dir.remove_file(&name);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cap_std::ambient_authority;
    fn world(path: &std::path::Path) -> Dir {
        Dir::open_ambient_dir(path, ambient_authority()).unwrap()
    }
    #[test]
    fn parent_sync_failure_is_retried_for_existing_store() {
        let temp = tempfile::tempdir().unwrap();
        let world = world(temp.path());
        let result =
            VolumeStore::open_with_sync(&world, |_| Err(io::Error::other("injected sync failure")));
        assert!(matches!(result, Err(Error::Io(_))));
        assert!(temp.path().join("finality-volumes").is_dir());
        let mut called = false;
        let store = VolumeStore::open_with_sync(&world, |world| {
            called = true;
            sync_directory(world)
        })
        .unwrap();
        assert!(called);
        let id = store.create().unwrap();
        assert_eq!(store.load(id).unwrap(), Filesystem::new());
    }

    #[test]
    fn reopen_isolation_conflict_and_lock() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let store = VolumeStore::open(&world(a.path())).unwrap();
        assert!(VolumeStore::open(&world(a.path())).is_err());
        let id = store.create().unwrap();
        let other = store.create().unwrap();
        assert_ne!(id, other);
        let empty = store.load(id).unwrap();
        let mut next = empty.clone();
        next.write("/dir/../../not-host-path", b"x").unwrap_err();
        next.write("/dir/file", b"hello").unwrap();
        store.save(id, &empty, &next).unwrap();
        assert!(matches!(
            store.save(id, &empty, &empty),
            Err(Error::Conflict)
        ));
        assert_eq!(store.load(other).unwrap(), empty);
        assert!(
            VolumeStore::open(&world(b.path()))
                .unwrap()
                .load(id)
                .is_err()
        );
        drop(store);
        let reopened = VolumeStore::open(&world(a.path())).unwrap();
        assert_eq!(reopened.load(id).unwrap(), next);
        assert_eq!(id.to_string().parse::<VolumeId>().unwrap(), id);
    }
    #[test]
    fn collisions_corruption_and_invalid_ids() {
        let a = tempfile::tempdir().unwrap();
        let store = VolumeStore::open(&world(a.path())).unwrap();
        let id = store.create().unwrap();
        assert!(
            matches!(store.create_at(id, &Filesystem::new()), Err(Error::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists)
        );
        assert_eq!(store.load(id).unwrap(), Filesystem::new());
        for s in [
            "../x",
            "0000000000000000000000000000000/",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "é0000000000000000000000000000000",
        ] {
            assert!(s.parse::<VolumeId>().is_err());
        }
        let path = a.path().join("finality-volumes").join(filename(id));
        std::fs::write(&path, b"broken").unwrap();
        assert!(matches!(store.load(id), Err(Error::Snapshot(_))));
        assert!(
            store
                .save(id, &Filesystem::new(), &Filesystem::new())
                .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"broken");
        std::fs::write(&path, vec![0; MAX_SNAPSHOT_BYTES + 1]).unwrap();
        assert!(matches!(
            store.load(id),
            Err(Error::Snapshot(crate::Error::LimitExceeded))
        ));
        std::fs::remove_file(path).unwrap();
        assert!(
            store
                .save(id, &Filesystem::new(), &Filesystem::new())
                .is_err()
        );
    }
    #[cfg(unix)]
    #[test]
    fn symlinks_rejected() {
        use std::os::unix::fs::symlink;
        let a = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), a.path().join("finality-volumes")).unwrap();
        assert!(VolumeStore::open(&world(a.path())).is_err());
        std::fs::remove_file(a.path().join("finality-volumes")).unwrap();
        let store = VolumeStore::open(&world(a.path())).unwrap();
        let id = store.create().unwrap();
        let path = a.path().join("finality-volumes").join(filename(id));
        let target = outside.path().join("target");
        std::fs::write(&target, b"safe").unwrap();
        std::fs::remove_file(&path).unwrap();
        symlink(&target, &path).unwrap();
        assert!(store.load(id).is_err());
        assert!(
            store
                .save(id, &Filesystem::new(), &Filesystem::new())
                .is_err()
        );
        assert_eq!(std::fs::read(target).unwrap(), b"safe");
    }
}
