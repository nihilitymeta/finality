//! Finality: the disks of in-game computers in a backup of a running server. The game goes on writing them while it
//! holds back the world, so they are taken at one moment: every disk the ledger names is there, as it was.
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

const FOLDER: &str = "finality-volumes";
/// Which disks there are, and whose (`finality-vfs`).
const LEDGER: &str = "owners-v1";
/// Computers come and go far more slowly than their disks are linked.
const TRIES: u32 = 20;

/// The disks as they were, until this is dropped.
pub(super) struct Snapshot {
    folder: PathBuf,
    names: Vec<String>,
}

impl Snapshot {
    /// Of the world's disks, kept in the server's own folder `scratch`. None when the world has none.
    pub(super) fn take(world: &Path, scratch: &Path) -> Result<Option<Self>, String> {
        let from = world.join(FOLDER);
        if !from.is_dir() {
            return Ok(None);
        }
        let failed = |e: io::Error| format!("{}: {e}", from.display());
        for attempt in 0..TRIES {
            std::thread::sleep(std::time::Duration::from_millis(u64::from(attempt) * 10));
            let mut snapshot = Self { folder: scratch.join(format!("{FOLDER}-{}", std::process::id())), names: Vec::new() };
            snapshot.clear();
            std::fs::create_dir_all(&snapshot.folder).map_err(|e| format!("{}: {e}", snapshot.folder.display()))?;
            if snapshot.fill(&from).map_err(failed)? {
                return Ok(Some(snapshot));
            }
        }
        Err(format!("{}: computers were placed and broken all the time; try again", from.display()))
    }

    /// Takes every disk; false when the ledger changed meanwhile, so that they may not fit together.
    fn fill(&mut self, from: &Path) -> io::Result<bool> {
        let ledger = || match std::fs::read(from.join(LEDGER)) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            read => read.map(Some),
        };
        let before = ledger()?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            // Hidden: the lock, which Windows lets nobody else read, and files that are not complete yet.
            if name.starts_with('.') || name == LEDGER || !entry.file_type()?.is_file() {
                continue;
            }
            // The game replaces a disk by a new file and never writes into one, so a link stays as it is.
            let to = self.folder.join(&name);
            match std::fs::hard_link(entry.path(), &to).or_else(|_| std::fs::copy(entry.path(), &to).map(drop)) {
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
                done => done?,
            }
            self.names.push(name);
        }
        if let Some(bytes) = &before {
            std::fs::write(self.folder.join(LEDGER), bytes)?;
            self.names.push(LEDGER.into());
        }
        self.names.sort();
        Ok(ledger()? == before)
    }

    /// Replaces the disks among `files` by the ones taken.
    pub(super) fn put_into(&self, files: &mut Vec<(PathBuf, String)>, world: &str) {
        let prefix = format!("{world}/{FOLDER}/");
        files.retain(|(_, inner)| !inner.starts_with(&prefix));
        files.extend(self.names.iter().map(|name| (self.folder.join(name), format!("{prefix}{name}"))));
    }

    fn clear(&self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn put(folder: &Path, name: &str, data: &str) {
        std::fs::write(folder.join(".new.tmp"), data).unwrap();
        std::fs::rename(folder.join(".new.tmp"), folder.join(name)).unwrap();
    }

    #[test]
    fn every_disk_the_ledger_names_is_there() {
        let root = std::env::temp_dir().join(format!("horizon-server-disks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (world, scratch) = (root.join("world"), root.join(".horizon"));
        assert!(Snapshot::take(&world, &scratch).unwrap().is_none());
        let volumes = world.join(FOLDER);
        std::fs::create_dir_all(&volumes).unwrap();
        std::fs::write(volumes.join(".lock"), "").unwrap();
        for i in 0..40 {
            put(&volumes, &format!("{i}.fvfs"), "0");
        }
        put(&volumes, LEDGER, "0..40");
        let done = AtomicBool::new(false);
        std::thread::scope(|threads| {
            // As the game does it: a disk before its entry, and an entry gone before its disk. Now and then it rests.
            threads.spawn(|| {
                let mut first = 0;
                while !done.load(Ordering::Relaxed) {
                    let last = first + 40;
                    put(&volumes, &format!("{last}.fvfs"), "new");
                    put(&volumes, LEDGER, &format!("{}..{}", first + 1, last + 1));
                    std::fs::remove_file(volumes.join(format!("{first}.fvfs"))).unwrap();
                    put(&volumes, &format!("{last}.fvfs"), "saved");
                    first += 1;
                    std::thread::sleep(std::time::Duration::from_millis(3));
                }
            });
            for _ in 0..100 {
                let snapshot = Snapshot::take(&world, &scratch).unwrap().unwrap();
                let ledger = std::fs::read_to_string(snapshot.folder.join(LEDGER)).unwrap();
                let (first, last) = ledger.split_once("..").unwrap();
                for i in first.parse::<u32>().unwrap()..last.parse().unwrap() {
                    assert!(snapshot.folder.join(format!("{i}.fvfs")).is_file(), "{ledger}: {i}");
                }
                let mut files = vec![(PathBuf::new(), "w/level.dat".into()), (PathBuf::new(), format!("w/{FOLDER}/.lock"))];
                snapshot.put_into(&mut files, "w");
                assert_eq!(files.len(), snapshot.names.len() + 1);
            }
            done.store(true, Ordering::Relaxed);
        });
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0, "nothing is left");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
