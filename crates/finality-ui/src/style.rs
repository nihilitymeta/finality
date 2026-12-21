//! Colours and per-window styling shared by declared panels and canvases.

use egui::{Color32, CornerRadius, FontId, Margin, Shadow, Stroke, TextStyle};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

use crate::assets::UiAssets;

/// A colour written as `"#rgb"`, `"#rrggbb"`, `"#rrggbbaa"`, `[r, g, b]` or `[r, g, b, a]` (0-255).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiColor(pub Color32);

impl UiColor {
    pub fn parse(text: &str) -> Option<Self> {
        let hex = text.strip_prefix('#')?;
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
        let nibble = |i: usize| u8::from_str_radix(&hex[i..=i], 16).ok().map(|n| n * 17);
        let [r, g, b, a] = match hex.len() {
            3 => [nibble(0)?, nibble(1)?, nibble(2)?, 255],
            6 => [byte(0)?, byte(2)?, byte(4)?, 255],
            8 => [byte(0)?, byte(2)?, byte(4)?, byte(6)?],
            _ => return None,
        };
        Some(Self(Color32::from_rgba_unmultiplied(r, g, b, a)))
    }
}

impl<'de> Deserialize<'de> for UiColor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Text(String),
            Channels(Vec<f64>),
        }
        const HELP: &str = "use \"#rgb\", \"#rrggbb\", \"#rrggbbaa\" or {r, g, b[, a]}";
        match Raw::deserialize(deserializer)
            .map_err(|_| D::Error::custom(format!("invalid color: {HELP}")))?
        {
            Raw::Text(text) => {
                Self::parse(&text).ok_or_else(|| D::Error::custom(format!("invalid color {text:?}: {HELP}")))
            }
            Raw::Channels(c) if c.len() == 3 || c.len() == 4 => {
                // `as u8` saturates out-of-range channels.
                let a = c.get(3).map_or(255, |a| *a as u8);
                Ok(Self(Color32::from_rgba_unmultiplied(c[0] as u8, c[1] as u8, c[2] as u8, a)))
            }
            Raw::Channels(_) => Err(D::Error::custom(format!("invalid color: {HELP}"))),
        }
    }
}

impl Serialize for UiColor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.to_srgba_unmultiplied().serialize(serializer)
    }
}

/// Look of one window. Everything left out keeps Finality's default dark theme.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PanelStyle {
    /// Window background. Use an alpha of 0 for no background at all.
    pub fill: Option<UiColor>,
    pub stroke: Option<UiColor>,
    pub stroke_width: Option<f32>,
    pub rounding: Option<f32>,
    /// Space between the window edge and its contents.
    pub padding: Option<f32>,
    /// Space between widgets.
    pub spacing: Option<f32>,
    pub shadow: Option<bool>,
    /// Default text and icon colour.
    pub text: Option<UiColor>,
    /// Selection, slider and link colour.
    pub accent: Option<UiColor>,
    /// Background of buttons and other widgets.
    pub widget_fill: Option<UiColor>,
    /// Background of text fields.
    pub input_fill: Option<UiColor>,
    /// `"monospace"`, `"proportional"` or a mod font such as `"my_mod:terminal"`.
    pub font: Option<String>,
    pub font_size: Option<f32>,
}

/// Keeps script-supplied sizes inside what the font atlas and tessellator handle.
pub(crate) fn font_size(size: f32) -> f32 {
    size.clamp(4.0, 200.0)
}

impl PanelStyle {
    pub fn apply(&self, style: &mut egui::Style, assets: &mut UiAssets, ctx: &egui::Context) {
        let visuals = &mut style.visuals;
        if let Some(c) = self.fill {
            visuals.window_fill = c.0;
            visuals.panel_fill = c.0;
        }
        if let Some(c) = self.stroke {
            visuals.window_stroke.color = c.0;
        }
        if let Some(w) = self.stroke_width {
            visuals.window_stroke.width = w.clamp(0.0, 32.0);
        }
        if let Some(r) = self.rounding {
            visuals.window_corner_radius = CornerRadius::same(r.clamp(0.0, 255.0) as u8);
        }
        if self.shadow == Some(false) {
            visuals.window_shadow = Shadow::NONE;
        }
        if let Some(c) = self.text {
            visuals.override_text_color = Some(c.0);
            // The title bar's icons and check marks are drawn with these, not as text.
            let widgets = &mut visuals.widgets;
            for state in [&mut widgets.inactive, &mut widgets.hovered, &mut widgets.active, &mut widgets.open] {
                state.fg_stroke.color = c.0;
            }
        }
        if let Some(c) = self.accent {
            visuals.selection.bg_fill = c.0;
            visuals.hyperlink_color = c.0;
            visuals.slider_trailing_fill = true;
        }
        if let Some(c) = self.widget_fill {
            let states = [
                (&mut visuals.widgets.inactive, 0.0),
                (&mut visuals.widgets.open, 0.0),
                (&mut visuals.widgets.hovered, 0.12),
                (&mut visuals.widgets.active, 0.24),
            ];
            for (widget, lighten) in states {
                let fill = c.0.lerp_to_gamma(Color32::WHITE, lighten);
                widget.bg_fill = fill;
                widget.weak_bg_fill = fill;
                widget.bg_stroke = Stroke::NONE;
            }
        }
        if let Some(c) = self.input_fill {
            visuals.extreme_bg_color = c.0;
        }
        if let Some(p) = self.padding {
            style.spacing.window_margin = Margin::same(p.clamp(0.0, 127.0) as i8);
        }
        if let Some(s) = self.spacing {
            style.spacing.item_spacing = egui::Vec2::splat(s.clamp(0.0, 200.0));
        }
        if self.font.is_some() || self.font_size.is_some() {
            let base = self.font_size.map(font_size);
            for (text_style, id) in &mut style.text_styles {
                if let Some(name) = &self.font {
                    id.family = assets.font_family(ctx, name);
                }
                if let Some(base) = base {
                    id.size = match text_style {
                        TextStyle::Small => base * 0.75,
                        TextStyle::Heading => base * 1.4,
                        _ => base,
                    };
                }
            }
        }
    }
}

/// Resolves a script's font name and size.
pub(crate) fn font_id(
    ctx: &egui::Context,
    assets: &mut UiAssets,
    name: Option<&str>,
    size: Option<f32>,
) -> FontId {
    FontId::new(
        font_size(size.unwrap_or(14.0)),
        assets.font_family(ctx, name.unwrap_or("proportional")),
    )
}
