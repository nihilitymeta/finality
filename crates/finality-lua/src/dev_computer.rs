//! Opt-in native block with a developer-selected, read-only volume.
use cap_std::{ambient_authority, fs::Dir};
use finality_vfs::volume::{VolumeId, VolumeStore};
use horizon_core::nbt::{Compound, Tag};
use mod_api::{
    AttachmentCodec, AttachmentError, AttachmentType, BlockEntityPart, BlockEntityPartState,
    BlockEntityTickEvent, BlockEntityTicksEvent, BlockPart, BlocksEvent, Host, ItemPart,
    OnBlockPlacedByEvent, Registrar, ServerHost,
};
use std::{collections::HashSet, sync::Mutex};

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
struct WorldFixture {
    store: VolumeStore,
    allowed: VolumeId,
    seen: HashSet<(String, i32, i32, i32)>,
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
        store
            .load(id)
            .map_err(|e| format!("fixture volume unavailable: {e}"))?;
        Ok(WorldFixture {
            store,
            allowed: id,
            seen: HashSet::new(),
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

struct Computer;
#[mod_api::horizon_part]
impl BlockPart for Computer {}
#[mod_api::horizon_part]
impl ItemPart for Computer {
    fn on_block_placed_by(&self, host: &mut dyn ServerHost, event: &mut OnBlockPlacedByEvent<'_>) {
        let id = {
            let mut guard = WORLD.lock().unwrap_or_else(|e| e.into_inner());
            let Some(world) = guard.as_mut() else { return };
            world.seen.remove(&(
                host.dimension().to_owned(),
                event.pos[0],
                event.pos[1],
                event.pos[2],
            ));
            world.allowed.to_string()
        };
        let Some(level) = host.level(host.dimension()) else {
            return;
        };
        let Some(entity) = host.block_entity(level, event.pos) else {
            return;
        };
        // Never replace an attachment, including a malformed one on an item stack.
        match Computer::state_existing(host, entity) {
            Ok(None) => {
                if let Err(e) = Computer::edit_state(host, entity, |_, value| *value = id) {
                    log::warn!("[dev computer] cannot attach volume: {e}");
                }
            }
            Ok(Some(_)) => {}
            Err(e) => log::warn!("[dev computer] refusing existing attachment: {e}"),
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
        let mut guard = WORLD.lock().unwrap_or_else(|e| e.into_inner());
        let Some(world) = guard.as_mut() else { return };
        let pos = event.pos;
        if !world
            .seen
            .insert((dimension.clone(), pos[0], pos[1], pos[2]))
        {
            return;
        }
        let result = (|| -> Result<Vec<u8>, String> {
            let level = host.level(&dimension).ok_or("level unavailable")?;
            let entity = host
                .block_entity_identity(level, pos)
                .ok_or("block entity unavailable")?;
            let id = Computer::state_existing(host, entity)
                .map_err(|e| e.to_string())?
                .ok_or("no volume attachment (place the block as an item)")?;
            read_fixture(&world.store, world.allowed, &id)
        })();
        match result {
            Ok(bytes) => log::info!(
                "[dev computer] {dimension} {pos:?}: /hello.txt = {:?}",
                String::from_utf8_lossy(&bytes)
            ),
            Err(e) => log::warn!("[dev computer] {dimension} {pos:?}: {e}"),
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

fn read_fixture(store: &VolumeStore, allowed: VolumeId, id: &str) -> Result<Vec<u8>, String> {
    let id: VolumeId = id.parse().map_err(|e| format!("invalid ID: {e}"))?;
    if id != allowed {
        return Err("attachment is not the configured fixture volume".into());
    }
    let fs = store.load(id).map_err(|e| e.to_string())?;
    Ok(fs
        .read("/hello.txt")
        .map_err(|e| format!("{e:?}"))?
        .to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use finality_vfs::Filesystem;
    #[test]
    fn reference_reads_existing_store_across_reopen_and_rejects_errors() {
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
            assert!(read_fixture(&store, id, "bogus").is_err());
            let other = store.create().unwrap();
            assert!(read_fixture(&store, id, &other.to_string()).is_err());
        }
        let store = VolumeStore::open(&dir).unwrap();
        assert_eq!(
            read_fixture(&store, id, &id.to_string()).unwrap(),
            b"Finality fixture\n"
        );
        std::fs::write(
            tmp.path()
                .join("finality-volumes")
                .join(format!("{id}.fvfs")),
            b"corrupt",
        )
        .unwrap();
        assert!(read_fixture(&store, id, &id.to_string()).is_err());
        std::fs::remove_file(
            tmp.path()
                .join("finality-volumes")
                .join(format!("{id}.fvfs")),
        )
        .unwrap();
        assert!(read_fixture(&store, id, &id.to_string()).is_err());
    }
    #[test]
    fn attachment_codec_rejects_unrecognized_metadata() {
        let codec = VOLUME.codec.as_ref().unwrap();
        assert!((codec.decode)(&[("id".into(), Tag::String("invalid".into()))].into()).is_err());
        assert!((codec.decode)(&Compound::default()).is_err());
    }
}
