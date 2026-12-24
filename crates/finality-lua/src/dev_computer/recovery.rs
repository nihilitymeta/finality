//! `/bin/recover`: operators list the world's lost disks and copy their files. Copying never
//! changes a lost disk or its ticket, because nobody can be sure that its item is gone.
use super::{BLOCK_KEY, DIMENSIONS, world};
use finality_computer::Disks;
use finality_vfs::Filesystem;
use finality_vfs::volume::{VolumeId, VolumeStore, ownership::OwnerKey};
use mod_api::ServerHost;
use std::cmp::Reverse;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

/// Permission level that may see every disk of the world.
pub(super) const LEVEL: u8 = 4;
/// How much of a disk's name is shown. The start of a name is enough to pick it.
const SHOWN: usize = 12;
/// Characters of file names shown for each.
const NAMES: usize = 60;
/// A survey older than this was for a program that is gone.
const FRESH: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// Its computer stands where the ledger says.
    InUse(OwnerKey),
    /// Something else is there.
    Vanished(OwnerKey),
    /// That part of the world is not loaded.
    Unloaded(OwnerKey),
    /// An item carries it, if that still exists.
    Item,
}
#[derive(Default)]
enum Survey {
    #[default]
    Idle,
    Wanted,
    Ready(Instant, Result<Vec<(VolumeId, Place)>, String>),
}
/// Who used a computer; 0 is nobody yet.
const OPERATORS: u8 = 1;
const OTHERS: u8 = 2;
/// Shared by a computer that is on and the server's tick.
#[derive(Default)]
pub(super) struct Access {
    /// Who used the computer since it was turned on. Anyone else may have left programs running
    /// or redefined commands, so one of them is enough to lose access until it is turned off.
    users: AtomicU8,
    survey: Mutex<Survey>,
}
impl Access {
    pub(super) fn used_by(&self, operator: bool) {
        let who = if operator { OPERATORS } else { OTHERS };
        self.users.fetch_max(who, Ordering::SeqCst);
    }
    fn survey(&self) -> std::sync::MutexGuard<'_, Survey> {
        self.survey.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn check(&self) -> Result<(), String> {
        match self.users.load(Ordering::SeqCst) {
            OPERATORS => Ok(()),
            _ => Err(format!(
                "only for operators (permission level {LEVEL}), at a computer nobody else has used \
                 since it was turned on: place a new one"
            )),
        }
    }
}

/// Once a tick: look for the computers of all disks if a `recover` waits for that. Loads no chunks.
pub(crate) fn survey(host: &dyn ServerHost) {
    let (waiting, owners) = {
        let guard = world();
        let Some(world) = guard.as_ref() else { return };
        let accesses = world.machines.values().map(|m| &m.access);
        let waiting = accesses.filter(|a| matches!(*a.survey(), Survey::Wanted));
        let waiting: Vec<_> = waiting.cloned().collect();
        if waiting.is_empty() {
            return;
        }
        (waiting, world.store.owners())
    };
    let block_at = |at: OwnerKey| {
        let (dimension, pos) = at.server_location();
        let level = host.level(DIMENSIONS.get(dimension as usize)?)?;
        level.block(host, pos)
    };
    let found = owners.map_err(|e| e.to_string()).map(|owners| {
        let place = |at: Option<OwnerKey>| match at.map(|at| (at, block_at(at))) {
            None => Place::Item,
            Some((at, None)) => Place::Unloaded(at),
            Some((at, block)) if block == BLOCK_KEY.get().copied() => Place::InUse(at),
            Some((at, _)) => Place::Vanished(at),
        };
        let owners = owners.into_iter().map(|(id, at)| (id, place(at)));
        owners.collect::<Vec<_>>()
    });
    for access in waiting {
        *access.survey() = Survey::Ready(Instant::now(), found.clone());
    }
}

/// What one computer's `recover` sees.
pub(super) struct Lost {
    store: Arc<VolumeStore>,
    access: Arc<Access>,
    /// The computer's own disk.
    own: VolumeId,
    /// The last list, latest saved first.
    listed: Vec<(VolumeId, Place, Option<SystemTime>)>,
}
impl Lost {
    pub(super) fn new(store: Arc<VolumeStore>, access: Arc<Access>, own: VolumeId) -> Self {
        Self {
            store,
            access,
            own,
            listed: Vec::new(),
        }
    }
}
impl Disks for Lost {
    fn list(&mut self) -> Result<Option<usize>, String> {
        self.access.check()?;
        let mut survey = self.access.survey();
        match std::mem::take(&mut *survey) {
            Survey::Ready(when, found) if when.elapsed() < FRESH => {
                drop(survey);
                let disks = found?.into_iter().filter(|(id, _)| *id != self.own);
                let dated = disks.map(|(id, place)| (id, place, self.store.saved_at(id).ok()));
                self.listed = dated.collect();
                self.listed.sort_by_key(|(.., saved)| Reverse(*saved));
                Ok(Some(self.listed.len()))
            }
            _ => {
                *survey = Survey::Wanted;
                Ok(None)
            }
        }
    }
    fn describe(&mut self, index: usize) -> Result<(bool, String), String> {
        self.access.check()?;
        let (id, place, saved) = *self.listed.get(index).ok_or("no such disk")?;
        let (disk, (files, bytes)) = match self.store.load(id) {
            Ok(disk) => {
                let usage = disk.usage();
                (disk, usage)
            }
            Err(e) => {
                let line = format!("{}  cannot be read: {e}", &id.to_string()[..SHOWN]);
                return Ok((true, line));
            }
        };
        let age = saved.map_or("?".into(), |t| ago(t.elapsed().unwrap_or_default()));
        let at = |at: OwnerKey| {
            let (dimension, [x, y, z]) = at.server_location();
            let name = DIMENSIONS.get(dimension as usize).unwrap_or(&"?");
            let name = name.trim_start_matches("minecraft:");
            format!("{x} {y} {z} in {name}")
        };
        let place = match place {
            Place::InUse(key) => format!("in use at {}", at(key)),
            Place::Vanished(key) => format!("computer gone from {}", at(key)),
            Place::Unloaded(key) => format!("not loaded: {}", at(key)),
            Place::Item => "no computer; perhaps in an item".into(),
        };
        let name = &id.to_string()[..SHOWN];
        let s = if files == 1 { "" } else { "s" };
        let kib = bytes.div_ceil(1024);
        // The names at the top tell the disks apart.
        let mut names = disk.list("/").unwrap_or_default().join(" ");
        if names.chars().count() > NAMES {
            names = names.chars().take(NAMES).chain("...".chars()).collect();
        }
        let line = format!("{name}  {files} file{s}, {kib} KiB, {age}  {place}\n    {names}");
        let used = matches!(self.listed[index].1, Place::InUse(_));
        Ok((files > 0 && !used, line))
    }
    fn load(&mut self, name: &str) -> Result<Filesystem, String> {
        self.access.check()?;
        let owners = self.store.owners().map_err(|e| e.to_string())?;
        let ids = owners.into_iter().map(|(id, _)| id);
        let mut found = ids.filter(|id| id.to_string().starts_with(name) && *id != self.own);
        let id = found.next().ok_or("no such disk")?;
        if found.next().is_some() {
            return Err("several disks begin like that: type more of the name".into());
        }
        let disk = self.store.load(id).map_err(|e| e.to_string())?;
        log::info!("[dev computer] volume {id} read by recover on {}", self.own);
        Ok(disk)
    }
}
fn ago(time: Duration) -> String {
    let minutes = time.as_secs() / 60;
    match minutes {
        0 => "just now".into(),
        1..60 => format!("{minutes} min ago"),
        60..2880 => format!("{} h ago", minutes / 60),
        _ => format!("{} days ago", minutes / 1440),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{new_world, overworld};
    use super::*;

    #[test]
    fn only_operators_and_only_while_alone() {
        let access = Access::default();
        assert!(access.check().is_err());
        access.used_by(true);
        assert!(access.check().is_ok());
        access.used_by(false);
        access.used_by(true);
        assert!(access.check().is_err());
    }

    #[test]
    fn lost_disks_are_listed_and_only_read() {
        let tmp = tempfile::tempdir().unwrap();
        let store = new_world(tmp.path()).store;
        let place = |x| store.take_place(overworld([x, 0, 0]), None).unwrap();
        let ((own, ..), (gone, owner, _), (used, ..), (empty, ..)) =
            (place(0), place(1), place(2), place(3));
        let mut disk = Filesystem::new();
        disk.write("/note", b"hi").unwrap();
        store
            .save_owned(gone, owner, &Filesystem::new(), &disk)
            .unwrap();
        let access = Arc::new(Access::default());
        let mut lost = Lost::new(store.clone(), access.clone(), own);
        assert!(lost.list().is_err() && lost.load(&gone.to_string()).is_err());
        access.used_by(true);
        assert_eq!(lost.list(), Ok(None));
        assert!(matches!(*access.survey(), Survey::Wanted));
        let at = |x| overworld([x, 0, 0]);
        let found = vec![
            (own, Place::InUse(at(0))),
            (gone, Place::Vanished(at(1))),
            (used, Place::InUse(at(2))),
            (empty, Place::Item),
        ];
        *access.survey() = Survey::Ready(Instant::now(), Ok(found));
        assert_eq!(lost.list(), Ok(Some(3)));
        let lines: Vec<_> = (0..3).map(|n| lost.describe(n).unwrap()).collect();
        let shown: Vec<_> = lines.iter().filter(|(lost, _)| *lost).collect();
        assert_eq!(shown.len(), 1);
        let want = "1 file, 1 KiB, just now  computer gone from 1 0 0 in overworld\n    note";
        assert!(shown[0].1.ends_with(want), "{lines:?}");
        assert!(lost.describe(3).is_err());
        let before = store.owners().unwrap();
        assert_eq!(lost.load(&gone.to_string()[..SHOWN]), Ok(disk));
        assert_eq!(store.owners().unwrap(), before);
        assert!(lost.load("").is_err() && lost.load(&own.to_string()).is_err());
        access.used_by(false);
        assert!(lost.describe(0).is_err() && lost.load(&gone.to_string()).is_err());
    }
}
