//! Carries `horizon.ui` and `horizon.panel` between the server's scripts and each player's
//! client, on one optional payload channel: compressed `PanelOp` lists down, `PanelAction`
//! lists up. Peers without Finality simply have no windows.

use crate::runtime::LuauRuntime;
use mod_api::{
    ClientHost, IPayloadContext, IPayloadHandler, PayloadBytes, PayloadHandleError, PayloadId,
    PayloadSendError, PlayerRef, Registrar, ServerHost,
};
use serde_json::Value;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

/// Largest compressed message to a client; well inside a packet frame.
const MAX_OPS_BYTES: usize = 1 << 20;
/// Largest message a client unpacks. Text packs a thousandfold, so this bounds what a server can make a client hold.
const MAX_OPS_JSON: u64 = 8 << 20;
/// Largest message from a client; a client sends more in several.
const MAX_ACTIONS_BYTES: usize = 64 << 10;
/// UI events a client keeps while it can't send.
const MAX_WAITING_ACTIONS: usize = 4096;

fn channel() -> PayloadId {
    PayloadId("finality_lua:ui".into())
}

pub(crate) fn register(r: &mut dyn Registrar) {
    r.payload_handlers()
        .registrar("1")
        .optional()
        .play_bidirectional(channel(), Arc::new(FromClient), Some(Arc::new(FromServer)));
}

/// Packs `ops` into one message, or None if a client would not take it.
fn pack(ops: &[Value]) -> Option<Vec<u8>> {
    let mut out = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
    serde_json::to_writer(&mut out, ops).ok()?;
    out.flush().ok()?;
    let fits = out.total_in() <= MAX_OPS_JSON;
    out.finish().ok().filter(|bytes| fits && bytes.len() <= MAX_OPS_BYTES)
}

fn unpack(bytes: &[u8]) -> Result<Vec<Value>, String> {
    let mut json = Vec::new();
    let mut input = flate2::read::DeflateDecoder::new(bytes).take(MAX_OPS_JSON + 1);
    input.read_to_end(&mut json).map_err(|e| e.to_string())?;
    if json.len() as u64 > MAX_OPS_JSON {
        return Err("too large".to_owned());
    }
    serde_json::from_slice(&json).map_err(|e| e.to_string())
}

/// Packs `ops` into messages that each fit a packet. An operation too large on its own is left
/// out with a warning.
fn messages(ops: &[Value]) -> Vec<Vec<u8>> {
    match pack(ops) {
        Some(bytes) => vec![bytes],
        _ if ops.len() > 1 => {
            let (a, b) = ops.split_at(ops.len() / 2);
            let mut out = messages(a);
            out.extend(messages(b));
            out
        }
        _ => {
            let id = ops.first().and_then(|op| op.get("id")).and_then(Value::as_str).unwrap_or("?");
            log::warn!("[finality_lua] contents of window {id} are too large to send");
            Vec::new()
        }
    }
}

/// Server: sends every player what is waiting for them.
pub(crate) fn flush(host: &mut dyn ServerHost, rt: &Mutex<LuauRuntime>) {
    let waiting: Vec<(String, Vec<Value>)> = {
        let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
        let mut b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
        let uuids = b.ui.waiting();
        uuids.into_iter().map(|uuid| (uuid.clone(), b.ui.take_outbox(&uuid))).collect()
    };
    if waiting.is_empty() {
        return;
    }
    let players = host.players().server_players();
    for (uuid, ops) in waiting {
        let player = players.iter().copied().find(|player| {
            player.entity().known_uuid(host).map(crate::world_api::format_uuid).as_deref() == Some(uuid.as_str())
        });
        let mut later = player.is_none();
        for bytes in messages(&ops) {
            let Some(player) = player else { break };
            match player.send_payload(host, &channel(), PayloadBytes(bytes)) {
                Ok(_) => {}
                // Sending all of it again later is harmless: each operation sets a state.
                Err(PayloadSendError::Backpressure | PayloadSendError::NotNegotiated) => {
                    later = true;
                    break;
                }
                Err(PayloadSendError::UnsupportedPeer(_) | PayloadSendError::Disconnected | PayloadSendError::StaleEpoch) => break,
                Err(err) => {
                    log::warn!("[finality_lua] could not send UI to a player: {err:?}");
                    break;
                }
            }
        }
        if later {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            rt.bridge().lock().unwrap_or_else(|e| e.into_inner()).ui.restore_outbox(&uuid, ops);
        }
    }
}

/// Server: UI events from one player.
struct FromClient;

impl IPayloadHandler for FromClient {
    fn handle(&self, payload: PayloadBytes, cx: &mut dyn IPayloadContext) -> Result<(), PayloadHandleError> {
        // Anything can come from a client: what doesn't fit is ignored, not an error.
        if payload.0.len() > MAX_ACTIONS_BYTES {
            return Ok(());
        }
        let (Ok(player), Ok(rt)) = (cx.player(), crate::runtime()) else {
            return Ok(());
        };
        let Ok(host) = cx.server_host() else {
            return Ok(());
        };
        let uuid = player.entity().known_uuid(host).map(crate::world_api::format_uuid).unwrap_or_default();
        let full = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let full = rt.bridge().lock().unwrap_or_else(|e| e.into_inner()).ui.events_full(&uuid);
            full
        };
        // Before reading it: a client that floods the server gets no work out of it.
        if full {
            return Ok(());
        }
        let Ok(actions) = serde_json::from_slice::<Vec<Value>>(&payload.0) else {
            return Ok(());
        };
        {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            rt.bridge().lock().unwrap_or_else(|e| e.into_inner()).ui.push_events(&uuid, actions);
        }
        run_events(host, &rt, &[player]);
        Ok(())
    }
}

/// Server: runs the waiting UI events of these players, each for as long as their time in this tick lasts.
fn run_events(host: &mut dyn ServerHost, rt: &Mutex<LuauRuntime>, players: &[PlayerRef]) {
    let game_actions = {
        let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
        for player in players {
            let snapshot = crate::world_api::snapshot_player(host, *player);
            rt.with_world(host, player.level(host), || rt.run_player_events(&snapshot));
        }
        let actions = rt.bridge().lock().unwrap_or_else(|e| e.into_inner()).scheduler.take_actions();
        actions
    };
    crate::flush_actions(host, game_actions);
    flush(host, rt);
}

/// Server: a new tick has begun; runs the UI events the last one had no time for.
pub(crate) fn next_tick(host: &mut dyn ServerHost, rt: &Mutex<LuauRuntime>) {
    let waiting = {
        let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
        let waiting = rt.bridge().lock().unwrap_or_else(|e| e.into_inner()).ui.next_tick();
        waiting
    };
    if waiting.is_empty() {
        return;
    }
    let mut players = host.players().server_players();
    players.retain(|player| {
        let uuid = player.entity().known_uuid(host).map(crate::world_api::format_uuid);
        uuid.is_some_and(|uuid| waiting.contains(&uuid))
    });
    run_events(host, rt, &players);
}

/// Client: UI operations from the server.
struct FromServer;

impl IPayloadHandler for FromServer {
    fn handle(&self, payload: PayloadBytes, _: &mut dyn IPayloadContext) -> Result<(), PayloadHandleError> {
        match unpack(&payload.0) {
            Ok(ops) => ops.into_iter().for_each(show),
            Err(err) => log::warn!("[finality_lua] unreadable UI from the server: {err}"),
        }
        Ok(())
    }
}

fn show(op: Value) {
    if op.get("op").and_then(Value::as_str) == Some("inspect_entity") {
        let id = op.get("id").and_then(Value::as_u64).and_then(|id| u32::try_from(id).ok());
        let label = op.get("label").and_then(Value::as_str).unwrap_or("entity");
        if let (Some(id), Some(cb)) = (id, crate::INSPECT_ENTITY_CB.get()) {
            cb(id, label.to_owned());
        }
    } else if let Some(cb) = crate::PANEL_OP_CB.get() {
        cb(op.to_string());
    }
}

/// UI events waiting for the client's next tick, oldest first.
static ACTIONS: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

/// Client: queues a JSON `PanelAction` for the server.
pub(crate) fn queue_action(json: &str) {
    let mut queue = ACTIONS.lock().unwrap_or_else(|e| e.into_inner());
    if queue.len() >= MAX_WAITING_ACTIONS {
        queue.pop_front();
    }
    queue.push_back(json.to_owned());
}

/// Client: sends the queued UI events.
pub(crate) fn send_actions(host: &mut dyn ClientHost) {
    let mut queue = std::mem::take(&mut *ACTIONS.lock().unwrap_or_else(|e| e.into_inner()));
    if queue.is_empty() || !host.has_channel(&channel()) {
        return;
    }
    while !queue.is_empty() {
        let body = next_message(&mut queue);
        if let Err(err) = host.send_payload_to_server(&channel(), PayloadBytes(body)) {
            log::warn!("[finality_lua] UI events were not sent: {err:?}");
            return;
        }
    }
}

/// Takes as many events as fit one message, dropping any that is too large by itself.
fn next_message(queue: &mut VecDeque<String>) -> Vec<u8> {
    let mut body = String::from("[");
    while let Some(action) = queue.front() {
        if action.len() + 2 > MAX_ACTIONS_BYTES {
            queue.pop_front();
            continue;
        }
        if body.len() + action.len() + 2 > MAX_ACTIONS_BYTES {
            break;
        }
        if body.len() > 1 {
            body.push(',');
        }
        body.push_str(action);
        queue.pop_front();
    }
    body.push(']');
    body.into_bytes()
}

/// Client: the connection ended, and its windows with it.
pub(crate) fn disconnected() {
    ACTIONS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    show(serde_json::json!({ "op": "clear" }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn flate2_of(text: &str) -> Vec<u8> {
        let mut out = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        serde_json::to_writer(&mut out, text).unwrap();
        out.finish().unwrap()
    }

    #[test]
    fn operations_survive_the_trip_in_messages_that_fit() {
        let ops: Vec<Value> = (0..6u64)
            .map(|n| {
                // Barely compressible text, so that several messages are needed.
                let mut seed = n + 1;
                let noise: String = (0..600_000)
                    .map(|_| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                        char::from(b'0' + (seed >> 58) as u8)
                    })
                    .collect();
                json!({ "op": "set_canvas", "id": n.to_string(), "draw": [{ "op": "text", "text": noise }] })
            })
            .collect();
        let sent = messages(&ops);
        assert!(sent.len() > 1 && sent.iter().all(|m| m.len() <= MAX_OPS_BYTES), "{}", sent.len());
        let received: Vec<Value> = sent.iter().flat_map(|m| unpack(m).unwrap()).collect();
        assert_eq!(received, ops);
        assert!(unpack(b"not deflate").is_err());
        // Well packed text is split by what it unpacks to.
        let ops: Vec<Value> = (0..5).map(|n| json!({ "id": n.to_string(), "text": "a".repeat(3 << 20) })).collect();
        let sent = messages(&ops);
        assert!(sent.len() > 1 && sent[0].len() < 100_000);
        assert_eq!(sent.iter().flat_map(|m| unpack(m).unwrap()).collect::<Vec<Value>>(), ops);
        let huge = flate2_of(&"a".repeat(9 << 20));
        assert!(huge.len() < 100_000 && unpack(&huge).unwrap_err() == "too large");
    }

    #[test]
    fn events_are_split_into_messages_the_server_accepts() {
        let event = |n: usize| json!({ "n": n, "value": "x".repeat(20_000) }).to_string();
        let mut queue: VecDeque<String> = (0..5).map(event).collect();
        queue.insert(1, "x".repeat(MAX_ACTIONS_BYTES));
        let mut seen = Vec::new();
        while !queue.is_empty() {
            let body = next_message(&mut queue);
            assert!(body.len() <= MAX_ACTIONS_BYTES);
            seen.extend(serde_json::from_slice::<Vec<Value>>(&body).unwrap().iter().map(|a| a["n"].as_u64().unwrap()));
        }
        assert_eq!(seen, [0, 1, 2, 3, 4]);
    }
}
