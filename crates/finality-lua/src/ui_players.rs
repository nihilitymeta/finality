//! What each player on this server has on screen through `horizon.ui` and `horizon.panel`.
//!
//! Scripts run on the server only. Every operation goes to one player or to everyone, waits in
//! that player's outbox and is sent by `ui_net.rs`; singleplayer is the case of one player. What
//! was declared for everyone is kept and sent to players who join later.

use serde_json::{Value, json};
use std::collections::BTreeMap;

/// One player's panels and unsent operations.
#[derive(Default)]
struct PlayerUi {
    name: String,
    /// Panels this player has, and whether each is open.
    panels: BTreeMap<String, bool>,
    outbox: Vec<Value>,
}

#[derive(Default)]
pub struct UiPlayers {
    /// Panels declared for everyone, oldest first. Their `open` follows later `open()` calls.
    shared: Vec<Value>,
    /// By player UUID.
    players: BTreeMap<String, PlayerUi>,
}

fn field<'a>(op: &'a Value, name: &str) -> &'a str {
    op.get(name).and_then(Value::as_str).unwrap_or_default()
}

fn is_open(spec: &Value) -> bool {
    spec.get("open").and_then(Value::as_bool).unwrap_or(true)
}

impl UiPlayers {
    /// A player joined: clears whatever their client still shows and sends the shared panels.
    pub fn join(&mut self, uuid: &str, name: &str) {
        let mut ui = PlayerUi { name: name.to_owned(), ..Default::default() };
        ui.outbox.push(json!({ "op": "clear" }));
        for spec in &self.shared {
            ui.apply(spec.clone());
        }
        self.players.insert(uuid.to_owned(), ui);
    }

    pub fn leave(&mut self, uuid: &str) {
        self.players.remove(uuid);
    }

    /// The server stopped: nobody is left, and the next world starts from the declarations.
    pub fn clear_players(&mut self) {
        self.players.clear();
    }

    /// Finds an online player by UUID or name.
    pub fn find(&self, who: &str) -> Option<&str> {
        self.players
            .iter()
            .find(|(uuid, ui)| *uuid == who || ui.name.eq_ignore_ascii_case(who))
            .map(|(uuid, _)| uuid.as_str())
    }

    /// Queues a `PanelOp` for the player with this UUID, or for everyone.
    pub fn emit(&mut self, mut op: Value, uuid: Option<&str>) {
        if let Some(uuid) = uuid {
            if let Some(ui) = self.players.get_mut(uuid) {
                ui.apply(op);
            }
            return;
        }
        let id = field(&op, "id").to_owned();
        let index = self.shared.iter().position(|spec| field(spec, "id") == id);
        match (field(&op, "op"), index) {
            ("upsert", Some(index)) => {
                op["open"] = is_open(&self.shared[index]).into();
                self.shared[index] = op.clone();
            }
            ("upsert", None) => self.shared.push(op.clone()),
            ("set_open", Some(index)) => self.shared[index]["open"] = op["open"].clone(),
            ("toggle", Some(index)) => {
                // Everyone ends up the same, whoever had closed it.
                let open = !is_open(&self.shared[index]);
                self.shared[index]["open"] = open.into();
                op = json!({ "op": "set_open", "id": id, "open": open });
            }
            ("remove", Some(index)) => _ = self.shared.remove(index),
            _ => {}
        }
        for ui in self.players.values_mut() {
            ui.apply(op.clone());
        }
    }

    /// Whether this player has a panel open, as far as the server knows.
    pub fn is_open(&self, uuid: &str, id: &str) -> bool {
        self.players.get(uuid).is_some_and(|ui| ui.panels.get(id) == Some(&true))
    }

    /// UUID and name of the players who have a panel open.
    pub fn viewers(&self, id: &str) -> Vec<(String, String)> {
        self.players
            .iter()
            .filter(|(_, ui)| ui.panels.get(id) == Some(&true))
            .map(|(uuid, ui)| (uuid.clone(), ui.name.clone()))
            .collect()
    }

    /// Notes that the player closed a panel with its close button.
    pub fn closed_by_player(&mut self, uuid: &str, id: &str) {
        if let Some(open) = self.players.get_mut(uuid).and_then(|ui| ui.panels.get_mut(id)) {
            *open = false;
        }
    }

    /// Takes the unsent operations of one player.
    pub fn take_outbox(&mut self, uuid: &str) -> Vec<Value> {
        self.players.get_mut(uuid).map(|ui| std::mem::take(&mut ui.outbox)).unwrap_or_default()
    }

    /// Puts operations that could not be sent yet back in front.
    pub fn restore_outbox(&mut self, uuid: &str, mut ops: Vec<Value>) {
        if let Some(ui) = self.players.get_mut(uuid) {
            ops.append(&mut ui.outbox);
            for op in ops {
                ui.queue(op);
            }
        }
    }

    /// UUIDs of the players with unsent operations.
    pub fn waiting(&self) -> Vec<String> {
        self.players.iter().filter(|(_, ui)| !ui.outbox.is_empty()).map(|(uuid, _)| uuid.clone()).collect()
    }
}

impl PlayerUi {
    fn apply(&mut self, mut op: Value) {
        let id = field(&op, "id").to_owned();
        let had = self.panels.get(&id).copied();
        match field(&op, "op") {
            "upsert" => {
                // As in the UI: new contents don't open or close what the player has.
                let open = had.unwrap_or_else(|| is_open(&op));
                op["open"] = open.into();
                self.panels.insert(id, open);
            }
            kind @ ("set_open" | "toggle") => {
                let Some(had) = had else { return };
                let open = if kind == "toggle" { !had } else { is_open(&op) };
                self.panels.insert(id.clone(), open);
                self.queue(json!({ "op": "set_open", "id": id, "open": open }));
                if open && !had {
                    // Drawing skips players who can't see it; the size report draws it again.
                    self.queue(json!({ "op": "sync", "id": id }));
                }
                return;
            }
            "remove" => {
                if self.panels.remove(&id).is_none() {
                    return;
                }
                self.outbox.retain(|queued| field(queued, "id") != id);
            }
            "reload_assets" | "inspect_entity" => {}
            _ if had.is_none() => return,
            _ => {}
        }
        self.queue(op);
    }

    /// Adds an operation, replacing an unsent older version of the same contents.
    fn queue(&mut self, op: Value) {
        let kind = field(&op, "op");
        if matches!(kind, "upsert" | "set_canvas" | "sync" | "set_open" | "reload_assets") {
            let same = |old: &Value| {
                field(old, "op") == kind
                    && field(old, "id") == field(&op, "id")
                    && field(old, "canvas") == field(&op, "canvas")
            };
            if let Some(index) = self.outbox.iter().position(same) {
                if kind == "upsert" {
                    // Later operations on the panel need it to exist, so it keeps its place.
                    self.outbox[index] = op;
                    return;
                }
                self.outbox.remove(index);
            }
        }
        self.outbox.push(op);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(ui: &mut UiPlayers, uuid: &str) -> Vec<String> {
        ui.take_outbox(uuid).iter().map(|op| format!("{} {}", field(op, "op"), field(op, "id")).trim().to_owned()).collect()
    }

    fn panel(id: &str, open: bool) -> Value {
        json!({ "op": "upsert", "id": id, "open": open })
    }

    #[test]
    fn players_see_shared_panels_and_only_their_own() {
        let mut ui = UiPlayers::default();
        ui.emit(panel("map", false), None);
        ui.join("1", "Ann");
        ui.join("2", "Bo");
        assert_eq!(kinds(&mut ui, "1"), ["clear", "upsert map"]);
        ui.take_outbox("2");

        ui.emit(json!({ "op": "set_open", "id": "map", "open": true }), Some("1"));
        ui.emit(panel("secret", true), Some("2"));
        assert_eq!(kinds(&mut ui, "1"), ["set_open map", "sync map"]);
        assert_eq!(kinds(&mut ui, "2"), ["upsert secret"]);
        assert_eq!(ui.viewers("map"), [("1".to_owned(), "Ann".to_owned())]);
        assert!(ui.is_open("2", "secret") && !ui.is_open("1", "secret"));
        assert_eq!(ui.find("bo"), Some("2"));

        // New contents leave each player's open state alone.
        ui.emit(panel("map", true), None);
        assert_eq!(ui.take_outbox("1")[0]["open"], true);
        assert_eq!(ui.take_outbox("2")[0]["open"], false);

        // Someone joining later gets what is shared, as it is now.
        ui.emit(json!({ "op": "toggle", "id": "map" }), None);
        ui.join("3", "Cy");
        let ops = ui.take_outbox("3");
        assert_eq!((ops.len(), &ops[1]["open"]), (2, &json!(true)));
        ui.emit(json!({ "op": "remove", "id": "map" }), None);
        ui.join("4", "Di");
        assert_eq!(kinds(&mut ui, "4"), ["clear"]);
    }

    #[test]
    fn unsent_updates_do_not_pile_up() {
        let mut ui = UiPlayers::default();
        ui.join("1", "Ann");
        ui.take_outbox("1");
        let canvas = |n: i32| json!({ "op": "set_canvas", "id": "w", "canvas": "canvas", "draw": [n] });
        ui.emit(canvas(0), None);
        assert!(ui.waiting().is_empty(), "nothing is drawn on a panel the player doesn't have");
        ui.emit(panel("w", true), None);
        ui.emit(canvas(1), None);
        let unsent = ui.take_outbox("1");
        ui.emit(panel("w", true), None);
        ui.emit(canvas(2), None);
        ui.restore_outbox("1", unsent);
        let ops = ui.take_outbox("1");
        assert_eq!(ops.len(), 2, "{ops:?}");
        assert_eq!(ops[1]["draw"], json!([2]));
        ui.emit(canvas(3), None);
        ui.emit(json!({ "op": "remove", "id": "w" }), None);
        ui.emit(panel("w", true), None);
        assert_eq!(kinds(&mut ui, "1"), ["remove w", "upsert w"]);
    }
}
