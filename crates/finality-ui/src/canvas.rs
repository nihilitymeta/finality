//! The `canvas` element: a free-draw surface with pointer and keyboard events.
//!
//! The owner sends a list of [`DrawOp`]s, which is kept and repainted every frame,
//! so a script runs only when something changes. Coordinates are UI points from the
//! canvas's top-left corner.

use egui::{Align2, Color32, CornerRadius, Event, EventFilter, Key, Modifiers, PointerButton, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::assets::UiAssets;
use crate::panels::{PanelAction, lua_list};
use crate::style::{UiColor, font_id};

/// What a canvas may draw, counted in corners and characters: a full screen of small text many times over. The rest is
/// dropped with a warning.
const MAX_DRAWN: usize = 400_000;

/// About how many corners an operation is drawn with, and never none.
fn corners(op: &DrawOp) -> usize {
    match op {
        DrawOp::Circle { .. } => 128,
        DrawOp::Rect { rounding, .. } if *rounding > 0.0 => 64,
        DrawOp::Path { points, .. } => points.len().max(1),
        DrawOp::Text { text, .. } => text.len().max(1),
        DrawOp::Rect { .. } | DrawOp::Image { .. } | DrawOp::Clip { .. } | DrawOp::Unclip => 4,
    }
}

/// Drops the operations that go beyond [`MAX_DRAWN`].
pub(crate) fn limit(panel: &str, draw: &mut Vec<DrawOp>) {
    let mut drawn = 0;
    let fits = draw.iter().take_while(|op| {
        drawn += corners(op);
        drawn <= MAX_DRAWN
    });
    let fits = fits.count();
    if fits < draw.len() {
        log::warn!("[finality_ui] a canvas in {panel:?} draws too much; keeping {fits} of {} operations", draw.len());
        draw.truncate(fits);
    }
}
/// Bound on script coordinates, which keeps tessellation well-behaved.
const MAX_COORD: f32 = 100_000.0;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CanvasSpec {
    pub id: String,
    /// Fixed size. Left out, the canvas fills the space that remains in its window.
    #[serde(default)]
    pub width: Option<f32>,
    #[serde(default)]
    pub height: Option<f32>,
    /// Take keyboard focus when the window opens or the canvas is clicked.
    #[serde(default)]
    pub keyboard: bool,
    /// Receive Escape instead of letting it give up keyboard focus.
    #[serde(default)]
    pub capture_escape: bool,
    /// Report pointer movement when no button is held too.
    #[serde(default)]
    pub hover: bool,
    /// `[x, y, w, h]` areas that move the window when dragged. A negative `w` or `h`
    /// is measured back from the right or bottom edge.
    #[serde(default, deserialize_with = "lua_list")]
    pub drag_zones: Vec<[f32; 4]>,
    #[serde(default, deserialize_with = "lua_list")]
    pub draw: Vec<DrawOp>,
}

impl CanvasSpec {
    pub fn fills(&self) -> bool {
        self.width.is_none() || self.height.is_none()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DrawOp {
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        #[serde(default)]
        fill: Option<UiColor>,
        #[serde(default)]
        stroke: Option<UiColor>,
        #[serde(default)]
        width: Option<f32>,
        #[serde(default)]
        rounding: f32,
    },
    Circle {
        x: f32,
        y: f32,
        r: f32,
        #[serde(default)]
        fill: Option<UiColor>,
        #[serde(default)]
        stroke: Option<UiColor>,
        #[serde(default)]
        width: Option<f32>,
    },
    /// A line through `points`; `closed` with a `fill` draws a convex polygon.
    Path {
        points: Vec<[f32; 2]>,
        #[serde(default)]
        closed: bool,
        #[serde(default)]
        fill: Option<UiColor>,
        #[serde(default)]
        color: Option<UiColor>,
        #[serde(default)]
        width: Option<f32>,
    },
    Text {
        x: f32,
        y: f32,
        text: String,
        #[serde(default)]
        color: Option<UiColor>,
        #[serde(default)]
        size: Option<f32>,
        #[serde(default)]
        font: Option<String>,
        #[serde(default)]
        align: TextAlign,
        /// Puts each character in its own cell this wide, whatever the font.
        #[serde(default)]
        advance: Option<f32>,
        /// Wraps lines at this width.
        #[serde(default)]
        wrap: Option<f32>,
    },
    Image {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        image: String,
        #[serde(default)]
        tint: Option<UiColor>,
        /// `[x0, y0, x1, y1]` from 0 to 1.
        #[serde(default)]
        uv: Option<[f32; 4]>,
    },
    /// Limits what follows to a rectangle, until `unclip`.
    Clip {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
    Unclip,
}

#[derive(Default)]
pub struct CanvasState {
    draw: Option<Vec<DrawOp>>,
    reported_size: Option<Vec2>,
    pointer: Option<Pos2>,
    held: [bool; 3],
    moving_window: bool,
    focused_once: bool,
}

impl CanvasState {
    pub fn set_draw(&mut self, panel: &str, mut draw: Vec<DrawOp>) {
        limit(panel, &mut draw);
        self.draw = Some(draw);
    }

    fn drawing<'a>(&'a self, spec: &'a CanvasSpec) -> &'a [DrawOp] {
        self.draw.as_deref().unwrap_or(&spec.draw)
    }

    /// Reports the size again, for an owner that just (re)attached.
    pub fn resync(&mut self) {
        self.reported_size = None;
    }

    /// The window closed: forget held input, and take keyboard focus again when it reopens.
    pub fn window_closed(&mut self) {
        self.focused_once = false;
        self.moving_window = false;
        self.held = [false; 3];
        self.pointer = None;
    }
}

const BUTTONS: [(PointerButton, &str); 3] = [
    (PointerButton::Primary, "left"),
    (PointerButton::Secondary, "right"),
    (PointerButton::Middle, "middle"),
];

fn modifiers(m: Modifiers) -> Value {
    json!({ "shift": m.shift, "ctrl": m.ctrl || m.command, "alt": m.alt })
}

fn key_event(key: Key, pressed: bool, repeat: bool, m: Modifiers) -> Value {
    let mut value = modifiers(m);
    value["key"] = json!(key.name());
    value["pressed"] = json!(pressed);
    value["repeat"] = json!(repeat);
    value
}

/// Shows the canvas, pushes its events, and returns how far a drag zone moved the window.
pub fn show(
    ui: &mut Ui,
    panel_id: &str,
    spec: &CanvasSpec,
    state: &mut CanvasState,
    assets: &mut UiAssets,
    grip: Option<Rect>,
    out: &mut Vec<PanelAction>,
) -> Vec2 {
    let available = ui.available_size();
    let side = |fixed: Option<f32>, available: f32| {
        let size = fixed.unwrap_or(if available.is_finite() { available } else { 200.0 });
        size.clamp(1.0, 16_384.0)
    };
    let size = vec2(side(spec.width, available.x), side(spec.height, available.y));
    // Over the window's resize grip, the window gets the press.
    let over_grip = !state.moving_window
        && !state.held.contains(&true)
        && grip.is_some_and(|grip| ui.input(|i| i.pointer.latest_pos()).is_some_and(|p| grip.contains(p)));
    let sense = if over_grip { Sense::focusable_noninteractive() } else { Sense::click_and_drag() };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    if ui.is_sizing_pass() {
        return Vec2::ZERO;
    }

    let mut emit = |kind: &str, value: Value| {
        out.push(PanelAction {
            panel_id: panel_id.to_owned(),
            widget_id: spec.id.clone(),
            kind: format!("canvas_{kind}"),
            value: Some(value),
            command: None,
        });
    };

    if state.reported_size != Some(size) {
        state.reported_size = Some(size);
        emit("resize", json!({ "width": size.x, "height": size.y }));
    }

    // Pointer.
    let events = ui.input(|i| i.events.clone());
    let mods = ui.input(|i| i.modifiers);
    let point = |pos: Pos2, button: Option<&str>| {
        let mut value = modifiers(mods);
        value["x"] = json!(pos.x - rect.min.x);
        value["y"] = json!(pos.y - rect.min.y);
        if let Some(button) = button {
            value["button"] = json!(button);
        }
        value
    };
    let in_drag_zone = |pos: Pos2| {
        spec.drag_zones.iter().any(|&[x, y, w, h]| {
            let from_edge = |v: f32, side: f32| if v < 0.0 { side + v } else { v };
            Rect::from_min_max(
                rect.min + vec2(x, y),
                rect.min
                    + vec2(
                        if w < 0.0 { from_edge(w, size.x) } else { x + w },
                        if h < 0.0 { from_edge(h, size.y) } else { y + h },
                    ),
            )
            .contains(pos)
        })
    };
    // Another widget (a resize edge, a window on top) may own the press.
    let ours = response.is_pointer_button_down_on()
        || BUTTONS.iter().any(|(button, _)| response.clicked_by(*button));
    for event in &events {
        match event {
            Event::PointerButton { pos, button, pressed, .. } => {
                let Some(i) = BUTTONS.iter().position(|(b, _)| b == button) else {
                    continue;
                };
                let name = BUTTONS[i].1;
                if *pressed {
                    if !ours || !rect.contains(*pos) {
                        continue;
                    }
                    if spec.keyboard {
                        response.request_focus();
                    }
                    if i == 0 && in_drag_zone(*pos) {
                        state.moving_window = true;
                    } else {
                        state.held[i] = true;
                        emit("mouse_down", point(*pos, Some(name)));
                    }
                } else if i == 0 && state.moving_window {
                    state.moving_window = false;
                } else if std::mem::take(&mut state.held[i]) {
                    emit("mouse_up", point(*pos, Some(name)));
                    if response.clicked_by(*button) {
                        emit("click", point(*pos, Some(name)));
                    }
                }
            }
            Event::MouseWheel { unit, delta, .. } if response.contains_pointer() => {
                let lines = match unit {
                    egui::MouseWheelUnit::Line => 1.0,
                    egui::MouseWheelUnit::Point => 1.0 / 40.0,
                    egui::MouseWheelUnit::Page => 10.0,
                };
                emit("scroll", json!({ "dx": delta.x * lines, "dy": delta.y * lines }));
            }
            _ => {}
        }
    }
    let held = state.held.iter().any(|h| *h);
    let now = ui.input(|i| i.pointer.latest_pos());
    if now != state.pointer {
        if let Some(pos) = now
            && !state.moving_window
            && (held || (spec.hover && response.contains_pointer()))
        {
            let mut value = point(pos, None);
            value["dragging"] = json!(held);
            emit("mouse_move", value);
        }
        state.pointer = now;
    }
    let moved = if state.moving_window && ui.input(|i| i.pointer.primary_down()) {
        ui.input(|i| i.pointer.delta())
    } else {
        Vec2::ZERO
    };

    // Keyboard.
    if spec.keyboard {
        if !state.focused_once {
            state.focused_once = true;
            response.request_focus();
        }
        if response.has_focus() {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    response.id,
                    EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: spec.capture_escape,
                    },
                );
            });
            let held = ui.input(|i| i.modifiers);
            for event in &events {
                match event {
                    Event::Text(text) => emit("text", json!({ "text": text })),
                    Event::Paste(text) => emit("paste", json!({ "text": text })),
                    Event::Key { key, pressed, repeat, modifiers, .. } => {
                        emit("key", key_event(*key, *pressed, *repeat, *modifiers));
                    }
                    // The window layer turns Ctrl+C and Ctrl+X into these.
                    Event::Copy => emit("key", key_event(Key::C, true, false, held | Modifiers::CTRL)),
                    Event::Cut => emit("key", key_event(Key::X, true, false, held | Modifiers::CTRL)),
                    _ => {}
                }
            }
        }
    }

    paint(ui, rect, state.drawing(spec), assets);
    moved
}

fn stroke(color: Option<UiColor>, width: Option<f32>) -> Stroke {
    color.map_or(Stroke::NONE, |c| Stroke::new(width.unwrap_or(1.0).clamp(0.0, 1000.0), c.0))
}

fn paint(ui: &Ui, rect: Rect, draw: &[DrawOp], assets: &mut UiAssets) {
    let base = ui.painter_at(rect);
    let mut painter = base.clone();
    let coord = |v: f32| v.clamp(-MAX_COORD, MAX_COORD);
    let at = |x: f32, y: f32| pos2(rect.min.x + coord(x), rect.min.y + coord(y));
    let area = |x: f32, y: f32, w: f32, h: f32| {
        Rect::from_min_size(at(x, y), vec2(coord(w).max(0.0), coord(h).max(0.0)))
    };
    let fill = |c: &Option<UiColor>| c.map_or(Color32::TRANSPARENT, |c| c.0);
    for op in draw {
        match op {
            DrawOp::Rect { x, y, w, h, fill: f, stroke: s, width, rounding } => {
                painter.rect(
                    area(*x, *y, *w, *h),
                    CornerRadius::same(rounding.clamp(0.0, 255.0) as u8),
                    fill(f),
                    stroke(*s, *width),
                    StrokeKind::Inside,
                );
            }
            DrawOp::Circle { x, y, r, fill: f, stroke: s, width } => {
                painter.circle(at(*x, *y), coord(*r).max(0.0), fill(f), stroke(*s, *width));
            }
            DrawOp::Path { points, closed, fill: f, color, width } => {
                if points.len() < 2 {
                    continue;
                }
                let points: Vec<Pos2> = points.iter().map(|[x, y]| at(*x, *y)).collect();
                let line = stroke(*color, *width);
                painter.add(if *closed {
                    Shape::convex_polygon(points, fill(f), line)
                } else {
                    Shape::line(points, line)
                });
            }
            DrawOp::Text { x, y, text, color, size, font, align, advance, wrap } => {
                let font = font_id(ui.ctx(), assets, font.as_deref(), *size);
                let color = color.map_or_else(|| ui.visuals().text_color(), |c| c.0);
                if let Some(cell) = advance {
                    let count = text.chars().count() as f32;
                    let start = match align {
                        TextAlign::Left => 0.0,
                        TextAlign::Center => -count * cell / 2.0,
                        TextAlign::Right => -count * cell,
                    };
                    for (i, ch) in text.chars().enumerate() {
                        if !ch.is_whitespace() {
                            let pos = at(x + start + (i as f32 + 0.5) * cell, *y);
                            painter.text(pos, Align2::CENTER_TOP, ch, font.clone(), color);
                        }
                    }
                    continue;
                }
                let anchor = match align {
                    TextAlign::Left => Align2::LEFT_TOP,
                    TextAlign::Center => Align2::CENTER_TOP,
                    TextAlign::Right => Align2::RIGHT_TOP,
                };
                let wrap = wrap.map_or(f32::INFINITY, |w| w.max(1.0));
                let galley = painter.layout(text.clone(), font, color, wrap);
                let pos = anchor.anchor_size(at(*x, *y), galley.size()).min;
                painter.galley(pos, galley, color);
            }
            DrawOp::Image { x, y, w, h, image, tint, uv } => {
                if let Some(texture) = assets.image(ui.ctx(), image) {
                    let [x0, y0, x1, y1] = uv.unwrap_or([0.0, 0.0, 1.0, 1.0]);
                    painter.image(
                        texture.id(),
                        area(*x, *y, *w, *h),
                        Rect::from_min_max(pos2(x0, y0), pos2(x1, y1)),
                        tint.map_or(Color32::WHITE, |c| c.0),
                    );
                }
            }
            DrawOp::Clip { x, y, w, h } => painter = base.with_clip_rect(area(*x, *y, *w, *h)),
            DrawOp::Unclip => painter = base.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_replacement_clears_initial_canvas_drawing() {
        let spec: CanvasSpec = serde_json::from_value(json!({
            "id": "screen",
            "draw": [{ "op": "circle", "x": 1, "y": 2, "r": 3 }]
        })).unwrap();
        let mut state = CanvasState::default();
        assert_eq!(state.drawing(&spec).len(), 1);

        state.set_draw("computer", vec![]);
        assert!(state.drawing(&spec).is_empty());

        state.set_draw("computer", spec.draw.clone());
        assert_eq!(state.drawing(&spec).len(), 1);
        state.set_draw("computer", vec![]);
        assert!(state.drawing(&spec).is_empty());
    }
}
