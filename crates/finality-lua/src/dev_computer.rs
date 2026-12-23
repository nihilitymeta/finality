//! Opt-in developer computer block: a writable world volume that follows the block's item.
//! The server's ownership ledger is the authority; block and item data only refer to it.
use cap_std::{ambient_authority, fs::Dir};
use finality_vfs::volume::ownership::{OwnerHandle, OwnerKey, TransferTicket};
use finality_vfs::volume::{Error, VolumeId, VolumeStore};
use horizon_core::nbt::{Compound, Tag};
use mod_api::{
    AttachmentCodec, AttachmentError, AttachmentType, BlockDropsEvent, BlockEntityPart,
    BlockEntityPartState, BlockEntityTickEvent, BlockEntityTicksEvent, BlockPart, BlocksEvent,
    Host, ItemDrop, ItemKey, ItemPart, ItemStack, LevelDimension, LevelHost, OnBlockPlacedByEvent,
    Registrar, ServerHost,
};
use std::{
    collections::HashSet,
    sync::{Mutex, MutexGuard, OnceLock},
};

const BLOCK: &str = "finality_lua:dev_computer";
const CUSTOM_DATA: &str = "minecraft:custom_data";
const VOLUME_KEY: &str = "finality_volume";
const TICKET_KEY: &str = "finality_ticket";
/// Blocks booted per world open; later ones stay idle.
const MAX_BOOTS: usize = 256;

/// `<volume id>:<placement generation>`, both 32 hex digits.
static VOLUME: AttachmentType<String> = AttachmentType {
    namespace: "finality_lua",
    name: "dev_computer_volume",
    default: String::new,
    codec: Some(AttachmentCodec {
        encode: |id| {
            parse_reference(id).ok_or(AttachmentError::Decode)?;
            Ok([("id".into(), Tag::String(id.as_str().into()))].into())
        },
        decode: |saved: &Compound| match saved.get(&"id".into()) {
            Some(Tag::String(id)) => {
                let id = id.to_string().map_err(|_| AttachmentError::Decode)?;
                parse_reference(&id).ok_or(AttachmentError::Decode)?;
                Ok(id)
            }
            _ => Err(AttachmentError::Decode),
        },
    }),
    copy_on_death: false,
    sync: false,
};
struct World {
    store: VolumeStore,
    booted: HashSet<(u32, [i32; 3])>,
}
static WORLD: Mutex<Option<World>> = Mutex::new(None);
static ITEM: OnceLock<ItemKey> = OnceLock::new();

fn world() -> MutexGuard<'static, Option<World>> {
    WORLD.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn start(host: &dyn ServerHost) {
    stop();
    let result = (|| -> Result<VolumeStore, String> {
        let path = host.world_dir().ok_or("world directory unavailable")?;
        let dir = Dir::open_ambient_dir(path, ambient_authority()).map_err(|e| e.to_string())?;
        let store = VolumeStore::open(&dir).map_err(|e| e.to_string())?;
        store.ensure_ownership().map_err(|e| e.to_string())?;
        Ok(store)
    })();
    match result {
        Ok(store) => {
            *world() = Some(World {
                store,
                booted: HashSet::new(),
            })
        }
        Err(e) => log::warn!("[dev computer] disabled: {e}"),
    }
}
pub(crate) fn stop() {
    *world() = None;
}

/// Vanilla dimensions only: the ledger needs a stable number for each.
fn location(dimension: &str, [x, y, z]: [i32; 3]) -> Option<(u32, OwnerKey)> {
    let number = match dimension {
        "minecraft:overworld" => 0,
        "minecraft:the_nether" => 1,
        "minecraft:the_end" => 2,
        _ => return None,
    };
    Some((number, OwnerKey::from_server_location(number, x, y, z)))
}

fn hex(bytes: [u8; 16]) -> String {
    format!("{:032x}", u128::from_be_bytes(bytes))
}
fn unhex(text: &str) -> Option<[u8; 16]> {
    if text.len() != 32 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u128::from_str_radix(text, 16).ok().map(u128::to_be_bytes)
}
fn parse_reference(reference: &str) -> Option<(VolumeId, [u8; 16])> {
    let (id, generation) = reference.split_once(':')?;
    Some((id.parse().ok()?, unhex(generation)?))
}

/// The volume and ticket a dropped computer item carries. `Err` for a damaged pair.
fn carried(custom: Option<&Tag>) -> Result<Option<(VolumeId, TransferTicket)>, ()> {
    let Some(Tag::Compound(data)) = custom else {
        return Ok(None);
    };
    let text = |key: &str| match data.get(&key.into()) {
        Some(Tag::String(value)) => value.to_string().ok(),
        _ => None,
    };
    if !data.contains_key(&VOLUME_KEY.into()) && !data.contains_key(&TICKET_KEY.into()) {
        return Ok(None);
    }
    let id = text(VOLUME_KEY).and_then(|v| v.parse().ok()).ok_or(())?;
    let ticket = text(TICKET_KEY).and_then(|v| unhex(&v)).ok_or(())?;
    Ok(Some((id, TransferTicket::from_trusted_bytes(ticket))))
}
fn carry(id: VolumeId, ticket: TransferTicket) -> Compound {
    let data: Compound = [
        (
            VOLUME_KEY.into(),
            Tag::String(id.to_string().as_str().into()),
        ),
        (
            TICKET_KEY.into(),
            Tag::String(hex(ticket.to_bytes()).as_str().into()),
        ),
    ]
    .into();
    [(CUSTOM_DATA.into(), Tag::Compound(data))].into()
}

/// A block was just placed at `at`: give it the carried volume, or a new one for a blank item.
fn place(
    store: &VolumeStore,
    at: OwnerKey,
    carried: Option<(VolumeId, TransferTicket)>,
) -> Result<(VolumeId, OwnerHandle), Error> {
    // Whatever was bound here is gone without dropping (creative, /setblock). Its volume is
    // kept on disk, but nothing refers to it any more.
    if let Some((orphan, _)) = store.detach_at(at)? {
        log::warn!("[dev computer] orphaned volume {orphan}: its block vanished without a drop");
    }
    match carried {
        Some((id, ticket)) => Ok((id, store.place_owner(id, ticket, at)?)),
        None => {
            let id = store.create()?;
            Ok((id, store.bind_new_owner(id, at)?))
        }
    }
}

/// Count a boot in the block's own volume, proving both access and writes.
fn boot(store: &VolumeStore, id: VolumeId, owner: OwnerHandle) -> Result<u32, String> {
    let before = store.load_owned(id, owner).map_err(|e| e.to_string())?;
    let boots = before
        .read("/boots")
        .ok()
        .and_then(|bytes| std::str::from_utf8(bytes).ok()?.parse::<u32>().ok())
        .unwrap_or(0)
        .saturating_add(1);
    let mut after = before.clone();
    after
        .write("/boots", boots.to_string().as_bytes())
        .map_err(|e| format!("{e:?}"))?;
    store
        .save_owned(id, owner, &before, &after)
        .map_err(|e| e.to_string())?;
    Ok(boots)
}

struct Computer;
#[mod_api::horizon_part]
impl BlockPart for Computer {}
#[mod_api::horizon_part]
impl ItemPart for Computer {
    fn on_block_placed_by(&self, host: &mut dyn ServerHost, event: &mut OnBlockPlacedByEvent<'_>) {
        let Some((number, at)) = location(host.dimension(), event.pos) else {
            return;
        };
        let custom = event
            .stack
            .components()
            .and_then(|c| c.as_nbt().get(&CUSTOM_DATA.into()));
        let placed = {
            let mut guard = world();
            let Some(world) = guard.as_mut() else { return };
            world.booted.remove(&(number, event.pos));
            match carried(custom) {
                Ok(carried) => place(&world.store, at, carried).map_err(|e| e.to_string()),
                Err(()) => Err("damaged volume data on the item".into()),
            }
        };
        let (id, owner) = match placed {
            Ok(placed) => placed,
            Err(e) => {
                log::warn!("[dev computer] {:?} stays inert: {e}", event.pos);
                return;
            }
        };
        let reference = format!("{id}:{}", hex(owner.generation_bytes()));
        let stored = host
            .level(host.dimension())
            .and_then(|level| host.block_entity(level, event.pos))
            .is_some_and(|entity| {
                Computer::edit_state(host, entity, |_, value| *value = reference).is_ok()
            });
        if !stored {
            log::warn!(
                "[dev computer] {:?}: cannot store the volume reference",
                event.pos
            );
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
        let Some((number, at)) = location(&dimension, event.pos) else {
            return;
        };
        {
            let mut guard = world();
            let Some(world) = guard.as_mut() else { return };
            if world.booted.len() >= MAX_BOOTS || !world.booted.insert((number, event.pos)) {
                return;
            }
        }
        let reference = host
            .level(&dimension)
            .and_then(|level| host.block_entity_identity(level, event.pos))
            .and_then(|entity| Computer::state_existing(host, entity).ok().flatten());
        let result = match reference.as_deref().and_then(parse_reference) {
            Some((id, generation)) => match world().as_ref() {
                Some(world) => {
                    let owner = OwnerHandle::from_trusted_metadata(at, generation);
                    boot(&world.store, id, owner).map(|boots| (id, boots))
                }
                None => return,
            },
            None => Err("no volume reference (place the block as an item)".into()),
        };
        match result {
            Ok((id, boots)) => log::info!(
                "[dev computer] {dimension} {:?}: volume {id} boots={boots}",
                event.pos
            ),
            Err(e) => log::warn!("[dev computer] {dimension} {:?}: {e}", event.pos),
        }
    }
}
impl BlockEntityPartState for Computer {
    type Data = String;
    const DATA: &'static AttachmentType<String> = &VOLUME;
}

/// Replace a broken computer's loot with its item, carrying a one-use ticket to its volume.
pub(crate) fn drops(level: &dyn LevelHost, event: &mut BlockDropsEvent<'_>) {
    if level.state_block(event.state) != Some(BLOCK) {
        return;
    }
    let dimension = match event.dimension {
        LevelDimension::Overworld => "minecraft:overworld",
        LevelDimension::Nether => "minecraft:the_nether",
        LevelDimension::End => "minecraft:the_end",
        _ => return,
    };
    let pos = [event.pos.x, event.pos.y, event.pos.z];
    let (Some((number, at)), Some(&item)) = (location(dimension, pos), ITEM.get()) else {
        return;
    };
    let detached = {
        let mut guard = world();
        let Some(world) = guard.as_mut() else { return };
        world.booted.remove(&(number, pos));
        world.store.detach_at(at)
    };
    let mut stack = ItemStack::of(item);
    match detached {
        Ok(Some((id, ticket))) => {
            if let Err(e) = stack.apply_components(&carry(id, ticket)) {
                log::warn!("[dev computer] volume {id} orphaned, item data refused: {e}");
                return;
            }
        }
        Ok(None) => {}
        Err(e) => {
            log::warn!("[dev computer] {pos:?}: cannot release volume: {e}");
            return;
        }
    }
    let [x, y, z] = pos.map(|v| f64::from(v) + 0.5);
    event.drops.clear();
    event
        .drops
        .push(ItemDrop::new(stack, [x, y, z], [0.0, 0.1, 0.0], 10));
}

pub(crate) fn register(r: &mut dyn Registrar) {
    let kind = r.block_entity_type("dev_computer").blocks(&[BLOCK]).build();
    r.block_entity_part_with_state(&kind, Computer)
        .expect("dev computer registration");
    let item = r.item_key(BLOCK);
    let _ = ITEM.set(item);
    r.item_part(item, Computer);
}
pub(crate) fn blocks(event: &mut BlocksEvent<'_>) {
    // Planks, so that breaking by hand still drops the computer.
    event
        .blocks
        .push(mod_api::Block::new(BLOCK, "minecraft:oak_planks"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(path: &std::path::Path) -> VolumeStore {
        let dir = Dir::open_ambient_dir(path, ambient_authority()).unwrap();
        let store = VolumeStore::open(&dir).unwrap();
        store.ensure_ownership().unwrap();
        store
    }

    #[test]
    fn volume_follows_the_item_and_copies_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let here = location("minecraft:overworld", [1, 2, 3]).unwrap().1;
        let there = location("minecraft:the_nether", [1, 2, 3]).unwrap().1;
        let (id, first) = place(&store, here, None).unwrap();
        assert_eq!(boot(&store, id, first), Ok(1));
        let (_, ticket) = store.detach_at(here).unwrap().unwrap();
        let item = carry(id, ticket);
        let item = carried(item.get(&CUSTOM_DATA.into())).unwrap().unwrap();
        drop(store);
        let store = open(tmp.path());
        let (same, second) = place(&store, there, Some(item)).unwrap();
        assert_eq!(same, id);
        assert_eq!(boot(&store, id, second), Ok(2));
        assert!(boot(&store, id, first).is_err());
        assert!(place(&store, here, Some(item)).is_err());
        assert_eq!(boot(&store, id, second), Ok(3));
    }

    #[test]
    fn replacing_without_a_drop_gives_a_new_volume() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let here = location("minecraft:overworld", [0, 0, 0]).unwrap().1;
        let (old, first) = place(&store, here, None).unwrap();
        let (new, _) = place(&store, here, None).unwrap();
        assert_ne!(old, new);
        assert!(boot(&store, old, first).is_err());
        assert!(store.load(old).is_ok());
    }

    #[test]
    fn damaged_metadata_is_rejected() {
        assert_eq!(carried(None), Ok(None));
        let bad = Tag::Compound([(VOLUME_KEY.into(), Tag::String("x".into()))].into());
        assert_eq!(carried(Some(&bad)), Err(()));
        assert!(parse_reference("x:y").is_none());
        assert!(location("example:moon", [0, 0, 0]).is_none());
    }
}
