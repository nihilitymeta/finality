//! Server-side ownership ledger. This is not a block/entity integration.
//!
//! Owner keys must be derived by trusted server code from a world's canonical
//! placement identity, never from item or block NBT. A detached ticket is a
//! single-use bearer capability and must only be transferred by trusted code.
use super::{Error, VolumeId, VolumeStore, random_id};
use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::OpenOptions;
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};

const INDEX: &str = "owners-v1";
const MAGIC: &[u8; 8] = b"FVOWN\0\0\x03";
/// Without who placed a volume and whether it is locked. Still read.
const MAGIC_2: &[u8; 8] = b"FVOWN\0\0\x02";
const MAX_ENTRIES: usize = 4096;
const RECORD: usize = 66;
const RECORD_2: usize = 49;
const MAX_BYTES: usize = 20 + MAX_ENTRIES * RECORD;

/// Opaque bounded placement identity supplied by trusted server code.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OwnerKey([u8; 16]);
impl OwnerKey {
    /// Construct from the server's canonical dimension registry ID and block
    /// coordinates. IDs must be stable and unique for the world lifetime; the
    /// host must validate coordinate bounds and never trust client-supplied IDs.
    pub fn from_server_location(dimension: u32, x: i32, y: i32, z: i32) -> Self {
        let mut bytes = [0; 16];
        bytes[..4].copy_from_slice(&dimension.to_le_bytes());
        bytes[4..8].copy_from_slice(&x.to_le_bytes());
        bytes[8..12].copy_from_slice(&y.to_le_bytes());
        bytes[12..].copy_from_slice(&z.to_le_bytes());
        Self(bytes)
    }
    /// The dimension and block coordinates it was made from.
    pub fn server_location(self) -> (u32, [i32; 3]) {
        let part = |n: usize| {
            let b = &self.0[n * 4..];
            [b[0], b[1], b[2], b[3]]
        };
        let [x, y, z] = [1, 2, 3].map(|n| i32::from_le_bytes(part(n)));
        (u32::from_le_bytes(part(0)), [x, y, z])
    }
}
/// Trusted placement handle. The generation is randomly generated on every
/// bind or placement and must be stored only in trusted host-managed metadata.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OwnerHandle {
    location: OwnerKey,
    generation: [u8; 16],
}
impl OwnerHandle {
    pub fn location(self) -> OwnerKey {
        self.location
    }
    pub fn generation_bytes(self) -> [u8; 16] {
        self.generation
    }
    /// The host must authenticate and validate this metadata itself.
    pub fn from_trusted_metadata(location: OwnerKey, generation: [u8; 16]) -> Self {
        Self {
            location,
            generation,
        }
    }
}
/// Single-use server-generated transfer capability; do not accept arbitrary
/// item metadata as evidence that an item is legitimately being placed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransferTicket([u8; 16]);
impl TransferTicket {
    /// Encode into trusted server-managed transfer metadata.
    pub fn to_bytes(self) -> [u8; 16] {
        self.0
    }
    /// Decode only metadata authenticated by the embedding host.
    pub fn from_trusted_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum State {
    Placed(OwnerHandle),
    Detached(TransferTicket),
}
/// Who may use a volume. Kept here, enforced by the host.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Access {
    /// The player who placed it, by UUID; while it is locked, the one who had placed it then.
    pub placer: Option<u128>,
    /// Only for the placer.
    pub locked: bool,
}
#[derive(Clone, Copy, Debug)]
struct Entry {
    id: VolumeId,
    state: State,
    access: Access,
}
fn invalid() -> Error {
    Error::Io(io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid ownership index",
    ))
}
// Non-cryptographic FNV-1a detects accidental corruption, not tampering.
pub(super) fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    })
}
fn encode(entries: &[Entry]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + entries.len() * RECORD);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for e in entries {
        out.extend_from_slice(&e.id.0);
        match e.state {
            State::Placed(handle) => {
                out.push(0);
                out.extend_from_slice(&handle.location.0);
                out.extend_from_slice(&handle.generation);
            }
            State::Detached(ticket) => {
                out.push(1);
                out.extend_from_slice(&ticket.0);
                out.extend_from_slice(&[0; 16]);
            }
        }
        out.push(u8::from(e.access.locked));
        out.extend_from_slice(&e.access.placer.unwrap_or(0).to_be_bytes());
    }
    out.extend_from_slice(&checksum(&out).to_le_bytes());
    out
}
fn decode(bytes: &[u8]) -> Result<Vec<Entry>, Error> {
    let record = match bytes.get(..8) {
        Some(magic) if magic == MAGIC => RECORD,
        Some(magic) if magic == MAGIC_2 => RECORD_2,
        _ => return Err(invalid()),
    };
    if bytes.len() < 20 {
        return Err(invalid());
    }
    let count = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    if count > MAX_ENTRIES || bytes.len() != 20 + count * record {
        return Err(invalid());
    }
    let end = bytes.len() - 8;
    if checksum(&bytes[..end]) != u64::from_le_bytes(bytes[end..].try_into().unwrap()) {
        return Err(invalid());
    }
    let mut entries: Vec<Entry> = Vec::with_capacity(count);
    let (mut ids, mut places, mut tickets) = (HashSet::new(), HashSet::new(), HashSet::new());
    for r in bytes[12..end].chunks_exact(record) {
        let id = VolumeId(r[..16].try_into().unwrap());
        let value = r[17..33].try_into().unwrap();
        let generation = r[33..49].try_into().unwrap();
        let state = match r[16] {
            0 => State::Placed(OwnerHandle {
                location: OwnerKey(value),
                generation,
            }),
            1 if generation == [0; 16] => State::Detached(TransferTicket(value)),
            _ => return Err(invalid()),
        };
        let access = match r.get(RECORD_2..) {
            Some([locked @ 0..=1, placer @ ..]) => {
                let placer = u128::from_be_bytes(placer.try_into().map_err(|_| invalid())?);
                Access {
                    placer: (placer != 0).then_some(placer),
                    locked: *locked == 1,
                }
            }
            Some([_, ..]) => return Err(invalid()),
            _ => Access::default(),
        };
        let new = match state {
            State::Placed(handle) => places.insert(handle.location.0),
            State::Detached(ticket) => tickets.insert(ticket.0),
        };
        if !new || !ids.insert(id) {
            return Err(invalid());
        }
        entries.push(Entry { id, state, access });
    }
    Ok(entries)
}
impl VolumeStore {
    /// Provision an empty ledger ONCE for a new world, before assigning any
    /// owned volume. Never call to recover a missing/corrupt ledger: restore a
    /// coordinated backup or perform explicit offline reconciliation instead.
    pub fn initialize_ownership(&self) -> Result<(), Error> {
        let _guard = self
            .writes
            .lock()
            .map_err(|_| io::Error::other("volume write lock poisoned"))?;
        self.ensure_ownership_certain()?;
        let mut options = OpenOptions::new();
        options
            .write(true)
            .create_new(true)
            .follow(FollowSymlinks::No);
        let mut f = self.dir.open_with(INDEX, &options)?;
        // Once the name exists, *any* failure can leave an incomplete or
        // unsynced ledger visible. Fence this instance until reopening.
        let result = (|| -> io::Result<()> {
            #[cfg(test)]
            if self
                .ownership_init_failure
                .load(std::sync::atomic::Ordering::SeqCst)
                == 1
            {
                f.write_all(b"FVOWN")?;
                return Err(io::Error::other("injected partial write"));
            }
            f.write_all(&encode(&[]))?;
            #[cfg(test)]
            if self
                .ownership_init_failure
                .load(std::sync::atomic::Ordering::SeqCst)
                == 2
            {
                return Err(io::Error::other("injected file sync failure"));
            }
            f.sync_all()?;
            #[cfg(test)]
            if self
                .ownership_init_failure
                .load(std::sync::atomic::Ordering::SeqCst)
                == 3
            {
                return Err(io::Error::other("injected directory sync failure"));
            }
            super::sync_directory(&self.dir)?;
            Ok(())
        })();
        match result {
            Ok(()) => Ok(()),
            Err(e) => {
                self.ownership_uncertain
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                Err(Error::CommitUncertain(e))
            }
        }
    }

    fn ensure_ownership_certain(&self) -> Result<(), Error> {
        if self
            .ownership_uncertain
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(io::Error::other("ownership commit uncertain; reopen store").into());
        }
        Ok(())
    }
    fn read_owners(&self) -> Result<Vec<Entry>, Error> {
        self.ensure_ownership_certain()?;
        let mut opts = OpenOptions::new();
        opts.read(true).follow(FollowSymlinks::No);
        let f = self.dir.open_with(INDEX, &opts)?;
        if !f.metadata()?.is_file() {
            return Err(invalid());
        }
        let mut bytes = Vec::new();
        f.take((MAX_BYTES + 1) as u64).read_to_end(&mut bytes)?;
        decode(&bytes)
    }
    fn commit_owners(&self, entries: &[Entry]) -> Result<(), Error> {
        let mut temp = None;
        for _ in 0..16 {
            let name = format!(".owners-{}.tmp", random_id()?);
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true).follow(FollowSymlinks::No);
            match self.dir.open_with(&name, &opts) {
                Ok(f) => {
                    temp = Some((name, f));
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        let (name, mut f) = temp.ok_or(Error::Collision)?;
        let result = (|| {
            f.write_all(&encode(entries))?;
            f.sync_all()?;
            self.dir.rename(&name, &self.dir, INDEX)?;
            #[cfg(test)]
            if self
                .ownership_fail_after_rename
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err(Error::CommitUncertain(io::Error::other(
                    "injected sync failure",
                )));
            }
            self.sync_dir().map_err(|e| match e {
                Error::Io(e) => Error::CommitUncertain(e),
                e => e,
            })
        })();
        if matches!(result, Err(Error::CommitUncertain(_))) {
            self.ownership_uncertain
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        if result.is_err() {
            let _ = self.dir.remove_file(&name);
        }
        result
    }
    /// Bind a freshly-created, never previously assigned volume.
    pub fn bind_new_owner(&self, id: VolumeId, owner: OwnerKey) -> Result<OwnerHandle, Error> {
        let _g = self
            .writes
            .lock()
            .map_err(|_| io::Error::other("volume write lock poisoned"))?;
        let mut entries = self.read_owners()?;
        self.load(id)?;
        if entries.len() == MAX_ENTRIES
            || entries
                .iter()
                .any(|e| e.id == id || matches!(e.state, State::Placed(h) if h.location == owner))
        {
            return Err(Error::Conflict);
        }
        let handle = OwnerHandle {
            location: owner,
            generation: random_id()?.0,
        };
        entries.push(Entry {
            id,
            state: State::Placed(handle),
            access: Access::default(),
        });
        self.commit_owners(&entries)?;
        Ok(handle)
    }
    /// Initialize the ledger only for a store that has never held a volume. A store with
    /// volumes but no ledger is left alone and reported: it may have lost its ledger.
    pub fn ensure_ownership(&self) -> Result<(), Error> {
        match self.dir.symlink_metadata(INDEX) {
            Ok(_) => self.read_owners().map(drop),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                for entry in self.dir.entries()? {
                    if entry?.file_name().to_string_lossy().ends_with(".fvfs") {
                        return Err(invalid());
                    }
                }
                self.initialize_ownership()
            }
            Err(e) => Err(e.into()),
        }
    }
    /// Detach whatever volume is bound at `location`, if any. For server removal hooks,
    /// which know where a block was but cannot read its metadata.
    pub fn detach_at(
        &self,
        location: OwnerKey,
    ) -> Result<Option<(VolumeId, TransferTicket)>, Error> {
        let _g = self
            .writes
            .lock()
            .map_err(|_| io::Error::other("volume write lock poisoned"))?;
        let mut entries = self.read_owners()?;
        let Some(entry) = entries
            .iter_mut()
            .find(|e| matches!(e.state, State::Placed(h) if h.location == location))
        else {
            return Ok(None);
        };
        let ticket = TransferTicket(random_id()?.0);
        entry.state = State::Detached(ticket);
        let id = entry.id;
        self.commit_owners(&entries)?;
        Ok(Some((id, ticket)))
    }
    /// Every volume in the ledger, and where it is bound; `None` if it is detached. For
    /// administration: it says nothing about who may read them.
    pub fn owners(&self) -> Result<Vec<(VolumeId, Option<OwnerKey>)>, Error> {
        let _g = self
            .writes
            .lock()
            .map_err(|_| io::Error::other("volume write lock poisoned"))?;
        let entries = self.read_owners()?.into_iter();
        let place = |state| match state {
            State::Placed(handle) => Some(handle.location),
            State::Detached(_) => None,
        };
        Ok(entries.map(|e| (e.id, place(e.state))).collect())
    }
    /// The dimensions of all places in the ledger. The caller holds `writes`.
    pub(super) fn placed_dimensions(&self) -> Result<Vec<u32>, Error> {
        let entries = self.read_owners()?.into_iter();
        let dimension = |e: Entry| match e.state {
            State::Placed(handle) => Some(handle.location.server_location().0),
            State::Detached(_) => None,
        };
        Ok(entries.filter_map(dimension).collect())
    }
    /// Delete a volume for good, if it is still where the caller saw it: bound at `place`, or
    /// detached. A ticket for it becomes worthless. For administration.
    pub fn delete(&self, id: VolumeId, place: Option<OwnerKey>) -> Result<(), Error> {
        self.delete_all(&[(id, place)])
    }
    /// The same for many with one change of the ledger. Nothing changes if one is not where the
    /// caller saw it.
    pub fn delete_all(&self, gone: &[(VolumeId, Option<OwnerKey>)]) -> Result<(), Error> {
        let _g = self.lock()?;
        let mut entries = self.read_owners()?;
        let here = |state| match state {
            State::Placed(handle) => Some(handle.location),
            State::Detached(_) => None,
        };
        let before = entries.len();
        let places: HashMap<_, _> = gone.iter().copied().collect();
        entries.retain(|e| places.get(&e.id) != Some(&here(e.state)));
        if before - entries.len() != gone.len() {
            return Err(Error::Conflict);
        }
        // The ledger first: a crash may leave files nobody knows of, but no entry without one.
        self.commit_owners(&entries)?;
        let mut result = Ok(());
        for (id, _) in gone {
            match self.dir.remove_file(super::filename(*id)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => result = Err(e.into()),
                _ => {}
            }
        }
        result
    }
    /// Make a detached copy of a volume, with a ticket of its own. The original, its entry and
    /// its ticket stay as they are. For administration.
    pub fn copy_detached(&self, id: VolumeId) -> Result<(VolumeId, TransferTicket), Error> {
        let _g = self
            .writes
            .lock()
            .map_err(|_| io::Error::other("volume write lock poisoned"))?;
        let mut entries = self.read_owners()?;
        if entries.len() >= MAX_ENTRIES {
            return Err(Error::Full);
        }
        let ticket = TransferTicket(random_id()?.0);
        let access = entries.iter().find(|e| e.id == id).map(|e| e.access);
        let copy = self.create_with(&self.load(id)?)?;
        entries.push(Entry {
            id: copy,
            state: State::Detached(ticket),
            // A lock holds for the copy too.
            access: access.unwrap_or_default(),
        });
        match self.commit_owners(&entries) {
            Ok(()) => Ok((copy, ticket)),
            Err(e) => {
                // Nobody knows of the new file, unless the ledger might.
                if !matches!(e, Error::CommitUncertain(_)) {
                    let _ = self.dir.remove_file(super::filename(copy));
                }
                Err(e)
            }
        }
    }
    /// Who is bound at a location.
    pub fn owner_at(&self, location: OwnerKey) -> Result<Option<(VolumeId, OwnerHandle)>, Error> {
        let _g = self
            .writes
            .lock()
            .map_err(|_| io::Error::other("volume write lock poisoned"))?;
        let found = self.read_owners()?.into_iter().find_map(|e| match e.state {
            State::Placed(h) if h.location == location => Some((e.id, h)),
            _ => None,
        });
        Ok(found)
    }
    /// Who may use a volume.
    pub fn access(&self, id: VolumeId) -> Result<Access, Error> {
        let _g = self.lock()?;
        let entries = self.read_owners()?;
        let entry = entries.iter().find(|e| e.id == id);
        Ok(entry.ok_or(Error::Conflict)?.access)
    }
    /// All locked volumes.
    pub fn locked(&self) -> Result<HashSet<VolumeId>, Error> {
        let _g = self.lock()?;
        let entries = self.read_owners()?.into_iter();
        Ok(entries.filter(|e| e.access.locked).map(|e| e.id).collect())
    }
    /// Lock or unlock a volume for its placer. The host checks who may.
    pub fn set_locked(&self, id: VolumeId, owner: OwnerHandle, locked: bool) -> Result<(), Error> {
        let _g = self.lock()?;
        let mut entries = self.read_owners()?;
        let entry = entries
            .iter_mut()
            .find(|e| e.id == id && e.state == State::Placed(owner))
            .ok_or(Error::Conflict)?;
        if locked && entry.access.placer.is_none() {
            return Err(Error::Conflict);
        }
        entry.access.locked = locked;
        self.commit_owners(&entries)
    }
    /// `take_place_by` nobody.
    pub fn take_place(
        &self,
        location: OwnerKey,
        carried: Option<(VolumeId, TransferTicket)>,
    ) -> Result<(VolumeId, OwnerHandle, Option<VolumeId>), Error> {
        self.take_place_by(None, location, carried)
    }
    /// Bind a location in one step: to the volume a ticket stands for, or to a new one. A volume
    /// still bound there is detached and returned. Nothing changes if the ticket is not valid or
    /// the ledger is full. The volume becomes the placer's, unless it is locked.
    pub fn take_place_by(
        &self,
        placer: Option<u128>,
        location: OwnerKey,
        carried: Option<(VolumeId, TransferTicket)>,
    ) -> Result<(VolumeId, OwnerHandle, Option<VolumeId>), Error> {
        let _g = self
            .writes
            .lock()
            .map_err(|_| io::Error::other("volume write lock poisoned"))?;
        let mut entries = self.read_owners()?;
        let entry = match carried {
            Some((id, ticket)) => {
                let valid = |e: &Entry| e.id == id && e.state == State::Detached(ticket);
                let entry = entries.iter().position(valid).ok_or(Error::Conflict)?;
                self.load(id)?;
                Some(entry)
            }
            None if entries.len() >= MAX_ENTRIES => return Err(Error::Full),
            None => None,
        };
        let before = entries
            .iter_mut()
            .find(|e| matches!(e.state, State::Placed(h) if h.location == location));
        let replaced = match before {
            Some(entry) => {
                entry.state = State::Detached(TransferTicket(random_id()?.0));
                Some(entry.id)
            }
            None => None,
        };
        let handle = OwnerHandle {
            location,
            generation: random_id()?.0,
        };
        let state = State::Placed(handle);
        let id = match entry {
            Some(entry) => {
                let entry = &mut entries[entry];
                entry.state = state;
                if !entry.access.locked {
                    entry.access.placer = placer;
                }
                entry.id
            }
            None => {
                let id = self.create()?;
                let access = Access {
                    placer,
                    locked: false,
                };
                entries.push(Entry { id, state, access });
                id
            }
        };
        match self.commit_owners(&entries) {
            Ok(()) => Ok((id, handle, replaced)),
            Err(e) => {
                // Nobody knows of the new file, unless the ledger might.
                if carried.is_none() && !matches!(e, Error::CommitUncertain(_)) {
                    let _ = self.dir.remove_file(super::filename(id));
                }
                Err(e)
            }
        }
    }
    fn verify_owner(&self, id: VolumeId, handle: OwnerHandle) -> Result<(), Error> {
        if !self
            .read_owners()?
            .iter()
            .any(|e| e.id == id && e.state == State::Placed(handle))
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }
    /// Check only; access separately using raw APIs is not atomic with this check.
    pub fn check_owner(&self, id: VolumeId, handle: OwnerHandle) -> Result<(), Error> {
        let _g = self
            .writes
            .lock()
            .map_err(|_| io::Error::other("volume write lock poisoned"))?;
        self.verify_owner(id, handle)?;
        self.load(id)?;
        Ok(())
    }
    /// Authorize and read while holding the same mutex used by transfers.
    pub fn load_owned(
        &self,
        id: VolumeId,
        handle: OwnerHandle,
    ) -> Result<super::Filesystem, Error> {
        let _g = self
            .writes
            .lock()
            .map_err(|_| io::Error::other("volume write lock poisoned"))?;
        self.verify_owner(id, handle)?;
        self.load(id)
    }
    /// Authorize and save atomically with respect to ownership transitions.
    pub fn save_owned(
        &self,
        id: VolumeId,
        handle: OwnerHandle,
        expected: &super::Filesystem,
        fs: &super::Filesystem,
    ) -> Result<(), Error> {
        let _g = self
            .writes
            .lock()
            .map_err(|_| io::Error::other("volume write lock poisoned"))?;
        self.verify_owner(id, handle)?;
        self.save_locked(id, expected, fs)
    }
    /// Detach the current owner and issue one transfer ticket.
    pub fn detach_owner(&self, id: VolumeId, owner: OwnerHandle) -> Result<TransferTicket, Error> {
        let _g = self
            .writes
            .lock()
            .map_err(|_| io::Error::other("volume write lock poisoned"))?;
        let mut entries = self.read_owners()?;
        self.load(id)?;
        let pos = entries
            .iter()
            .position(|e| e.id == id && e.state == State::Placed(owner))
            .ok_or(Error::Conflict)?;
        let mut ticket = None;
        for _ in 0..16 {
            let candidate = TransferTicket(random_id()?.0);
            if !entries
                .iter()
                .any(|e| e.state == State::Detached(candidate))
            {
                ticket = Some(candidate);
                break;
            }
        }
        let ticket = ticket.ok_or(Error::Collision)?;
        entries[pos].state = State::Detached(ticket);
        self.commit_owners(&entries)?;
        Ok(ticket)
    }
    /// Consume a ticket once, and issue a new placement generation.
    pub fn place_owner(
        &self,
        id: VolumeId,
        ticket: TransferTicket,
        owner: OwnerKey,
    ) -> Result<OwnerHandle, Error> {
        let _g = self
            .writes
            .lock()
            .map_err(|_| io::Error::other("volume write lock poisoned"))?;
        let mut entries = self.read_owners()?;
        self.load(id)?;
        if entries
            .iter()
            .any(|e| matches!(e.state, State::Placed(h) if h.location == owner))
        {
            return Err(Error::Conflict);
        }
        let entry = entries
            .iter_mut()
            .find(|e| e.id == id && e.state == State::Detached(ticket))
            .ok_or(Error::Conflict)?;
        let handle = OwnerHandle {
            location: owner,
            generation: random_id()?.0,
        };
        entry.state = State::Placed(handle);
        self.commit_owners(&entries)?;
        Ok(handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cap_std::{ambient_authority, fs::Dir};
    use std::sync::atomic::Ordering;

    fn store(path: &std::path::Path) -> VolumeStore {
        VolumeStore::open(&Dir::open_ambient_dir(path, ambient_authority()).unwrap()).unwrap()
    }
    fn key(x: i32) -> OwnerKey {
        OwnerKey::from_server_location(7, x, 64, 0)
    }

    #[test]
    fn initialization_failures_fence_and_reopen_requires_valid_synced_index() {
        for stage in 1..=3 {
            let dir = tempfile::tempdir().unwrap();
            let s = store(dir.path());
            let id = s.create().unwrap();
            s.ownership_init_failure.store(stage, Ordering::SeqCst);
            assert!(matches!(
                s.initialize_ownership(),
                Err(Error::CommitUncertain(_))
            ));
            assert!(s.bind_new_owner(id, key(1)).is_err());
            assert!(s.initialize_ownership().is_err());
            drop(s);
            let s = store(dir.path());
            if stage == 1 {
                assert!(s.bind_new_owner(id, key(1)).is_err());
            } else {
                s.bind_new_owner(id, key(1)).unwrap();
            }
        }
    }
    #[test]
    fn transfer_is_one_use_and_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        let id = s.create().unwrap();
        assert!(s.bind_new_owner(id, key(1)).is_err()); // missing index
        s.initialize_ownership().unwrap();
        assert!(s.initialize_ownership().is_err());
        let owner = s.bind_new_owner(id, key(1)).unwrap();
        assert!(s.bind_new_owner(id, key(2)).is_err());
        let other = s.create().unwrap();
        assert!(s.bind_new_owner(other, key(1)).is_err());
        let ticket = s.detach_owner(id, owner).unwrap();
        assert!(s.check_owner(id, owner).is_err());
        drop(s);
        let s = store(dir.path());
        let next_owner = s.place_owner(id, ticket, key(2)).unwrap();
        assert!(s.place_owner(id, ticket, key(3)).is_err());
        assert!(s.check_owner(id, owner).is_err());
        s.check_owner(id, next_owner).unwrap();
        let next = s.detach_owner(id, next_owner).unwrap();
        assert!(s.place_owner(id, ticket, key(3)).is_err());
        s.place_owner(id, next, key(1)).unwrap();
    }
    #[test]
    fn simultaneous_redemption_has_one_winner() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        s.initialize_ownership().unwrap();
        let id = s.create().unwrap();
        let owner = s.bind_new_owner(id, key(1)).unwrap();
        let ticket = s.detach_owner(id, owner).unwrap();
        std::thread::scope(|scope| {
            let a = scope.spawn(|| s.place_owner(id, ticket, key(2)).is_ok());
            let b = scope.spawn(|| s.place_owner(id, ticket, key(3)).is_ok());
            assert_ne!(a.join().unwrap(), b.join().unwrap());
        });
    }
    #[test]
    fn uncertain_commit_fences_until_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        s.initialize_ownership().unwrap();
        let id = s.create().unwrap();
        let owner = s.bind_new_owner(id, key(1)).unwrap();
        s.ownership_fail_after_rename.store(true, Ordering::SeqCst);
        assert!(matches!(
            s.detach_owner(id, owner),
            Err(Error::CommitUncertain(_))
        ));
        assert!(s.check_owner(id, owner).is_err());
        assert!(s.bind_new_owner(s.create().unwrap(), key(2)).is_err());
        drop(s);
        let s = store(dir.path());
        assert!(s.check_owner(id, owner).is_err()); // detached ticket was not returned
    }
    #[test]
    fn detach_by_location_and_guarded_access_follow_the_volume() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        s.ensure_ownership().unwrap();
        s.ensure_ownership().unwrap();
        let id = s.create().unwrap();
        let first = s.bind_new_owner(id, key(1)).unwrap();
        assert_eq!(s.detach_at(key(2)).unwrap(), None);
        let empty = s.load_owned(id, first).unwrap();
        let (found, ticket) = s.detach_at(key(1)).unwrap().unwrap();
        assert_eq!(found, id);
        assert!(s.load_owned(id, first).is_err());
        // Same location again: the old generation stays dead.
        let second = s.place_owner(id, ticket, key(1)).unwrap();
        assert!(s.save_owned(id, first, &empty, &empty).is_err());
        s.save_owned(id, second, &empty, &empty).unwrap();
    }
    #[test]
    fn owners_lists_places_and_detached_volumes() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        s.ensure_ownership().unwrap();
        let at = OwnerKey::from_server_location(2, -5, -64, i32::MAX);
        assert_eq!(at.server_location(), (2, [-5, -64, i32::MAX]));
        let (a, ..) = s.take_place(at, None).unwrap();
        let (b, ..) = s.take_place(key(1), None).unwrap();
        s.detach_at(key(1)).unwrap();
        assert_eq!(s.owners().unwrap(), [(a, Some(at)), (b, None)]);
        assert!(!s.glance(a).unwrap().1);
    }
    #[test]
    fn a_copy_leaves_the_original_and_its_ticket() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        s.ensure_ownership().unwrap();
        let (id, owner, _) = s.take_place(key(1), None).unwrap();
        let mut fs = s.load(id).unwrap();
        fs.write("/note", b"hi").unwrap();
        s.save_owned(id, owner, &s.load(id).unwrap(), &fs).unwrap();
        assert!(s.glance(id).unwrap().1);
        let (_, ticket) = s.detach_at(key(1)).unwrap().unwrap();
        let (copy, other) = s.copy_detached(id).unwrap();
        assert!(copy != id && s.place_owner(id, other, key(2)).is_err());
        s.place_owner(id, ticket, key(2)).unwrap();
        s.place_owner(copy, other, key(3)).unwrap();
        assert_eq!(
            (s.load(id).unwrap(), s.load(copy).unwrap()),
            (fs.clone(), fs)
        );
        assert!(s.copy_detached(random_id().unwrap()).is_err());
        assert_eq!(s.owners().unwrap().len(), 2);
    }
    #[test]
    fn a_lock_stays_with_the_volume() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        s.ensure_ownership().unwrap();
        let access = |placer, locked| Access { placer, locked };
        let (id, owner, _) = s.take_place_by(Some(7), key(1), None).unwrap();
        assert_eq!(s.access(id).unwrap(), access(Some(7), false));
        // Whoever places it next has it, while it is not locked.
        let (_, ticket) = s.detach_at(key(1)).unwrap().unwrap();
        assert!(s.set_locked(id, owner, true).is_err());
        let carried = Some((id, ticket));
        let (_, owner, _) = s.take_place_by(Some(8), key(1), carried).unwrap();
        assert_eq!(s.access(id).unwrap(), access(Some(8), false));
        s.set_locked(id, owner, true).unwrap();
        let (_, ticket) = s.detach_at(key(1)).unwrap().unwrap();
        let (copy, _) = s.copy_detached(id).unwrap();
        s.take_place_by(Some(9), key(2), Some((id, ticket)))
            .unwrap();
        drop(s);
        let s = store(dir.path());
        assert_eq!(s.access(id).unwrap(), access(Some(8), true));
        assert_eq!(s.access(copy).unwrap(), access(Some(8), true));
        // Nobody could open it again.
        let (id, owner, _) = s.take_place(key(3), None).unwrap();
        assert!(s.set_locked(id, owner, true).is_err());
    }
    #[test]
    fn ledgers_without_locks_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        s.ensure_ownership().unwrap();
        let (a, owner, _) = s.take_place_by(Some(7), key(1), None).unwrap();
        let (b, ..) = s.take_place(key(2), None).unwrap();
        let (_, ticket) = s.detach_at(key(2)).unwrap().unwrap();
        // As version 2 wrote it.
        let file = dir.path().join("finality-volumes").join(INDEX);
        let now = std::fs::read(&file).unwrap();
        let mut old = MAGIC_2.to_vec();
        old.extend(&now[8..12]);
        for record in now[12..now.len() - 8].chunks(RECORD) {
            old.extend(&record[..RECORD_2]);
        }
        old.extend(checksum(&old).to_le_bytes());
        std::fs::write(&file, old).unwrap();
        s.check_owner(a, owner).unwrap();
        assert_eq!(s.access(a).unwrap(), Access::default());
        s.take_place_by(Some(8), key(2), Some((b, ticket))).unwrap();
        assert_eq!(s.access(b).unwrap().placer, Some(8));
        assert_eq!(&std::fs::read(&file).unwrap()[..8], MAGIC);
        s.check_owner(a, owner).unwrap();
    }
    #[test]
    fn deleting_needs_the_right_place() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        s.ensure_ownership().unwrap();
        let (a, owner, _) = s.take_place(key(1), None).unwrap();
        let (b, ..) = s.take_place(key(2), None).unwrap();
        assert!(matches!(s.delete(a, None), Err(Error::Conflict)));
        assert!(matches!(s.delete(a, Some(key(2))), Err(Error::Conflict)));
        let (_, ticket) = s.detach_at(key(2)).unwrap().unwrap();
        assert!(matches!(s.delete(b, Some(key(2))), Err(Error::Conflict)));
        s.delete(b, None).unwrap();
        // Its item is worth nothing now.
        let placed = s.take_place(key(2), Some((b, ticket)));
        assert!(matches!(placed, Err(Error::Conflict)));
        assert!(s.load(b).is_err());
        s.delete(a, Some(key(1))).unwrap();
        assert!(s.load_owned(a, owner).is_err());
        assert!(matches!(s.delete(a, Some(key(1))), Err(Error::Conflict)));
        assert!(s.owners().unwrap().is_empty());
        // Even without its file an entry can go.
        let (c, ..) = s.take_place(key(3), None).unwrap();
        s.dir.remove_file(super::super::filename(c)).unwrap();
        s.delete(c, Some(key(3))).unwrap();
        // Many at once: all or none.
        let mut many = Vec::new();
        for x in 0..3 {
            many.push((s.take_place(key(x), None).unwrap().0, Some(key(x))));
        }
        let wrong = [many[0], (many[1].0, None)];
        assert!(matches!(s.delete_all(&wrong), Err(Error::Conflict)));
        assert!(s.owners().unwrap() == many && s.load(many[0].0).is_ok());
        s.delete_all(&many[..2]).unwrap();
        assert!(s.owners().unwrap() == many[2..] && s.load(many[0].0).is_err());
        s.delete_all(&many[2..]).unwrap();
        drop(s);
        store(dir.path()).ensure_ownership().unwrap();
    }
    #[test]
    fn taking_a_place_is_one_step() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        s.ensure_ownership().unwrap();
        let files = || {
            let all = std::fs::read_dir(dir.path().join("finality-volumes")).unwrap();
            let names = all.map(|e| e.unwrap().file_name().into_string().unwrap());
            names.filter(|n| n.ends_with(".fvfs")).count()
        };
        let (a, first, none) = s.take_place(key(1), None).unwrap();
        assert_eq!(
            (none, s.owner_at(key(1)).unwrap()),
            (None, Some((a, first)))
        );
        let (_, ticket) = s.detach_at(key(1)).unwrap().unwrap();
        let (b, _, _) = s.take_place(key(2), None).unwrap();
        // A wrong ticket does not cost the volume that is there.
        assert!(s.take_place(key(2), Some((b, ticket))).is_err());
        assert_eq!(s.owner_at(key(2)).unwrap().unwrap().0, b);
        let (same, _, replaced) = s.take_place(key(2), Some((a, ticket))).unwrap();
        assert_eq!((same, replaced), (a, Some(b)));
        assert!(s.take_place(key(3), Some((a, ticket))).is_err());
        assert_eq!(files(), 2);
        // A full ledger makes no files.
        let mut all = s.read_owners().unwrap();
        while all.len() < MAX_ENTRIES {
            all.push(Entry {
                access: Access::default(),
                id: random_id().unwrap(),
                state: State::Detached(TransferTicket(random_id().unwrap().0)),
            });
        }
        s.commit_owners(&all).unwrap();
        assert!(matches!(s.take_place(key(9), None), Err(Error::Full)));
        assert_eq!(files(), 2);
    }
    #[test]
    fn lost_ledger_is_not_recreated() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        s.create().unwrap();
        assert!(s.ensure_ownership().is_err());
        assert!(!dir.path().join("finality-volumes").join(INDEX).exists());
    }
    #[test]
    fn a_flipped_bit_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        s.ensure_ownership().unwrap();
        let id = s.create().unwrap();
        let owner = s.bind_new_owner(id, key(1)).unwrap();
        let path = dir.path().join("finality-volumes").join(INDEX);
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[30] ^= 1;
        std::fs::write(&path, bytes).unwrap();
        assert!(s.check_owner(id, owner).is_err());
    }
    #[test]
    fn corruption_and_foreign_world_fail_closed() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let s = store(a.path());
        s.initialize_ownership().unwrap();
        let t = store(b.path());
        t.initialize_ownership().unwrap();
        let id = s.create().unwrap();
        let owner = s.bind_new_owner(id, key(1)).unwrap();
        let ticket = s.detach_owner(id, owner).unwrap();
        assert!(t.place_owner(id, ticket, key(2)).is_err());
        std::fs::write(a.path().join("finality-volumes").join(INDEX), b"broken").unwrap();
        assert!(s.place_owner(id, ticket, key(2)).is_err());
        assert!(s.initialize_ownership().is_err());
        std::fs::remove_file(a.path().join("finality-volumes").join(INDEX)).unwrap();
        assert!(s.place_owner(id, ticket, key(2)).is_err());
    }
}
