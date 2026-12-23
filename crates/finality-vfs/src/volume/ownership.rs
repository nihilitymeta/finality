//! Server-side ownership ledger. This is not a block/entity integration.
//!
//! Owner keys must be derived by trusted server code from a world's canonical
//! placement identity, never from item or block NBT. A detached ticket is a
//! single-use bearer capability and must only be transferred by trusted code.
use super::{Error, VolumeId, VolumeStore, random_id};
use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::OpenOptions;
use std::io::{self, Read, Write};

const INDEX: &str = "owners-v1";
const MAGIC: &[u8; 8] = b"FVOWN\0\0\x01";
const MAX_ENTRIES: usize = 4096;
const RECORD: usize = 33;
const MAX_BYTES: usize = 12 + MAX_ENTRIES * RECORD;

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
    Placed(OwnerKey),
    Detached(TransferTicket),
}
#[derive(Clone, Copy, Debug)]
struct Entry {
    id: VolumeId,
    state: State,
}
fn invalid() -> Error {
    Error::Io(io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid ownership index",
    ))
}
fn encode(entries: &[Entry]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + entries.len() * RECORD);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for e in entries {
        out.extend_from_slice(&e.id.0);
        match e.state {
            State::Placed(key) => {
                out.push(0);
                out.extend_from_slice(&key.0);
            }
            State::Detached(ticket) => {
                out.push(1);
                out.extend_from_slice(&ticket.0);
            }
        }
    }
    out
}
fn decode(bytes: &[u8]) -> Result<Vec<Entry>, Error> {
    if bytes.len() < 12 || &bytes[..8] != MAGIC {
        return Err(invalid());
    }
    let count = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    if count > MAX_ENTRIES || bytes.len() != 12 + count * RECORD {
        return Err(invalid());
    }
    let mut entries: Vec<Entry> = Vec::with_capacity(count);
    for r in bytes[12..].chunks_exact(RECORD) {
        let id = VolumeId(r[..16].try_into().unwrap());
        let value = r[17..].try_into().unwrap();
        let state = match r[16] {
            0 => State::Placed(OwnerKey(value)),
            1 => State::Detached(TransferTicket(value)),
            _ => return Err(invalid()),
        };
        if entries.iter().any(|e| e.id == id || e.state == state) {
            return Err(invalid());
        }
        entries.push(Entry { id, state });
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
            self.dir.open(".")?.sync_all()?;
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
    /// Bind a freshly-created, never previously assigned volume. The caller
    /// must serialize this with world state and must not treat raw IDs as proof.
    pub fn bind_new_owner(&self, id: VolumeId, owner: OwnerKey) -> Result<(), Error> {
        let _g = self
            .writes
            .lock()
            .map_err(|_| io::Error::other("volume write lock poisoned"))?;
        let mut entries = self.read_owners()?;
        self.load(id)?;
        if entries.len() == MAX_ENTRIES
            || entries
                .iter()
                .any(|e| e.id == id || e.state == State::Placed(owner))
        {
            return Err(Error::Conflict);
        }
        entries.push(Entry {
            id,
            state: State::Placed(owner),
        });
        self.commit_owners(&entries)
    }
    /// Check a trusted placement before giving it access to a volume.
    pub fn check_owner(&self, id: VolumeId, owner: OwnerKey) -> Result<(), Error> {
        let _g = self
            .writes
            .lock()
            .map_err(|_| io::Error::other("volume write lock poisoned"))?;
        let entries = self.read_owners()?;
        if !entries
            .iter()
            .any(|e| e.id == id && e.state == State::Placed(owner))
        {
            return Err(Error::Conflict);
        }
        self.load(id)?;
        Ok(())
    }
    /// Detach the current owner and issue one transfer ticket.
    pub fn detach_owner(&self, id: VolumeId, owner: OwnerKey) -> Result<TransferTicket, Error> {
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
    /// Consume a ticket once, associating the original volume with the new owner.
    pub fn place_owner(
        &self,
        id: VolumeId,
        ticket: TransferTicket,
        owner: OwnerKey,
    ) -> Result<(), Error> {
        let _g = self
            .writes
            .lock()
            .map_err(|_| io::Error::other("volume write lock poisoned"))?;
        let mut entries = self.read_owners()?;
        self.load(id)?;
        if entries.iter().any(|e| e.state == State::Placed(owner)) {
            return Err(Error::Conflict);
        }
        let entry = entries
            .iter_mut()
            .find(|e| e.id == id && e.state == State::Detached(ticket))
            .ok_or(Error::Conflict)?;
        entry.state = State::Placed(owner);
        self.commit_owners(&entries)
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
        s.bind_new_owner(id, key(1)).unwrap();
        assert!(s.bind_new_owner(id, key(2)).is_err());
        let other = s.create().unwrap();
        assert!(s.bind_new_owner(other, key(1)).is_err());
        let ticket = s.detach_owner(id, key(1)).unwrap();
        assert!(s.check_owner(id, key(1)).is_err());
        drop(s);
        let s = store(dir.path());
        s.place_owner(id, ticket, key(2)).unwrap();
        assert!(s.place_owner(id, ticket, key(3)).is_err());
        assert!(s.check_owner(id, key(1)).is_err());
        s.check_owner(id, key(2)).unwrap();
        let next = s.detach_owner(id, key(2)).unwrap();
        assert!(s.place_owner(id, ticket, key(3)).is_err());
        s.place_owner(id, next, key(1)).unwrap();
    }
    #[test]
    fn simultaneous_redemption_has_one_winner() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        s.initialize_ownership().unwrap();
        let id = s.create().unwrap();
        s.bind_new_owner(id, key(1)).unwrap();
        let ticket = s.detach_owner(id, key(1)).unwrap();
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
        s.bind_new_owner(id, key(1)).unwrap();
        s.ownership_fail_after_rename.store(true, Ordering::SeqCst);
        assert!(matches!(
            s.detach_owner(id, key(1)),
            Err(Error::CommitUncertain(_))
        ));
        assert!(s.check_owner(id, key(1)).is_err());
        assert!(s.bind_new_owner(s.create().unwrap(), key(2)).is_err());
        drop(s);
        let s = store(dir.path());
        assert!(s.check_owner(id, key(1)).is_err()); // detached ticket was not returned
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
        s.bind_new_owner(id, key(1)).unwrap();
        let ticket = s.detach_owner(id, key(1)).unwrap();
        assert!(t.place_owner(id, ticket, key(2)).is_err());
        std::fs::write(a.path().join("finality-volumes").join(INDEX), b"broken").unwrap();
        assert!(s.place_owner(id, ticket, key(2)).is_err());
        assert!(s.initialize_ownership().is_err());
        std::fs::remove_file(a.path().join("finality-volumes").join(INDEX)).unwrap();
        assert!(s.place_owner(id, ticket, key(2)).is_err());
    }
}
