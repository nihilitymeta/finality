//! Opt-in developer computer block: a small computer whose disk is a world volume that follows
//! the block's item. The ownership ledger alone says which volume belongs to which place; the
//! block itself stores nothing.
use crate::world_api::PlayerSnapshot;
use cap_std::{ambient_authority, fs::Dir};
use finality_computer::{Computers, Input, Screen};
use finality_vfs::Filesystem;
use finality_vfs::volume::ownership::{OwnerHandle, OwnerKey, TransferTicket};
use finality_vfs::volume::{VolumeId, VolumeStore};
use horizon_core::nbt::{Compound, Tag};
use mod_api::{
    BlockDropsEvent, BlockPart, BlocksEvent, InteractionResult, ItemDrop, ItemKey, ItemPart,
    ItemStack, LevelDimension, LevelHost, OnBlockPlacedByEvent, OnDestroyedByPlayerEvent,
    Registrar, ServerHost, UseWithoutItemEvent,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
};

#[path = "dev_computer/recovery.rs"]
pub(crate) mod recovery;
use recovery::Access;

const BLOCK: &str = "finality_lua:dev_computer";
const CUSTOM_DATA: &str = "minecraft:custom_data";
const VOLUME_KEY: &str = "finality_volume";
const TICKET_KEY: &str = "finality_ticket";
/// The window of `terminal.luau` that shows a computer.
pub(crate) const WINDOW: &str = "finality_terminal_dev:computer";
/// Computers turned on at once.
const MAX_MACHINES: usize = 64;
/// Blocks a player may be away from the computer they use.
const REACH: f64 = 8.0;
/// What one player's client may send in a tick; the rest is dropped.
const INPUTS_PER_TICK: usize = 200;
const TEXT_BYTES: usize = 256;
const PASTE_BYTES: usize = 16 * 1024;
/// The window's layout, as `terminal.luau` draws it: a cell, the title bar, the margin.
const CELL: (f64, f64) = (8.0, 16.0);
const BAR: f64 = 26.0;
const PAD: f64 = 8.0;

/// Who uses a computer. At most one player per computer.
struct Session {
    name: String,
    id: VolumeId,
    dimension: String,
    pos: [i32; 3],
    /// May see other disks with `recover`.
    operator: bool,
    /// Left in this tick.
    inputs: usize,
}
/// A computer that is on. Its programs run on the `finality_computer` threads.
struct Machine {
    number: u64,
    owner: OwnerHandle,
    screen: Value,
    changed: bool,
    /// Programs run or sleep, so it must not be turned off to make room.
    working: bool,
    /// It broke down or could not start; the screen says why.
    off: bool,
    /// What `recover` may do here.
    access: Arc<Access>,
}
struct World {
    machines: HashMap<VolumeId, Machine>,
    /// Started with the first computer used.
    shells: Option<Computers>,
    next_number: u64,
    /// By player.
    sessions: HashMap<String, Session>,
    /// Rows and columns that fit in each player's window.
    sizes: HashMap<String, (u16, u16)>,
    /// Players whose computer is gone.
    closing: Vec<String>,
    store: Arc<VolumeStore>,
}
static WORLD: Mutex<Option<World>> = Mutex::new(None);
static ITEM: OnceLock<ItemKey> = OnceLock::new();
static BLOCK_KEY: OnceLock<mod_api::BlockKey> = OnceLock::new();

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
            sizes: HashMap::new(),
            closing: Vec::new(),
            store: Arc::new(store),
        }
    }

    /// Turn the computer on unless it already runs.
    fn power_on(&mut self, id: VolumeId, owner: OwnerHandle) -> Result<(), String> {
        let known = self.machines.get(&id);
        if known.is_some_and(|m| m.owner == owner && !m.off) {
            return Ok(());
        }
        if known.is_some() {
            // Broken down, or its volume has moved.
            self.shut_down(id);
        }
        let saved = self
            .store
            .load_owned(id, owner)
            .map_err(|e| e.to_string())?;
        if self.machines.len() >= MAX_MACHINES {
            let sessions = &self.sessions;
            let used = |id: &VolumeId| sessions.values().any(|s| s.id == *id);
            let mut unused = self
                .machines
                .iter()
                .filter(|(id, m)| !m.working && !used(id));
            let unused = unused.next().map(|(id, _)| *id);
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
        let save = saver(self.store.clone(), id, owner, saved.clone());
        let access = Arc::new(Access::default());
        let disks = recovery::Lost::new(self.store.clone(), access.clone(), id);
        let (save, disks) = (Box::new(save), Box::new(disks));
        if !shells.open(self.next_number, saved, save, Some(disks)) {
            return Err("the server's computers are busy: try again".into());
        }
        let machine = Machine {
            number: self.next_number,
            owner,
            screen: Value::Null,
            changed: true,
            working: true,
            off: false,
            access,
        };
        self.machines.insert(id, machine);
        Ok(())
    }

    /// End its programs and save its disk. Waits for the disk.
    fn shut_down(&mut self, id: VolumeId) {
        if let (Some(machine), Some(shells)) = (self.machines.remove(&id), &mut self.shells)
            && let Err(e) = shells.close(machine.number)
        {
            log::error!("[dev computer] volume {id}: the last changes may be lost: {e}");
        }
    }
    /// The same, and send its user away.
    fn power_off(&mut self, id: VolumeId) {
        self.shut_down(id);
        let closing = &mut self.closing;
        self.sessions.retain(|uuid, session| {
            let keep = session.id != id;
            if !keep {
                closing.push(uuid.clone());
            }
            keep
        });
    }
    fn at(&self, at: OwnerKey) -> Option<(VolumeId, OwnerHandle)> {
        let mut here = self.machines.iter();
        let here = here.find(|(_, m)| m.owner.location() == at);
        here.map(|(id, m)| (*id, m.owner))
    }

    /// Bring the screens up to date.
    fn receive(&mut self) {
        let Some(shells) = &mut self.shells else {
            return;
        };
        for event in shells.events() {
            let mut machines = self.machines.values_mut();
            // None: turned off in the meantime.
            if let Some(machine) = machines.find(|m| m.number == event.computer) {
                machine.working = event.working;
                machine.off |= event.off;
                if let Some(screen) = event.screen {
                    machine.screen = picture(&screen);
                    machine.changed = true;
                }
            }
        }
    }

    /// Let a player use the computer, unless someone else does. Answers with its screen.
    fn enter(
        &mut self,
        uuid: &str,
        mut session: Session,
        owner: OwnerHandle,
    ) -> Result<Value, String> {
        let id = session.id;
        let other = |(who, s): &(&String, &Session)| s.id == id && *who != uuid;
        if let Some((_, session)) = self.sessions.iter().find(other) {
            return Err(format!("{} is using this computer", session.name));
        }
        self.power_on(id, owner)?;
        if let Some(machine) = self.machines.get(&id) {
            machine.access.used_by(session.operator);
        }
        if let (Some(&(rows, cols)), Some(m), Some(shells)) =
            (self.sizes.get(uuid), self.machines.get(&id), &self.shells)
        {
            shells.resize(m.number, rows, cols);
        }
        session.inputs = INPUTS_PER_TICK;
        self.sessions.insert(uuid.into(), session);
        self.closing.retain(|u| u != uuid);
        let screen = self.machines.get(&id).map(|m| m.screen.clone());
        Ok(screen.unwrap_or_default())
    }

    /// Something a player's client says happened in the computer's window. Nothing in it is
    /// trusted; what does not fit is dropped.
    fn act(&mut self, player: &PlayerSnapshot, kind: &str, value: &Value) {
        let real = |name: &str| {
            let n = value.get(name).and_then(Value::as_f64);
            n.filter(|n| n.is_finite()).unwrap_or(0.0)
        };
        if kind == "canvas_resize" {
            // Saturates; the terminal has its own limits.
            let cols = (real("width") - 2.0 * PAD) / CELL.0;
            let rows = (real("height") - BAR - 2.0 * PAD) / CELL.1;
            let size = (rows as u16, cols as u16);
            self.sizes.insert(player.uuid.clone(), size);
        }
        let Some(session) = self.sessions.get_mut(&player.uuid) else {
            return;
        };
        if session.inputs == 0 || !session.reaches(&player.dimension, player.position) {
            return;
        }
        session.inputs -= 1;
        let (Some(machine), Some(shells)) = (self.machines.get(&session.id), &self.shells) else {
            return;
        };
        let number = machine.number;
        let text = |name: &str| value.get(name).and_then(Value::as_str).unwrap_or_default();
        let flag = |name: &str| value.get(name).and_then(Value::as_bool).unwrap_or(false);
        // Refused only if the computer has far too much to do, or is off, as its screen says.
        let _ = match kind {
            "canvas_text" if text("text").len() <= TEXT_BYTES => {
                shells.input(number, Input::Text(text("text").into()))
            }
            "canvas_paste" if text("text").len() <= PASTE_BYTES => {
                shells.input(number, Input::Paste(text("text").into()))
            }
            "canvas_paste" => shells.print(number, "\n[not pasted: more than 16 KiB]\n"),
            "canvas_key" if flag("pressed") && text("key").len() <= 16 => {
                let key = Input::Key {
                    name: text("key").into(),
                    ctrl: flag("ctrl"),
                    shift: flag("shift"),
                    alt: flag("alt"),
                };
                shells.input(number, key)
            }
            "canvas_scroll" if real("dy") != 0.0 => {
                shells.scroll(number, if real("dy") > 0.0 { 3 } else { -3 })
            }
            "canvas_resize" => match self.sizes.get(&player.uuid) {
                Some(&(rows, cols)) => shells.resize(number, rows, cols),
                None => true,
            },
            _ => true,
        };
    }
}
/// Saves a computer's disk, on the computer's own thread.
fn saver(
    store: Arc<VolumeStore>,
    id: VolumeId,
    owner: OwnerHandle,
    mut saved: Filesystem,
) -> impl FnMut(&Filesystem) -> Result<(), String> + Send {
    move |disk| {
        let result = store.save_owned(id, owner, &saved, disk);
        if let Err(e) = result {
            // An uncertain save may have worked. Anything else there was put by someone else and
            // must not be overwritten.
            if !store.load_owned(id, owner).is_ok_and(|now| now == *disk) {
                return Err(e.to_string());
            }
        }
        saved.clone_from(disk);
        Ok(())
    }
}
/// A screen for `terminal.luau`: rows of `{column, width, text, color?, background?}`.
fn picture(screen: &Screen) -> Value {
    let color = |c: Option<[u8; 3]>| c.map(|[r, g, b]| format!("#{r:02x}{g:02x}{b:02x}"));
    let row = |row: &Vec<finality_computer::Span>| {
        let spans = row.iter().map(|s| {
            json!({
                "at": s.at,
                "width": s.width,
                "text": s.text,
                "color": color(s.color),
                "background": color(s.background),
            })
        });
        Value::Array(spans.collect())
    };
    json!({
        "rows": screen.rows.iter().map(row).collect::<Vec<_>>(),
        "cursor": screen.cursor.map(|(row, column)| json!({ "row": row, "column": column })),
    })
}

/// What to tell the terminal mod about a player.
pub(crate) enum Update {
    Screen(Value),
    /// They walked away, or the computer is gone.
    Close,
}
/// Once a tick: who stopped using their computer, and what the others see now. `windows` are the
/// players with the computer's window open.
pub(crate) fn poll(players: &[PlayerSnapshot], windows: &HashSet<String>) -> Vec<(String, Update)> {
    let mut guard = world();
    let Some(world) = guard.as_mut() else {
        return Vec::new();
    };
    let closing = &mut world.closing;
    world.sessions.retain(|uuid, session| {
        session.inputs = INPUTS_PER_TICK;
        let player = players.iter().find(|p| p.uuid == *uuid);
        let Some(player) = player.filter(|_| windows.contains(uuid)) else {
            return false;
        };
        let near = session.reaches(&player.dimension, player.position);
        if !near {
            closing.push(uuid.clone());
        }
        near
    });
    world.receive();
    let mut updates: Vec<_> = world
        .closing
        .drain(..)
        .map(|u| (u, Update::Close))
        .collect();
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
const DIMENSIONS: [&str; 3] = [
    "minecraft:overworld",
    "minecraft:the_nether",
    "minecraft:the_end",
];
fn location(dimension: &str, [x, y, z]: [i32; 3]) -> Option<OwnerKey> {
    let number = DIMENSIONS.iter().position(|d| *d == dimension)?;
    Some(OwnerKey::from_server_location(number as u32, x, y, z))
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

fn open(host: &mut dyn ServerHost, player: u128, pos: [i32; 3]) -> Result<(), String> {
    let dimension = host.dimension().to_owned();
    let at = location(&dimension, pos).ok_or("computers do not work in this dimension")?;
    let player = host.player(player).ok_or("player unavailable")?;
    let operator = player.permission_level(host).unwrap_or(0) >= recovery::LEVEL;
    let player = crate::world_api::snapshot_player(host, player);
    let screen = {
        let mut guard = world();
        let world = guard.as_mut().ok_or("computer storage unavailable")?;
        let bound = match world.at(at) {
            Some(bound) => Some(bound),
            None => world.store.owner_at(at).map_err(|e| e.to_string())?,
        };
        let (id, owner) = bound.ok_or("this computer has no disk: break it and place it again")?;
        let session = Session {
            name: player.name,
            id,
            dimension,
            pos,
            operator,
            inputs: 0,
        };
        world.enter(&player.uuid, session, owner)?
    };
    crate::computer_event(host, "computer_use", &player.uuid, &screen);
    Ok(())
}
pub(crate) fn leave(uuid: &str) {
    if let Some(world) = world().as_mut() {
        world.sessions.remove(uuid);
        world.sizes.remove(uuid);
    }
}
pub(crate) fn act(player: &PlayerSnapshot, kind: &str, value: &Value) {
    if let Some(world) = world().as_mut() {
        world.act(player, kind, value);
    }
}

/// Detach the volume of the computer at `pos` and make the item that carries it. A blank
/// computer item if nothing was bound; none if the volume cannot be released.
fn release(dimension: &str, pos: [i32; 3]) -> Option<ItemStack> {
    let mut stack = ItemStack::of(*ITEM.get()?);
    let at = location(dimension, pos)?;
    let detached = {
        let mut guard = world();
        let world = guard.as_mut()?;
        if let Some((id, _)) = world.at(at) {
            world.power_off(id);
        }
        world.store.detach_at(at)
    };
    match detached {
        Ok(Some((id, ticket))) => {
            if let Err(e) = stack.apply_components(&carry(id, ticket)) {
                log::error!("[dev computer] volume {id} orphaned, item data refused: {e}");
                return None;
            }
        }
        Ok(None) => {}
        Err(e) => {
            log::error!("[dev computer] {pos:?}: cannot release volume: {e}");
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
        let custom = event
            .stack
            .components()
            .and_then(|c| c.as_nbt().get(&CUSTOM_DATA.into()));
        let carried = carried(custom);
        let placed = (|| {
            let at = location(host.dimension(), event.pos)
                .ok_or("computers do not work in this dimension")?;
            let carried = carried.map_err(|()| "the item's data is damaged")?;
            let mut guard = world();
            let world = guard.as_mut().ok_or("computer storage unavailable")?;
            // Left from a block that vanished without a drop.
            if let Some((id, _)) = world.at(at) {
                world.power_off(id);
            }
            let taken = world.store.take_place(at, carried);
            let (id, _, orphan) = taken.map_err(|e| match e {
                finality_vfs::volume::Error::Conflict => {
                    "this is a copy: its disk is in use elsewhere".to_owned()
                }
                e => e.to_string(),
            })?;
            if let Some(orphan) = orphan {
                log::warn!("[dev computer] orphaned volume {orphan}: its block vanished");
            }
            Ok::<_, String>(id)
        })();
        let Err(e) = placed else { return };
        log::warn!("[dev computer] {:?} stays without a disk: {e}", event.pos);
        // The item is used up, but not its disk: hand it back. Copies do no harm.
        if matches!(carried, Ok(Some(_)))
            && let Some(level) = host.level(host.dimension())
            && let Some(item) = ITEM.get()
        {
            let mut stack = ItemStack::of(*item);
            if let Some(components) = event.stack.components() {
                let _ = stack.apply_components(components.as_nbt());
            }
            let [x, y, z] = event.pos.map(|v| f64::from(v) + 0.5);
            let spawned = level.spawn_item(host, x, y + 0.75, z, stack, 10);
            if !matches!(spawned, Ok(Some(_))) {
                log::error!(
                    "[dev computer] {:?}: the item could not be handed back",
                    event.pos
                );
            }
        }
        if let Some(placer) = event.placer {
            let _ = placer.action_bar(host, mod_api::Text::literal(e));
        }
    }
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

/// On the client: the computer takes the click, whatever the player holds.
pub(crate) fn predict_use(
    host: mod_api::HostSide<'_>,
    event: &mut mod_api::UseItemOnBlockEvent<'_>,
) -> mod_api::Flow {
    if let mod_api::HostSide::Client(host) = host
        && event.phase == mod_api::UsePhase::Block
        && event.click.hand == mod_api::Hand::Main
        && let Some(level) = host.level(host.dimension())
        && let Some(block) = level.block(host, event.click.pos)
        && Some(block) == BLOCK_KEY.get().copied()
    {
        *event.cancellation_result = InteractionResult::Success;
        return mod_api::Flow::Cancel;
    }
    mod_api::Flow::Continue
}
pub(crate) fn register(r: &mut dyn Registrar) {
    let item = r.item_key(BLOCK);
    let _ = ITEM.set(item);
    r.item_part(item, Computer);
    let block = r.block_key(BLOCK);
    let _ = BLOCK_KEY.set(block);
    r.block_part(block, Computer);
}
pub(crate) fn blocks(event: &mut BlocksEvent<'_>) {
    // Planks, so that breaking by hand still drops the computer.
    event
        .blocks
        .push(mod_api::Block::new(BLOCK, "minecraft:oak_planks"));
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    const HERE: [i32; 3] = [1, 2, 3];
    pub(super) fn overworld(pos: [i32; 3]) -> OwnerKey {
        location("minecraft:overworld", pos).unwrap()
    }
    pub(super) fn new_world(path: &std::path::Path) -> World {
        let dir = Dir::open_ambient_dir(path, ambient_authority()).unwrap();
        let store = VolumeStore::open(&dir).unwrap();
        store.ensure_ownership().unwrap();
        World::new(store)
    }
    fn session(id: VolumeId, name: &str) -> Session {
        Session {
            name: name.into(),
            id,
            dimension: "minecraft:overworld".into(),
            pos: HERE,
            operator: false,
            inputs: INPUTS_PER_TICK,
        }
    }
    fn player(uuid: &str, position: [f64; 3]) -> PlayerSnapshot {
        PlayerSnapshot {
            entity_id: 1,
            name: uuid.into(),
            uuid: uuid.into(),
            position,
            yaw: 0.0,
            pitch: 0.0,
            dimension: "minecraft:overworld".into(),
            game_mode: 0,
            held_item: None,
            effects: Vec::new(),
            armor: Vec::new(),
        }
    }
    const NEAR: [f64; 3] = [2.0, 2.0, 3.0];
    fn text(world: &World, id: VolumeId) -> String {
        let rows = world.machines[&id].screen["rows"].as_array().cloned();
        let row = |row: &Value| {
            let spans = row.as_array().into_iter().flatten();
            spans.filter_map(|s| s["text"].as_str()).collect::<String>()
        };
        let rows: Vec<String> = rows.unwrap_or_default().iter().map(row).collect();
        rows.join("\n")
    }
    /// Wait until the screen contains `want`.
    fn see(world: &mut World, id: VolumeId, want: &str) {
        for _ in 0..1000 {
            world.receive();
            if text(world, id).contains(want) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("no {want:?}: {}", text(world, id));
    }
    fn typed(world: &mut World, uuid: &str, line: &str) {
        let text = json!({ "text": line });
        world.act(&player(uuid, NEAR), "canvas_text", &text);
        let enter = json!({ "key": "Enter", "pressed": true });
        world.act(&player(uuid, NEAR), "canvas_key", &enter);
    }

    #[test]
    fn a_computer_saves_to_its_volume() {
        if !finality_computer::available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let mut world = new_world(tmp.path());
        let (id, owner, _) = world.store.take_place(overworld(HERE), None).unwrap();
        world.enter("ann", session(id, "Ann"), owner).unwrap();
        see(&mut world, id, "$");
        typed(&mut world, "ann", "mkdir /d; echo hi > /d/note; x=5");
        typed(&mut world, "ann", "echo [$x]");
        see(&mut world, id, "[5]\n$");
        // Off, even while computing, and on: files stay, variables do not.
        typed(&mut world, "ann", "echo late > /late; while :; do :; done");
        std::thread::sleep(std::time::Duration::from_millis(200));
        world.power_off(id);
        assert_eq!(world.closing, ["ann"]);
        assert!(world.sessions.is_empty());
        world.enter("ann", session(id, "Ann"), owner).unwrap();
        typed(&mut world, "ann", "cat /d/note /late; echo [$x]");
        see(&mut world, id, "hi\nlate\n[]\n");
        // Once the volume belongs elsewhere, the computer can no longer save.
        world.store.detach_at(overworld(HERE)).unwrap();
        typed(&mut world, "ann", "echo no > /gone");
        see(&mut world, id, "not saved");
        assert!(world.store.load(id).unwrap().read("/gone").is_err());
        assert!(world.power_on(id, owner).is_ok(), "still on");
        world.power_off(id);
        assert!(world.power_on(id, owner).is_err());
    }

    #[test]
    fn one_player_at_a_time_and_only_nearby() {
        if !finality_computer::available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let mut world = new_world(tmp.path());
        let (id, owner, _) = world.store.take_place(overworld(HERE), None).unwrap();
        world.enter("ann", session(id, "Ann"), owner).unwrap();
        let refused = world.enter("bo", session(id, "Bo"), owner);
        assert_eq!(refused, Err("Ann is using this computer".into()));
        typed(&mut world, "bo", "echo from bo");
        let far = json!({ "text": "echo from afar" });
        world.act(&player("ann", [30.0, 2.0, 3.0]), "canvas_text", &far);
        // Whatever a client sends.
        for value in [
            json!(null),
            json!({ "text": 5, "key": [], "pressed": "yes" }),
            json!({ "text": "x".repeat(1 << 20), "key": "x".repeat(99), "pressed": true }),
            json!({ "width": -1e300, "height": 1e300, "dy": 1e300 }),
            json!({ "width": 0, "height": 0 }),
        ] {
            for kind in [
                "canvas_text",
                "canvas_paste",
                "canvas_key",
                "canvas_resize",
                "canvas_scroll",
                "x",
            ] {
                world.act(&player("ann", NEAR), kind, &value);
            }
        }
        world.act(
            &player("ann", NEAR),
            "canvas_resize",
            &json!({ "width": 656, "height": 442 }),
        );
        typed(&mut world, "ann", "echo from an''n");
        see(&mut world, id, "from ann\n");
        assert!(!text(&world, id).contains("from bo") && !text(&world, id).contains("afar"));
        // No more than its share per tick.
        for _ in 0..INPUTS_PER_TICK {
            world.act(&player("ann", NEAR), "x", &json!(null));
        }
        typed(&mut world, "ann", "echo too much");
        std::thread::sleep(std::time::Duration::from_millis(100));
        world.receive();
        assert!(!text(&world, id).contains("too much"));
    }

    #[test]
    fn sessions_reach_eight_blocks() {
        let session = session("00000000000000000000000000000000".parse().unwrap(), "a");
        assert!(session.reaches("minecraft:overworld", [5.0, 2.0, 3.0]));
        assert!(!session.reaches("minecraft:overworld", [15.0, 2.0, 3.0]));
        assert!(!session.reaches("minecraft:the_end", [1.0, 2.0, 3.0]));
    }

    #[test]
    fn items_carry_a_volume_and_damaged_ones_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let world = new_world(tmp.path());
        let (id, ..) = world.store.take_place(overworld(HERE), None).unwrap();
        let (_, ticket) = world.store.detach_at(overworld(HERE)).unwrap().unwrap();
        let item = carry(id, ticket);
        let read = carried(item.get(&CUSTOM_DATA.into())).unwrap().unwrap();
        assert_eq!(read, (id, ticket));
        assert_eq!(carried(None), Ok(None));
        let bad = Tag::Compound([(VOLUME_KEY.into(), Tag::String("x".into()))].into());
        assert_eq!(carried(Some(&bad)), Err(()));
        assert!(location("example:moon", [0, 0, 0]).is_none());
    }
}
