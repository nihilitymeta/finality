//! `horizon.computer`: turns a mod's block into a small computer whose disk is a world volume that
//! follows the block's item. The ownership ledger alone says which volume belongs to which place;
//! the block itself stores nothing. Without such a mod, nothing here runs.
use crate::world_api::PlayerSnapshot;
use cap_std::{ambient_authority, fs::Dir};
use finality_computer::{Computers, Input, Screen};
use finality_vfs::Filesystem;
use finality_vfs::volume::ownership::{OwnerHandle, OwnerKey, TransferTicket};
use finality_vfs::volume::{VolumeId, VolumeStore};
use horizon_core::nbt::{Compound, Tag};
use mod_api::{
    BlockDropsEvent, BlockKey, BlockPart, InteractionResult, ItemDrop, ItemKey, ItemPart,
    ItemStack, LevelHost, OnBlockPlacedByEvent, OnDestroyedByPlayerEvent, Registrar, ServerHost,
    UseWithoutItemEvent,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
};

pub(crate) mod recovery;

const CUSTOM_DATA: &str = "minecraft:custom_data";
const VOLUME_KEY: &str = "finality_volume";
const TICKET_KEY: &str = "finality_ticket";
/// Computers turned on at once.
const MAX_MACHINES: usize = 64;
/// Blocks a player may be away from the computer they use.
const REACH: f64 = 8.0;
/// What one player's client may send in a tick; the rest is dropped.
const INPUTS_PER_TICK: usize = 200;
const TEXT_BYTES: usize = 256;
/// Pieces of screens shown per tick on average, for all players together: scripts draw them, at
/// about 6 µs each. An ordinary screen has fewer than 100.
const PIECES_PER_TICK: usize = 1000;
const PASTE_BYTES: usize = 16 * 1024;
/// Permission level that may use and unlock locked computers, as for `/recover`.
const OPERATOR: u8 = 4;
/// Ticks between changes of a lock by one player: each is written to disk at once.
const LOCK_TICKS: u64 = 10;

/// What a script said about a block.
pub(crate) struct Definition {
    /// The unit (see `reload.rs`) that declared it.
    pub unit: String,
    /// The `horizon.ui` window that shows the computer and has its keyboard.
    pub window: String,
    pub layout: Layout,
}
/// How the window draws the screen, to know how many rows and columns fit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Layout {
    /// Width and height of a character.
    cell: [f64; 2],
    /// Space left, above, right and below.
    inset: [f64; 4],
}
impl Definition {
    pub fn read(unit: &str, block: &str, options: &mlua::Table) -> Result<Self, String> {
        let owner = unit.split('/').next().unwrap_or_default();
        if !block
            .split_once(':')
            .is_some_and(|(mod_id, name)| mod_id == owner && !name.is_empty())
        {
            return Err(format!(
                "horizon.computer: {block:?} is not a block of {owner}"
            ));
        }
        let window = match options.get("window") {
            Ok(mlua::Value::Table(window)) => window.get("id").ok(),
            Ok(mlua::Value::String(id)) => id.to_str().ok().map(|id| id.to_owned()),
            _ => None,
        };
        fn numbers<const N: usize>(
            options: &mlua::Table,
            name: &str,
            range: std::ops::RangeInclusive<f64>,
        ) -> Result<[f64; N], String> {
            let list: Option<Vec<f64>> = options.get(name).ok();
            let list = list.filter(|l| l.iter().all(|n| range.contains(n)));
            let list = list.and_then(|l| l.try_into().ok());
            list.ok_or_else(|| format!("horizon.computer: {name} needs {N} numbers in {range:?}"))
        }
        Ok(Self {
            unit: unit.into(),
            window: window.ok_or("horizon.computer: window must be a horizon.ui window")?,
            layout: Layout {
                cell: numbers(options, "cell", 1.0..=256.0)?,
                inset: numbers(options, "inset", 0.0..=4096.0)?,
            },
        })
    }
}
/// A block that is a computer, from when the game started.
struct Kind {
    name: String,
    block: BlockKey,
    item: ItemKey,
}
static KINDS: OnceLock<Vec<Kind>> = OnceLock::new();
fn kinds() -> &'static [Kind] {
    KINDS.get().map_or(&[], Vec::as_slice)
}
/// Whether any mod has computers.
pub(crate) fn in_use() -> bool {
    !kinds().is_empty()
}
fn is_computer(block: BlockKey) -> bool {
    kinds().iter().any(|k| k.block == block)
}

/// Who uses a computer. At most one player per computer.
struct Session {
    name: String,
    /// The computer's block.
    block: String,
    /// The window it is used through.
    window: String,
    id: VolumeId,
    dimension: String,
    pos: [i32; 3],
    /// Left in this tick.
    inputs: usize,
    /// UUID.
    player: u128,
    operator: bool,
    lock: Lock,
    /// The tick from which the lock may be changed.
    lock_from: u64,
}
/// What a player is told about the lock of the computer they use.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Lock {
    locked: bool,
    /// They may change it.
    yours: bool,
}
/// A computer that is on. Its programs run on the `finality_computer` threads.
struct Machine {
    number: u64,
    owner: OwnerHandle,
    screen: Screen,
    changed: bool,
    /// The tick it was last shown in.
    shown: u64,
    /// Programs run or sleep, so it must not be turned off to make room.
    working: bool,
    /// It broke down or could not start; the screen says why.
    off: bool,
}
struct World {
    machines: HashMap<VolumeId, Machine>,
    /// Started with the first computer used.
    shells: Option<Computers>,
    next_number: u64,
    /// By player.
    sessions: HashMap<String, Session>,
    /// Rows and columns that fit, by player and window.
    sizes: HashMap<(String, String), (u16, u16)>,
    /// Players whose computer is gone, and its block.
    closing: Vec<(String, String)>,
    tick: u64,
    /// Pieces shown beyond what was due.
    ahead: usize,
    /// The ledger's numbers for dimensions.
    dimensions: Vec<String>,
    store: Arc<VolumeStore>,
}
static WORLD: Mutex<Option<World>> = Mutex::new(None);

fn world() -> MutexGuard<'static, Option<World>> {
    WORLD.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn start(host: &dyn ServerHost) {
    stop();
    if !in_use() {
        return;
    }
    let result = (|| -> Result<World, String> {
        let path = host.world_dir().ok_or("world directory unavailable")?;
        let dir = Dir::open_ambient_dir(path, ambient_authority()).map_err(|e| e.to_string())?;
        let store = VolumeStore::open(&dir).map_err(|e| e.to_string())?;
        store.ensure_ownership().map_err(|e| e.to_string())?;
        World::new(store)
    })();
    match result {
        Ok(new) => *world() = Some(new),
        Err(e) => log::warn!("[computer] disabled: {e}"),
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
    fn new(store: VolumeStore) -> Result<Self, String> {
        Ok(Self {
            machines: HashMap::new(),
            shells: None,
            next_number: 0,
            sessions: HashMap::new(),
            sizes: HashMap::new(),
            closing: Vec::new(),
            tick: 0,
            ahead: 0,
            dimensions: store.dimensions().map_err(|e| e.to_string())?,
            store: Arc::new(store),
        })
    }

    /// None in a dimension that never had a computer.
    fn location(&self, dimension: &str, [x, y, z]: [i32; 3]) -> Option<OwnerKey> {
        let number = self.dimensions.iter().position(|d| d == dimension)?;
        Some(OwnerKey::from_server_location(number as u32, x, y, z))
    }
    /// The same for a new computer.
    fn new_location(&mut self, dimension: &str, pos: [i32; 3]) -> Result<OwnerKey, String> {
        if self.location(dimension, pos).is_none() {
            let numbered = self.store.number_dimension(dimension);
            numbered.map_err(|e| e.to_string())?;
            self.dimensions = self.store.dimensions().map_err(|e| e.to_string())?;
        }
        self.location(dimension, pos)
            .ok_or_else(|| "computers do not work in this dimension".into())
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
        if !shells.open(self.next_number, saved, Box::new(save)) {
            return Err("the server's computers are busy: try again".into());
        }
        let machine = Machine {
            number: self.next_number,
            owner,
            screen: Screen::default(),
            changed: true,
            shown: 0,
            working: true,
            off: false,
        };
        self.machines.insert(id, machine);
        Ok(())
    }

    /// End its programs and save its disk. Waits for the disk.
    fn shut_down(&mut self, id: VolumeId) {
        if let (Some(machine), Some(shells)) = (self.machines.remove(&id), &mut self.shells)
            && let Err(e) = shells.close(machine.number)
        {
            log::error!("[computer] volume {id}: the last changes may be lost: {e}");
        }
    }
    /// The same, and send its user away.
    fn power_off(&mut self, id: VolumeId) {
        self.shut_down(id);
        let closing = &mut self.closing;
        self.sessions.retain(|uuid, session| {
            let keep = session.id != id;
            if !keep {
                closing.push((uuid.clone(), session.block.clone()));
            }
            keep
        });
    }
    fn at(&self, at: OwnerKey) -> Option<(VolumeId, OwnerHandle)> {
        let mut here = self.machines.iter();
        let here = here.find(|(_, m)| m.owner.location() == at);
        here.map(|(id, m)| (*id, m.owner))
    }

    /// Give a new computer the disk its item carries, or an empty one if it carries none or that was deleted.
    fn bind(&self, placer: Option<u128>, at: OwnerKey, carried: Option<(VolumeId, TransferTicket)>) -> Result<VolumeId, String> {
        use finality_vfs::volume::Error;
        let mut taken = self.store.take_place_by(placer, at, carried);
        if let (Err(Error::Conflict), Some((id, _))) = (&taken, carried)
            && self.store.owners().is_ok_and(|disks| disks.iter().all(|(known, _)| *known != id))
        {
            taken = self.store.take_place_by(placer, at, None);
        }
        let taken = taken.map_err(|e| match e {
            Error::Conflict => "its disk is in use elsewhere".to_owned(),
            Error::Full => "this world has no room for another disk: /recover delete empty".to_owned(),
            e => e.to_string(),
        });
        taken.map(|(id, ..)| id)
    }

    /// Delete the disk of the computer that stood at `at` if nothing was ever kept on it, so that it does not take one
    /// of the world's places for disks for good. Its item is then like a new one.
    fn drop_empty(&self, at: OwnerKey) -> bool {
        let Ok(Some((id, _))) = self.store.owner_at(at) else {
            return false;
        };
        let empty = self.store.glance(id).is_ok_and(|(_, holds)| !holds);
        let locked = self.store.access(id).is_ok_and(|access| access.locked);
        empty && !locked && self.store.delete(id, Some(at)).is_ok()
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
                    machine.screen = screen;
                    machine.changed = true;
                }
            }
        }
    }

    fn poll(
        &mut self,
        players: &[PlayerSnapshot],
        windows: &HashSet<(String, String)>,
    ) -> Vec<(String, String, Update)> {
        let closing = &mut self.closing;
        self.sessions.retain(|uuid, session| {
            session.inputs = INPUTS_PER_TICK;
            let player = players.iter().find(|p| p.uuid == *uuid);
            let Some(player) =
                player.filter(|_| windows.contains(&(uuid.clone(), session.window.clone())))
            else {
                return false;
            };
            let near = session.reaches(&player.dimension, player.position);
            if !near {
                closing.push((uuid.clone(), session.block.clone()));
            }
            near
        });
        self.receive();
        let mut updates: Vec<_> = self
            .closing
            .drain(..)
            .map(|(u, block)| (u, block, Update::Close))
            .collect();
        self.tick += 1;
        self.ahead = self.ahead.saturating_sub(PIECES_PER_TICK);
        // Who waited longest comes first.
        let shown = |s: &Session| self.machines.get(&s.id).map(|m| m.shown);
        let mut turns: Vec<_> = self.sessions.iter().collect();
        turns.sort_by_key(|(_, s)| shown(s));
        for (uuid, session) in turns {
            if self.ahead >= PIECES_PER_TICK {
                break;
            }
            if let Some(machine) = self.machines.get_mut(&session.id)
                && std::mem::take(&mut machine.changed)
            {
                machine.shown = self.tick;
                self.ahead += machine.screen.rows.iter().map(Vec::len).sum::<usize>();
                let screen = Update::Screen(picture(&machine.screen, session.lock));
                updates.push((uuid.clone(), session.block.clone(), screen));
            }
        }
        updates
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
        let access = self.store.access(id).map_err(|e| e.to_string())?;
        let own = access.placer == Some(session.player);
        if access.locked && !own && !session.operator {
            return Err("this computer is locked".into());
        }
        session.lock = Lock {
            locked: access.locked,
            // Without a placer nobody could use it.
            yours: access.placer.is_some() && (own || session.operator),
        };
        let lock = session.lock;
        self.power_on(id, owner)?;
        let size = (uuid.to_owned(), session.window.clone());
        if let (Some(&(rows, cols)), Some(m), Some(shells)) =
            (self.sizes.get(&size), self.machines.get(&id), &self.shells)
        {
            shells.resize(m.number, rows, cols);
        }
        // Opening it again gives no new allowance.
        let before = self.sessions.get(uuid);
        session.inputs = before.map_or(INPUTS_PER_TICK, |before| before.inputs);
        session.lock_from = before.map_or(0, |before| before.lock_from);
        let (block, window) = (session.block.clone(), session.window.clone());
        let before = self.sessions.insert(uuid.into(), session);
        self.closing.retain(|(u, b)| u != uuid || *b != block);
        // One computer at a time: the other's window goes.
        if let Some(before) = before.filter(|b| b.window != window) {
            self.closing.push((uuid.into(), before.block));
        }
        let screen = self.machines.get(&id).map(|m| picture(&m.screen, lock));
        Ok(screen.unwrap_or_default())
    }

    /// Lock or unlock the computer a player uses, for a script of `mod_id`. Says whether it is
    /// now as wanted.
    fn set_locked(&mut self, uuid: &str, mod_id: &str, locked: bool) -> bool {
        let Some(session) = self.sessions.get_mut(uuid) else {
            return false;
        };
        let theirs = session.block.split(':').next() == Some(mod_id);
        if !theirs || !session.lock.yours {
            return false;
        }
        if session.lock.locked == locked {
            return true;
        }
        let Some(machine) = self.machines.get_mut(&session.id) else {
            return false;
        };
        if self.tick < session.lock_from {
            return false;
        }
        session.lock_from = self.tick + LOCK_TICKS;
        if let Err(e) = self.store.set_locked(session.id, machine.owner, locked) {
            log::error!("[computer] volume {}: lock not changed: {e}", session.id);
            return false;
        }
        session.lock.locked = locked;
        machine.changed = true;
        true
    }

    /// Something a player's client says happened in the computer's window. Nothing in it is
    /// trusted; what does not fit is dropped.
    fn act(
        &mut self,
        player: &PlayerSnapshot,
        window: &str,
        layout: &Layout,
        kind: &str,
        value: &Value,
    ) {
        let real = |name: &str| {
            let n = value.get(name).and_then(Value::as_f64);
            n.filter(|n| n.is_finite()).unwrap_or(0.0)
        };
        if kind == "canvas_resize" {
            // Saturates; the terminal has its own limits.
            let [left, top, right, bottom] = layout.inset;
            let cols = (real("width") - left - right) / layout.cell[0];
            let rows = (real("height") - top - bottom) / layout.cell[1];
            let size = (rows as u16, cols as u16);
            let whose = (player.uuid.clone(), window.to_owned());
            self.sizes.insert(whose, size);
        }
        let Some(session) = self.sessions.get_mut(&player.uuid) else {
            return;
        };
        if session.window != window
            || session.inputs == 0
            || !session.reaches(&player.dimension, player.position)
        {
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
            "canvas_resize" => match self.sizes.get(&(player.uuid.clone(), window.to_owned())) {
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
/// A screen for scripts: rows of `{column, width, text, color?, background?}`.
fn picture(screen: &Screen, lock: Lock) -> Value {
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
        "locked": lock.locked,
        "may_lock": lock.yours,
        "cursor": screen.cursor.map(|(row, column)| json!({ "row": row, "column": column })),
    })
}

/// What to tell scripts about a player.
pub(crate) enum Update {
    Screen(Value),
    /// They walked away, or the computer is gone.
    Close,
}
/// Once a tick: who stopped using their computer, and what the others see now. `windows` are the
/// players and the windows of computers they have open. Answers with the player, the block and the news.
pub(crate) fn poll(
    players: &[PlayerSnapshot],
    windows: &HashSet<(String, String)>,
) -> Vec<(String, String, Update)> {
    let mut guard = world();
    guard
        .as_mut()
        .map_or_else(Vec::new, |w| w.poll(players, windows))
}
impl Session {
    fn reaches(&self, dimension: &str, position: [f64; 3]) -> bool {
        let away = position.iter().zip(self.pos);
        let away = away.map(|(p, b)| (p - f64::from(b) - 0.5).powi(2));
        self.dimension == dimension && away.sum::<f64>() <= REACH * REACH
    }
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

fn open(host: &mut dyn ServerHost, player: u128, pos: [i32; 3], block: &str) -> Result<(), String> {
    let dimension = host.dimension().to_owned();
    let uuid = player;
    let player = host.player(player).ok_or("player unavailable")?;
    let operator = player.permission_level(host).unwrap_or(0) >= OPERATOR;
    let player = crate::world_api::snapshot_player(host, player);
    let window = {
        let rt = crate::runtime()?;
        let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
        let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
        let computer = b.registry.computers.get(block);
        computer.map(|c| c.window.clone())
    };
    let window = window.ok_or("the mod of this computer does not run")?;
    let screen = {
        let mut guard = world();
        let world = guard.as_mut().ok_or("computer storage unavailable")?;
        let bound = match world.location(&dimension, pos) {
            Some(at) => match world.at(at) {
                Some(bound) => Some(bound),
                None => world.store.owner_at(at).map_err(|e| e.to_string())?,
            },
            None => None,
        };
        let (id, owner) = bound.ok_or("this computer has no disk: break it and place it again")?;
        let session = Session {
            name: player.name,
            block: block.into(),
            window,
            id,
            dimension,
            pos,
            inputs: 0,
            player: uuid,
            operator,
            lock: Lock::default(),
            lock_from: 0,
        };
        world.enter(&player.uuid, session, owner)?
    };
    crate::computer_event(host, "computer_use", &player.uuid, block, &screen);
    Ok(())
}
pub(crate) fn leave(uuid: &str) {
    if let Some(world) = world().as_mut() {
        world.sessions.remove(uuid);
        world.sizes.retain(|(who, _), _| who != uuid);
    }
}
pub(crate) fn set_locked(uuid: &str, mod_id: &str, locked: bool) -> bool {
    let mut world = world();
    let world = world.as_mut();
    world.is_some_and(|w| w.set_locked(uuid, mod_id, locked))
}
pub(crate) fn act(
    player: &PlayerSnapshot,
    window: &str,
    layout: &Layout,
    kind: &str,
    value: &Value,
) {
    if let Some(world) = world().as_mut() {
        world.act(player, window, layout, kind, value);
    }
}

/// Scripts were reloaded and forgot the screens.
pub(crate) fn show_again() {
    if let Some(world) = world().as_mut() {
        world.machines.values_mut().for_each(|m| m.changed = true);
    }
}

/// Detach the volume of the computer at `pos` and make the item that carries it. A blank
/// `item` if nothing was bound; none if the volume cannot be released.
fn release(dimension: &str, pos: [i32; 3], item: ItemKey) -> Option<ItemStack> {
    let mut stack = ItemStack::of(item);
    let detached = {
        let mut guard = world();
        let world = guard.as_mut()?;
        // A dimension without a number never had a disk.
        let Some(at) = world.location(dimension, pos) else {
            return Some(stack);
        };
        if let Some((id, _)) = world.at(at) {
            world.power_off(id);
        }
        if world.drop_empty(at) {
            return Some(stack);
        }
        world.store.detach_at(at)
    };
    match detached {
        Ok(Some((id, ticket))) => {
            if let Err(e) = stack.apply_components(&carry(id, ticket)) {
                log::error!("[computer] volume {id} orphaned, item data refused: {e}");
                return None;
            }
        }
        Ok(None) => {}
        Err(e) => {
            log::error!("[computer] {pos:?}: cannot release volume: {e}");
            return None;
        }
    }
    Some(stack)
}

/// Attached to each computer's block and item.
struct Computer(&'static Kind);
#[mod_api::horizon_part]
impl BlockPart for Computer {
    /// A piston would move the block away from its disk.
    fn piston_push_reaction(
        &self,
        _: &mut mod_api::PistonPushReactionEvent,
    ) -> Option<mod_api::PushReaction> {
        Some(mod_api::PushReaction::Immoveable)
    }

    fn use_without_item(
        &self,
        host: &mut dyn ServerHost,
        event: &mut UseWithoutItemEvent<'_>,
    ) -> Option<InteractionResult> {
        let pos = event.click.pos;
        if let Err(e) = open(host, event.click.player, pos, &self.0.name) {
            log::info!("[computer] {pos:?}: cannot open: {e}");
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
            && let Some(stack) = release(host.dimension(), event.pos, self.0.item)
        {
            let [x, y, z] = event.pos.map(|v| f64::from(v) + 0.5);
            if let Err(e) = level.spawn_item(host, x, y, z, stack, 10) {
                log::warn!("[computer] {:?}: item not dropped: {e:?}", event.pos);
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
        let placer = event.placer.and_then(|p| p.entity().known_uuid(host));
        let placed = (|| {
            let carried = carried.map_err(|()| "the item's data is damaged".to_owned());
            let mut guard = world();
            let world = guard.as_mut().ok_or("computer storage unavailable")?;
            let at = world.new_location(host.dimension(), event.pos)?;
            // Left from a block that vanished without a drop.
            if let Some((id, _)) = world.at(at) {
                world.power_off(id);
            }
            // Also if the new disk is refused: this block must not get at the old one.
            let orphan = world.store.detach_at(at).map_err(|e| e.to_string())?;
            if let Some((orphan, _)) = orphan {
                log::warn!("[computer] orphaned volume {orphan}: its block vanished");
            }
            world.bind(placer, at, carried?)
        })();
        let Err(e) = placed else { return };
        log::warn!("[computer] {:?} stays without a disk: {e}", event.pos);
        // The item is used up, but not its disk: hand it back, for the block, which would drop another one.
        if matches!(carried, Ok(Some(_)))
            && let Some(level) = host.level(host.dimension())
            && level.remove_block(host, event.pos, false)
        {
            let mut stack = ItemStack::of(self.0.item);
            if let Some(components) = event.stack.components() {
                let _ = stack.apply_components(components.as_nbt());
            }
            let [x, y, z] = event.pos.map(|v| f64::from(v) + 0.5);
            let spawned = level.spawn_item(host, x, y + 0.75, z, stack, 10);
            if !matches!(spawned, Ok(Some(_))) {
                log::error!(
                    "[computer] {:?}: the item could not be handed back",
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
    let block = level.state_block(event.state);
    let Some(kind) = kinds().iter().find(|k| Some(k.name.as_str()) == block) else {
        return;
    };
    let dimension = event.dimension.key().id();
    let pos = [event.pos.x, event.pos.y, event.pos.z];
    let Some(stack) = release(dimension, pos, kind.item) else {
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
        && is_computer(block)
    {
        *event.cancellation_result = InteractionResult::Success;
        return mod_api::Flow::Cancel;
    }
    mod_api::Flow::Continue
}
pub(crate) fn register(r: &mut dyn Registrar, blocks: Vec<String>) {
    let kind = |name: String| Kind {
        block: r.block_key(&name),
        item: r.item_key(&name),
        name,
    };
    let _ = KINDS.set(blocks.into_iter().map(kind).collect());
    for kind in kinds() {
        r.block_part(kind.block, Computer(kind));
        r.item_part(kind.item, Computer(kind));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAYOUT: Layout = Layout {
        cell: [8.0, 16.0],
        inset: [8.0, 34.0, 8.0, 8.0],
    };
    const HERE: [i32; 3] = [1, 2, 3];
    pub(super) fn overworld([x, y, z]: [i32; 3]) -> OwnerKey {
        OwnerKey::from_server_location(0, x, y, z)
    }
    pub(super) fn new_world(path: &std::path::Path) -> World {
        let dir = Dir::open_ambient_dir(path, ambient_authority()).unwrap();
        let store = VolumeStore::open(&dir).unwrap();
        store.ensure_ownership().unwrap();
        World::new(store).unwrap()
    }
    fn session(id: VolumeId, name: &str) -> Session {
        Session {
            name: name.into(),
            block: "test:computer".into(),
            window: "w".into(),
            id,
            dimension: "minecraft:overworld".into(),
            pos: HERE,
            inputs: INPUTS_PER_TICK,
            player: name.bytes().map(u128::from).sum(),
            operator: false,
            lock: Lock::default(),
            lock_from: 0,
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
        let rows = world.machines[&id].screen.rows.iter();
        let rows: Vec<String> = rows
            .map(|r| r.iter().map(|s| s.text.as_str()).collect())
            .collect();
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
        world.act(&player(uuid, NEAR), "w", &LAYOUT, "canvas_text", &text);
        let enter = json!({ "key": "Enter", "pressed": true });
        world.act(&player(uuid, NEAR), "w", &LAYOUT, "canvas_key", &enter);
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
        assert_eq!(world.closing, [("ann".into(), "test:computer".into())]);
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

    /// Placing and breaking computers must not use up the world's disks.
    #[test]
    fn an_empty_computer_leaves_no_disk_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let world = new_world(tmp.path());
        let at = overworld(HERE);
        let disks = || world.store.owners().unwrap().len();
        world.bind(Some(1), at, None).unwrap();
        assert!(world.drop_empty(at) && disks() == 0);
        assert!(!world.drop_empty(at), "nothing is there");

        // One that holds something goes into the item, and so does one its placer locked.
        let id = world.bind(Some(1), at, None).unwrap();
        let (_, owner) = world.store.owner_at(at).unwrap().unwrap();
        world.store.set_locked(id, owner, true).unwrap();
        assert!(!world.drop_empty(at));
        world.store.set_locked(id, owner, false).unwrap();
        let mut disk = finality_vfs::Filesystem::new();
        disk.write("/note", b"hi").unwrap();
        world.store.save_owned(id, owner, &finality_vfs::Filesystem::new(), &disk).unwrap();
        assert!(!world.drop_empty(at));

        // An item whose disk was deleted gives a new computer, one whose disk is elsewhere none.
        let (_, ticket) = world.store.detach_at(at).unwrap().unwrap();
        assert_eq!(world.bind(None, at, Some((id, ticket))), Ok(id));
        let there = overworld([9, 9, 9]);
        assert!(world.bind(None, there, Some((id, ticket))).unwrap_err().contains("in use elsewhere"));
        world.store.delete(id, Some(at)).unwrap();
        let new = world.bind(None, there, Some((id, ticket))).unwrap();
        assert!(new != id && disks() == 1);
    }

    #[test]
    fn opening_it_again_gives_no_new_allowance() {
        if !finality_computer::available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let mut world = new_world(tmp.path());
        let at = overworld(HERE);
        let ann = session("00000000000000000000000000000000".parse().unwrap(), "Ann").player;
        let id = world.bind(Some(ann), at, None).unwrap();
        let (_, owner) = world.store.owner_at(at).unwrap().unwrap();
        let mut changes = 0;
        for n in 0..50 {
            world.enter("ann", session(id, "Ann"), owner).unwrap();
            world.sessions.get_mut("ann").unwrap().inputs -= 1;
            changes += i32::from(world.set_locked("ann", "test", n % 2 == 0));
        }
        assert!(changes <= 26, "{changes} of 50 in one tick");
        let session = &world.sessions["ann"];
        assert_eq!((session.inputs, session.lock_from), (INPUTS_PER_TICK - 50, LOCK_TICKS));
        world.power_off(id);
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
        world.act(
            &player("ann", [30.0, 2.0, 3.0]),
            "w",
            &LAYOUT,
            "canvas_text",
            &far,
        );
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
                world.act(&player("ann", NEAR), "w", &LAYOUT, kind, &value);
            }
        }
        world.act(
            &player("ann", NEAR),
            "w",
            &LAYOUT,
            "canvas_resize",
            &json!({ "width": 656, "height": 442 }),
        );
        typed(&mut world, "ann", "echo from an''n");
        see(&mut world, id, "from ann\n");
        assert!(!text(&world, id).contains("from bo") && !text(&world, id).contains("afar"));
        // No more than its share per tick.
        for _ in 0..INPUTS_PER_TICK {
            world.act(&player("ann", NEAR), "w", &LAYOUT, "x", &json!(null));
        }
        typed(&mut world, "ann", "echo too much");
        std::thread::sleep(std::time::Duration::from_millis(100));
        world.receive();
        assert!(!text(&world, id).contains("too much"));
    }

    #[test]
    fn a_player_uses_one_computer_through_its_own_window() {
        if !finality_computer::available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let mut world = new_world(tmp.path());
        let (a, owner_a, _) = world.store.take_place(overworld(HERE), None).unwrap();
        let (b, owner_b, _) = world.store.take_place(overworld([2, 2, 3]), None).unwrap();
        world.enter("ann", session(a, "Ann"), owner_a).unwrap();
        let mut other = session(b, "Ann");
        (other.block, other.window) = ("test:other".into(), "v".into());
        world.enter("ann", other, owner_b).unwrap();
        assert_eq!(world.closing, [("ann".into(), "test:computer".into())]);
        see(&mut world, b, "$");
        // The first window is still open for a moment.
        typed(&mut world, "ann", "echo astray");
        std::thread::sleep(std::time::Duration::from_millis(100));
        world.receive();
        assert!(!text(&world, b).contains("astray"));
        world.enter("bo", session(a, "Bo"), owner_a).unwrap();
    }

    #[test]
    fn a_locked_computer_is_its_placers() {
        if !finality_computer::available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let mut world = new_world(tmp.path());
        let ann = session("00000000000000000000000000000000".parse().unwrap(), "Ann").player;
        let place = |w: &World, carried| w.store.take_place_by(Some(ann), overworld(HERE), carried);
        let (id, owner, _) = place(&world, None).unwrap();
        // Anyone may use it, but not lock it.
        let screen = world.enter("bo", session(id, "Bo"), owner).unwrap();
        assert_eq!(
            (&screen["locked"], &screen["may_lock"]),
            (&json!(false), &json!(false))
        );
        assert!(!world.set_locked("bo", "test", true));
        world.sessions.clear();
        let screen = world.enter("ann", session(id, "Ann"), owner).unwrap();
        assert_eq!(screen["may_lock"], true);
        assert!(!world.set_locked("ann", "other", true) && !world.set_locked("cy", "test", true));
        assert!(world.set_locked("ann", "test", true));
        assert!(world.set_locked("ann", "test", true), "it is");
        assert!(!world.set_locked("ann", "test", false), "too soon");
        world.sessions.clear();
        let refused = world.enter("bo", session(id, "Bo"), owner);
        assert_eq!(refused, Err("this computer is locked".into()));
        // Taking it away does not help.
        world.power_off(id);
        let carried = world.store.detach_at(overworld(HERE)).unwrap();
        let at = overworld(HERE);
        let (_, owner, _) = world.store.take_place_by(Some(1), at, carried).unwrap();
        assert!(world.enter("bo", session(id, "Bo"), owner).is_err());
        assert!(!world.machines.contains_key(&id));
        let mut operator = session(id, "Op");
        operator.operator = true;
        let screen = world.enter("op", operator, owner).unwrap();
        assert_eq!(
            (&screen["locked"], &screen["may_lock"]),
            (&json!(true), &json!(true))
        );
        assert!(world.set_locked("op", "test", false));
        world.sessions.clear();
        world.enter("bo", session(id, "Bo"), owner).unwrap();
    }

    #[test]
    fn colourful_screens_take_turns() {
        if !finality_computer::available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let mut world = new_world(tmp.path());
        let mut windows = HashSet::new();
        let mut players = Vec::new();
        for n in 0..4 {
            let at = overworld([n, 2, 3]);
            let (id, owner, _) = world.store.take_place(at, None).unwrap();
            let name = format!("p{n}");
            world.enter(&name, session(id, &name), owner).unwrap();
            see(&mut world, id, "$");
            windows.insert((name.clone(), "w".to_owned()));
            players.push(player(&name, NEAR));
        }
        let piece = finality_computer::Span {
            at: 0,
            width: 1,
            text: "x".into(),
            color: None,
            background: None,
        };
        let mut seen = HashMap::new();
        for _ in 0..40 {
            for machine in world.machines.values_mut() {
                machine.screen.rows = vec![vec![piece.clone(); 2000]];
                machine.changed = true;
            }
            for (who, _, update) in world.poll(&players, &windows) {
                assert!(matches!(update, Update::Screen(_)));
                *seen.entry(who).or_insert(0) += 1;
            }
        }
        let total: i32 = seen.values().sum();
        assert!((18..=22).contains(&total) && seen.len() == 4, "{seen:?}");
        assert!(seen.values().all(|n| (4..=6).contains(n)), "{seen:?}");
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
    }

    #[test]
    fn other_dimensions_are_told_apart() {
        let tmp = tempfile::tempdir().unwrap();
        let mut world = new_world(tmp.path());
        assert_eq!(
            world.new_location("minecraft:overworld", HERE),
            Ok(overworld(HERE))
        );
        assert_eq!(world.location("example:moon", HERE), None);
        let moon = world.new_location("example:moon", HERE).unwrap();
        let mars = world.new_location("example:mars", HERE).unwrap();
        let (id, owner, _) = world.store.take_place(moon, None).unwrap();
        assert_eq!(world.store.owner_at(mars).unwrap(), None);
        assert_eq!(world.store.owner_at(overworld(HERE)).unwrap(), None);
        drop(world);
        let world = new_world(tmp.path());
        let at = world.location("example:moon", HERE).unwrap();
        assert_eq!(world.store.owner_at(at).unwrap(), Some((id, owner)));
    }
}
