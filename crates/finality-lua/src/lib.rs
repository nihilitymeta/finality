//! Sandboxed Luau scripting runtime for Horizon.
//!
//! Ships as an isolated built-in crate wired into `horizon-mod-host`. Each enabled mod
//! bundles its own Luau scripts under `scripts/*.luau` (or `.lua`), either inside an
//! unpacked mod folder (hot-reloadable) or a `.hmod` zip archive (reloaded on `/scripts reload`).

pub mod commands;
pub mod goals;
mod navigation;
mod perception;
pub mod reload;
pub mod runtime;
pub mod scheduler;
pub mod scripts;
mod sight;
mod social;
pub mod state;
mod computer;
mod ui_net;
pub mod ui_players;
pub mod world_api;

pub use commands::CommandSpec;
pub use goals::LuauGoal;
pub use reload::{ReloadReport, ScriptSet};
pub use runtime::LuauRuntime;
pub use scheduler::{PendingAction, Scheduler};
pub use scripts::{ScriptBundle, ScriptPackage, load_bundle};
pub use state::{AI_STATE_ATTACHMENT, EntityAiState};
pub use world_api::{NearbyEntitySnapshot, PlayerSnapshot, RaycastHit, SnapshotWorldView, WorldView, has_line_of_sight, raycast_blocks};

use mod_api::{
    self, AttachmentType, Command, CommandArgumentError, CommandArgumentKind, CommandArgumentType,
    CommandSender, CommandSuggestion, EntityJoinLevelEvent, EntityPart, EntityPartState,
    GeneralEntityTickEvent, GoalRegistrar, Hooks, HostSide, LivingDeathEvent,
    LevelTickPostEvent, LivingIncomingDamageEvent, PlayerTickPostEvent, RegisterCommandsEvent, Registrar,
    RegistrationContext, RunModCommandEvent, ServerHost, ServerTickEvent, ServerTickPhase, Text,
};
use std::sync::{Arc, Mutex, OnceLock};

/// Manifest for registering `finality_lua` as a built-in mod in `horizon-mod-host`.
pub const MANIFEST_TOML: &str = r#"id = "finality_lua"
name = "Finality Luau Scripting Runtime"
version = "0.1.0"
description = "Sandboxed Luau runtime for hot-reloadable mod scripts, mob AI goals, senses, and commands"
api = "0.2"
side = "both"
capabilities = ["registries"]
builtin = true
default_enabled = true
"#;

static PACKAGES: OnceLock<Mutex<Vec<ScriptPackage>>> = OnceLock::new();
static RUNTIME: OnceLock<Arc<Mutex<LuauRuntime>>> = OnceLock::new();
static INSPECT_ENTITY_CB: OnceLock<fn(u32, String)> = OnceLock::new();
static PANEL_OP_CB: OnceLock<fn(String)> = OnceLock::new();

/// Registers the client's callback receiving the JSON-serialized `PanelOp`s the server sends.
pub fn set_panel_op_handler(cb: fn(String)) {
    let _ = PANEL_OP_CB.set(cb);
}

/// Takes a JSON-serialized `PanelAction` from this client's UI, to be sent to the scripts on
/// the server with the next client tick.
pub fn dispatch_panel_action_json(json: &str) {
    ui_net::queue_action(json);
}

/// Reads a font or image that a script named, such as `assets/my_mod/font/terminal.ttf`,
/// from that mod's own package.
pub fn read_package_asset(path: &str) -> Option<Vec<u8>> {
    let mod_id = path.strip_prefix("assets/")?.split('/').next()?;
    let packages = package_store().lock().unwrap_or_else(|e| e.into_inner());
    let package = packages.iter().find(|p| p.mod_id == mod_id)?;
    scripts::read_package_file(&package.path, path)
}

/// Registers a host-provided callback allowing scripts (e.g. dev sticks) to open an entity inspector.
pub fn set_inspect_entity_handler(cb: fn(u32, String)) {
    let _ = INSPECT_ENTITY_CB.set(cb);
}

std::thread_local! {
    static INSPECT_FIRED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Notes that the running callback opened an inspector, so an interaction counts as handled.
pub(crate) fn note_inspect() {
    INSPECT_FIRED.with(|f| f.set(true));
}

fn package_store() -> &'static Mutex<Vec<ScriptPackage>> {
    PACKAGES.get_or_init(|| Mutex::new(Vec::new()))
}

/// Registers mod packages whose bundled `scripts/*.luau` files should be loaded.
/// Called by `horizon-mod-host` before mod registration runs.
pub fn register_packages(packages: Vec<ScriptPackage>) {
    *package_store().lock().unwrap_or_else(|e| e.into_inner()) = packages;
}

/// Initializes or returns the shared process-wide Luau runtime.
pub fn runtime() -> Result<Arc<Mutex<LuauRuntime>>, String> {
    if let Some(rt) = RUNTIME.get() {
        return Ok(rt.clone());
    }
    let packages = package_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let rt = Arc::new(Mutex::new(LuauRuntime::new(packages)?));
    let _ = RUNTIME.set(rt.clone());
    Ok(RUNTIME.get().cloned().unwrap_or(rt))
}

/// Reloads every mod's scripts, one mod's, or one of its script sets, while preserving entity
/// NBT state.
pub fn reload(mod_id: Option<&str>, set: Option<&str>) -> Result<ReloadReport, String> {
    let rt = runtime()?;
    let mut guard = rt.lock().unwrap_or_else(|e| e.into_inner());
    guard.reload(mod_id, set)
}

/// Returns the `ModEntry` installed by `horizon-mod-host`.
pub fn mod_entry() -> mod_api::ModEntry {
    mod_api::ModEntry::new("finality_lua", Box::new(FinalityLua))
}

/// Horizon `EntityPart` bound to every entity type registered by a Luau script.
struct LuauEntityPart {
    runtime: Arc<Mutex<LuauRuntime>>,
    kind: String,
}

#[mod_api::horizon_part]
impl EntityPart for LuauEntityPart {
    fn register_goals(&self, goals: &mut GoalRegistrar<'_>) {
        let entries = {
            let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
            b.registry
                .entities
                .get(&self.kind)
                .map(|ent| {
                    ent.goals
                        .iter()
                        .map(|g| (ent.mod_id.clone(), g.priority, g.name.clone(), g.flags))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        for (mod_id, priority, name, flags) in entries {
            log::info!("[finality_lua] attached goal {name} (prio {priority}) to {}", self.kind);
            goals.add_goal(
                priority,
                LuauGoal::new(self.runtime.clone(), mod_id, self.kind.clone(), name, flags),
            );
        }
    }

    fn general_entity_tick(&self, host: &mut dyn ServerHost, event: &mut GeneralEntityTickEvent<'_>) {
        let entity_id = event.entity.id();
        // Only hydrate from NBT if not already loaded in memory (prevents clobbering
        // writes made by a Luau `Goal` earlier in the same tick).
        let already_loaded = {
            let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
            b.entity_states.contains_key(&entity_id)
        };
        let initial = if already_loaded {
            None
        } else {
            Some(LuauEntityPart::state(host, event.entity).unwrap_or_default())
        };
        let (mod_id, func_opt, updated) = {
            let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            let now = event.entity.level(host).and_then(|level| level.game_time(host));
            rt.bridge().lock().unwrap_or_else(|e| e.into_inner()).scheduler.catch_up(now);
            if let Some(init) = initial {
                let mut bridge = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
                bridge.social.restore(entity_id, &init);
                bridge.entity_states.insert(entity_id, init);
            }
            let maybe_cb = {
                let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
                b.registry
                    .entities
                    .get(event.kind)
                    .and_then(|ent| {
                        ent.on_tick.as_ref().and_then(|key| {
                            rt.lua()
                                .registry_value::<mlua::Function>(key)
                                .ok()
                                .map(|f| (ent.mod_id.clone(), f))
                        })
                    })
            };
            let Some((mod_id, func)) = maybe_cb else {
                return;
            };
            let lua = rt.lua();
            let pos = event.entity.position(host).unwrap_or([0.0; 3]);
            let rot = event.entity.rotation(host).unwrap_or([0.0; 2]);
            let state_snapshot = rt
                .bridge()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entity_states
                .get(&entity_id)
                .cloned()
                .unwrap_or_default();
            if let (Ok(mob_tbl), Ok(data_tbl)) = (
                lua.create_table(),
                state::state_to_lua_table(lua, &state_snapshot),
            ) {
                let _ = mob_tbl.set("id", entity_id);
                let _ = mob_tbl.set("kind", event.kind);
                let _ = mob_tbl.set("position", runtime::vec3_to_lua(pos));
                let _ = mob_tbl.set("yaw", rot[0]);
                let _ = mob_tbl.set("pitch", rot[1]);
                let _ = mob_tbl.set("data", data_tbl.clone());
                rt.call_isolated(&mod_id, &format!("{}::on_tick", event.kind), func, mob_tbl);
                let next_state = state::lua_table_to_state(&data_tbl);
                rt.bridge()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .entity_states
                    .insert(entity_id, next_state.clone());
                (mod_id, true, next_state)
            } else {
                (mod_id, false, EntityAiState::default())
            }
        };
        let _ = mod_id;
        if func_opt {
            if LuauEntityPart::edit_state(host, event.entity, |_, s| *s = updated).is_ok() {
                let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                rt.bridge()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .dirty_states
                    .remove(&entity_id);
            }
        }
        let actions = {
            let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            let mut b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
            b.scheduler.take_actions()
        };
        flush_actions(host, actions);
    }
}

impl EntityPartState for LuauEntityPart {
    type Data = EntityAiState;
    const DATA: &'static AttachmentType<EntityAiState> = &AI_STATE_ATTACHMENT;
}

/// The `<mod> [set]` argument of `/scripts reload`. Completions come from the scripts as they
/// are now, so mods and sets added by a reload are offered right away.
struct ReloadTarget;

impl CommandArgumentType for ReloadTarget {
    fn kind(&self) -> CommandArgumentKind {
        CommandArgumentKind::Greedy
    }

    fn parse(&self, input: &str) -> Result<String, CommandArgumentError> {
        if input.split_whitespace().count() > 2 {
            return Err(CommandArgumentError::new(Text::literal("Expected a mod and one of its script sets")));
        }
        Ok(input.trim().to_owned())
    }

    fn suggest(&self, _: Option<&CommandSender>, prefix: &str) -> Vec<CommandSuggestion> {
        let Ok(rt) = runtime() else {
            return Vec::new();
        };
        let targets = rt.lock().unwrap_or_else(|e| e.into_inner()).reload_targets();
        complete_target(&targets, prefix)
            .into_iter()
            .map(|(start, word)| CommandSuggestion::new(word).replacing_from(start))
            .collect()
    }
}

/// The words that fit where `prefix` ends, and the byte each replaces from.
fn complete_target(targets: &[(String, Vec<String>)], prefix: &str) -> Vec<(usize, String)> {
    let (start, words) = match prefix.split_once(' ') {
        None => (0, targets.iter().map(|(id, _)| id).collect::<Vec<_>>()),
        Some((mod_id, _)) => {
            let sets = targets.iter().filter(|(id, _)| id == mod_id).flat_map(|(_, sets)| sets);
            (mod_id.len() + 1, sets.collect())
        }
    };
    words.into_iter().filter(|w| w.starts_with(&prefix[start..])).map(|w| (start, w.clone())).collect()
}

/// Top-level `Hooks` implementation installed by `horizon-mod-host`.
#[derive(Default)]
pub struct FinalityLua;

/// A short notice above the hotbar.
fn tell(host: &mut dyn ServerHost, player: u128, text: String) {
    if let Some(player) = host.player(player) {
        let _ = player.action_bar(host, mod_api::Text::literal(text));
    }
}

/// Tell scripts that a player uses a computer, or that its screen changed. Filtered by block.
fn computer_event(host: &mut dyn ServerHost, event: &str, uuid: &str, block: &str, screen: &serde_json::Value) {
    let (Ok(rt), Ok(id)) = (runtime(), uuid::Uuid::parse_str(uuid)) else {
        return;
    };
    let Some(player) = host.player(id.as_u128()) else {
        return;
    };
    let snap = world_api::snapshot_player(host, player);
    let actions = {
        let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
        let screen = state::json_to_lua_value(rt.lua(), screen);
        match (runtime::player_to_lua(rt.lua(), &snap), screen) {
            (Ok(player), Ok(screen)) => rt.dispatch_event(event, Some(block), (player, screen, block)),
            _ => Vec::new(),
        }
    };
    flush_actions(host, actions);
    ui_net::flush(host, &rt);
}

#[mod_api::horizon_mod]
impl Hooks for FinalityLua {
    fn register(&self, r: &mut dyn Registrar, _cx: &RegistrationContext) {
        r.register_command_argument("reload_target", ReloadTarget);
        ui_net::register(r);
        let rt = match runtime() {
            Ok(rt) => rt,
            Err(err) => {
                log::error!("[finality_lua] failed to initialize Luau runtime: {err}");
                return;
            }
        };
        let (kinds, computers) = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
            let computers: Vec<_> = b.registry.computers.keys().cloned().collect();
            (b.registry.entity_kinds(), computers)
        };
        computer::register(r, computers);
        for kind in kinds {
            let part = LuauEntityPart {
                runtime: rt.clone(),
                kind: kind.clone(),
            };
            if let Err(err) = r.entity_part_with_state(&kind, part) {
                log::warn!("[finality_lua] could not attach state to {kind}: {err}");
                r.entity_part(
                    &kind.clone(),
                    LuauEntityPart {
                        runtime: rt.clone(),
                        kind,
                    },
                );
            }
        }
    }

    fn block_drops(
        &self,
        level: &dyn mod_api::LevelHost,
        event: &mut mod_api::BlockDropsEvent<'_>,
    ) -> mod_api::Flow {
        computer::drops(level, event);
        mod_api::Flow::Continue
    }

    /// Without this the client would show the item in hand as placed.
    fn use_item_on_block(
        &self,
        host: mod_api::HostSide<'_>,
        event: &mut mod_api::UseItemOnBlockEvent<'_>,
    ) -> mod_api::Flow {
        computer::predict_use(host, event)
    }

    /// The entities of a level only answer while the game has that level in hand, which at the end of the server
    /// tick is the first one alone: each level's mobs are seen and saved here.
    fn level_tick_post(&self, host: HostSide, event: &mut LevelTickPostEvent) {
        let (HostSide::Server(host), Ok(rt)) = (host, runtime()) else {
            return;
        };
        let entities = world_api::collect_all_entities(host, event.level);
        {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let mut b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
            b.level_entities.retain(|(level, _)| *level != event.level);
            b.level_entities.push((event.level, entities));
        }
        flush_dirty_states(host, &rt);
    }

    fn server_tick(&self, host: &mut dyn ServerHost, event: &mut ServerTickEvent<'_>) {
        let ServerTickPhase::ServerTickEnd { world_running } = event.phase else {
            return;
        };
        let Ok(rt) = runtime() else {
            return;
        };
        // Also under `/tick freeze`: windows go on working in a frozen world.
        ui_net::next_tick(host, &rt);
        if !world_running {
            return;
        }
        let levels = host.levels().list_levels();
        let live_game_time = levels
            .first()
            .and_then(|lvl| lvl.game_time(host))
            .map(|t| t.max(0) as u64);

        // Refresh live online player and entity snapshots across loaded levels.
        let mut players = Vec::new();
        let mut populations = Vec::new();
        let mut entities = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut rt.bridge().lock().unwrap_or_else(|e| e.into_inner()).level_entities)
        };
        for level in &levels {
            let local = world_api::collect_players(host, *level);
            players.extend(local.iter().cloned());
            // None for a level that did not tick: its mobs' goals did not run either.
            let ticked = entities.iter_mut().find(|(ticked, _)| ticked == level);
            let entities = ticked.map(|(_, entities)| std::mem::take(entities)).unwrap_or_default();
            populations.push((*level, local, entities));
        }
        let updates = {
            let windows = {
                let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
                let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
                let windows = b.registry.computers.values().map(|c| &c.window);
                let viewers = windows.map(|w| (w, b.ui.viewers(w)));
                let pairs = viewers.flat_map(|(w, v)| v.into_iter().map(move |(uuid, _)| (uuid, w.clone())));
                pairs.collect()
            };
            computer::poll(&players, &windows)
        };

        let mut commands_changed = false;
        let actions = {
            let mut rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            {
                rt.publish_population(populations);
                let mut b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
                b.call_context.world = Box::new(world_api::SnapshotWorldView {
                    players,
                    ..Default::default()
                });
            }
            let tick = live_game_time
                .unwrap_or_else(|| rt.bridge().lock().unwrap().scheduler.game_time().saturating_add(1));
            // Check unpacked dev mod folders for edits once per second (every 20 ticks).
            if tick % 20 == 0 {
                match rt.reload_if_changed() {
                    Ok(report) => {
                        if !report.reloaded.is_empty() {
                            log::info!("[finality_lua] scripts changed; reloaded {}", report.reloaded.join(", "));
                        }
                        for err in report.errors {
                            log::warn!("[finality_lua] hot-reload: {err}");
                        }
                        commands_changed = report.commands_changed;
                        if !report.reloaded.is_empty() {
                            computer::show_again();
                        }
                    }
                    Err(err) => log::warn!("[finality_lua] hot-reload skipped: {err}"),
                }
            }
            rt.tick_scheduler(Some(tick))
        };
        if commands_changed {
            host.commands().refresh_commands();
        }
        flush_actions(host, actions);
        flush_dirty_states(host, &rt);
        for (uuid, block, update) in updates {
            let (event, screen) = match update {
                computer::Update::Screen(screen) => ("computer_screen", screen),
                computer::Update::Close => ("computer_close", serde_json::Value::Null),
            };
            computer_event(host, event, &uuid, &block, &screen);
        }
        ui_net::flush(host, &rt);
    }

    fn player_logged_in(&self, host: &mut dyn ServerHost, event: &mut mod_api::PlayerLoggedInEvent<'_>) {
        let (Some(player), Ok(rt)) = (host.player(event.player), runtime()) else {
            return;
        };
        let snap = world_api::snapshot_player(host, player);
        let actions = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            rt.bridge().lock().unwrap_or_else(|e| e.into_inner()).ui.join(&snap.uuid, &snap.name);
            match runtime::player_to_lua(rt.lua(), &snap) {
                Ok(player) => rt.dispatch_event("player_join", None, player),
                Err(_) => Vec::new(),
            }
        };
        flush_actions(host, actions);
        ui_net::flush(host, &rt);
    }

    fn player_leaving(&self, host: &mut dyn ServerHost, event: &mut mod_api::PlayerLeavingEvent<'_>) {
        let (Some(player), Ok(rt)) = (host.player(event.player), runtime()) else {
            return;
        };
        let snap = world_api::snapshot_player(host, player);
        computer::leave(&snap.uuid);
        let actions = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            {
                let bridge = rt.bridge();
                let mut b = bridge.lock().unwrap_or_else(|e| e.into_inner());
                b.ui.leave(&snap.uuid);
            }
            match runtime::player_to_lua(rt.lua(), &snap) {
                Ok(player) => rt.dispatch_event("player_leave", None, player),
                Err(_) => Vec::new(),
            }
        };
        flush_actions(host, actions);
    }

    fn client_tick_post(&self, host: &mut dyn mod_api::ClientHost, _: &mut mod_api::ClientTickPostEvent) {
        ui_net::send_actions(host);
    }

    fn client_disconnecting(&self, _: &dyn mod_api::ClientHost, _: &mut mod_api::ClientDisconnectingEvent) {
        ui_net::disconnected();
    }

    fn vanilla_game_event(
        &self,
        host: &mut dyn ServerHost,
        event: &mut mod_api::VanillaGameEventEvent<'_>,
    ) -> mod_api::Flow {
        if let Some(level) = host.level(event.dimension)
            && let Ok(rt) = runtime()
        {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            rt.observe_game_event(level, event.event, event.pos, event.cause);
        }
        mod_api::Flow::Continue
    }

    fn server_started(&self, host: &mut dyn ServerHost, _: &mut mod_api::ServerStartedEvent) {
        computer::start(host);
    }

    fn server_stopped(&self, _: &mut dyn ServerHost, _: &mut mod_api::ServerStoppedEvent) {
        computer::stop();
        if let Ok(rt) = runtime() {
            let rt = rt.lock().unwrap();
            let mut b = rt.bridge().lock().unwrap();
            b.social = Default::default();
            b.ui.clear_players();
            b.entity_states.clear();
            b.dirty_states.clear();
            b.call_context = Default::default();
        }
    }

    fn entity_leave_level(&self, _: &mut dyn ServerHost, event: &mut mod_api::EntityLeaveLevelEvent<'_>) {
        if let Ok(rt) = runtime() {
            let rt = rt.lock().unwrap();
            let mut b = rt.bridge().lock().unwrap();
            b.social.remove(event.entity);
            b.entity_states.remove(&event.entity);
            b.dirty_states.remove(&event.entity);
        }
    }

    fn register_commands(&self, _host: &mut dyn ServerHost, event: &mut RegisterCommandsEvent<'_>) {
        event.commands.push(Command::op("scripts reload [what:finality_lua:reload_target]", 2));
        event.commands.extend(computer::recovery::commands());
        if let Ok(rt) = runtime() {
            let specs = rt.lock().unwrap_or_else(|e| e.into_inner()).command_specs();
            for spec in specs {
                event.commands.push(spec.to_horizon_command());
            }
        }
    }

    fn run_mod_command(
        &self,
        host: &mut dyn ServerHost,
        event: &mut RunModCommandEvent<'_>,
    ) -> mod_api::Flow {
        if computer::recovery::run(host, event.command) {
            return mod_api::Flow::Cancel;
        }
        if event.command.literals == ["scripts", "reload"] {
            let what = event.command.arguments.iter().find_map(|arg| match &arg.value {
                mod_api::CommandArgumentValue::Custom { value, .. } => Some(value.as_str()),
                _ => None,
            });
            let mut words = what.unwrap_or_default().split_whitespace();
            let report = reload(words.next(), words.next()).unwrap_or_else(|err| ReloadReport {
                errors: vec![err],
                ..Default::default()
            });
            if !report.reloaded.is_empty() {
                computer::show_again();
                let text = format!("Reloaded scripts: {}", report.reloaded.join(", "));
                let _ = host.commands().feedback(Text::literal(text));
            }
            for err in report.errors {
                let _ = host.commands().failure(Text::literal(format!("Script reload: {err}")));
            }
            if report.commands_changed {
                host.commands().refresh_commands();
            }
            return mod_api::Flow::Cancel;
        }
        let Ok(rt) = runtime() else {
            return mod_api::Flow::Continue;
        };
        let (matched, feedback, actions) = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let player_tbl = host.players().acting_player().and_then(|p| {
                let snap = world_api::snapshot_player(host, p);
                runtime::player_to_lua(rt.lua(), &snap).ok()
            });
            rt.dispatch_command(event.command, event.source.permission().level(), player_tbl)
        };
        for line in feedback {
            let _ = host.commands().feedback(Text::literal(line));
        }
        flush_actions(host, actions);
        ui_net::flush(host, &rt);
        if matched {
            mod_api::Flow::Cancel
        } else {
            mod_api::Flow::Continue
        }
    }

    fn entity_join_level(
        &self,
        host: &mut dyn ServerHost,
        event: &mut EntityJoinLevelEvent<'_>,
    ) -> mod_api::Flow {
        let Ok(rt) = runtime() else {
            return mod_api::Flow::Continue;
        };
        let tracked = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
            b.registry.entities.contains_key(event.kind)
        };
        if tracked && let Some(entity_ref) = host.entity(event.entity) {
            if let Ok(Some(saved)) = LuauEntityPart::state_existing(host, entity_ref) {
                let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
                let mut b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
                b.social.restore(event.entity, &saved);
                b.entity_states.insert(event.entity, saved);
            }
        }
        let actions = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let maybe = {
                let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
                b.registry.entities.get(event.kind).and_then(|ent| {
                    ent.on_spawned.as_ref().and_then(|k| {
                        rt.lua()
                            .registry_value::<mlua::Function>(k)
                            .ok()
                            .map(|f| (ent.mod_id.clone(), f))
                    })
                })
            };
            if let Some((mod_id, func)) = maybe {
                if let Ok(ev_tbl) = rt.lua().create_table() {
                    let pos = host
                        .entity(event.entity)
                        .and_then(|e| e.position(host))
                        .unwrap_or([0.0; 3]);
                    let _ = ev_tbl.set("kind", event.kind);
                    let _ = ev_tbl.set("position", runtime::vec3_to_lua(pos));
                    let _ = ev_tbl.set("x", pos[0]);
                    let _ = ev_tbl.set("y", pos[1]);
                    let _ = ev_tbl.set("z", pos[2]);
                    let _ = ev_tbl.set("natural", !event.loaded_from_disk);
                    rt.call_isolated(&mod_id, &format!("{}::on_spawned", event.kind), func, ev_tbl);
                }
            }
            let mut b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
            b.scheduler.take_actions()
        };
        flush_actions(host, actions);
        mod_api::Flow::Continue
    }

    fn living_incoming_damage(
        &self,
        _level: &mut dyn mod_api::LevelRandomHost,
        event: &mut LivingIncomingDamageEvent<'_>,
    ) -> mod_api::Flow {
        let Ok(rt) = runtime() else {
            return mod_api::Flow::Continue;
        };
        let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
        let maybe = {
            let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
            b.registry.entities.get(event.kind).and_then(|ent| {
                ent.on_hurt.as_ref().and_then(|k| {
                    rt.lua()
                        .registry_value::<mlua::Function>(k)
                        .ok()
                        .map(|f| (ent.mod_id.clone(), f))
                })
            })
        };
        if let Some((mod_id, func)) = maybe {
            let lua = rt.lua();
            if let (Ok(mob_tbl), Ok(hit_tbl)) = (lua.create_table(), lua.create_table()) {
                let _ = mob_tbl.set("id", event.entity);
                let _ = mob_tbl.set("kind", event.kind);
                let _ = hit_tbl.set("causing", event.source.causing);
                rt.call_isolated(
                    &mod_id,
                    &format!("{}::on_hurt", event.kind),
                    func,
                    (mob_tbl, hit_tbl),
                );
            }
        }
        mod_api::Flow::Continue
    }

    fn living_death(
        &self,
        host: &mut dyn ServerHost,
        event: &mut LivingDeathEvent<'_>,
    ) -> mod_api::Flow {
        let Ok(rt) = runtime() else {
            return mod_api::Flow::Continue;
        };
        let actions = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let maybe = {
                let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
                b.registry.entities.get(event.kind).and_then(|ent| {
                    ent.on_death.as_ref().and_then(|k| {
                        rt.lua()
                            .registry_value::<mlua::Function>(k)
                            .ok()
                            .map(|f| (ent.mod_id.clone(), f))
                    })
                })
            };
            if let Some((mod_id, func)) = maybe {
                let lua = rt.lua();
                if let (Ok(mob_tbl), Ok(cause_tbl)) = (lua.create_table(), lua.create_table()) {
                    let _ = mob_tbl.set("id", event.entity);
                    let _ = mob_tbl.set("kind", event.kind);
                    let _ = cause_tbl.set("causing", event.source.causing);
                    rt.call_isolated(
                        &mod_id,
                        &format!("{}::on_death", event.kind),
                        func,
                        (mob_tbl, cause_tbl),
                    );
                }
            }
            let mut b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
            b.entity_states.remove(&event.entity);
            b.social.remove(event.entity);
            b.dirty_states.remove(&event.entity);
            b.scheduler.take_actions()
        };
        flush_actions(host, actions);
        mod_api::Flow::Continue
    }

    fn entity_interact(
        &self,
        host: HostSide,
        event: &mut mod_api::EntityInteractEvent<'_>,
    ) -> Option<mod_api::InteractionResult> {
        INSPECT_FIRED.with(|f| f.set(false));
        let HostSide::Server(server) = host else {
            return None;
        };
        let Ok(rt) = runtime() else {
            return None;
        };
        let actions = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let lua = rt.lua();
            let mut result_actions = Vec::new();
            let maybe = {
                let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
                b.registry.entities.get(event.kind).and_then(|ent| {
                    ent.on_interact.as_ref().and_then(|k| {
                        lua.registry_value::<mlua::Function>(k)
                            .ok()
                            .map(|f| (ent.mod_id.clone(), f))
                    })
                })
            };
            if let Some((mod_id, func)) = maybe {
                if let (Ok(mob_tbl), Ok(held_tbl)) = (lua.create_table(), lua.create_table()) {
                    let _ = mob_tbl.set("id", event.entity);
                    let _ = mob_tbl.set("kind", event.kind);
                    if let Some(stack) = event.stack {
                        let _ = held_tbl.set("item", stack.item().id(server));
                    }
                    let player_val = server
                        .players()
                        .acting_player()
                        .and_then(|p| {
                            let snap = world_api::snapshot_player(server, p);
                            runtime::player_to_lua(lua, &snap).ok()
                        })
                        .map(mlua::Value::Table)
                        .unwrap_or(mlua::Value::Nil);
                    rt.call_isolated(
                        &mod_id,
                        &format!("{}::on_interact", event.kind),
                        func,
                        (mob_tbl, player_val, held_tbl),
                    );
                }
            }
            if let Ok(ent_tbl) = lua.create_table() {
                let _ = ent_tbl.set("id", event.entity);
                let _ = ent_tbl.set("kind", event.kind);
                if let Ok(held_tbl) = lua.create_table() {
                    if let Some(stack) = event.stack {
                        let _ = held_tbl.set("item", stack.item().id(server));
                    }
                    let player_val = server
                        .players()
                        .acting_player()
                        .and_then(|p| {
                            let snap = world_api::snapshot_player(server, p);
                            runtime::player_to_lua(lua, &snap).ok()
                        })
                        .map(mlua::Value::Table)
                        .unwrap_or(mlua::Value::Nil);
                    result_actions = rt.dispatch_event(
                        "entity_interact",
                        Some(event.kind),
                        (event.dimension, ent_tbl, player_val, held_tbl),
                    );
                }
            }
            result_actions
        };
        flush_actions(server, actions);
        if INSPECT_FIRED.with(|f| f.replace(false)) {
            Some(mod_api::InteractionResult::Success)
        } else {
            None
        }
    }

    fn player_tick_post(&self, host: HostSide, event: &mut PlayerTickPostEvent) {
        let HostSide::Server(server) = host else {
            return;
        };
        let Ok(rt) = runtime() else {
            return;
        };
        let actions = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let lua = rt.lua();
            // Goals only run every other tick, so they may not have moved the clock on yet.
            let now = event.player.level(server).and_then(|level| level.game_time(server));
            rt.bridge().lock().unwrap_or_else(|e| e.into_inner()).scheduler.catch_up(now);
            let snap = world_api::snapshot_player(server, event.player);
            if let Ok(p_tbl) = runtime::player_to_lua(lua, &snap) {
                rt.dispatch_event("player_tick", None, p_tbl)
            } else {
                Vec::new()
            }
        };
        flush_actions(server, actions);
    }

    fn right_click_item(
        &self,
        host: HostSide,
        event: &mut mod_api::RightClickItemEvent<'_>,
    ) -> mod_api::Flow {
        let HostSide::Server(server) = host else {
            return mod_api::Flow::Continue;
        };
        let Ok(rt) = runtime() else {
            return mod_api::Flow::Continue;
        };
        let item_id = event
            .click
            .stack
            .item()
            .id(server);
        let actions = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let lua = rt.lua();
            if let Ok(item_tbl) = lua.create_table() {
                let _ = item_tbl.set("id", item_id.as_str());
                let player_val = server
                    .players()
                    .acting_player()
                    .and_then(|p| {
                        let snap = world_api::snapshot_player(server, p);
                        runtime::player_to_lua(lua, &snap).ok()
                    })
                    .map(mlua::Value::Table)
                    .unwrap_or(mlua::Value::Nil);
                rt.dispatch_event("item_use", Some(item_id.as_str()), (item_tbl, player_val))
            } else {
                Vec::new()
            }
        };
        flush_actions(server, actions);
        mod_api::Flow::Continue
    }
}

/// Drains deferred Luau `PendingAction`s against an authoritative `&mut dyn ServerHost`.
fn flush_actions(host: &mut dyn ServerHost, actions: Vec<PendingAction>) {
    for action in actions {
        match action {
            PendingAction::RunCommand { command } => {
                let _ = host.commands().run_command(&command);
            }
            PendingAction::Feedback { text } => {
                let _ = host.commands().feedback(Text::literal(text));
            }
            PendingAction::Tell { who, text } => {
                // Safe server-level chat delivery without shelling out to raw commands where possible.
                let _ = host
                    .commands()
                    .run_command(&format!("tellraw {who} {}", serde_json::json!({ "text": text })));
            }
            PendingAction::ActionBar { who, text } => {
                let _ = host.commands().run_command(&format!(
                    "title {who} actionbar {}",
                    serde_json::json!({ "text": text })
                ));
            }
            PendingAction::Title { who, slot, text } => {
                let _ = host.commands().run_command(&format!(
                    "title {who} {slot} {}",
                    serde_json::json!({ "text": text })
                ));
            }
            PendingAction::Summon {
                dimension,
                kind,
                pos,
            } => {
                // `ServerHost::summon` only reaches the level being ticked. The `{}` keeps the
                // mob as given, without random equipment or age.
                let [x, y, z] = pos;
                let _ = host.commands().run_command(&format!("execute in {dimension} run summon {kind} {x} {y} {z} {{}}"));
            }
            PendingAction::GiveItems {
                player,
                item_id,
                count,
            } => {
                let _ = host
                    .commands()
                    .run_command(&format!("give {player} {item_id} {count}"));
            }
        }
    }
}

/// Commits any in-memory `EntityAiState` mutations (including on vanilla mobs that do not
/// fire `general_entity_tick`) back into each entity's native NBT attachment map.
fn flush_dirty_states(host: &mut dyn ServerHost, rt: &Arc<Mutex<LuauRuntime>>) {
    let dirty: Vec<u32> = {
        let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
        let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
        b.dirty_states.iter().copied().collect()
    };
    // An entity of another level stays dirty until that level's turn; one that is gone was forgotten when it left.
    let here: Vec<_> = dirty.into_iter().filter_map(|id| Some((id, host.entity(id)?))).collect();
    if here.is_empty() {
        return;
    }
    let pending: Vec<(u32, mod_api::EntityRef, EntityAiState)> = {
        let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
        let mut b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
        here.into_iter()
            .filter_map(|(id, entity)| {
                b.dirty_states.remove(&id);
                Some((id, entity, b.entity_states.get(&id)?.clone()))
            })
            .collect()
    };
    let mut retry = Vec::new();
    for (id, entity, state) in pending {
        match LuauEntityPart::edit_state(host, entity, |_, s| *s = state.clone()) {
            Ok(()) => {}
            Err(mod_api::PartStateError::HolderBusy) => retry.push(id),
            Err(mod_api::PartStateError::Stale) => {}
            Err(err) => log::warn!("[finality_lua] could not persist state for entity {id}: {err}"),
        }
    }
    if !retry.is_empty() {
        let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
        let mut b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
        b.dirty_states.extend(retry);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reload_completes_mods_then_their_sets() {
        let targets = [("alpha".to_owned(), vec!["ai".to_owned(), "panels".to_owned()]), ("beta".to_owned(), vec![])];
        assert_eq!(complete_target(&targets, "a"), [(0, "alpha".to_owned())]);
        assert_eq!(complete_target(&targets, "alpha "), [(6, "ai".to_owned()), (6, "panels".to_owned())]);
        assert_eq!(complete_target(&targets, "alpha p"), [(6, "panels".to_owned())]);
        assert!(complete_target(&targets, "beta ").is_empty());
    }
}
