//! Finality egui UI and dev-tool glue inside `Game`.
//!
//! Keeps all `egui` / `/inspect` / focus-keybind wiring in one file so edits
//! to upstream `game.rs` stay minimal.

use super::{Game, Screen};
use crate::game::commands::{Target, data::DataRef};
use finality_ui::{Behind, FinalityUi, InspectTarget, NbtEdit, UiRequest};
use horizon_client::{nbt_path::NbtPath, text::Text};
use horizon_core::nbt::parse_snbt;
use winit::event::{ElementState, WindowEvent};
use winit::keyboard::PhysicalKey;

const INSPECT_REACH: f64 = 32.0;

fn entity_before_block(entity_distance: f64, block_distance: Option<f64>) -> bool {
    block_distance.is_none_or(|distance| entity_distance < distance)
}

impl Game<'_> {
    fn ensure_finality_ui(&mut self) -> Option<&mut FinalityUi> {
        if self.finality_ui.is_none() {
            let window = self.window.as_ref()?;
            let key_label = horizon_client::keybinds::display_name(
                self.settings.keys.get("key.finality.ui_focus"),
            )
            .plain();
            self.finality_ui = Some(FinalityUi::new(window, key_label));
        }
        if let Some(ui) = self.finality_ui.as_mut() {
            ui.focus_key_label = horizon_client::keybinds::display_name(
                self.settings.keys.get("key.finality.ui_focus"),
            )
            .plain();
        }
        self.finality_ui.as_mut()
    }

    pub(super) fn finality_ui_focus_key_match(&self, key_name: &str) -> bool {
        let bound = self.settings.keys.get("key.finality.ui_focus");
        bound != "key.keyboard.unknown" && bound == key_name
    }

    pub(super) fn finality_ui_toggle_focus(&mut self) {
        let Some(ui) = self.ensure_finality_ui() else {
            return;
        };
        if !ui.has_any_open() {
            if let Some(t) = self.finality_ui_crosshair_target() {
                if let Some(ui) = self.finality_ui.as_mut() {
                    ui.open_target(t, true);
                }
            } else if let Some(ui) = self.finality_ui.as_mut() {
                ui.open = true;
                ui.mouse_attached = true;
            }
            log::info!("[finality_ui] opened and attached via keybind");
            self.capture_no_warp(false);
            if let Some(window) = &self.window {
                window.set_cursor_visible(true);
            }
            return;
        }
        let attached = ui.toggle_focus();
        log::info!(
            "[finality_ui] focus toggled via keybind: mouse_attached={attached} screen={:?}",
            self.screen
        );
        if attached {
            self.capture_no_warp(false);
            if let Some(window) = &self.window {
                window.set_cursor_visible(true);
            }
        } else if self.screen == Screen::Playing {
            self.capture_no_warp(true);
        }
    }

    /// Returns `true` when the event was consumed by the egui overlay and must
    /// not be forwarded to vanilla game input handlers.
    pub(super) fn finality_ui_window_event(&mut self, event: &WindowEvent) -> bool {
        // Always intercept the rebindable focus keybind first so the user can
        // never get trapped with keyboard focus stuck inside egui.
        if let WindowEvent::KeyboardInput { event: key_ev, .. } = event
            && key_ev.state == ElementState::Pressed
            && !key_ev.repeat
            && let PhysicalKey::Code(code) = key_ev.physical_key
            && let Some(name) = horizon_client::keybinds::key_name(code)
            && self.finality_ui_focus_key_match(name)
        {
            self.finality_ui_toggle_focus();
            return true;
        }

        let keeps_pointer = self.finality_ui.is_some() && self.screen_has_pointer();
        let (Some(ui), Some(window)) = (self.finality_ui.as_mut(), self.window.as_ref()) else {
            return false;
        };
        let behind = match (self.title.is_some(), keeps_pointer) {
            (true, _) => Behind::Title,
            (false, true) => Behind::Screen,
            (false, false) => Behind::World,
        };
        let outcome = ui.handle_window_event(window, event, behind);
        outcome.consumed
    }

    pub(super) fn finality_ui_crosshair_target(&self) -> Option<InspectTarget> {
        let (eye, direction) = self.aim()?;
        let block = self.clip_ray(eye, direction, INSPECT_REACH);
        let block_distance = block.as_ref().map(|hit| {
            (0..3)
                .map(|axis| (hit.point[axis] - eye[axis]).powi(2))
                .sum::<f64>()
                .sqrt()
        });
        if let Some((idx, distance, _)) = self.mob_hit_within(INSPECT_REACH)
            && entity_before_block(distance, block_distance)
            && let Some(mob) = self.mobs.get(idx)
        {
            return Some(InspectTarget::Entity {
                id: mob.id,
                label: mob.kind.id.clone(),
            });
        }
        if let Some(hit) = block {
            return Some(InspectTarget::Block {
                pos: hit.pos,
            });
        }
        None
    }

    pub(super) fn finality_ui_handle_command(&mut self, raw_args: &str) {
        let args: Vec<&str> = raw_args.split_whitespace().collect();
        let req = match args.as_slice() {
            [] => {
                if let Some(target) = self.finality_ui_crosshair_target() {
                    UiRequest::Open(target)
                } else {
                    UiRequest::OpenLastOrToggle
                }
            }
            ["close"] | ["hide"] => UiRequest::Close,
            ["focus"] => UiRequest::ToggleFocus,
            ["entity", id_str] => match id_str.parse::<u32>() {
                Ok(id) => {
                    let label = self
                        .mobs
                        .iter()
                        .find(|m| m.id == id)
                        .map_or_else(|| "entity".to_owned(), |m| m.kind.id.clone());
                    UiRequest::Open(InspectTarget::Entity { id, label })
                }
                Err(_) => {
                    self.system_message_local(Text::literal(format!(
                        "Invalid entity id: {id_str}"
                    )));
                    return;
                }
            },
            ["block", xs, ys, zs] => {
                if let (Ok(x), Ok(y), Ok(z)) =
                    (xs.parse::<i32>(), ys.parse::<i32>(), zs.parse::<i32>())
                {
                    UiRequest::Open(InspectTarget::Block { pos: [x, y, z] })
                } else {
                    self.system_message_local(Text::literal("Usage: /inspect block <x> <y> <z>"));
                    return;
                }
            }
            ["storage", id] => UiRequest::Open(InspectTarget::Storage {
                id: (*id).to_owned(),
            }),
            _ => {
                self.system_message_local(Text::literal(
                    "Usage: /inspect [entity <id> | block <x> <y> <z> | storage <id> | focus | close]",
                ));
                return;
            }
        };
        finality_ui::push_request(req);
        self.finality_ui_sync();
    }

    fn finality_ui_data_ref(target: &InspectTarget) -> DataRef {
        match target {
            InspectTarget::Entity { id, .. } => DataRef::Entity(Target::Mob(*id)),
            InspectTarget::Block { pos } => DataRef::Block(*pos),
            InspectTarget::Storage { id } => DataRef::Storage(id.clone()),
        }
    }

    fn format_uuid_words(words: [i32; 4]) -> String {
        let u = words
            .iter()
            .fold(0u128, |acc, &w| (acc << 32) | u128::from(w as u32));
        format!(
            "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
            (u >> 96) as u32,
            (u >> 80) as u16,
            (u >> 64) as u16,
            (u >> 48) as u16,
            (u & 0xffff_ffff_ffff) as u64,
        )
    }

    fn finality_ui_apply_edit(&mut self, target: &InspectTarget, edit: NbtEdit) -> Result<(), String> {
        // Validate SNBT & path locally before sending to server / applying directly.
        let (value, _) = parse_snbt(&edit.snbt_value)
            .map_err(|e| format!("Invalid SNBT '{}': {e}", edit.snbt_value))?;
        let path = NbtPath::parse(&edit.path)
            .map_err(|e| format!("Invalid NBT path '{}': {e:?}", edit.path))?;

        // Send edits through the authoritative server command path (singleplayer integrated
        // server and multiplayer alike). Editing only the local client copy makes mobs
        // visually fall without taking real server-side fall damage.
        if self.remote.is_some() {
            let cmd = match target {
                InspectTarget::Entity { id, .. } => {
                    let uuid = Self::format_uuid_words(self.uuid_for(*id));
                    format!("data modify entity {uuid} {} set value {}", edit.path, edit.snbt_value)
                }
                InspectTarget::Block { pos: [x, y, z] } => {
                    format!("data modify block {x} {y} {z} {} set value {}", edit.path, edit.snbt_value)
                }
                InspectTarget::Storage { id } => {
                    format!("data modify storage {id} {} set value {}", edit.path, edit.snbt_value)
                }
            };
            log::info!("[finality_ui] sending authoritative edit: /{cmd}");
            self.send_command(&cmd);
            return Ok(());
        }

        let data_ref = Self::finality_ui_data_ref(target);
        let mut root = self
            .data_of(&data_ref)
            .map_err(|_| "Could not read target NBT".to_owned())?;
        path.set(&mut root, &value)
            .map_err(|e| format!("Could not set path '{}': {e:?}", edit.path))?;
        self.set_data_of(&data_ref, root)
            .map_err(|_| "Could not write modified NBT back to target".to_owned())
    }

    pub(super) fn finality_ui_sync(&mut self) {
        let panel_ops = finality_ui::take_panel_ops();
        if !panel_ops.is_empty() {
            let mut opened_floating = false;
            if let Some(ui) = self.ensure_finality_ui() {
                let had_floating = ui.has_interactive_open();
                for op in panel_ops {
                    ui.panels.apply_op(op);
                }
                opened_floating = !had_floating && ui.has_interactive_open();
                if opened_floating {
                    ui.mouse_attached = true;
                }
            }
            if opened_floating {
                self.capture_no_warp(false);
                if let Some(window) = &self.window {
                    window.set_cursor_visible(true);
                }
            }
        }
        for req in finality_ui::take_requests() {
            match req {
                UiRequest::Open(target) => {
                    let already_open = self.finality_ui.as_ref().is_some_and(|ui| ui.open);
                    let same_target = self
                        .finality_ui
                        .as_ref()
                        .is_some_and(|ui| ui.open && ui.target.as_ref() == Some(&target));
                    if same_target {
                        continue;
                    }
                    log::info!("[finality_ui] open target: {}", target.display_label());
                    if let Some(ui) = self.ensure_finality_ui() {
                        ui.open_target(target, !already_open);
                    }
                    if !already_open {
                        self.capture_no_warp(false);
                        if let Some(window) = &self.window {
                            window.set_cursor_visible(true);
                        }
                    }
                }
                UiRequest::OpenLastOrToggle => {
                    let opened = if let Some(ui) = self.ensure_finality_ui() {
                        if ui.open {
                            ui.close();
                            false
                        } else {
                            ui.open = true;
                            ui.mouse_attached = true;
                            true
                        }
                    } else {
                        false
                    };
                    if opened {
                        self.capture_no_warp(false);
                    } else if self.screen == Screen::Playing {
                        self.capture_no_warp(true);
                    }
                }
                UiRequest::Close => {
                    if let Some(ui) = self.finality_ui.as_mut() {
                        ui.close();
                    }
                    if self.screen == Screen::Playing {
                        self.capture_no_warp(true);
                    }
                }
                UiRequest::ToggleFocus => self.finality_ui_toggle_focus(),
            }
        }

        // The inspector looks into a world, and is not drawn without one.
        if self.title.is_some()
            && let Some(ui) = self.finality_ui.as_mut().filter(|ui| ui.open)
        {
            ui.close();
        }
        if self.finality_ui.as_mut().is_some_and(FinalityUi::last_window_closed) && self.screen == Screen::Playing {
            self.capture_no_warp(true);
        }

        let Some(mut ui) = self.finality_ui.take() else {
            return;
        };
        let actions = ui.take_actions();
        if actions.closed || actions.focus_detached {
            if self.screen == Screen::Playing {
                self.capture_no_warp(true);
            }
        }
        if let Some(edit) = actions.edit_requested
            && let Some(target) = ui.target.clone()
        {
            match self.finality_ui_apply_edit(&target, edit) {
                Ok(()) => {
                    ui.status_msg = Some("Sent NBT edit".to_owned());
                    ui.set_snapshot(ui.snapshot.clone(), None);
                }
                Err(msg) => ui.status_msg = Some(format!("Edit failed: {msg}")),
            }
        }
        if actions.refresh_requested || ui.snapshot.is_none() && ui.open && ui.target.is_some() {
            if let Some(target) = ui.target.clone() {
                let data_ref = Self::finality_ui_data_ref(&target);
                match self.data_of(&data_ref) {
                    Ok(tag) => ui.set_snapshot(Some(tag), None),
                    Err(_) => ui.set_snapshot(
                        None,
                        Some(format!("Could not read NBT for {}", target.display_label())),
                    ),
                }
            }
        }
        if !actions.panel_actions.is_empty() {
            // Put ui back before executing commands that may mutate self.
            let panel_actions = actions.panel_actions;
            let has_open = ui.has_interactive_open();
            self.finality_ui = Some(ui);
            for pa in panel_actions {
                if let Some(cmd) = &pa.command {
                    let normalized = if cmd.starts_with('/') {
                        cmd.clone()
                    } else {
                        format!("/{cmd}")
                    };
                    // The server chose this command, the player only the button. In someone else's world the game asks
                    // before one that needs permissions, as for a clicked line of chat.
                    if self.remote.is_none() || self.has_singleplayer_server() || normalized.starts_with("/inspect") {
                        self.handle_chat_input(&normalized);
                    } else {
                        self.send_unattended_command(&normalized);
                    }
                }
                if let Ok(json) = serde_json::to_string(&pa) {
                    crate::emit_panel_action_json(&json);
                }
            }
            if !has_open && self.screen == Screen::Playing {
                self.capture_no_warp(true);
            }
            return;
        }
        self.finality_ui = Some(ui);
    }
}

#[cfg(test)]
mod inspect_target_tests {
    use super::entity_before_block;

    #[test]
    fn blocks_hide_entities_at_or_behind_the_hit() {
        assert!(entity_before_block(3.0, None));
        assert!(entity_before_block(3.0, Some(4.0)));
        assert!(!entity_before_block(4.0, Some(4.0)));
        assert!(!entity_before_block(5.0, Some(4.0)));
    }
}
