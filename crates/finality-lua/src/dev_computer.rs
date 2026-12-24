//! Opt-in developer computer block: a writable world volume that follows the block's item.
//! The server's ownership ledger is the authority; block and item data only refer to it.
use crate::world_api::PlayerSnapshot;
use cap_std::{ambient_authority, fs::Dir};
use finality_computer::Computers;
use finality_vfs::Filesystem;
use finality_vfs::volume::ownership::{OwnerHandle, OwnerKey, TransferTicket};
use finality_vfs::volume::{Error, VolumeId, VolumeStore};
use horizon_core::nbt::{Compound, Tag};
use mod_api::{
    AttachmentCodec, AttachmentError, AttachmentType, BlockDropsEvent, BlockEntityPart,
    BlockEntityPartState, BlockPart, BlocksEvent, InteractionResult, ItemDrop, ItemKey, ItemPart,
    ItemStack, LevelDimension, LevelHost, OnBlockPlacedByEvent, OnDestroyedByPlayerEvent,
    Registrar, ServerHost, UseWithoutItemEvent,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
};

const BLOCK: &str = "finality_lua:dev_computer";
const CUSTOM_DATA: &str = "minecraft:custom_data";
const VOLUME_KEY: &str = "finality_volume";
const TICKET_KEY: &str = "finality_ticket";
/// Computers turned on at once.
const MAX_MACHINES: usize = 64;
/// Blocks a player may be away from the computer they use.
const REACH: f64 = 8.0;
/// Bytes of output a screen remembers.
const MAX_SCREEN: usize = 16 * 1024;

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
/// The computer a player last right-clicked. The handle dies when the block's volume moves.
struct Session {
    name: String,
    id: VolumeId,
    owner: OwnerHandle,
    dimension: String,
    pos: [i32; 3],
}
/// A computer that is on: its programs run on the `finality_computer` threads, its screen is here.
struct Machine {
    number: u64,
    owner: OwnerHandle,
    screen: String,
    /// In the middle of a terminal control sequence.
    escape: bool,
    changed: bool,
    /// Programs run or sleep, so it must not be turned off to make room.
    working: bool,
}
struct World {
    machines: HashMap<VolumeId, Machine>,
    /// Started with the first computer used.
    shells: Option<Computers>,
    next_number: u64,
    /// By player: at most one player per computer.
    sessions: HashMap<String, Session>,
    store: Arc<VolumeStore>,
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
        Ok(store) => *world() = Some(World::new(store)),
        Err(e) => log::warn!("[dev computer] disabled: {e}"),
    }
}
pub(crate) fn stop() {
    if let Some(mut world) = world().take() {
        for id in world.machines.keys().copied().collect::<Vec<_>>() {
            world.power_off(id);
        }
    }
}

impl World {
    fn new(store: VolumeStore) -> Self {
        Self {
            machines: HashMap::new(),
            shells: None,
            next_number: 0,
            sessions: HashMap::new(),
            store: Arc::new(store),
        }
    }

    /// Turn the computer on unless it already runs.
    fn power_on(&mut self, id: VolumeId, owner: OwnerHandle) -> Result<(), String> {
        if self.machines.get(&id).is_some_and(|m| m.owner == owner) {
            return Ok(());
        }
        let mut saved = self
            .store
            .load_owned(id, owner)
            .map_err(|e| e.to_string())?;
        if self.machines.len() >= MAX_MACHINES {
            let sessions = &self.sessions;
            let unused = self
                .machines
                .iter()
                .find(|(id, m)| !m.working && !sessions.values().any(|s| s.id == **id))
                .map(|(id, _)| *id);
            self.power_off(unused.ok_or("too many computers are running")?);
        }
        let shells = match &mut self.shells {
            Some(shells) => shells,
            None => {
                let cores = std::thread::available_parallelism().map_or(1, usize::from);
                let shells = Computers::start((cores / 4).clamp(1, 4));
                self.shells.insert(shells.map_err(|e| e.to_string())?)
            }
        };
        self.next_number += 1;
        let (store, disk) = (self.store.clone(), saved.clone());
        // Runs on the computer's own thread.
        let save = Box::new(move |disk: &Filesystem| {
            match store.save_owned(id, owner, &saved, disk) {
                Ok(()) => saved.clone_from(disk),
                Err(e) => {
                    if let Ok(disk) = store.load_owned(id, owner) {
                        saved = disk;
                    }
                    return Err(e.to_string());
                }
            }
            Ok(())
        });
        shells.open(self.next_number, disk, save);
        self.machines.insert(
            id,
            Machine {
                number: self.next_number,
                owner,
                screen: String::new(),
                escape: false,
                changed: true,
                working: true,
            },
        );
        Ok(())
    }

    /// End its programs and save its disk. Waits for that.
    fn power_off(&mut self, id: VolumeId) {
        if let (Some(machine), Some(shells)) = (self.machines.remove(&id), &mut self.shells) {
            shells.close(machine.number);
        }
    }
    fn power_off_at(&mut self, at: OwnerKey) {
        let here = self.machines.iter().find(|(_, m)| m.owner.location() == at);
        if let Some((&id, _)) = here {
            self.power_off(id);
        }
    }

    /// Bring the screens up to date.
    fn receive(&mut self) {
        let Some(shells) = &self.shells else { return };
        for event in shells.events() {
            let machine = self.machines.values_mut();
            // None: turned off in the meantime.
            if let Some(machine) = machine.into_iter().find(|m| m.number == event.computer) {
                machine.working = event.working;
                machine.show(&event.output);
            }
        }
    }

    /// One line typed at a computer, or Ctrl+C or Ctrl+D.
    fn type_line(&mut self, id: VolumeId, line: &str) -> Result<(), String> {
        let off = "computer is off: right-click it again";
        let (Some(machine), Some(shells)) = (self.machines.get_mut(&id), &self.shells) else {
            return Err(off.into());
        };
        let on = match line {
            "\u{3}" => {
                machine.show("^C\n");
                shells.interrupt(machine.number)
            }
            "\u{4}" => shells.end_input(machine.number),
            "clear" => {
                let prompt = machine.screen.rfind('\n').map_or(0, |i| i + 1);
                machine.screen.drain(..prompt);
                machine.changed = true;
                true
            }
            _ => {
                let line: String = line
                    .chars()
                    .filter(|c| *c == '\t' || !c.is_control())
                    .chain(['\n'])
                    .collect();
                machine.show(&line);
                shells.type_text(machine.number, line)
            }
        };
        if on { Ok(()) } else { Err(off.into()) }
    }
}
impl Machine {
    /// Plain text only: control sequences are left out.
    fn show(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        for c in text.chars() {
            match c {
                '\u{1b}' => self.escape = true,
                _ if self.escape => self.escape = !c.is_ascii_alphabetic(),
                '\t' => self.screen.push_str("    "),
                '\n' => self.screen.push('\n'),
                c if c.is_control() => {}
                c => self.screen.push(c),
            }
        }
        if self.screen.len() > MAX_SCREEN {
            let mut cut = self.screen.len() - MAX_SCREEN;
            while !self.screen.is_char_boundary(cut) {
                cut += 1;
            }
            self.screen.drain(..cut);
        }
        self.changed = true;
    }
}

/// What to tell the terminal mod about a player.
pub(crate) enum Update {
    Screen(String),
    /// They walked away.
    Close,
}
/// Once a tick: who stopped using their computer, and what the others see now.
pub(crate) fn poll(
    players: &[PlayerSnapshot],
    window_open: impl Fn(&str) -> bool,
) -> Vec<(String, Update)> {
    let mut guard = world();
    let Some(world) = guard.as_mut() else {
        return Vec::new();
    };
    let mut updates = Vec::new();
    world.sessions.retain(|uuid, session| {
        let player = players.iter().find(|p| p.uuid == *uuid);
        let Some(player) = player.filter(|_| window_open(uuid)) else {
            return false;
        };
        let near = session.reaches(&player.dimension, player.position);
        if !near {
            updates.push((uuid.clone(), Update::Close));
        }
        near
    });
    world.receive();
    for (uuid, session) in &world.sessions {
        if let Some(machine) = world.machines.get_mut(&session.id)
            && std::mem::take(&mut machine.changed)
        {
            updates.push((uuid.clone(), Update::Screen(machine.screen.clone())));
        }
    }
    updates
}
impl Session {
    fn reaches(&self, dimension: &str, position: [f64; 3]) -> bool {
        let away = position.iter().zip(self.pos);
        let away = away.map(|(p, b)| (p - f64::from(b) - 0.5).powi(2));
        self.dimension == dimension && away.sum::<f64>() <= REACH * REACH
    }
}

/// Vanilla dimensions only: the ledger needs a stable number for each.
fn location(dimension: &str, [x, y, z]: [i32; 3]) -> Option<OwnerKey> {
    let number = match dimension {
        "minecraft:overworld" => 0,
        "minecraft:the_nether" => 1,
        "minecraft:the_end" => 2,
        _ => return None,
    };
    Some(OwnerKey::from_server_location(number, x, y, z))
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

/// Let this player use the computer, unless someone else does, and show its screen.
fn open(host: &mut dyn ServerHost, player: u128, pos: [i32; 3]) -> Result<(), String> {
    let dimension = host.dimension().to_owned();
    let at = location(&dimension, pos).ok_or("unsupported dimension")?;
    let level = host.level(&dimension).ok_or("level unavailable")?;
    let entity = host
        .block_entity_identity(level, pos)
        .ok_or("block entity unavailable")?;
    let reference = Computer::state_existing(host, entity).map_err(|e| e.to_string())?;
    let (id, generation) = reference
        .as_deref()
        .and_then(parse_reference)
        .ok_or("no volume reference")?;
    let owner = OwnerHandle::from_trusted_metadata(at, generation);
    let (uuid, screen) = {
        let player = host.player(player).ok_or("player unavailable")?;
        let player = crate::world_api::snapshot_player(host, player);
        let uuid = player.uuid;
        let mut guard = world();
        let world = guard.as_mut().ok_or("computer storage unavailable")?;
        world
            .store
            .check_owner(id, owner)
            .map_err(|e| e.to_string())?;
        let other = |(who, s): &(&String, &Session)| s.id == id && **who != uuid;
        if let Some((_, session)) = world.sessions.iter().find(other) {
            return Err(format!("{} is using this computer", session.name));
        }
        world.power_on(id, owner)?;
        world.sessions.insert(
            uuid.clone(),
            Session {
                name: player.name,
                id,
                owner,
                dimension,
                pos,
            },
        );
        let screen = world.machines.get(&id).map(|m| m.screen.clone());
        (uuid, screen.unwrap_or_default())
    };
    crate::computer_event(host, "computer_use", &uuid, &screen);
    Ok(())
}

pub(crate) fn leave(uuid: &str) {
    if let Some(world) = world().as_mut() {
        world.sessions.remove(uuid);
    }
}

/// Type a line into the computer `uuid` opened, if they are still beside it. Returns a
/// refusal, or nothing: output reaches the screen through `poll`.
pub(crate) fn run(uuid: &str, dimension: &str, position: [f64; 3], source: &str) -> String {
    let mut guard = world();
    let Some(world) = guard.as_mut() else {
        return "computer storage unavailable".into();
    };
    let Some(session) = world.sessions.get(uuid) else {
        return "no computer: right-click one".into();
    };
    if !session.reaches(dimension, position) {
        return "too far from the computer".into();
    }
    let (id, owner) = (session.id, session.owner);
    if world.store.check_owner(id, owner).is_err() {
        return "computer unavailable: right-click it again".into();
    }
    world.type_line(id, source).err().unwrap_or_default()
}

/// Detach the volume of the computer at `pos` and make the item that carries it. A blank
/// computer item if nothing was bound; none if the volume cannot be released.
fn release(dimension: &str, pos: [i32; 3]) -> Option<ItemStack> {
    let at = location(dimension, pos)?;
    let item = *ITEM.get()?;
    let detached = {
        let mut guard = world();
        let world = guard.as_mut()?;
        world.power_off_at(at);
        world.store.detach_at(at)
    };
    let mut stack = ItemStack::of(item);
    match detached {
        Ok(Some((id, ticket))) => {
            if let Err(e) = stack.apply_components(&carry(id, ticket)) {
                log::warn!("[dev computer] volume {id} orphaned, item data refused: {e}");
                return None;
            }
        }
        Ok(None) => {}
        Err(e) => {
            log::warn!("[dev computer] {pos:?}: cannot release volume: {e}");
            return None;
        }
    }
    Some(stack)
}

struct Computer;
#[mod_api::horizon_part]
impl BlockPart for Computer {
    fn use_without_item(
        &self,
        host: &mut dyn ServerHost,
        event: &mut UseWithoutItemEvent<'_>,
    ) -> Option<InteractionResult> {
        let pos = event.click.pos;
        if let Err(e) = open(host, event.click.player, pos) {
            log::info!("[dev computer] {pos:?}: cannot open: {e}");
            crate::tell(host, event.click.player, e);
        }
        Some(InteractionResult::Success)
    }

    /// Creative breaking drops no loot, so drop the computer here or its files are lost.
    fn on_destroyed_by_player(
        &self,
        host: &mut dyn ServerHost,
        event: &mut OnDestroyedByPlayerEvent<'_>,
    ) -> Option<bool> {
        let creative = host
            .player(event.player)
            .and_then(|player| player.has_infinite_materials(host));
        if creative == Some(true)
            && let Some(level) = host.level(host.dimension())
            && let Some(stack) = release(host.dimension(), event.pos)
        {
            let [x, y, z] = event.pos.map(|v| f64::from(v) + 0.5);
            if let Err(e) = level.spawn_item(host, x, y, z, stack, 10) {
                log::warn!("[dev computer] {:?}: item not dropped: {e:?}", event.pos);
            }
        }
        None
    }
}
#[mod_api::horizon_part]
impl ItemPart for Computer {
    fn on_block_placed_by(&self, host: &mut dyn ServerHost, event: &mut OnBlockPlacedByEvent<'_>) {
        let Some(at) = location(host.dimension(), event.pos) else {
            return;
        };
        let custom = event
            .stack
            .components()
            .and_then(|c| c.as_nbt().get(&CUSTOM_DATA.into()));
        let placed = {
            let mut guard = world();
            let Some(world) = guard.as_mut() else { return };
            world.power_off_at(at);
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
impl BlockEntityPart for Computer {}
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
    let Some(stack) = release(dimension, pos) else {
        return;
    };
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

    fn open_store(path: &std::path::Path) -> VolumeStore {
        let dir = Dir::open_ambient_dir(path, ambient_authority()).unwrap();
        let store = VolumeStore::open(&dir).unwrap();
        store.ensure_ownership().unwrap();
        store
    }

    /// Wait until the screen contains `want`.
    fn see(world: &mut World, id: VolumeId, want: &str) {
        for _ in 0..1000 {
            world.receive();
            if world.machines[&id].screen.contains(want) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("no {want:?}: {:?}", world.machines[&id].screen);
    }
    const HERE: [i32; 3] = [1, 2, 3];

    #[test]
    fn volume_follows_the_item_and_copies_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(tmp.path());
        let here = location("minecraft:overworld", HERE).unwrap();
        let there = location("minecraft:the_nether", HERE).unwrap();
        let (id, first) = place(&store, here, None).unwrap();
        assert!(store.load_owned(id, first).is_ok());
        let (_, ticket) = store.detach_at(here).unwrap().unwrap();
        let item = carry(id, ticket);
        let item = carried(item.get(&CUSTOM_DATA.into())).unwrap().unwrap();
        drop(store);
        let store = open_store(tmp.path());
        let (same, second) = place(&store, there, Some(item)).unwrap();
        assert_eq!(same, id);
        assert!(store.load_owned(id, second).is_ok());
        assert!(store.load_owned(id, first).is_err());
        assert!(place(&store, here, Some(item)).is_err());
        assert!(store.load_owned(id, second).is_ok());
    }

    #[test]
    fn a_computer_saves_to_its_volume() {
        if !finality_computer::available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let mut world = World::new(open_store(tmp.path()));
        let here = location("minecraft:overworld", HERE).unwrap();
        let (id, owner) = place(&world.store, here, None).unwrap();
        assert!(world.type_line(id, "ls").is_err());
        world.power_on(id, owner).unwrap();
        see(&mut world, id, "$ ");
        world
            .type_line(id, "mkdir /d; echo hi > /d/note; x=5")
            .unwrap();
        world.type_line(id, "echo [$x]").unwrap();
        see(&mut world, id, "[5]\n$ ");
        world.type_line(id, "clear").unwrap();
        assert_eq!(world.machines[&id].screen, "$ ");
        world.type_line(id, "while :; do :; done").unwrap();
        world.type_line(id, "\u{3}").unwrap();
        world.type_line(id, "echo b''ack").unwrap();
        see(&mut world, id, "back\n$ ");
        // Off, even while computing, and on: files stay, variables do not.
        world
            .type_line(id, "echo late > /late; while :; do :; done")
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        world.power_off(id);
        world.power_on(id, owner).unwrap();
        world.type_line(id, "cat /d/note /late; echo [$x]").unwrap();
        see(&mut world, id, "hi\nlate\n[]\n");
        // Once the block is gone, the computer can no longer save.
        world.store.detach_at(here).unwrap();
        world.type_line(id, "echo no > /gone").unwrap();
        see(&mut world, id, "not saved");
        assert!(world.store.load(id).unwrap().read("/gone").is_err());
    }

    #[test]
    fn a_session_ends_with_its_window_or_by_walking_away() {
        let session = Session {
            name: "a".into(),
            id: "00000000000000000000000000000000".parse().unwrap(),
            owner: OwnerHandle::from_trusted_metadata(
                location("minecraft:overworld", HERE).unwrap(),
                [0; 16],
            ),
            dimension: "minecraft:overworld".into(),
            pos: HERE,
        };
        assert!(session.reaches("minecraft:overworld", [5.0, 2.0, 3.0]));
        assert!(!session.reaches("minecraft:overworld", [15.0, 2.0, 3.0]));
        assert!(!session.reaches("minecraft:the_end", [1.0, 2.0, 3.0]));
    }

    #[test]
    fn screens_show_plain_text() {
        let mut machine = Machine {
            number: 0,
            owner: OwnerHandle::from_trusted_metadata(
                location("minecraft:overworld", HERE).unwrap(),
                [0; 16],
            ),
            screen: String::new(),
            escape: false,
            changed: false,
            working: false,
        };
        machine.show("a\u{1b}[3");
        machine.show("1mb\u{7}\r\n");
        assert_eq!(machine.screen, "ab\n");
        machine.show(&"é".repeat(MAX_SCREEN));
        assert!(machine.screen.len() <= MAX_SCREEN);
    }

    #[test]
    fn replacing_without_a_drop_gives_a_new_volume() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(tmp.path());
        let here = location("minecraft:overworld", [0, 0, 0]).unwrap();
        let (old, first) = place(&store, here, None).unwrap();
        let (new, _) = place(&store, here, None).unwrap();
        assert_ne!(old, new);
        assert!(store.load_owned(old, first).is_err());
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
