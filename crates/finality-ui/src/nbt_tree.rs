//! Collapsible, searchable NBT tree viewer/editor for `horizon_core::nbt::Tag`.

use egui::{Color32, RichText, Ui};
use horizon_core::nbt::Tag;

fn format_snbt(tag: &Tag) -> String {
    match tag {
        Tag::End => "end".to_owned(),
        Tag::Byte(v) => format!("{v}b"),
        Tag::Short(v) => format!("{v}s"),
        Tag::Int(v) => format!("{v}"),
        Tag::Long(v) => format!("{v}L"),
        Tag::Float(v) => format!("{}f", f32::from_bits(*v)),
        Tag::Double(v) => format!("{}d", f64::from_bits(*v)),
        Tag::String(v) => format!("\"{}\"", v.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"")),
        Tag::ByteArray(a) => format!("[B;{}]", a.iter().map(|v| format!("{v}b")).collect::<Vec<_>>().join(",")),
        Tag::IntArray(a) => format!("[I;{}]", a.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(",")),
        Tag::LongArray(a) => format!("[L;{}]", a.iter().map(|v| format!("{v}L")).collect::<Vec<_>>().join(",")),
        Tag::List(items) => format!("[{}]", items.iter().map(format_snbt).collect::<Vec<_>>().join(",")),
        Tag::Compound(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!("{}:{}", quote_key_if_needed(&k.to_string_lossy()), format_snbt(v)))
                .collect::<Vec<_>>()
                .join(",")
        ),
    }
}

/// Emitted when the user submits an inline edit for a primitive tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NbtEdit {
    pub path: String,
    pub snbt_value: String,
}

pub struct NbtTreeState {
    pub filter: String,
    pub expand_all_once: bool,
    editing_path: Option<String>,
    edit_buffer: String,
    focus_edit_once: bool,
}

impl Default for NbtTreeState {
    fn default() -> Self {
        Self {
            filter: String::new(),
            expand_all_once: false,
            editing_path: None,
            edit_buffer: String::new(),
            focus_edit_once: false,
        }
    }
}

pub struct NbtTreeActions {
    pub edit: Option<NbtEdit>,
    pub copied_path: Option<String>,
}

fn tag_badge(tag: &Tag) -> (&'static str, Color32) {
    match tag {
        Tag::End => ("END", Color32::GRAY),
        Tag::Byte(_) => ("B", Color32::from_rgb(130, 200, 255)),
        Tag::Short(_) => ("S", Color32::from_rgb(130, 200, 255)),
        Tag::Int(_) => ("I", Color32::from_rgb(110, 220, 175)),
        Tag::Long(_) => ("L", Color32::from_rgb(110, 220, 175)),
        Tag::Float(_) => ("F", Color32::from_rgb(255, 200, 120)),
        Tag::Double(_) => ("D", Color32::from_rgb(255, 200, 120)),
        Tag::String(_) => ("STR", Color32::from_rgb(220, 170, 255)),
        Tag::Compound(_) => ("{}", Color32::from_rgb(180, 190, 205)),
        Tag::List(_) => ("[]", Color32::from_rgb(180, 190, 205)),
        Tag::ByteArray(_) => ("B[]", Color32::from_rgb(150, 180, 220)),
        Tag::IntArray(_) => ("I[]", Color32::from_rgb(150, 180, 220)),
        Tag::LongArray(_) => ("L[]", Color32::from_rgb(150, 180, 220)),
    }
}

fn matches_filter(key: &str, tag: &Tag, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if key.to_ascii_lowercase().contains(needle) {
        return true;
    }
    match tag {
        Tag::Compound(map) => map
            .iter()
            .any(|(k, v)| matches_filter(&k.to_string_lossy(), v, needle)),
        Tag::List(items) => items
            .iter()
            .enumerate()
            .any(|(i, v)| matches_filter(&format!("[{i}]"), v, needle)),
        other => format_snbt(other).to_ascii_lowercase().contains(needle),
    }
}

fn join_path(parent: &str, key: &str) -> String {
    if parent.is_empty() {
        quote_key_if_needed(key)
    } else if key.starts_with('[') {
        format!("{parent}{key}")
    } else {
        format!("{parent}.{}", quote_key_if_needed(key))
    }
}

fn quote_key_if_needed(key: &str) -> String {
    let simple = !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'+');
    if simple {
        key.to_owned()
    } else {
        format!("\"{}\"", key.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn is_highlighted_key(key: &str) -> bool {
    matches!(key, "finality_lua:state" | "horizon_ai_lua:state" | "finality" | "attachments")
}

fn is_editable(tag: &Tag) -> bool {
    matches!(
        tag,
        Tag::Byte(_)
            | Tag::Short(_)
            | Tag::Int(_)
            | Tag::Long(_)
            | Tag::Float(_)
            | Tag::Double(_)
            | Tag::String(_)
    )
}

/// `text` as one line of the tree shows it: a long one is cut, between two characters.
fn shortened(text: &str) -> std::borrow::Cow<'_, str> {
    if text.len() <= 140 {
        return text.into();
    }
    format!("{}...", &text[..text.floor_char_boundary(137)]).into()
}

pub fn show_nbt_tree(ui: &mut Ui, state: &mut NbtTreeState, root: &Tag) -> NbtTreeActions {
    let needle = state.filter.trim().to_ascii_lowercase();
    let mut actions = NbtTreeActions {
        edit: None,
        copied_path: None,
    };
    show_node(ui, state, "root", "", root, &needle, true, &mut actions);
    state.expand_all_once = false;
    actions
}

#[allow(clippy::too_many_arguments)]
fn show_node(
    ui: &mut Ui,
    state: &mut NbtTreeState,
    label: &str,
    path: &str,
    tag: &Tag,
    needle: &str,
    default_open: bool,
    actions: &mut NbtTreeActions,
) {
    if !matches_filter(label, tag, needle) {
        return;
    }
    let (badge, badge_color) = tag_badge(tag);
    let highlight = is_highlighted_key(label);
    let key_color = if highlight {
        Color32::from_rgb(255, 225, 110)
    } else {
        Color32::from_rgb(230, 234, 240)
    };

    match tag {
        Tag::Compound(map) => {
            let id = ui.make_persistent_id(("nbt_c", path, label));
            let open = if state.expand_all_once || !needle.is_empty() || highlight {
                Some(true)
            } else {
                None
            };
            let header = egui::collapsing_header::CollapsingState::load_with_default_open(
                ui.ctx(),
                id,
                default_open,
            );
            let mut header = header;
            if let Some(force) = open {
                header.set_open(force);
            }
            header
                .show_header(ui, |ui| {
                    ui.label(RichText::new(badge).monospace().color(badge_color));
                    ui.label(RichText::new(label).monospace().strong().color(key_color));
                    ui.label(
                        RichText::new(format!("({} keys)", map.len()))
                            .small()
                            .color(Color32::GRAY),
                    );
                    if !path.is_empty() && ui.small_button("copy").clicked() {
                        ui.ctx().copy_text(path.to_owned());
                        actions.copied_path = Some(path.to_owned());
                    }
                })
                .body(|ui| {
                    let mut entries: Vec<(String, &Tag)> = map
                        .iter()
                        .map(|(k, v)| (k.to_string_lossy(), v))
                        .collect();
                    entries.sort_by(|a, b| a.0.cmp(&b.0));
                    for (k, v) in entries {
                        let child_path = join_path(path, &k);
                        let open_child = is_highlighted_key(&k);
                        show_node(ui, state, &k, &child_path, v, needle, open_child, actions);
                    }
                });
        }
        Tag::List(items) => {
            let id = ui.make_persistent_id(("nbt_l", path, label));
            let mut header = egui::collapsing_header::CollapsingState::load_with_default_open(
                ui.ctx(),
                id,
                default_open,
            );
            if state.expand_all_once || !needle.is_empty() {
                header.set_open(true);
            }
            header
                .show_header(ui, |ui| {
                    ui.label(RichText::new(badge).monospace().color(badge_color));
                    ui.label(RichText::new(label).monospace().strong().color(key_color));
                    ui.label(
                        RichText::new(format!("[{}]", items.len()))
                            .small()
                            .color(Color32::GRAY),
                    );
                    if !path.is_empty() && ui.small_button("copy").clicked() {
                        ui.ctx().copy_text(path.to_owned());
                        actions.copied_path = Some(path.to_owned());
                    }
                })
                .body(|ui| {
                    for (i, item) in items.iter().enumerate() {
                        let k = format!("[{i}]");
                        let child_path = join_path(path, &k);
                        show_node(ui, state, &k, &child_path, item, needle, false, actions);
                    }
                });
        }
        other => {
            ui.horizontal(|ui| {
                ui.label(RichText::new(badge).monospace().color(badge_color));
                ui.label(RichText::new(format!("{label}:")).monospace().color(key_color));
                let editing_this = state.editing_path.as_deref() == Some(path);
                if editing_this {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut state.edit_buffer)
                            .font(egui::TextStyle::Monospace)
                            .desired_width(180.0),
                    );
                    if state.focus_edit_once {
                        resp.request_focus();
                        state.focus_edit_once = false;
                    }
                    if resp.has_focus() {
                        ui.ctx().request_repaint();
                    }
                    let commit = ui.small_button("apply").clicked()
                        || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                    let cancel = ui.small_button("cancel").clicked()
                        || ui.input(|i| i.key_pressed(egui::Key::Escape));
                    if commit {
                        actions.edit = Some(NbtEdit {
                            path: path.to_owned(),
                            snbt_value: state.edit_buffer.trim().to_owned(),
                        });
                        state.editing_path = None;
                    } else if cancel {
                        state.editing_path = None;
                    }
                } else {
                    let formatted = match other {
                        Tag::ByteArray(a) => format!("B[{} items]", a.len()),
                        Tag::IntArray(a) => format!("I[{} items]", a.len()),
                        Tag::LongArray(a) => format!("L[{} items]", a.len()),
                        leaf => format_snbt(leaf),
                    };
                    ui.label(RichText::new(shortened(&formatted)).monospace().color(Color32::from_rgb(205, 225, 200)));
                    if !path.is_empty() && ui.small_button("copy").clicked() {
                        ui.ctx().copy_text(path.to_owned());
                        actions.copied_path = Some(path.to_owned());
                    }
                    if is_editable(other) && !path.is_empty() && ui.small_button("edit").clicked() {
                        state.editing_path = Some(path.to_owned());
                        state.edit_buffer = format_snbt(other);
                        state.focus_edit_once = true;
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_is_cut_between_characters() {
        assert_eq!(shortened("short"), "short");
        assert_eq!(shortened(&"a".repeat(140)).len(), 140);
        assert_eq!(shortened(&"a".repeat(141)), format!("{}...", "a".repeat(137)));
        for text in ["漢".repeat(60), "a".to_owned() + &"é".repeat(90), "🐄".repeat(50)] {
            let cut = shortened(&text);
            assert!(cut.len() <= 140 && text.starts_with(cut.strip_suffix("...").unwrap()), "{cut}");
        }
    }
}
