//! Generic, mod-agnostic declarative `egui` panel schema and renderer.
//!
//! Any Rust system or headless scripting runtime (e.g. `finality-lua` via JSON)
//! can declare/update floating windows or docked overlays built from reusable
//! widgets (`StatGrid`, `ProgressBar`, `Table`, `Slider`, `ButtonGrid`, etc.)
//! without hardcoding mod-specific concepts inside `finality-ui`.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};

use egui::{Color32, RichText, Ui};
use serde::{Deserialize, Serialize};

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
    pub color: Option<[u8; 3]>,
    #[serde(default)]
    pub tooltip: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StatItem {
    pub label: String,
    pub value: String,
    #[serde(default)]
    pub color: Option<[u8; 3]>,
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
        color: Option<[u8; 3]>,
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
        color: Option<[u8; 3]>,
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
        color: Option<[u8; 3]>,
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
    pub elements: Vec<PanelElement>,
}

/// Operations queued from mods/commands to manage declared panels.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PanelOp {
    Upsert(PanelSpec),
    SetOpen { id: String, open: bool },
    Toggle { id: String },
    Remove { id: String },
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

#[derive(Default)]
struct PanelLocalState {
    table_filters: HashMap<String, String>,
    slider_values: HashMap<String, f64>,
    number_values: HashMap<String, f64>,
    text_values: HashMap<String, String>,
    checkbox_values: HashMap<String, bool>,
}

#[derive(Default)]
pub struct PanelManager {
    pub panels: BTreeMap<String, PanelSpec>,
    state: HashMap<String, PanelLocalState>,
}

impl PanelManager {
    pub fn apply_op(&mut self, op: PanelOp) {
        match op {
            PanelOp::Upsert(spec) => {
                let id = spec.id.clone();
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
        }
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
            if !spec.open {
                continue;
            }
            let local = self.state.entry(id.clone()).or_default();
            let mut open = spec.open;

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
                        egui::Frame::window(ui.style())
                            .fill(Color32::from_rgba_unmultiplied(24, 26, 30, 220))
                            .show(ui, |ui| {
                                ui.set_max_width(spec.default_size.map_or(280.0, |s| s[0]));
                                ui.horizontal(|ui| {
                                    ui.strong(&spec.title);
                                    if spec.closable && ui.small_button("×").clicked() {
                                        open = false;
                                    }
                                });
                                ui.separator();
                                render_elements(ui, &spec.id, &spec.elements, local, out_actions);
                            });
                    });
            } else {
                let mut win = egui::Window::new(&spec.title)
                    .id(egui::Id::unique(("finality_panel_win", &spec.id)))
                    .resizable([true, true])
                    .constrain(true);
                if spec.closable {
                    win = win.open(&mut open);
                }
                if let Some([x, y]) = spec.default_pos {
                    win = win.default_pos(egui::pos2(x, y));
                }
                if let Some([w, h]) = spec.default_size {
                    win = win.default_size(egui::vec2(w, h));
                }
                if let Some([mw, mh]) = spec.min_size {
                    win = win.min_size(egui::vec2(mw, mh));
                } else {
                    win = win.min_size(egui::vec2(220.0, 120.0));
                }
                win.show(ctx, |ui| {
                    let max_h = ui.available_height().max(80.0);
                    egui::ScrollArea::both()
                        .max_height(max_h)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            render_elements(ui, &spec.id, &spec.elements, local, out_actions);
                        });
                });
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

fn opt_color(c: Option<[u8; 3]>, default: Color32) -> Color32 {
    c.map_or(default, |[r, g, b]| Color32::from_rgb(r, g, b))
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
    let text = if let Some([r, g, b]) = btn.color {
        RichText::new(&btn.label).color(Color32::from_rgb(r, g, b))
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
                if let Some([r, g, b]) = color {
                    rt = rt.color(Color32::from_rgb(*r, *g, *b));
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
                    if let Some([r, g, b]) = color {
                        bar = bar.fill(Color32::from_rgb(*r, *g, *b));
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
                let entry = local.checkbox_values.entry(id.clone()).or_insert(*value);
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
                let entry = local.slider_values.entry(id.clone()).or_insert(*value);
                let prev = *entry;
                let mut slider = egui::Slider::new(entry, *min..=*max).text(label);
                if let Some(s) = step {
                    slider = slider.step_by(*s);
                }
                let resp = ui.add(slider);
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
                let entry = local.number_values.entry(id.clone()).or_insert(*value);
                ui.horizontal(|ui| {
                    ui.label(label);
                    let mut drag = egui::DragValue::new(entry).speed(*step);
                    if let (Some(lo), Some(hi)) = (min, max) {
                        drag = drag.range(*lo..=*hi);
                    }
                    if ui.add(drag).changed() {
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
                let entry = local
                    .text_values
                    .entry(id.clone())
                    .or_insert_with(|| value.clone());
                ui.horizontal(|ui| {
                    if !label.is_empty() {
                        ui.label(label);
                    }
                    let mut te = egui::TextEdit::singleline(entry).desired_width(140.0);
                    if let Some(h) = hint {
                        te = te.hint_text(h);
                    }
                    let resp = ui.add(te);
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
            PanelElement::Row { children } => {
                ui.horizontal_wrapped(|ui| {
                    render_elements(ui, panel_id, children, local, out);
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
                        render_elements(ui, panel_id, children, local, out);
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
