//! Declared windows driven by synthetic input, without a GPU or an OS window.

use egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, pos2, vec2};
use finality_ui::{PanelAction, PanelManager, PanelOp};
use serde_json::{Value, json};

struct Ui {
    ctx: egui::Context,
    panels: PanelManager,
    time: f64,
}

impl Ui {
    fn new(spec: Value) -> Self {
        let mut ui = Self { ctx: egui::Context::default(), panels: PanelManager::default(), time: 0.0 };
        ui.op(spec);
        ui
    }

    fn op(&mut self, op: Value) {
        self.panels.apply_op(serde_json::from_value::<PanelOp>(op).unwrap());
    }

    fn frame(&mut self, events: Vec<Event>) -> Vec<PanelAction> {
        self.time += 0.1;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0))),
            time: Some(self.time),
            focused: true,
            events,
            ..Default::default()
        };
        // As `FinalityUi::render`: only the last pass of a frame counts.
        let mut actions = Vec::new();
        let mut output = self.ctx.clone().run_ui(input, |ui| {
            actions.clear();
            self.panels.render_all(ui.ctx(), &mut actions);
        });
        output.textures_delta.clear();
        actions
    }

    fn settle(&mut self) -> Vec<PanelAction> {
        (0..4).flat_map(|_| self.frame(vec![])).collect()
    }

    fn button(&mut self, at: Pos2, pressed: bool) -> Vec<PanelAction> {
        self.frame(vec![
            Event::PointerMoved(at),
            Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
        ])
    }
}

fn window(extra: Value) -> Value {
    let mut spec = json!({
        "op": "upsert", "id": "w", "title": "W", "window_events": true, "titlebar": false,
        "default_pos": [100, 100], "default_size": [300, 200], "min_size": [100, 80],
        "style": { "padding": 0, "stroke_width": 0 },
        "elements": [{ "type": "canvas", "id": "c", "keyboard": true, "drag_zones": [[0, 0, -40, 20]] }],
    });
    for (key, value) in extra.as_object().unwrap() {
        spec[key] = value.clone();
    }
    spec
}

fn last<'a>(actions: &'a [PanelAction], kind: &str) -> &'a Value {
    let action = actions.iter().rev().find(|a| a.kind == kind);
    action.unwrap_or_else(|| panic!("no {kind} in {actions:?}")).value.as_ref().unwrap()
}

fn kinds(actions: &[PanelAction]) -> Vec<&str> {
    actions.iter().map(|a| a.kind.as_str()).collect()
}

fn near(v: &Value, want: f64) -> bool {
    (v.as_f64().unwrap() - want).abs() <= 8.0
}

#[test]
fn a_canvas_fills_its_window_and_follows_every_resize() {
    let mut ui = Ui::new(window(json!({})));
    let first = ui.settle();
    assert_eq!(last(&first, "canvas_resize"), &json!({ "width": 300.0, "height": 200.0 }));
    assert!(ui.settle().is_empty(), "nothing is reported while nothing changes");

    // The player drags the bottom-right corner out, then back in.
    for (from, to, size) in [
        (pos2(400.0, 300.0), pos2(480.0, 360.0), (380.0, 260.0)),
        (pos2(480.0, 360.0), pos2(300.0, 220.0), (200.0, 120.0)),
        // Inside the window, on the grip egui draws over the canvas.
        (pos2(292.0, 212.0), pos2(392.0, 312.0), (300.0, 220.0)),
    ] {
        ui.frame(vec![Event::PointerMoved(from)]);
        let mut seen = ui.button(from, true);
        seen.extend(ui.frame(vec![Event::PointerMoved(to)]));
        seen.extend(ui.button(to, false));
        seen.extend(ui.settle());
        assert!(!kinds(&seen).contains(&"canvas_mouse_down"), "the edge belongs to the window");
        let got = last(&seen, "canvas_resize");
        assert!(near(&got["width"], size.0) && near(&got["height"], size.1), "{got} for {size:?}");
    }
}

#[test]
fn scripts_move_resize_and_minimize_windows() {
    let mut ui = Ui::new(window(json!({ "titlebar": true })));
    ui.settle();
    ui.op(json!({ "op": "set_rect", "id": "w", "pos": [40, 50], "size": [420, 330] }));
    let seen = ui.settle();
    assert_eq!(last(&seen, "window_move"), &json!({ "x": 40.0, "y": 50.0 }));
    assert_eq!(last(&seen, "window_resize"), &json!({ "width": 420.0, "height": 330.0 }));

    ui.op(json!({ "op": "set_rect", "id": "w", "size": [10, 10] }));
    let seen = ui.settle();
    assert_eq!(last(&seen, "window_resize"), &json!({ "width": 100.0, "height": 80.0 }), "min_size holds");
    ui.op(json!({ "op": "set_rect", "id": "w", "size": [420, 330] }));
    ui.settle();

    ui.op(json!({ "op": "set_minimized", "id": "w", "minimized": true }));
    let seen: Vec<_> = (0..5).flat_map(|_| ui.settle()).collect();
    assert!(kinds(&seen).contains(&"window_minimize"));
    assert!(!kinds(&seen).contains(&"window_resize"), "{seen:?}");
    ui.op(json!({ "op": "set_minimized", "id": "w", "minimized": false }));
    let seen: Vec<_> = (0..5).flat_map(|_| ui.settle()).collect();
    assert!(kinds(&seen).contains(&"window_restore"));
    ui.op(json!({ "op": "sync", "id": "w" }));
    assert_eq!(last(&ui.settle(), "window_resize"), &json!({ "width": 420.0, "height": 330.0 }));
}

#[test]
fn drag_zones_move_the_window_and_the_rest_is_the_scripts() {
    let mut ui = Ui::new(window(json!({})));
    ui.settle();
    ui.button(pos2(150.0, 110.0), true);
    let mut seen = ui.frame(vec![Event::PointerMoved(pos2(200.0, 150.0))]);
    seen.extend(ui.frame(vec![Event::PointerMoved(pos2(230.0, 180.0))]));
    seen.extend(ui.button(pos2(230.0, 180.0), false));
    seen.extend(ui.settle());
    assert_eq!(last(&seen, "window_move"), &json!({ "x": 180.0, "y": 170.0 }), "it follows the pointer exactly");
    assert!(!kinds(&seen).contains(&"canvas_click"));

    // Past the zone's right edge: a button the script drew in its own title bar.
    let mut ui = Ui::new(window(json!({})));
    ui.settle();
    let mut seen = ui.button(pos2(380.0, 110.0), true);
    seen.extend(ui.button(pos2(380.0, 110.0), false));
    let click = last(&seen, "canvas_click");
    assert_eq!((&click["x"], &click["y"], &click["button"]), (&json!(280.0), &json!(10.0), &json!("left")));

    ui.button(pos2(300.0, 200.0), true);
    let mut seen = ui.frame(vec![Event::PointerMoved(pos2(340.0, 210.0))]);
    assert_eq!(last(&seen, "canvas_mouse_move")["dragging"], true);
    seen.extend(ui.settle());
    assert!(!kinds(&seen).contains(&"window_move"), "dragging in the canvas leaves the window alone");
}

#[test]
fn a_keyboard_canvas_hears_typing_as_soon_as_it_opens() {
    let mut ui = Ui::new(window(json!({})));
    ui.settle();
    let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
    let seen = ui.frame(vec![Event::Text("a".into()), key(Key::Tab), key(Key::ArrowLeft), Event::Copy]);
    let keys: Vec<_> = seen
        .iter()
        .filter(|a| a.kind == "canvas_key")
        .map(|a| a.value.as_ref().unwrap()["key"].clone())
        .collect();
    assert_eq!(last(&seen, "canvas_text"), &json!({ "text": "a" }));
    assert_eq!(keys, ["Tab", "Left", "C"]);
    assert!(ui.ctx.egui_wants_keyboard_input(), "the game must not get these keys too");

    ui.frame(vec![key(Key::Escape)]);
    ui.settle();
    assert!(!ui.ctx.egui_wants_keyboard_input(), "Escape hands the keyboard back");
    ui.op(json!({ "op": "set_open", "id": "w", "open": false }));
    ui.settle();
    ui.op(json!({ "op": "set_open", "id": "w", "open": true }));
    ui.settle();
    assert!(ui.ctx.egui_wants_keyboard_input(), "reopening takes the keyboard again");
}

#[test]
fn a_style_stays_on_its_own_window() {
    let mut ui = Ui::new(window(json!({ "style": { "fill": "#123456", "font": "missing:font", "rounding": 900 } })));
    ui.op(json!({ "op": "upsert", "id": "plain", "title": "P", "elements": {} }));
    let before = ui.ctx.global_style().visuals.window_fill;
    ui.settle();
    assert_eq!(ui.ctx.global_style().visuals.window_fill, before);
}

#[test]
fn every_draw_operation_survives_odd_values() {
    let mut ui = Ui::new(window(json!({})));
    let huge = 1e30;
    ui.op(json!({ "op": "set_canvas", "id": "w", "canvas": "c", "draw": [
        { "op": "rect", "x": -huge, "y": 0, "w": huge, "h": -5, "fill": "#ff000080", "rounding": 1e9 },
        { "op": "rect", "x": 1, "y": 1, "w": 5, "h": 5, "fill": [300, -4, 0.5], "stroke": [1, 2, 3, 4], "width": huge },
        { "op": "circle", "x": 5, "y": huge, "r": -3, "fill": "#abc" },
        { "op": "path", "points": [[0, 0], [huge, huge]], "color": "#fff" },
        { "op": "path", "points": [[0, 0]], "closed": true, "fill": "#fff" },
        { "op": "clip", "x": 0, "y": 0, "w": -1, "h": 4 },
        { "op": "text", "x": 0, "y": 0, "text": "\u{0}a\n\u{1F600}", "size": huge, "wrap": -1 },
        { "op": "unclip" },
        { "op": "text", "x": 0, "y": 0, "text": "cells", "advance": 8, "align": "right", "font": "no such font" },
        { "op": "image", "x": 0, "y": 0, "w": 9, "h": 9, "image": "missing:image" },
    ] }));
    ui.settle();
    ui.op(json!({ "op": "set_canvas", "id": "w", "canvas": "c", "draw": {} }));
    ui.settle();

    let bad = json!({ "op": "set_canvas", "id": "w", "canvas": "c", "draw": [
        { "op": "circle", "x": 0, "y": 0, "r": 1, "fill": "red" },
    ] });
    let err = serde_json::from_value::<PanelOp>(bad).unwrap_err().to_string();
    assert!(err.contains("red") && err.contains("#rrggbb"), "{err}");
}
