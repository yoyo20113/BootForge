//! Themes: the Rufus-like dark theme, and themes with a background picture.
//! Applied whatever the Windows theme is (title bar included).

use std::path::PathBuf;

use eframe::egui::{self, Color32, CornerRadius, Stroke, Theme, ViewportCommand};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ThemeId {
    Dark,
    Beach,
    Library,
    Pink,
}

/// A background picture: image bytes, the point to keep in view (the character's face,
/// as a fraction of width and height) and the accent color taken from the picture.
struct Picture {
    bytes: &'static [u8],
    focus: (f32, f32),
    accent: Color32,
}

// BEACH, LIBRARY, PINK: the background pictures found in assets/themes when building
// (see build.rs), None when a file is absent. They are not part of the public repository.
include!(concat!(env!("OUT_DIR"), "/themes.rs"));

impl ThemeId {
    pub const ALL: [ThemeId; 4] = [ThemeId::Dark, ThemeId::Beach, ThemeId::Library, ThemeId::Pink];

    /// The themes this build can show: Dark, plus each one whose picture was built in.
    pub fn available() -> Vec<ThemeId> {
        Self::ALL.into_iter().filter(|t| *t == ThemeId::Dark || t.picture().is_some()).collect()
    }

    pub fn name(self) -> &'static str {
        match self {
            ThemeId::Dark => "Dark",
            ThemeId::Beach => "Beach",
            ThemeId::Library => "Library",
            ThemeId::Pink => "Pink",
        }
    }

    fn picture(self) -> Option<Picture> {
        match self {
            ThemeId::Dark => None,
            ThemeId::Beach => BEACH.map(|bytes| Picture {
                bytes,
                focus: (0.50, 0.19),
                accent: Color32::from_rgb(0x2b, 0x8f, 0xe6),
            }),
            ThemeId::Library => LIBRARY.map(|bytes| Picture {
                bytes,
                focus: (0.49, 0.42),
                accent: Color32::from_rgb(0x8a, 0x84, 0xd8),
            }),
            ThemeId::Pink => PINK.map(|bytes| Picture {
                bytes,
                focus: (0.53, 0.21),
                accent: Color32::from_rgb(0xe2, 0x5f, 0x93),
            }),
        }
    }

    fn accent(self) -> Color32 {
        self.picture().map(|p| p.accent).unwrap_or(Color32::from_rgb(0x2f, 0x7d, 0xd6))
    }

    // --- saved choice ---

    #[cfg(windows)]
    fn settings_file() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("BootForge").join("theme.txt"))
    }

    /// ~/.config/bootforge/theme.txt (or $XDG_CONFIG_HOME).
    #[cfg(not(windows))]
    fn settings_file() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("bootforge").join("theme.txt"))
    }

    /// The theme chosen last time, or None on the first launch.
    pub fn saved() -> Option<ThemeId> {
        let saved = std::fs::read_to_string(Self::settings_file()?).ok()?;
        Self::available().into_iter().find(|t| t.name().eq_ignore_ascii_case(saved.trim()))
    }

    pub fn save(self) {
        if let Some(p) = Self::settings_file() {
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(p, self.name());
        }
    }
}

/// Part of a picture (in 0..1 coordinates) with the shape of `target`, centered on `focus`
/// as far as the picture's edges allow: the crop on the character.
fn crop(tex: &egui::TextureHandle, focus: (f32, f32), target: egui::Rect) -> egui::Rect {
    let [w, h] = tex.resolution();
    let (img_aspect, aspect) = (w as f32 / h as f32, target.width() / target.height());
    let (uw, uh) = if img_aspect > aspect { (aspect / img_aspect, 1.0) } else { (1.0, img_aspect / aspect) };
    let u0 = (focus.0 - uw / 2.0).clamp(0.0, 1.0 - uw);
    let v0 = (focus.1 - uh / 2.0).clamp(0.0, 1.0 - uh);
    egui::Rect::from_min_size(egui::pos2(u0, v0), egui::vec2(uw, uh))
}

/// The current theme, and the pictures decoded so far (each once).
pub struct Themes {
    pub current: ThemeId,
    textures: std::collections::HashMap<ThemeId, egui::TextureHandle>,
}

impl Themes {
    pub fn new(ctx: &egui::Context, id: ThemeId) -> Self {
        let mut t = Themes { current: id, textures: Default::default() };
        t.set(ctx, id);
        t
    }

    fn texture(&mut self, ctx: &egui::Context, id: ThemeId) -> Option<(egui::TextureHandle, (f32, f32))> {
        let p = id.picture()?;
        if let std::collections::hash_map::Entry::Vacant(e) = self.textures.entry(id) {
            let img = image::load_from_memory(p.bytes).ok()?.to_rgba8();
            let size = [img.width() as usize, img.height() as usize];
            let color = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
            let options = egui::TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..egui::TextureOptions::LINEAR };
            e.insert(ctx.load_texture(format!("theme-{}", id.name()), color, options));
        }
        Some((self.textures[&id].clone(), p.focus))
    }

    pub fn set(&mut self, ctx: &egui::Context, id: ThemeId) {
        self.current = id;
        let picture = self.texture(ctx, id).is_some();
        apply(ctx, id, picture);
    }

    /// Paints the picture behind everything, cropped to the window around the focus point,
    /// then a dark veil so the text stays readable.
    pub fn paint_background(&mut self, ctx: &egui::Context, rect: egui::Rect) {
        let Some((tex, focus)) = self.texture(ctx, self.current) else { return };
        let painter = ctx.layer_painter(egui::LayerId::background());
        painter.image(tex.id(), rect, crop(&tex, focus, rect), Color32::WHITE);
        painter.rect_filled(rect, 0.0, Color32::from_black_alpha(150));
    }

    /// One card per theme (preview cropped on the character, name below); a click applies
    /// the theme at once. Returns true when the theme changed.
    pub fn picker(&mut self, ui: &mut egui::Ui) -> bool {
        let ctx = ui.ctx().clone();
        let card = egui::vec2(112.0, 150.0);
        let mut chosen = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            for id in ThemeId::available() {
                let (rect, resp) = ui.allocate_exact_size(card + egui::vec2(0.0, 24.0), egui::Sense::click());
                let img = egui::Rect::from_min_size(rect.min, card);
                let p = ui.painter();
                match self.texture(&ctx, id) {
                    Some((tex, focus)) => {
                        p.image(tex.id(), img, crop(&tex, focus, img), Color32::WHITE);
                    }
                    None => {
                        // Dark: a small sketch of the window.
                        p.rect_filled(img, 4, BG);
                        for (i, y) in [0.18, 0.34, 0.50, 0.66].into_iter().enumerate() {
                            let line = egui::Rect::from_min_size(img.lerp_inside(egui::vec2(0.1, y)), egui::vec2(img.width() * if i % 2 == 0 { 0.8 } else { 0.5 }, 10.0));
                            p.rect(line, 2, FIELD, Stroke::new(1.0, BORDER), egui::StrokeKind::Inside);
                        }
                        let bar = egui::Rect::from_min_size(img.lerp_inside(egui::vec2(0.1, 0.84)), egui::vec2(img.width() * 0.8, 10.0));
                        p.rect_filled(bar, 2, id.accent());
                    }
                }
                let selected = self.current == id;
                let stroke = if selected {
                    Stroke::new(3.0, id.accent())
                } else if resp.hovered() {
                    Stroke::new(1.5, BORDER_HOVER)
                } else {
                    Stroke::new(1.0, BORDER)
                };
                p.rect_stroke(img, 4, stroke, egui::StrokeKind::Inside);
                let name = if selected { egui::RichText::new(id.name()).strong().color(Color32::WHITE) } else { egui::RichText::new(id.name()).color(TEXT) };
                let galley = egui::WidgetText::from(name).into_galley(ui, None, card.x, egui::TextStyle::Body);
                let pos = egui::pos2(rect.center().x - galley.size().x / 2.0, img.bottom() + 5.0);
                ui.painter().galley(pos, galley, TEXT);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !selected {
                    chosen = Some(id);
                }
            }
        });
        if let Some(id) = chosen {
            self.set(&ctx, id);
        }
        chosen.is_some()
    }
}

const BG: Color32 = Color32::from_rgb(0x1f, 0x1f, 0x1f);
const WINDOW: Color32 = Color32::from_rgb(0x26, 0x26, 0x26);
const FIELD: Color32 = Color32::from_rgb(0x2b, 0x2b, 0x2b);
const FIELD_HOVER: Color32 = Color32::from_rgb(0x36, 0x36, 0x36);
const FIELD_ACTIVE: Color32 = Color32::from_rgb(0x40, 0x40, 0x40);
const INPUT: Color32 = Color32::from_rgb(0x19, 0x19, 0x19);
const LINE: Color32 = Color32::from_rgb(0x3c, 0x3c, 0x3c);
const BORDER: Color32 = Color32::from_rgb(0x5c, 0x5c, 0x5c);
const BORDER_HOVER: Color32 = Color32::from_rgb(0xa0, 0xa0, 0xa0);
const TEXT: Color32 = Color32::from_rgb(0xe8, 0xe8, 0xe8);
const TEXT_DIM: Color32 = Color32::from_rgb(0xb4, 0xb4, 0xb4);

/// Same color with the given opacity (0–255).
fn alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

fn apply(ctx: &egui::Context, id: ThemeId, picture: bool) {
    ctx.set_theme(Theme::Dark);
    ctx.send_viewport_cmd(ViewportCommand::SetTheme(egui::SystemTheme::Dark));

    let accent = id.accent();
    // With a picture, panels are see-through and fields slightly translucent.
    let (panel, field, field_hover, field_active, input) = if picture {
        (Color32::TRANSPARENT, alpha(FIELD, 220), alpha(FIELD_HOVER, 235), alpha(FIELD_ACTIVE, 240), alpha(INPUT, 200))
    } else {
        (BG, FIELD, FIELD_HOVER, FIELD_ACTIVE, INPUT)
    };

    let mut v = egui::Visuals::dark();
    let r = CornerRadius::same(2);

    v.panel_fill = panel;
    v.window_fill = WINDOW;
    v.window_stroke = Stroke::new(1.0, BORDER);
    v.window_corner_radius = CornerRadius::same(4);
    v.menu_corner_radius = CornerRadius::same(2);
    v.extreme_bg_color = input; // progress bar and text area background
    v.text_edit_bg_color = Some(field);
    v.faint_bg_color = Color32::from_rgb(0x24, 0x24, 0x24);
    v.hyperlink_color = accent;
    v.selection.bg_fill = accent;
    v.selection.stroke = Stroke::new(1.0, Color32::WHITE);

    let w = &mut v.widgets;
    // Text, separators, group frames
    w.noninteractive.bg_fill = panel;
    w.noninteractive.weak_bg_fill = panel;
    w.noninteractive.bg_stroke = Stroke::new(1.0, if picture { alpha(TEXT_DIM, 110) } else { LINE });
    w.noninteractive.fg_stroke = Stroke::new(1.0, if picture { TEXT } else { TEXT_DIM });
    w.noninteractive.corner_radius = r;
    // Buttons, lists, checkboxes at rest
    w.inactive.bg_fill = field;
    w.inactive.weak_bg_fill = field;
    w.inactive.bg_stroke = Stroke::new(1.0, BORDER);
    w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    w.inactive.corner_radius = r;
    // Hover
    w.hovered.bg_fill = field_hover;
    w.hovered.weak_bg_fill = field_hover;
    w.hovered.bg_stroke = Stroke::new(1.0, if picture { accent } else { BORDER_HOVER });
    w.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;
    // Click
    w.active.bg_fill = field_active;
    w.active.weak_bg_fill = field_active;
    w.active.bg_stroke = Stroke::new(1.0, accent);
    w.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;
    // Open drop-down
    w.open.bg_fill = field;
    w.open.weak_bg_fill = field;
    w.open.bg_stroke = Stroke::new(1.0, accent);
    w.open.fg_stroke = Stroke::new(1.0, TEXT);
    w.open.corner_radius = r;

    ctx.set_visuals_of(Theme::Dark, v);
    ctx.style_mut_of(Theme::Dark, |s| {
        s.spacing.button_padding = egui::vec2(10.0, 4.0);
        s.spacing.interact_size.y = 24.0;
    });
}

/// Rufus-style status bar: outlined rectangle, accent-colored fill, centered text.
/// During a step without a percentage, a segment sweeps across the bar.
pub fn status_bar(ui: &mut egui::Ui, fraction: f32, text: &str, busy: bool) {
    let accent = ui.visuals().selection.bg_fill;
    let field = ui.visuals().widgets.inactive.bg_fill;
    let size = egui::vec2(ui.available_width(), 26.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(2), field);
    let fraction = fraction.clamp(0.0, 1.0);
    if fraction > 0.0 {
        let mut fill = rect.shrink(1.0);
        fill.set_width(fill.width() * fraction);
        p.rect_filled(fill, CornerRadius::same(1), accent);
    } else if busy {
        let t = ui.input(|i| i.time) as f32;
        let w = rect.width() * 0.25;
        let x = rect.left() + (t * 0.6).fract() * (rect.width() + w) - w;
        let seg = egui::Rect::from_min_max(egui::pos2(x.max(rect.left()), rect.top() + 1.0), egui::pos2((x + w).min(rect.right()), rect.bottom() - 1.0));
        p.rect_filled(seg, CornerRadius::same(1), accent);
        ui.ctx().request_repaint();
    }
    p.rect_stroke(rect, CornerRadius::same(2), Stroke::new(1.0, BORDER), egui::StrokeKind::Inside);
    let galley_text = egui::RichText::new(text).strong().color(Color32::WHITE);
    let galley = egui::WidgetText::from(galley_text).into_galley(ui, Some(egui::TextWrapMode::Truncate), rect.width() - 12.0, egui::TextStyle::Body);
    p.galley(rect.center() - galley.size() / 2.0, galley, Color32::WHITE);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_decode() {
        for t in ThemeId::ALL {
            if let Some(p) = t.picture() {
                let img = image::load_from_memory(p.bytes).unwrap();
                assert!(img.width() > 100 && img.height() > 100, "{}", t.name());
            }
        }
    }
}
