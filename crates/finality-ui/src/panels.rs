//! Generic, mod-agnostic declarative `egui` panel schema and renderer.
//!
//! Any Rust system or headless scripting runtime (e.g. `finality-lua` via JSON)
//! can declare/update floating windows or docked overlays built from reusable
//! widgets (`StatGrid`, `ProgressBar`, `Table`, `Slider`, `ButtonGrid`, etc.)
//! without hardcoding mod-specific concepts inside `finality-ui`.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};

use egui::{Color32, RichText, Ui, Vec2};
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};

use crate::assets::UiAssets;
use crate::canvas::{self, CanvasSpec, CanvasState, DrawOp};
use crate::style::{PanelStyle, UiColor};

/// Accepts `{}` for an empty list: an empty Luau table looks the same either way.
pub(crate) fn lua_list<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    use serde::de::Error as _;
    match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Object(map) if map.is_empty() => Ok(Vec::new()),
        value => serde_json::from_value(value).map_err(D::Error::custom),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PanelButton {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub color: Option<UiColor>,
    #[serde(default)]
    pub tooltip: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StatItem {
    pub label: String,
    pub value: String,
    #[serde(default)]
    pub color: Option<UiColor>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TableRow {
    pub id: String,
    pub cells: Vec<String>,
    #[serde(default)]
    pub actions: Vec<PanelButton>,
    #[serde(default)]
    pub highlight: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PanelElement {
    Heading {
        text: String,
    },
    Text {
        text: String,
        #[serde(default)]
        color: Option<UiColor>,
        #[serde(default)]
        monospace: bool,
        #[serde(default)]
        small: bool,
    },
    Separator,
    ProgressBar {
        label: String,
        value: f32,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        color: Option<UiColor>,
    },
    StatGrid {
        items: Vec<StatItem>,
        #[serde(default = "default_cols_2")]
        columns: usize,
    },
    Button {
        id: String,
        label: String,
        #[serde(default)]
        command: Option<String>,
        #[serde(default)]
        color: Option<UiColor>,
        #[serde(default)]
        tooltip: Option<String>,
    },
    ButtonGrid {
        #[serde(default = "default_cols_2")]
        columns: usize,
        buttons: Vec<PanelButton>,
    },
    Checkbox {
        id: String,
        label: String,
        value: bool,
        #[serde(default)]
        command_on: Option<String>,
        #[serde(default)]
        command_off: Option<String>,
    },
    Slider {
        id: String,
        label: String,
        value: f64,
        min: f64,
        max: f64,
        #[serde(default)]
        step: Option<f64>,
        #[serde(default)]
        command_template: Option<String>,
    },
    NumberInput {
        id: String,
        label: String,
        value: f64,
        #[serde(default = "default_step")]
        step: f64,
        #[serde(default)]
        min: Option<f64>,
        #[serde(default)]
        max: Option<f64>,
    },
    TextInput {
        id: String,
        label: String,
        value: String,
        #[serde(default)]
        hint: Option<String>,
        #[serde(default)]
        submit_label: Option<String>,
        #[serde(default)]
        command_template: Option<String>,
    },
    /// A free-draw surface; see [`crate::canvas`].
    Canvas(CanvasSpec),
    Image {
        image: String,
        width: f32,
        height: f32,
        #[serde(default)]
        tint: Option<UiColor>,
    },
    Row {
        children: Vec<PanelElement>,
    },
    Section {
        title: String,
        #[serde(default = "default_true")]
        default_open: bool,
        children: Vec<PanelElement>,
    },
    Table {
        id: String,
        columns: Vec<String>,
        rows: Vec<TableRow>,
        #[serde(default)]
        filterable: bool,
        #[serde(default)]
        empty_text: Option<String>,
    },
}

fn default_cols_2() -> usize {
    2
}
fn default_step() -> f64 {
    0.1
}
fn default_true() -> bool {
    true
}

/// Declarative definition for one floating window or docked overlay panel.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PanelSpec {
    pub id: String,
    pub title: String,
    #[serde(default = "default_true")]
    pub open: bool,
    #[serde(default)]
    pub docked: Option<DockCorner>,
    #[serde(default = "default_true")]
    pub closable: bool,
    #[serde(default)]
    pub default_pos: Option<[f32; 2]>,
    #[serde(default)]
    pub default_size: Option<[f32; 2]>,
    #[serde(default)]
    pub min_size: Option<[f32; 2]>,
    #[serde(default)]
    pub max_size: Option<[f32; 2]>,
    #[serde(default = "default_true")]
    pub resizable: bool,
    #[serde(default = "default_true")]
    pub movable: bool,
    /// `false` removes the title bar with its close and collapse buttons.
    #[serde(default = "default_true")]
    pub titlebar: bool,
    /// Scroll contents that don't fit. Defaults to on, except with a canvas that fills the window.
    #[serde(default)]
    pub scroll: Option<bool>,
    #[serde(default)]
    pub style: Option<PanelStyle>,
    /// Also report moves, resizes and minimising as `window_*` actions.
    #[serde(default)]
    pub window_events: bool,
    #[serde(default, deserialize_with = "lua_list")]
    pub elements: Vec<PanelElement>,
}

impl PanelSpec {
    fn scrolls(&self) -> bool {
        self.scroll.unwrap_or_else(|| {
            !self
                .elements
                .iter()
                .any(|el| matches!(el, PanelElement::Canvas(c) if c.fills()))
        })
    }
}

/// Operations queued from mods/commands to manage declared panels.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PanelOp {
    Upsert(PanelSpec),
    SetOpen { id: String, open: bool },
    Toggle { id: String },
    Remove { id: String },
    /// Moves and/or resizes a floating window.
    SetRect {
        id: String,
        #[serde(default)]
        pos: Option<[f32; 2]>,
        #[serde(default)]
        size: Option<[f32; 2]>,
    },
    /// Brings a floating window to the front.
    Focus { id: String },
    /// Collapses a window to its title bar, or restores it.
    SetMinimized { id: String, minimized: bool },
    /// Replaces what a canvas shows.
    SetCanvas {
        id: String,
        canvas: String,
        #[serde(deserialize_with = "lua_list")]
        draw: Vec<DrawOp>,
    },
    /// Asks for every canvas size and window position in a panel to be reported again.
    Sync { id: String },
    /// Reads mod fonts and images again on next use.
    ReloadAssets,
    /// Removes every panel, for a new or ended connection.
    Clear,
}

/// User interaction emitted when a widget inside a declared panel is used.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PanelAction {
    pub panel_id: String,
    pub widget_id: String,
    pub kind: String,
    #[serde(default)]
    pub value: Option<serde_json::Value>,
    #[serde(default)]
    pub command: Option<String>,
}

static PENDING_PANEL_OPS: OnceLock<Mutex<Vec<PanelOp>>> = OnceLock::new();

fn op_queue() -> &'static Mutex<Vec<PanelOp>> {
    PENDING_PANEL_OPS.get_or_init(|| Mutex::new(Vec::new()))
}

pub fn push_panel_op(op: PanelOp) {
    op_queue()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(op);
}

pub fn take_panel_ops() -> Vec<PanelOp> {
    let mut q = op_queue().lock().unwrap_or_else(|e| e.into_inner());
    std::mem::take(&mut *q)
}

/// What the player has in a widget, on top of the value its owner declared.
struct Edited<T> {
    declared: T,
    value: T,
    /// The player is dragging or typing in it.
    busy: bool,
}

/// The widget's state, with a value its owner declared anew taking over. While the player is at it theirs stays: what
/// arrives then answers something they did a moment ago.
fn edited<'a, T: Clone + PartialEq>(widgets: &'a mut HashMap<String, Edited<T>>, id: &str, declared: &T) -> &'a mut Edited<T> {
    let fresh = || Edited { declared: declared.clone(), value: declared.clone(), busy: false };
    let widget = widgets.entry(id.to_owned()).or_insert_with(fresh);
    if widget.declared != *declared {
        widget.declared = declared.clone();
        if !widget.busy {
            widget.value = declared.clone();
        }
    }
    widget
}

#[derive(Default)]
struct PanelLocalState {
    table_filters: HashMap<String, String>,
    slider_values: HashMap<String, Edited<f64>>,
    number_values: HashMap<String, Edited<f64>>,
    text_values: HashMap<String, Edited<String>>,
    checkbox_values: HashMap<String, Edited<bool>>,
    canvases: HashMap<String, CanvasState>,
    window: WindowState,
}

/// Requested changes to a floating window, and what was last reported about it.
#[derive(Default)]
struct WindowState {
    set_pos: Option<[f32; 2]>,
    set_size: Option<[f32; 2]>,
    raise: bool,
    set_minimized: Option<bool>,
    reported: Option<egui::Rect>,
    reported_minimized: bool,
}

/// What rendering elements needs besides the panel's own widget state.
struct RenderEnv<'a> {
    assets: &'a mut UiAssets,
    /// How far canvas drag zones moved the window this pass.
    moved: Vec2,
    /// The window's resize grip, which stays above a canvas.
    grip: Option<egui::Rect>,
}

/// Panels a server may show a player at once, open or not.
const MAX_PANELS: usize = 64;
/// Elements of a panel, however they are nested.
const MAX_ELEMENTS: usize = 4096;

/// Cuts off what a panel has beyond `left` elements, and what is too much to draw in its canvases.
fn limit_elements(panel: &str, elements: &mut Vec<PanelElement>, left: &mut usize) {
    if elements.len() > *left {
        log::warn!("[finality_ui] panel {panel:?} has more than {MAX_ELEMENTS} elements; the rest is left out");
        elements.truncate(*left);
    }
    *left -= elements.len();
    for element in elements {
        match element {
            PanelElement::Canvas(canvas) => canvas::limit(panel, &mut canvas.draw),
            PanelElement::Row { children } | PanelElement::Section { children, .. } => {
                limit_elements(panel, children, left);
            }
            _ => {}
        }
    }
}

#[derive(Default)]
pub struct PanelManager {
    pub panels: BTreeMap<String, PanelSpec>,
    state: HashMap<String, PanelLocalState>,
    assets: UiAssets,
}

impl PanelManager {
    pub fn apply_op(&mut self, op: PanelOp) {
        match op {
            PanelOp::Upsert(mut spec) => {
                let id = spec.id.clone();
                if self.panels.len() >= MAX_PANELS && !self.panels.contains_key(&id) {
                    log::warn!("[finality_ui] more than {MAX_PANELS} panels; {id:?} is left out");
                    return;
                }
                limit_elements(&id, &mut spec.elements, &mut MAX_ELEMENTS.clone());
                // Keep user-edited open state if an existing panel gets a live data refresh
                // unless the caller explicitly opens/closes via SetOpen/Toggle.
                let preserved_open = self.panels.get(&id).map(|old| old.open);
                let mut next = spec;
                if let Some(was_open) = preserved_open {
                    next.open = was_open;
                }
                self.panels.insert(id, next);
            }
            PanelOp::SetOpen { id, open } => {
                if let Some(p) = self.panels.get_mut(&id) {
                    p.open = open;
                }
            }
            PanelOp::Toggle { id } => {
                if let Some(p) = self.panels.get_mut(&id) {
                    p.open = !p.open;
                }
            }
            PanelOp::Remove { id } => {
                self.panels.remove(&id);
                self.state.remove(&id);
            }
            PanelOp::SetRect { id, pos, size } => {
                if let Some(window) = self.window_mut(&id) {
                    window.set_pos = pos.or(window.set_pos);
                    window.set_size = size.or(window.set_size);
                }
            }
            PanelOp::Focus { id } => {
                if let Some(window) = self.window_mut(&id) {
                    window.raise = true;
                }
            }
            PanelOp::SetMinimized { id, minimized } => {
                if let Some(window) = self.window_mut(&id) {
                    window.set_minimized = Some(minimized);
                }
            }
            PanelOp::SetCanvas { id, canvas, draw } => {
                if self.panels.contains_key(&id) {
                    let state = self.state.entry(id.clone()).or_default();
                    state.canvases.entry(canvas).or_default().set_draw(&id, draw);
                }
            }
            PanelOp::Sync { id } => {
                if let Some(state) = self.state.get_mut(&id) {
                    state.window.reported = None;
                    state.canvases.values_mut().for_each(CanvasState::resync);
                }
            }
            PanelOp::ReloadAssets => self.assets.clear(),
            PanelOp::Clear => {
                self.panels.clear();
                self.state.clear();
            }
        }
    }

    fn window_mut(&mut self, id: &str) -> Option<&mut WindowState> {
        self.panels
            .contains_key(id)
            .then(|| &mut self.state.entry(id.to_owned()).or_default().window)
    }

    pub fn any_open(&self) -> bool {
        self.panels.values().any(|p| p.open)
    }

    pub fn any_floating_open(&self) -> bool {
        self.panels.values().any(|p| p.open && p.docked.is_none())
    }

    pub fn open_panel_ids(&self) -> Vec<String> {
        self.panels
            .values()
            .filter(|p| p.open)
            .map(|p| p.id.clone())
            .collect()
    }

    pub fn all_panel_ids(&self) -> Vec<String> {
        self.panels.keys().cloned().collect()
    }

    pub fn render_all(&mut self, ctx: &egui::Context, out_actions: &mut Vec<PanelAction>) {
        let ids: Vec<String> = self.panels.keys().cloned().collect();
        for id in ids {
            let Some(spec) = self.panels.get(&id).cloned() else {
                continue;
            };
            let local = self.state.entry(id.clone()).or_default();
            if !spec.open {
                local.canvases.values_mut().for_each(CanvasState::window_closed);
                continue;
            }
            let mut open = spec.open;
            // Windows read the context's style, so a panel's own look is swapped in around it.
            let base_style = ctx.global_style();
            if let Some(style) = &spec.style {
                let mut styled = (*base_style).clone();
                style.apply(&mut styled, &mut self.assets, ctx);
                ctx.set_global_style(styled);
            }
            let mut env = RenderEnv { assets: &mut self.assets, moved: Vec2::ZERO, grip: None };

            if let Some(corner) = spec.docked {
                let (align, offset) = match corner {
                    DockCorner::TopLeft => (egui::Align2::LEFT_TOP, egui::vec2(12.0, 12.0)),
                    DockCorner::TopRight => (egui::Align2::RIGHT_TOP, egui::vec2(-12.0, 44.0)),
                    DockCorner::BottomLeft => (egui::Align2::LEFT_BOTTOM, egui::vec2(12.0, -52.0)),
                    DockCorner::BottomRight => (egui::Align2::RIGHT_BOTTOM, egui::vec2(-12.0, -52.0)),
                };
                egui::Area::new(egui::Id::unique(("finality_panel_dock", &spec.id)))
                    .anchor(align, offset)
                    .show(ctx, |ui| {
                        let mut frame = egui::Frame::window(ui.style());
                        if spec.style.as_ref().is_none_or(|s| s.fill.is_none()) {
                            frame = frame.fill(Color32::from_rgba_unmultiplied(24, 26, 30, 220));
                        }
                        frame.show(ui, |ui| {
                                ui.set_max_width(spec.default_size.map_or(280.0, |s| s[0]));
                                if spec.titlebar {
                                    ui.horizontal(|ui| {
                                        ui.strong(&spec.title);
                                        if spec.closable && ui.small_button("×").clicked() {
                                            open = false;
                                        }
                                    });
                                    ui.separator();
                                }
                                render_elements(ui, &spec.id, &spec.elements, local, &mut env, out_actions);
                            });
                    });
            } else {
                show_window(ctx, &spec, local, &mut env, &mut open, out_actions);
            }
            if spec.style.is_some() {
                ctx.set_global_style(base_style);
            }

            if !open
                && let Some(p) = self.panels.get_mut(&id)
            {
                p.open = false;
                out_actions.push(PanelAction {
                    panel_id: id,
                    widget_id: "__close__".to_owned(),
                    kind: "close".to_owned(),
                    value: None,
                    command: None,
                });
            }
        }
    }
}

/// Shows a floating window, applying requested changes and reporting the player's.
fn show_window(
    ctx: &egui::Context,
    spec: &PanelSpec,
    local: &mut PanelLocalState,
    env: &mut RenderEnv<'_>,
    open: &mut bool,
    out: &mut Vec<PanelAction>,
) {
    let id = egui::Id::unique(("finality_panel_win", &spec.id));
    let collapse_id = id.with("collapsing");
    let mut win = egui::Window::new(&spec.title)
        .id(id)
        .title_bar(spec.titlebar)
        .resizable([spec.resizable; 2])
        .movable(spec.movable)
        .constrain(true)
        .min_size(spec.min_size.unwrap_or([220.0, 120.0]));
    if spec.closable {
        win = win.open(open);
    }
    if let Some(pos) = spec.default_pos {
        win = win.default_pos(pos);
    }
    if let Some(size) = spec.default_size {
        win = win.default_size(size);
    }
    if let Some(size) = spec.max_size {
        win = win.max_size(size);
    }
    if let Some(pos) = local.window.set_pos.take() {
        win = win.current_pos(pos);
    }
    if let Some(size) = local.window.set_size.take() {
        // One frame at a fixed size; egui remembers it from there.
        let min = spec.min_size.unwrap_or([220.0, 120.0]);
        let max = spec.max_size.unwrap_or([f32::INFINITY; 2]);
        win = win.fixed_size([0, 1].map(|i| size[i].min(max[i]).max(min[i])));
    }
    if let Some(minimized) = local.window.set_minimized.take() {
        let mut collapse =
            egui::collapsing_header::CollapsingState::load_with_default_open(ctx, collapse_id, true);
        collapse.set_open(!minimized);
        collapse.store(ctx);
    }
    if std::mem::take(&mut local.window.raise) {
        ctx.move_to_top(egui::LayerId::new(egui::Order::Middle, id));
    }

    env.grip = ctx.memory(|m| m.area_rect(id)).filter(|_| spec.resizable).map(|rect| {
        let size = egui::Vec2::splat(ctx.global_style().visuals.resize_corner_size + 2.0);
        egui::Rect::from_min_max(rect.max - size, rect.max)
    });

    let shown = win.show(ctx, |ui| {
        if spec.scrolls() {
            let max_h = ui.available_height().max(80.0);
            egui::ScrollArea::both()
                .max_height(max_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    render_elements(ui, &spec.id, &spec.elements, local, env, out);
                });
        } else {
            render_elements(ui, &spec.id, &spec.elements, local, env, out);
        }
    });
    let Some(shown) = shown else { return };
    let rect = shown.response.rect;
    if spec.movable && env.moved != Vec2::ZERO {
        let pos = rect.min + env.moved;
        local.window.set_pos = Some([pos.x, pos.y]);
    }
    if !spec.window_events {
        return;
    }

    let mut report = |kind: &str, value: serde_json::Value| {
        out.push(PanelAction {
            panel_id: spec.id.clone(),
            widget_id: "__window__".to_owned(),
            kind: format!("window_{kind}"),
            value: Some(value),
            command: None,
        });
    };
    let minimized = spec.titlebar
        && !egui::collapsing_header::CollapsingState::load_with_default_open(ctx, collapse_id, true)
            .is_open();
    if minimized != local.window.reported_minimized {
        local.window.reported_minimized = minimized;
        report(if minimized { "minimize" } else { "restore" }, serde_json::json!({}));
    }
    let before = local.window.reported.replace(rect);
    if before.map(|r| r.min) != Some(rect.min) {
        report("move", serde_json::json!({ "x": rect.min.x, "y": rect.min.y }));
    }
    // Collapsing isn't a resize: the window comes back at the size it had.
    if !minimized && before.map(|r| r.size()) != Some(rect.size()) {
        report("resize", serde_json::json!({ "width": rect.width(), "height": rect.height() }));
    }
}

fn opt_color(c: Option<UiColor>, default: Color32) -> Color32 {
    c.map_or(default, |c| c.0)
}

fn format_template(tpl: Option<&str>, val: &str) -> Option<String> {
    tpl.map(|t| t.replace("{value}", val))
}

fn render_button(
    ui: &mut Ui,
    panel_id: &str,
    btn: &PanelButton,
    out: &mut Vec<PanelAction>,
) {
    let text = if let Some(c) = btn.color {
        RichText::new(&btn.label).color(c.0)
    } else {
        RichText::new(&btn.label)
    };
    let mut resp = ui.button(text);
    if let Some(tip) = &btn.tooltip {
        resp = resp.on_hover_text(tip);
    }
    if resp.clicked() {
        out.push(PanelAction {
            panel_id: panel_id.to_owned(),
            widget_id: btn.id.clone(),
            kind: "click".to_owned(),
            value: None,
            command: btn.command.clone(),
        });
    }
}

fn render_elements(
    ui: &mut Ui,
    panel_id: &str,
    elements: &[PanelElement],
    local: &mut PanelLocalState,
    env: &mut RenderEnv<'_>,
    out: &mut Vec<PanelAction>,
) {
    for el in elements {
        match el {
            PanelElement::Heading { text } => {
                ui.strong(RichText::new(text).size(14.0));
            }
            PanelElement::Text {
                text,
                color,
                monospace,
                small,
            } => {
                let mut rt = RichText::new(text);
                if let Some(c) = color {
                    rt = rt.color(c.0);
                }
                if *monospace {
                    rt = rt.monospace();
                }
                if *small {
                    rt = rt.small();
                }
                ui.label(rt);
            }
            PanelElement::Separator => {
                ui.separator();
            }
            PanelElement::ProgressBar {
                label,
                value,
                text,
                color,
            } => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(label).small());
                    let mut bar = egui::ProgressBar::new(value.clamp(0.0, 1.0));
                    if let Some(t) = text {
                        bar = bar.text(t);
                    }
                    if let Some(c) = color {
                        bar = bar.fill(c.0);
                    }
                    ui.add(bar);
                });
            }
            PanelElement::StatGrid { items, columns } => {
                let cols = (*columns).max(1);
                egui::Grid::new(ui.next_auto_id())
                    .num_columns(cols * 2)
                    .spacing([8.0, 2.0])
                    .show(ui, |ui| {
                        for (i, item) in items.iter().enumerate() {
                            ui.label(RichText::new(&item.label).small().color(Color32::GRAY));
                            ui.label(
                                RichText::new(&item.value)
                                    .monospace()
                                    .small()
                                    .color(opt_color(item.color, Color32::from_rgb(230, 234, 240))),
                            );
                            if (i + 1) % cols == 0 {
                                ui.end_row();
                            }
                        }
                    });
            }
            PanelElement::Button {
                id,
                label,
                command,
                color,
                tooltip,
            } => {
                let btn = PanelButton {
                    id: id.clone(),
                    label: label.clone(),
                    command: command.clone(),
                    color: *color,
                    tooltip: tooltip.clone(),
                };
                render_button(ui, panel_id, &btn, out);
            }
            PanelElement::ButtonGrid { columns, buttons } => {
                let cols = (*columns).max(1);
                egui::Grid::new(ui.next_auto_id())
                    .num_columns(cols)
                    .spacing([4.0, 4.0])
                    .show(ui, |ui| {
                        for (i, btn) in buttons.iter().enumerate() {
                            render_button(ui, panel_id, btn, out);
                            if (i + 1) % cols == 0 {
                                ui.end_row();
                            }
                        }
                    });
            }
            PanelElement::Checkbox {
                id,
                label,
                value,
                command_on,
                command_off,
            } => {
                let entry = &mut edited(&mut local.checkbox_values, id, value).value;
                if ui.checkbox(entry, label).changed() {
                    let v = *entry;
                    out.push(PanelAction {
                        panel_id: panel_id.to_owned(),
                        widget_id: id.clone(),
                        kind: "checkbox".to_owned(),
                        value: Some(serde_json::json!(v)),
                        command: if v {
                            command_on.clone()
                        } else {
                            command_off.clone()
                        },
                    });
                }
            }
            PanelElement::Slider {
                id,
                label,
                value,
                min,
                max,
                step,
                command_template,
            } => {
                let widget = edited(&mut local.slider_values, id, value);
                let entry = &mut widget.value;
                let prev = *entry;
                let mut slider = egui::Slider::new(entry, *min..=*max).text(label);
                if let Some(s) = step {
                    slider = slider.step_by(*s);
                }
                let resp = ui.add(slider);
                widget.busy = resp.dragged() || resp.has_focus();
                let moved = (*entry - prev).abs() > 1e-3;
                if resp.drag_stopped() || (resp.changed() && !resp.dragged() && moved) {
                    let v = *entry;
                    let formatted = format!("{v:.3}");
                    let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
                    out.push(PanelAction {
                        panel_id: panel_id.to_owned(),
                        widget_id: id.clone(),
                        kind: "slider".to_owned(),
                        value: Some(serde_json::json!(v)),
                        command: format_template(command_template.as_deref(), trimmed),
                    });
                }
            }
            PanelElement::NumberInput {
                id,
                label,
                value,
                step,
                min,
                max,
            } => {
                let widget = edited(&mut local.number_values, id, value);
                let entry = &mut widget.value;
                ui.horizontal(|ui| {
                    ui.label(label);
                    let mut drag = egui::DragValue::new(entry).speed(*step);
                    if let (Some(lo), Some(hi)) = (min, max) {
                        drag = drag.range(*lo..=*hi);
                    }
                    let resp = ui.add(drag);
                    widget.busy = resp.dragged() || resp.has_focus();
                    if resp.changed() {
                        out.push(PanelAction {
                            panel_id: panel_id.to_owned(),
                            widget_id: id.clone(),
                            kind: "number".to_owned(),
                            value: Some(serde_json::json!(*entry)),
                            command: None,
                        });
                    }
                });
            }
            PanelElement::TextInput {
                id,
                label,
                value,
                hint,
                submit_label,
                command_template,
            } => {
                let widget = edited(&mut local.text_values, id, value);
                let entry = &mut widget.value;
                ui.horizontal(|ui| {
                    if !label.is_empty() {
                        ui.label(label);
                    }
                    let mut te = egui::TextEdit::singleline(entry).desired_width(140.0);
                    if let Some(h) = hint {
                        te = te.hint_text(h);
                    }
                    let resp = ui.add(te);
                    widget.busy = resp.has_focus();
                    if resp.has_focus() {
                        ui.ctx().request_repaint();
                    }
                    let submitted = submit_label
                        .as_deref()
                        .is_some_and(|lbl| ui.button(lbl).clicked())
                        || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                    if submitted {
                        out.push(PanelAction {
                            panel_id: panel_id.to_owned(),
                            widget_id: id.clone(),
                            kind: "submit".to_owned(),
                            value: Some(serde_json::json!(entry.clone())),
                            command: format_template(command_template.as_deref(), entry),
                        });
                    }
                });
            }
            PanelElement::Canvas(canvas) => {
                let state = local.canvases.entry(canvas.id.clone()).or_default();
                env.moved += canvas::show(ui, panel_id, canvas, state, env.assets, env.grip, out);
            }
            PanelElement::Image { image, width, height, tint } => {
                let size = egui::vec2(width.clamp(1.0, 8192.0), height.clamp(1.0, 8192.0));
                let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                if let Some(texture) = env.assets.image(ui.ctx(), image) {
                    let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
                    ui.painter().image(texture.id(), rect, uv, tint.map_or(Color32::WHITE, |c| c.0));
                }
            }
            PanelElement::Row { children } => {
                ui.horizontal_wrapped(|ui| {
                    render_elements(ui, panel_id, children, local, env, out);
                });
            }
            PanelElement::Section {
                title,
                default_open,
                children,
            } => {
                egui::CollapsingHeader::new(title)
                    .default_open(*default_open)
                    .show(ui, |ui| {
                        render_elements(ui, panel_id, children, local, env, out);
                    });
            }
            PanelElement::Table {
                id,
                columns,
                rows,
                filterable,
                empty_text,
            } => {
                let needle = if *filterable {
                    let filter = local.table_filters.entry(id.clone()).or_default();
                    let resp = ui.add(
                        egui::TextEdit::singleline(filter)
                            .hint_text("Filter...")
                            .desired_width(f32::INFINITY),
                    );
                    if resp.has_focus() {
                        ui.ctx().request_repaint();
                    }
                    filter.trim().to_ascii_lowercase()
                } else {
                    String::new()
                };
                let visible: Vec<&TableRow> = rows
                    .iter()
                    .filter(|r| {
                        needle.is_empty()
                            || r.cells
                                .iter()
                                .any(|c| c.to_ascii_lowercase().contains(&needle))
                    })
                    .collect();
                if visible.is_empty() {
                    ui.label(
                        RichText::new(empty_text.as_deref().unwrap_or("No entries."))
                            .color(Color32::GRAY)
                            .small(),
                    );
                } else {
                    egui::Grid::new(ui.next_auto_id())
                        .striped(true)
                        .spacing([8.0, 3.0])
                        .show(ui, |ui| {
                            for col in columns {
                                ui.strong(RichText::new(col).small());
                            }
                            if visible.iter().any(|r| !r.actions.is_empty()) {
                                ui.strong(RichText::new("Actions").small());
                            }
                            ui.end_row();
                            for row in visible {
                                for cell in &row.cells {
                                    let mut rt = RichText::new(cell).monospace().small();
                                    if row.highlight {
                                        rt = rt.color(Color32::from_rgb(255, 225, 110));
                                    }
                                    ui.label(rt);
                                }
                                if !row.actions.is_empty() {
                                    ui.horizontal(|ui| {
                                        for act in &row.actions {
                                            let text = RichText::new(&act.label).small();
                                            let mut r = ui.small_button(text);
                                            if let Some(tip) = &act.tooltip {
                                                r = r.on_hover_text(tip);
                                            }
                                            if r.clicked() {
                                                out.push(PanelAction {
                                                    panel_id: panel_id.to_owned(),
                                                    widget_id: format!("{}:{}", row.id, act.id),
                                                    kind: "row_action".to_owned(),
                                                    value: Some(serde_json::json!(row.id)),
                                                    command: act.command.clone(),
                                                });
                                            }
                                        }
                                    });
                                }
                                ui.end_row();
                            }
                        });
                }
            }
        }
    }
}
