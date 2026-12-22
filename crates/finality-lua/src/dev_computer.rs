//! Opt-in native block with a developer-selected, read-only volume.
use cap_std::{ambient_authority, fs::Dir};
use finality_vfs::volume::{VolumeId, VolumeStore};
use horizon_core::nbt::{Compound, Tag};
use mod_api::{
    AttachmentCodec, AttachmentError, AttachmentType, BlockEntityPart, BlockEntityPartState,
    BlockEntityTickEvent, BlockEntityTicksEvent, BlockPart, BlocksEvent, Host, ItemPart,
    OnBlockPlacedByEvent, Registrar, ServerHost,
};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

const BLOCK: &str = "finality_lua:dev_computer";
const ENV_ID: &str = "FINALITY_DEV_COMPUTER_VOLUME";
static VOLUME: AttachmentType<String> = AttachmentType {
    namespace: "finality_lua",
    name: "dev_computer_volume_id",
    default: String::new,
    codec: Some(AttachmentCodec {
        encode: |id| {
            id.parse::<VolumeId>()
                .map_err(|_| AttachmentError::Decode)?;
            Ok([("id".into(), Tag::String(id.as_str().into()))].into())
        },
        decode: |saved: &Compound| match saved.get(&"id".into()) {
            Some(Tag::String(id)) => {
                let id = id.to_string().map_err(|_| AttachmentError::Decode)?;
                id.parse::<VolumeId>()
                    .map_err(|_| AttachmentError::Decode)?;
                Ok(id)
            }
            _ => Err(AttachmentError::Decode),
        },
    }),
    copy_on_death: false,
    sync: false,
};
const MAX_POSITIONS: usize = 4096;
const MAX_FILE_BYTES: usize = 256;
const MAX_BLOCK_LOGS: usize = 256;
const RETRY_AFTER: Duration = Duration::from_secs(30);
type Position = (String, i32, i32, i32);

struct Attempts {
    entries: HashMap<Position, Option<Instant>>,
    quota_logged: bool,
}
impl Attempts {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            quota_logged: false,
        }
    }
    // Reserve before consulting the host. None means successfully checked, Some is a retry deadline.
    fn begin(&mut self, pos: Position, now: Instant) -> Attempt {
        if let Some(deadline) = self.entries.get_mut(&pos) {
            return match deadline {
                Some(deadline) if now >= *deadline => {
                    *deadline = now + RETRY_AFTER;
                    Attempt::Run
                }
                _ => Attempt::Skip,
            };
        }
        if self.entries.len() >= MAX_POSITIONS {
            return if std::mem::replace(&mut self.quota_logged, true) {
                Attempt::Skip
            } else {
                Attempt::Quota
            };
        }
        self.entries.insert(pos, Some(now + RETRY_AFTER));
        Attempt::Run
    }
    fn success(&mut self, pos: &Position) {
        if let Some(value) = self.entries.get_mut(pos) {
            *value = None;
        }
    }
}
#[derive(Debug, PartialEq, Eq)]
enum Attempt {
    Run,
    Skip,
    Quota,
}
struct WorldFixture {
    // Kept open to retain the world store's exclusive lock until server teardown.
    _store: VolumeStore,
    allowed: VolumeId,
    file: Vec<u8>,
    attempts: Attempts,
    logs_left: usize,
}
static WORLD: Mutex<Option<WorldFixture>> = Mutex::new(None);

pub(crate) fn start(host: &dyn ServerHost) {
    stop();
    let result = (|| -> Result<WorldFixture, String> {
        let id: VolumeId = std::env::var(ENV_ID)
            .map_err(|_| format!("{ENV_ID} is not set"))?
            .parse()
            .map_err(|e| format!("invalid fixture volume ID: {e}"))?;
        let path = host.world_dir().ok_or("world directory unavailable")?;
        let dir = Dir::open_ambient_dir(path, ambient_authority()).map_err(|e| e.to_string())?;
        let store = VolumeStore::open(&dir).map_err(|e| e.to_string())?;
        let file = read_fixture(&store, id)?;
        Ok(WorldFixture {
            _store: store,
            allowed: id,
            file,
            attempts: Attempts::new(),
            logs_left: MAX_BLOCK_LOGS,
        })
    })();
    match result {
        Ok(world) => *WORLD.lock().unwrap_or_else(|e| e.into_inner()) = Some(world),
        Err(e) => log::warn!("[dev computer] disabled: {e}"),
    }
}
pub(crate) fn stop() {
    *WORLD.lock().unwrap_or_else(|e| e.into_inner()) = None;
}
// Block-specific messages have a fixed budget per world open, including retries.
fn block_log_allowed() -> bool {
    let mut guard = WORLD.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_mut()
        .is_some_and(|world| take_log(&mut world.logs_left))
}
fn take_log(left: &mut usize) -> bool {
    if *left == 0 {
        return false;
    }
    *left -= 1;
    true
}

struct Computer;
#[mod_api::horizon_part]
impl BlockPart for Computer {}
#[mod_api::horizon_part]
impl ItemPart for Computer {
    fn on_block_placed_by(&self, host: &mut dyn ServerHost, event: &mut OnBlockPlacedByEvent<'_>) {
        let id = {
            let mut guard = WORLD.lock().unwrap_or_else(|e| e.into_inner());
            let Some(world) = guard.as_mut() else { return };
            world.attempts.entries.remove(&(
                host.dimension().to_owned(),
                event.pos[0],
                event.pos[1],
                event.pos[2],
            ));
            world.allowed.to_string()
        };
        let Some(level) = host.level(host.dimension()) else {
            if block_log_allowed() {
                log::warn!(
                    "[dev computer] placement level unavailable at {:?}",
                    event.pos
                );
            }
            return;
        };
        let Some(entity) = host.block_entity(level, event.pos) else {
            if block_log_allowed() {
                log::warn!(
                    "[dev computer] placement block entity unavailable at {:?}",
                    event.pos
                );
            }
            return;
        };
        // Never replace an attachment, including a malformed one on an item stack.
        match Computer::state_existing(host, entity) {
            Ok(None) => {
                if let Err(e) = Computer::edit_state(host, entity, |_, value| *value = id) {
                    if block_log_allowed() {
                        log::warn!("[dev computer] cannot attach volume: {e}");
                    }
                }
            }
            Ok(Some(_)) => {}
            Err(e) => {
                if block_log_allowed() {
                    log::warn!("[dev computer] refusing existing attachment: {e}");
                }
            }
        }
    }
}
#[mod_api::horizon_part]
impl BlockEntityPart for Computer {
    fn block_entity_ticks(&self, _: &dyn Host, event: &mut BlockEntityTicksEvent<'_>) {
        event.ticks = true;
    }
    fn block_entity_tick(&self, host: &mut dyn ServerHost, event: &mut BlockEntityTickEvent<'_>) {
        let dimension = host.dimension().to_owned();
        let pos = event.pos;
        let key = (dimension.clone(), pos[0], pos[1], pos[2]);
        let (allowed, file) = {
            let mut guard = WORLD.lock().unwrap_or_else(|e| e.into_inner());
            let Some(world) = guard.as_mut() else { return };
            match world.attempts.begin(key.clone(), Instant::now()) {
                Attempt::Skip => return,
                Attempt::Quota => {
                    log::warn!(
                        "[dev computer] position quota reached; new locations are disabled until a world restart"
                    );
                    return;
                }
                Attempt::Run => (world.allowed, world.file.clone()),
            }
        };
        let result = (|| -> Result<(), String> {
            let level = host.level(&dimension).ok_or("level unavailable")?;
            let entity = host
                .block_entity_identity(level, pos)
                .ok_or("block entity unavailable")?;
            let id = Computer::state_existing(host, entity)
                .map_err(|e| e.to_string())?
                .ok_or("no volume attachment (place the block as an item)")?;
            let id: VolumeId = id.parse().map_err(|e| format!("invalid ID: {e}"))?;
            if id != allowed {
                return Err("attachment is not the configured fixture volume".into());
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                if let Some(world) = WORLD.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                    world.attempts.success(&key);
                }
                if block_log_allowed() {
                    log::info!(
                        "[dev computer] {dimension} {pos:?}: cached /hello.txt = {:?}",
                        String::from_utf8_lossy(&file)
                    );
                }
            }
            Err(e) => {
                if block_log_allowed() {
                    log::warn!("[dev computer] {dimension} {pos:?}: {e}; retrying in 30 seconds");
                }
            }
        }
    }
}
impl BlockEntityPartState for Computer {
    type Data = String;
    const DATA: &'static AttachmentType<String> = &VOLUME;
}
pub(crate) fn register(r: &mut dyn Registrar) {
    let kind = r.block_entity_type("dev_computer").blocks(&[BLOCK]).build();
    r.block_entity_part_with_state(&kind, Computer)
        .expect("dev computer registration");
    let item = r.item_key(BLOCK);
    r.item_part(item, Computer);
}
pub(crate) fn blocks(event: &mut BlocksEvent<'_>) {
    event
        .blocks
        .push(mod_api::Block::new(BLOCK, "minecraft:stone"));
}

fn read_fixture(store: &VolumeStore, id: VolumeId) -> Result<Vec<u8>, String> {
    let fs = store
        .load(id)
        .map_err(|e| format!("fixture volume unavailable: {e}"))?;
    let bytes = fs
        .read("/hello.txt")
        .map_err(|e| format!("fixture file unavailable: {e:?}"))?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err("fixture file exceeds 256-byte cap".into());
    }
    Ok(bytes.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use finality_vfs::Filesystem;
    #[test]
    fn cache_load_reopens_and_rejects_missing_corrupt_and_oversized() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = Dir::open_ambient_dir(tmp.path(), ambient_authority()).unwrap();
        let id;
        {
            let store = VolumeStore::open(&dir).unwrap();
            id = store.create().unwrap();
            let empty = store.load(id).unwrap();
            let mut fs = Filesystem::new();
            fs.write("/hello.txt", b"Finality fixture\n").unwrap();
            store.save(id, &empty, &fs).unwrap();
        }
        let store = VolumeStore::open(&dir).unwrap();
        assert_eq!(read_fixture(&store, id).unwrap(), b"Finality fixture\n");
        let before = store.load(id).unwrap();
        let mut large = before.clone();
        large
            .write("/hello.txt", &vec![b'x'; MAX_FILE_BYTES + 1])
            .unwrap();
        store.save(id, &before, &large).unwrap();
        assert!(read_fixture(&store, id).is_err());
        std::fs::write(
            tmp.path()
                .join("finality-volumes")
                .join(format!("{id}.fvfs")),
            b"corrupt",
        )
        .unwrap();
        assert!(read_fixture(&store, id).is_err());
        std::fs::remove_file(
            tmp.path()
                .join("finality-volumes")
                .join(format!("{id}.fvfs")),
        )
        .unwrap();
        assert!(read_fixture(&store, id).is_err());
    }
    #[test]
    fn attempts_retry_and_enforce_bounded_quota() {
        let mut attempts = Attempts::new();
        let now = Instant::now();
        let pos = |n| ("dimension".to_owned(), n, 1, 1);
        assert_eq!(attempts.begin(pos(0), now), Attempt::Run);
        assert_eq!(
            attempts.begin(pos(0), now + RETRY_AFTER - Duration::from_millis(1)),
            Attempt::Skip
        );
        assert_eq!(attempts.begin(pos(0), now + RETRY_AFTER), Attempt::Run);
        attempts.success(&pos(0));
        assert_eq!(attempts.begin(pos(0), now + RETRY_AFTER * 2), Attempt::Skip);
        for n in 1..MAX_POSITIONS {
            assert_eq!(attempts.begin(pos(n as i32), now), Attempt::Run);
        }
        assert_eq!(
            attempts.begin(pos(MAX_POSITIONS as i32), now),
            Attempt::Quota
        );
        assert_eq!(
            attempts.begin(pos(MAX_POSITIONS as i32 + 1), now),
            Attempt::Skip
        );
        assert_eq!(attempts.entries.len(), MAX_POSITIONS);
        attempts.entries.remove(&pos(0));
        assert_eq!(attempts.begin(pos(MAX_POSITIONS as i32), now), Attempt::Run);
    }
    #[test]
    fn log_budget_is_hard_capped() {
        let mut left = MAX_BLOCK_LOGS;
        for _ in 0..MAX_BLOCK_LOGS {
            assert!(take_log(&mut left));
        }
        assert!(!take_log(&mut left));
        assert!(!take_log(&mut left));
    }
    #[test]
    fn attachment_codec_rejects_unrecognized_metadata() {
        let codec = VOLUME.codec.as_ref().unwrap();
        assert!((codec.decode)(&[("id".into(), Tag::String("invalid".into()))].into()).is_err());
        assert!((codec.decode)(&Compound::default()).is_err());
    }
}
