//! Theme and the few custom, animated controls.

use eframe::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Id, Rect, Sense, Stroke, StrokeKind, Ui};

pub const ACCENT: Color32 = Color32::from_rgb(132, 204, 22);
pub const TEXT: Color32 = Color32::from_rgb(235, 238, 245);
pub const MUTED: Color32 = Color32::from_rgb(143, 150, 166);
pub const CARD: Color32 = Color32::from_rgba_premultiplied(15, 17, 23, 238);
pub const RAISED: Color32 = Color32::from_rgb(33, 37, 48);
pub const LINE: Color32 = Color32::from_rgb(44, 49, 62);
pub const WARN: Color32 = Color32::from_rgb(251, 191, 36);

pub fn theme(ctx: &egui::Context) {
    // Windows' own interface font reads better than the built-in one.
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert("segoe".into(), egui::FontData::from_owned(bytes).into());
        fonts.families.entry(egui::FontFamily::Proportional).or_default().insert(0, "segoe".into());
        ctx.set_fonts(fonts);
    }
    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut(|style| {
        let v = &mut style.visuals;
        v.override_text_color = Some(TEXT);
        v.panel_fill = Color32::from_rgb(8, 9, 12);
        v.window_fill = CARD;
        v.selection.bg_fill = ACCENT.gamma_multiply(0.55);
        v.slider_trailing_fill = true;
        for (w, fill) in [
            (&mut v.widgets.inactive, RAISED),
            (&mut v.widgets.hovered, Color32::from_rgb(45, 50, 64)),
            (&mut v.widgets.active, Color32::from_rgb(55, 61, 78)),
            (&mut v.widgets.open, RAISED),
        ] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.corner_radius = CornerRadius::same(8);
            w.bg_stroke = Stroke::NONE;
        }
        style.spacing.item_spacing = vec2(8.0, 9.0);
        style.spacing.button_padding = vec2(12.0, 6.0);
        style.spacing.interact_size.y = 28.0;
        style.animation_time = 0.18;
    });
}

pub fn heading(ui: &mut Ui, text: &str) {
    ui.add_space(8.0);
    ui.label(egui::RichText::new(text.to_uppercase()).size(11.0).color(ACCENT).strong());
}

pub fn caption(ui: &mut Ui, text: &str) {
    ui.label(egui::RichText::new(text).size(12.0).color(MUTED));
}

/// A row of choices with a highlight that slides to the chosen one.
pub fn segmented(ui: &mut Ui, id: &str, options: &[&str], selected: &mut usize) -> bool {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 30.0), Sense::hover());
    let step = rect.width() / options.len() as f32;
    ui.painter().rect_filled(rect, 9.0, RAISED);
    let at = ui.ctx().animate_value_with_time(Id::new(id), *selected as f32, 0.16);
    let pill = Rect::from_min_size(rect.min + vec2(at * step, 0.0), vec2(step, rect.height())).shrink(3.0);
    ui.painter().rect_filled(pill, 7.0, ACCENT);
    let mut changed = false;
    for (i, option) in options.iter().enumerate() {
        let cell = Rect::from_min_size(rect.min + vec2(i as f32 * step, 0.0), vec2(step, rect.height()));
        let response = ui.interact(cell, ui.id().with((id, i)), Sense::click());
        if response.clicked() && *selected != i {
            *selected = i;
            changed = true;
        }
        let colour = if (at - i as f32).abs() < 0.5 {
            Color32::from_rgb(12, 20, 4)
        } else if response.hovered() {
            TEXT
        } else {
            MUTED
        };
        ui.painter().text(cell.center(), Align2::CENTER_CENTER, option, FontId::proportional(13.0), colour);
    }
    changed
}

/// An on/off switch with its label.
pub fn switch(ui: &mut Ui, label: &str, on: &mut bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
    if response.clicked() {
        *on = !*on;
    }
    let t = ui.ctx().animate_bool_with_time(response.id, *on, 0.15);
    ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, label, FontId::proportional(13.5), TEXT);
    let track = Rect::from_min_size(pos2(rect.right() - 38.0, rect.center().y - 10.0), vec2(38.0, 20.0));
    let colour = egui::lerp(egui::Rgba::from(LINE)..=egui::Rgba::from(ACCENT), t);
    ui.painter().rect_filled(track, 10.0, Color32::from(colour));
    let knob = pos2(egui::lerp(track.left() + 10.0..=track.right() - 10.0, t), track.center().y);
    ui.painter().circle_filled(knob, 7.5, Color32::WHITE);
    response.clicked()
}

/// A toolbar button that lights up when its feature is active.
pub fn tool(ui: &mut Ui, label: &str, active: bool) -> bool {
    let font = FontId::proportional(13.5);
    let galley = ui.painter().layout_no_wrap(label.to_string(), font.clone(), TEXT);
    let (rect, response) = ui.allocate_exact_size(vec2(galley.size().x + 28.0, 34.0), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(response.id, response.hovered(), 0.12);
    let rect_drawn = rect.translate(vec2(0.0, -1.5 * hover));
    let fill = if active { ACCENT.gamma_multiply(0.22) } else { RAISED.gamma_multiply(0.35 + 0.65 * hover) };
    ui.painter().rect_filled(rect_drawn, 10.0, fill);
    if active {
        ui.painter().rect_stroke(rect_drawn, 10.0, Stroke::new(1.0, ACCENT), StrokeKind::Inside);
    }
    ui.painter().text(rect_drawn.center(), Align2::CENTER_CENTER, label, font, if active { ACCENT } else { TEXT });
    response.clicked()
}

/// A figure with a title and a small history graph.
pub fn metric(ui: &mut Ui, title: &str, value: String, unit: &str, history: impl Iterator<Item = f64>) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 54.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 10.0, RAISED.gamma_multiply(0.7));
    p.text(rect.min + vec2(10.0, 6.0), Align2::LEFT_TOP, title, FontId::proportional(11.0), MUTED);
    let big = p.text(rect.min + vec2(10.0, 21.0), Align2::LEFT_TOP, value, FontId::proportional(22.0), TEXT);
    p.text(pos2(big.right() + 4.0, big.bottom() - 3.0), Align2::LEFT_BOTTOM, unit, FontId::proportional(11.0), MUTED);
    let values: Vec<f64> = history.collect();
    if values.len() < 2 {
        return;
    }
    let graph = Rect::from_min_max(pos2(rect.right() - 120.0, rect.top() + 10.0), rect.max - vec2(10.0, 10.0));
    let top = values.iter().copied().fold(1.0, f64::max) * 1.15;
    let points = values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            pos2(
                graph.left() + graph.width() * i as f32 / (values.len() - 1) as f32,
                graph.bottom() - graph.height() * (*v / top) as f32,
            )
        })
        .collect();
    p.add(egui::Shape::line(points, Stroke::new(1.4, ACCENT)));
}
