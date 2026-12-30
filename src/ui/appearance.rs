use eframe::egui::{
    self, Color32 as Color, CornerRadius, FontData, FontFamily, FontId, Frame, Margin, RichText,
    Stroke, StrokeKind, Ui, Vec2,
};
use memmap2::Mmap;
use std::{
    env, fs,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};

pub const CANVAS: Color = Color::from_rgb(247, 249, 252);
pub const PAPER: Color = Color::WHITE;
pub const INK: Color = Color::from_rgb(24, 33, 49);
pub const BODY: Color = Color::from_rgb(62, 75, 94);
pub const MUTED: Color = Color::from_rgb(83, 97, 117);
pub const LINE: Color = Color::from_rgb(224, 230, 239);
pub const BLUE: Color = Color::from_rgb(43, 77, 191);
pub const BLUE_DOWN: Color = Color::from_rgb(33, 59, 154);
pub const BLUE_WASH: Color = Color::from_rgb(235, 240, 255);
pub const NEUTRAL_WASH: Color = Color::from_rgb(238, 242, 247);
pub const GREEN: Color = Color::from_rgb(13, 114, 78);
pub const RED: Color = Color::from_rgb(153, 48, 48);
pub const HERO: Color = Color::from_rgb(24, 40, 76);
pub const HERO_TEXT: Color = Color::from_rgb(204, 216, 242);
pub const HERO_LINE: Color = Color::from_rgb(61, 81, 123);
pub const INPUT: Color = Color::from_rgb(248, 250, 253);

const DISPLAY: &str = "ui-heading";

static CJK_REGULAR: OnceLock<Option<FontBytes>> = OnceLock::new();
static CJK_BOLD: OnceLock<Option<FontBytes>> = OnceLock::new();

enum FontBytes {
    Mapped { view: Mmap, _file: fs::File },
    Owned(Vec<u8>),
}

impl FontBytes {
    fn load(path: &Path) -> Option<Self> {
        if let Ok(file) = fs::File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .open(path)
        {
            // SAFETY: Keep the read-only, write-denying handle for the lifetime of the view.
            // Replacing the file by rename leaves this mapping on the original file.
            if let Ok(view) = unsafe { Mmap::map(&file) } {
                return Some(Self::Mapped { view, _file: file });
            }
        }
        fs::read(path).ok().map(Self::Owned)
    }

    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Mapped { view, .. } => view,
            Self::Owned(bytes) => bytes,
        }
    }
}

fn system_font(cache: &'static OnceLock<Option<FontBytes>>, names: &[&str]) -> Option<FontData> {
    let bytes = cache.get_or_init(|| {
        let dir = PathBuf::from(env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
            .join("Fonts");
        names.iter().find_map(|name| FontBytes::load(&dir.join(name)))
    });
    // With borrowed bytes, egui's parser can reuse the same buffer as the font definition.
    bytes.as_ref().map(|font| FontData::from_static(font.as_slice()))
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    if let Some(font) = system_font(&CJK_REGULAR, &["msyh.ttc", "Deng.ttf", "simsun.ttc"]) {
        fonts.font_data.insert("cjk".into(), Arc::new(font));
        fonts
            .families
            .get_mut(&FontFamily::Proportional)
            .unwrap()
            .insert(0, "cjk".into());
        fonts
            .families
            .get_mut(&FontFamily::Monospace)
            .unwrap()
            .push("cjk".into());
    }
    let mut display = fonts.families[&FontFamily::Proportional].clone();
    if let Some(font) = system_font(&CJK_BOLD, &["msyhbd.ttc"]) {
        fonts.font_data.insert("cjk-bold".into(), Arc::new(font));
        display.insert(0, "cjk-bold".into());
    }
    fonts
        .families
        .insert(FontFamily::Name(DISPLAY.into()), display);
    ctx.set_fonts(fonts);

    let mut style = egui::Style {
        visuals: egui::Visuals::light(),
        ..Default::default()
    };
    style
        .text_styles
        .insert(egui::TextStyle::Body, FontId::proportional(14.5));
    style
        .text_styles
        .insert(egui::TextStyle::Button, FontId::proportional(14.0));
    style
        .text_styles
        .insert(egui::TextStyle::Small, FontId::proportional(12.5));
    style.spacing.interact_size = Vec2::new(40.0, 37.0);
    style.spacing.button_padding = Vec2::new(13.0, 6.0);
    style.spacing.item_spacing = Vec2::new(10.0, 9.0);
    let v = &mut style.visuals;
    v.override_text_color = Some(INK);
    v.panel_fill = CANVAS;
    v.window_fill = PAPER;
    v.extreme_bg_color = INPUT;
    v.faint_bg_color = CANVAS;
    v.selection.bg_fill = BLUE_WASH;
    v.selection.stroke = Stroke::new(1.5_f32, BLUE);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
    v.widgets.inactive.bg_fill = PAPER;
    v.widgets.inactive.weak_bg_fill = INPUT;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, LINE);
    v.widgets.hovered.bg_fill = CANVAS;
    v.widgets.hovered.weak_bg_fill = CANVAS;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, MUTED);
    v.widgets.active.bg_fill = BLUE_WASH;
    v.widgets.active.weak_bg_fill = BLUE_WASH;
    v.widgets.active.bg_stroke = Stroke::new(1.5_f32, BLUE);
    v.widgets.open.weak_bg_fill = BLUE_WASH;
    v.widgets.open.bg_stroke = Stroke::new(1.0_f32, BLUE);
    for widget in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        widget.corner_radius = CornerRadius::same(8);
        widget.expansion = 0.0;
    }
    ctx.set_theme(egui::ThemePreference::Light);
    ctx.set_style_of(egui::Theme::Light, style);
}

pub fn heading(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text)
        .font(FontId::new(size, FontFamily::Name(DISPLAY.into())))
        .color(INK)
}

pub fn hint(text: impl Into<String>) -> RichText {
    RichText::new(text).size(13.0).color(MUTED)
}

pub fn panel() -> Frame {
    Frame::new()
        .fill(PAPER)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(15)
        .inner_margin(Margin::same(23))
}

pub fn button(ui: &mut Ui, text: &str, primary: bool) -> egui::Response {
    button_style(
        ui,
        text,
        if primary { BLUE } else { PAPER },
        if primary { PAPER } else { INK },
    )
}

pub fn hero_button(ui: &mut Ui, text: &str) -> egui::Response {
    button_style(ui, text, PAPER, HERO)
}

fn button_style(ui: &mut Ui, text: &str, fill: Color, text_color: Color) -> egui::Response {
    let label = RichText::new(text).color(text_color);
    let widget = egui::Button::new(label)
        .fill(fill)
        .corner_radius(9)
        .stroke(if fill == BLUE {
            Stroke::NONE
        } else {
            Stroke::new(1.0_f32, LINE)
        })
        .min_size(Vec2::new(90.0, 40.0));
    let response = ui
        .add_sized(Vec2::new(106.0, 40.0), widget)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.has_focus() {
        ui.painter().rect_stroke(
            response.rect.expand(2.0),
            11,
            Stroke::new(1.5_f32, BLUE_DOWN),
            StrokeKind::Outside,
        );
    }
    response
}

pub fn link(ui: &mut Ui, text: &str) -> egui::Response {
    let response = ui
        .add(
            egui::Button::new(RichText::new(text).color(BLUE).size(13.5))
                .frame(false)
                .min_size(Vec2::new(68.0, 36.0)),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.has_focus() {
        ui.painter().rect_stroke(
            response.rect,
            8,
            Stroke::new(1.5_f32, BLUE),
            StrokeKind::Inside,
        );
    }
    response
}

pub fn tab(ui: &mut Ui, text: &str, selected: bool) -> egui::Response {
    let button = egui::Button::new(
        RichText::new(text)
            .color(if selected { BLUE } else { BODY })
            .size(13.5),
    )
    .fill(if selected { BLUE_WASH } else { PAPER })
    .stroke(Stroke::NONE)
    .corner_radius(9)
    .min_size(Vec2::new(78.0, 36.0));
    let response = ui
        .add(button)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.has_focus() {
        ui.painter().rect_stroke(
            response.rect,
            9,
            Stroke::new(1.5_f32, BLUE),
            StrokeKind::Inside,
        );
    }
    response
}

pub fn field(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    placeholder: &str,
    password: bool,
) -> bool {
    ui.label(heading(label, 14.0));
    let width = ui.available_width() - 24.0;
    ui.add(
        egui::TextEdit::singleline(value)
            .password(password)
            .hint_text(hint(placeholder))
            .desired_width(width)
            .font(FontId::proportional(14.5))
            .margin(Margin::symmetric(12, 10)),
    )
    .changed()
}

pub fn status(ui: &mut Ui, label: &str, tint: Color, color: Color) {
    Frame::new()
        .fill(tint)
        .corner_radius(6)
        .inner_margin(Margin::symmetric(9, 5))
        .show(ui, |ui| {
            ui.label(RichText::new(label).size(12.5).color(color));
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_view_denies_writes_and_falls_back_if_a_writer_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("font.ttc");
        fs::write(&path, b"font data").unwrap();

        let mapped = FontBytes::load(&path).unwrap();
        assert!(matches!(mapped, FontBytes::Mapped { .. }));
        assert_eq!(mapped.as_slice(), b"font data");
        assert!(fs::File::options().write(true).open(&path).is_err());
        drop(mapped);

        let _writer = fs::File::options().write(true).open(&path).unwrap();
        let owned = FontBytes::load(&path).unwrap();
        assert!(matches!(owned, FontBytes::Owned(_)));
        assert_eq!(owned.as_slice(), b"font data");
    }
}
