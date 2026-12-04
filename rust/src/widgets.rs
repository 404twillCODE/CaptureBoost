//! Colours, fonts and the few shapes shared by the island and the setup screen.

use eframe::egui::{self, Align2, Color32, FontFamily, FontId, Painter, Pos2, Rect, Sense, Ui};

pub const ACCENT: Color32 = Color32::from_rgb(200, 182, 255);
pub const TEXT: Color32 = Color32::from_rgb(243, 244, 248);
pub const MUTED: Color32 = Color32::from_rgb(155, 158, 173);
pub const SOFT: Color32 = Color32::from_rgb(190, 193, 206);
pub const INK: Color32 = Color32::from_rgb(20, 16, 31);
pub const SURFACE: Color32 = Color32::from_rgba_premultiplied(14, 15, 20, 242);
pub const TILE: Color32 = Color32::from_rgba_premultiplied(12, 12, 12, 12);
pub const ROW: Color32 = Color32::from_rgba_premultiplied(10, 10, 10, 10);
pub const EDGE: Color32 = Color32::from_rgb(52, 54, 66);
pub const WARN: Color32 = Color32::from_rgb(245, 213, 122);
pub const WARN_BACK: Color32 = Color32::from_rgb(58, 47, 18);

pub fn font(size: f32, bold: bool) -> FontId {
    let family = if bold { FontFamily::Name("bold".into()) } else { FontFamily::Proportional };
    FontId::new(size, family)
}

/// A rounded button. Returns whether it was clicked.
pub fn pill_button(ui: &mut Ui, id: &str, rect: Rect, label: &str, primary: bool) -> bool {
    let response = ui.interact(rect, egui::Id::new(id), Sense::click());
    let mut fill = if primary { ACCENT } else { SURFACE };
    if response.hovered() {
        fill = if primary { fill.gamma_multiply(0.85) } else { EDGE };
    }
    ui.painter().rect_filled(rect, rect.height() / 2.0, fill);
    let colour = if primary { INK } else { TEXT };
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, font(14.0, primary), colour);
    response.clicked()
}

pub fn theme(ctx: &egui::Context) {
    // Windows' own interface fonts read better than the built-in one.
    let mut fonts = egui::FontDefinitions::default();
    let regular = fonts.families[&FontFamily::Proportional].clone();
    fonts.families.insert(FontFamily::Name("bold".into()), regular);
    for (name, file, family) in
        [("segoe", "segoeui.ttf", FontFamily::Proportional), ("semibold", "seguisb.ttf", FontFamily::Name("bold".into()))]
    {
        if let Ok(bytes) = std::fs::read(format!(r"C:\Windows\Fonts\{file}")) {
            fonts.font_data.insert(name.into(), egui::FontData::from_owned(bytes).into());
            fonts.families.entry(family).or_default().insert(0, name.into());
        }
    }
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut(|style| {
        style.visuals.override_text_color = Some(TEXT);
        style.visuals.panel_fill = Color32::BLACK;
        style.animation_time = 0.18;
    });
}

/// Draws on a 1280x760 sheet that is scaled to fit the window and centred in it.
#[derive(Clone)]
pub struct Sheet {
    pub painter: Painter,
    pub origin: Pos2,
    pub scale: f32,
}

impl Sheet {
    pub fn new(painter: Painter, window: Rect) -> Sheet {
        let scale = (window.width() / 1280.0).min(window.height() / 760.0);
        let origin = window.center() - egui::vec2(1280.0, 760.0) * scale / 2.0;
        Sheet { painter, origin, scale }
    }

    pub fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_min_size(self.origin + egui::vec2(x, y) * self.scale, egui::vec2(w, h) * self.scale)
    }

    pub fn fill(&self, x: f32, y: f32, w: f32, h: f32, radius: f32, colour: Color32) {
        self.painter.rect_filled(self.rect(x, y, w, h), radius * self.scale, colour);
    }

    pub fn font(&self, size: f32, bold: bool) -> FontId {
        let family = if bold { FontFamily::Name("bold".into()) } else { FontFamily::Proportional };
        FontId::new(size * self.scale, family)
    }

    /// One line, placed by its `anchor` corner. Returns its width on the sheet.
    #[allow(clippy::too_many_arguments)]
    pub fn text(&self, x: f32, y: f32, anchor: Align2, size: f32, bold: bool, colour: Color32, text: &str) -> f32 {
        let at = self.rect(x, y, 0.0, 0.0).min;
        self.painter.text(at, anchor, text, self.font(size, bold), colour).width() / self.scale
    }

    /// Text wrapped to `width`. Returns its height on the sheet.
    pub fn paragraph(&self, x: f32, y: f32, width: f32, size: f32, colour: Color32, text: &str) -> f32 {
        let galley = self.painter.layout(text.to_string(), self.font(size, false), colour, width * self.scale);
        let height = galley.size().y / self.scale;
        self.painter.galley(self.rect(x, y, 0.0, 0.0).min, galley, colour);
        height
    }

    #[allow(clippy::too_many_arguments)]
    pub fn button(&self, ui: &mut Ui, id: &str, x: f32, y: f32, w: f32, h: f32, label: &str, primary: bool) -> bool {
        pill_button(ui, id, self.rect(x, y, w, h), label, primary)
    }
}
