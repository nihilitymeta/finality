//! Opt-in developer computer block: a writable world volume that follows the block's item.
//! The server's ownership ledger is the authority; block and item data only refer to it.
use cap_std::{ambient_authority, fs::Dir};
use finality_ash::Computers;
use finality_vfs::Filesystem;
use finality_vfs::volume::ownership::{OwnerHandle, OwnerKey, TransferTicket};
use finality_vfs::volume::{Error, VolumeId, VolumeStore};
use horizon_core::nbt::{Compound, Tag};
use mod_api::{
    AttachmentCodec, AttachmentError, AttachmentType, BlockDropsEvent, BlockEntityPart,
    BlockEntityPartState, BlockEntityTickEvent, BlockEntityTicksEvent, BlockPart, BlocksEvent,
    Host, InteractionResult, ItemDrop, ItemKey, ItemPart, ItemStack, LevelDimension, LevelHost,
    OnBlockPlacedByEvent, OnDestroyedByPlayerEvent, Registrar, ServerHost, UseWithoutItemEvent,
};
use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, MutexGuard, OnceLock},
    time::Duration,
};

const BLOCK: &str = "finality_lua:dev_computer";
const CUSTOM_DATA: &str = "minecraft:custom_data";
const VOLUME_KEY: &str = "finality_volume";
const TICKET_KEY: &str = "finality_ticket";
/// Blocks booted per world open; later ones stay idle.
const MAX_BOOTS: usize = 256;
/// Computers running a shell at once.
const MAX_MACHINES: usize = 16;
/// Typed lines a computer may have waiting.
const MAX_PENDING: usize = 8;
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
    id: VolumeId,
    owner: OwnerHandle,
    dimension: String,
    pos: [i32; 3],
}
/// A running computer: its shell lives on the `finality_ash` thread, its screen here.
struct Machine {
    number: u64,
    owner: OwnerHandle,
    /// The disk as last saved, which every save must still find.
    saved: Filesystem,
    screen: String,
    /// Commands sent and not yet answered.
    pending: usize,
    changed: bool,
}
struct World {
    machines: HashMap<VolumeId, Machine>,
    /// Started with the first computer used.
    shells: Option<Computers>,
    next_number: u64,
    sessions: HashMap<String, Session>,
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
        Ok(store) => *world() = Some(World::new(store)),
        Err(e) => log::warn!("[dev computer] disabled: {e}"),
    }
}
pub(crate) fn stop() {
    if let Some(mut world) = world().take() {
        // Let commands already typed finish and save.
        for id in world.machines.keys().copied().collect::<Vec<_>>() {
            world.finish(id);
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
            store,
            booted: HashSet::new(),
        }
    }

    /// Turn the computer on unless it already runs.
    fn power_on(&mut self, id: VolumeId, owner: OwnerHandle) -> Result<(), String> {
        if self.machines.get(&id).is_some_and(|m| m.owner == owner) {
            return Ok(());
        }
        let disk = self
            .store
            .load_owned(id, owner)
            .map_err(|e| e.to_string())?;
        if self.machines.len() >= MAX_MACHINES {
            let sessions = &self.sessions;
            let unused = self
                .machines
                .iter()
                .find(|(id, m)| m.pending == 0 && !sessions.values().any(|s| s.id == **id))
                .map(|(id, _)| *id);
            self.power_off(unused.ok_or("too many computers are in use")?);
        }
        let shells = match &self.shells {
            Some(shells) => shells,
            None => self
                .shells
                .insert(Computers::start().map_err(|e| e.to_string())?),
        };
        self.next_number += 1;
        shells.open(self.next_number, disk.clone());
        self.machines.insert(
            id,
            Machine {
                number: self.next_number,
                owner,
                saved: disk,
                screen: String::new(),
                pending: 1,
                changed: true,
            },
        );
        Ok(())
    }

    fn power_off(&mut self, id: VolumeId) {
        if let (Some(machine), Some(shells)) = (self.machines.remove(&id), &self.shells) {
            shells.close(machine.number);
        }
    }

    /// Wait for the commands this computer still runs, so that nothing typed is lost.
    fn finish(&mut self, id: VolumeId) {
        while self.machines.get(&id).is_some_and(|m| m.pending > 0) {
            if !self.receive(Duration::from_secs(2)) {
                log::warn!("[dev computer] volume {id}: a command did not finish");
                return;
            }
        }
    }

    /// Take one answer from the shells: show its output and save the disk.
    fn receive(&mut self, wait: Duration) -> bool {
        let Some(shells) = &self.shells else {
            return false;
        };
        let event = match shells.next(wait) {
            Ok(Some(event)) => event,
            Ok(None) => return false,
            Err(()) => {
                log::error!("[dev computer] the shell thread stopped; computers were turned off");
                self.shells = None;
                self.machines.clear();
                return false;
            }
        };
        // None: turned off in the meantime.
        if let Some((id, machine)) = self
            .machines
            .iter_mut()
            .find(|(_, m)| m.number == event.computer)
        {
            machine.pending -= 1;
            machine.show(&event.output);
            if let Some(disk) = event.disk {
                match self
                    .store
                    .save_owned(*id, machine.owner, &machine.saved, &disk)
                {
                    Ok(()) => machine.saved = disk,
                    Err(e) => {
                        machine.show(&format!("\n[files not saved: {e}]\n"));
                        if let Ok(disk) = self.store.load_owned(*id, machine.owner) {
                            machine.saved = disk;
                        }
                    }
                }
            }
        }
        true
    }

    /// One line, or Ctrl+C, typed at a computer.
    fn type_line(&mut self, id: VolumeId, line: &str) -> Result<(), String> {
        let off = "computer is off: right-click it again";
        let (Some(machine), Some(shells)) = (self.machines.get_mut(&id), &self.shells) else {
            return Err(off.into());
        };
        if machine.pending >= MAX_PENDING {
            return Err("busy".into());
        }
        match line {
            "\u{3}" => {
                machine.show("^C\n");
                shells.interrupt(machine.number);
            }
            "clear" => {
                let prompt = machine.screen.rfind('\n').map_or(0, |i| i + 1);
                machine.screen.drain(..prompt);
                machine.changed = true;
                return Ok(());
            }
            _ => {
                let line: String = line.chars().filter(|c| !c.is_control()).collect();
                machine.show(&format!("{line}\n"));
                shells.line(machine.number, line);
            }
        }
        machine.pending += 1;
        Ok(())
    }
}
impl Machine {
    fn show(&mut self, text: &str) {
        self.screen.push_str(text);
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

/// Collect what the computers did since the last tick: the new screen of each player watching.
pub(crate) fn poll() -> Vec<(String, String)> {
    let mut guard = world();
    let Some(world) = guard.as_mut() else {
        return Vec::new();
    };
    while world.receive(Duration::ZERO) {}
    let mut screens = Vec::new();
    for (id, machine) in &mut world.machines {
        if std::mem::take(&mut machine.changed) {
            let watching = world.sessions.iter().filter(|(_, s)| s.id == *id);
            screens.extend(watching.map(|(uuid, _)| (uuid.clone(), machine.screen.clone())));
        }
    }
    screens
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

/// Remember which computer this player is using and ask the terminal mod to show it.
fn open(host: &mut dyn ServerHost, player: u128, pos: [i32; 3]) -> Result<(), String> {
    let dimension = host.dimension().to_owned();
    let (_, at) = location(&dimension, pos).ok_or("unsupported dimension")?;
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
        let uuid = crate::world_api::snapshot_player(host, player).uuid;
        let mut guard = world();
        let world = guard.as_mut().ok_or("computer storage unavailable")?;
        world
            .store
            .check_owner(id, owner)
            .map_err(|e| e.to_string())?;
        world.power_on(id, owner)?;
        world.sessions.insert(
            uuid.clone(),
            Session {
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
    let near = session.dimension == dimension
        && position
            .iter()
            .zip(session.pos)
            .map(|(p, b)| (p - f64::from(b) - 0.5).powi(2))
            .sum::<f64>()
            <= 64.0;
    if !near {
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
    let (number, at) = location(dimension, pos)?;
    let item = *ITEM.get()?;
    let detached = {
        let mut guard = world();
        let world = guard.as_mut()?;
        world.booted.remove(&(number, pos));
        let here = world
            .machines
            .iter()
            .find(|(_, m)| m.owner.location() == at);
        if let Some((&id, _)) = here {
            world.finish(id);
            world.power_off(id);
        }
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
            log::warn!("[dev computer] {pos:?}: cannot open: {e}");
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

    #[test]
    fn volume_follows_the_item_and_copies_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(tmp.path());
        let here = location("minecraft:overworld", [1, 2, 3]).unwrap().1;
        let there = location("minecraft:the_nether", [1, 2, 3]).unwrap().1;
        let (id, first) = place(&store, here, None).unwrap();
        assert_eq!(boot(&store, id, first), Ok(1));
        let (_, ticket) = store.detach_at(here).unwrap().unwrap();
        let item = carry(id, ticket);
        let item = carried(item.get(&CUSTOM_DATA.into())).unwrap().unwrap();
        drop(store);
        let store = open_store(tmp.path());
        let (same, second) = place(&store, there, Some(item)).unwrap();
        assert_eq!(same, id);
        assert_eq!(boot(&store, id, second), Ok(2));
        assert!(boot(&store, id, first).is_err());
        assert!(place(&store, here, Some(item)).is_err());
        assert_eq!(boot(&store, id, second), Ok(3));
    }

    #[test]
    fn a_computers_shell_saves_to_its_volume() {
        if !finality_ash::available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let mut world = World::new(open_store(tmp.path()));
        let here = location("minecraft:overworld", [1, 2, 3]).unwrap().1;
        let (id, owner) = place(&world.store, here, None).unwrap();
        assert!(world.type_line(id, "ls").is_err());
        world.power_on(id, owner).unwrap();
        world.type_line(id, "mkdir /d; echo hi > /d/note").unwrap();
        world.type_line(id, "x=5; cat /d/note").unwrap();
        world.finish(id);
        world.type_line(id, "echo $x").unwrap();
        world.finish(id);
        // The echo of a line typed ahead comes before the first prompt.
        let screen = &world.machines[&id].screen;
        assert!(
            screen.contains("hi\n") && screen.ends_with("$ echo $x\n5\n$ "),
            "{screen}"
        );
        for _ in 0..MAX_PENDING {
            world.type_line(id, ":").unwrap();
        }
        assert_eq!(world.type_line(id, ":"), Err("busy".into()));
        world.finish(id);
        world.type_line(id, "echo end").unwrap();
        world.finish(id);
        world.type_line(id, "clear").unwrap();
        assert_eq!(world.machines[&id].screen, "$ ");
        // Off and on: files stay, variables do not.
        world.power_off(id);
        world.power_on(id, owner).unwrap();
        world.type_line(id, "cat /d/note; echo [$x]").unwrap();
        world.finish(id);
        assert!(world.machines[&id].screen.contains("hi\n[]\n"));
        // Once the block is gone, the shell can no longer save.
        world.store.detach_at(here).unwrap();
        world.type_line(id, "echo late > /late").unwrap();
        world.finish(id);
        assert!(world.machines[&id].screen.contains("not saved"));
        assert!(world.store.load(id).unwrap().read("/late").is_err());
    }

    #[test]
    fn replacing_without_a_drop_gives_a_new_volume() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open_store(tmp.path());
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
