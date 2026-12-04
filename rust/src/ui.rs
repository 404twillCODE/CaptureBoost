//! The single window: video behind, animated controls on top.

use crate::engine::{Engine, TEST_PATTERN};
use crate::logic::*;
use crate::video::Video;
use crate::widgets::*;
use crate::{audio, capture, diag, engine, install, update};
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Id, Rect, RichText, Sense, Stroke, ViewportCommand};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PANEL: f32 = 320.0;

/// Command line options used for testing without clicking.
#[derive(Default, Clone)]
pub struct Automation {
    pub bench: Option<f64>,
    pub screenshot: Option<PathBuf>,
    pub after: f64,
    pub settings_open: bool,
    pub stats_open: bool,
    pub compare: bool,
    pub fullscreen: bool,
    /// Use the built-in test pattern instead of the saved capture device.
    pub demo: bool,
    /// Change settings every few seconds while running (nothing is saved).
    pub cycle: bool,
    pub self_test: bool,
    pub example_update: bool,
    pub copy_log: bool,
}

#[derive(Default)]
struct Download {
    done: u64,
    total: u64,
    step: String,
    result: Option<Result<PathBuf, String>>,
    running: bool,
}

#[derive(Default)]
struct Updates {
    release: Option<update::Release>,
    /// What the last check or install has to say.
    note: String,
    busy: bool,
    installed: bool,
}

pub struct App {
    updates: Arc<Mutex<Updates>>,
    show_update: bool,
    offered: bool,
    settings: Settings,
    automation: Automation,
    engine: Option<Engine>,
    libs: Option<PathBuf>,
    download: Arc<Mutex<Download>>,
    video: Arc<Mutex<Video>>,
    audio: Option<audio::Audio>,
    audio_key: String,
    audio_opened: Instant,
    testing: bool,
    audio_note: String,
    devices: Vec<String>,
    inputs: Vec<String>,
    show_settings: bool,
    compare: bool,
    split: f32,
    last_activity: Instant,
    started: Instant,
    checked_screen: Instant,
    last_report: Instant,
    shot_requested: bool,
    cycled: u64,
    test_result: Arc<Mutex<Option<String>>>,
    copied: Option<Instant>,
    logged: Instant,
    logged_status: String,
    logged_settings: Settings,
    logged_view: String,
    hitched: Instant,
}

fn settings_path() -> PathBuf {
    install::data_dir().join("settings-v3.json")
}

fn load_settings() -> Settings {
    std::fs::read(settings_path())
        .ok()
        .and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
        .unwrap_or_default()
        .sanitised()
}

pub fn saved_vsync() -> bool {
    load_settings().vsync
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, automation: Automation) -> App {
        theme(&cc.egui_ctx);
        dark_title_bar(cc);
        let mut settings = load_settings();
        let devices = capture::devices();
        log::info!("capture devices: {devices:?}");
        if settings.device != TEST_PATTERN && !devices.contains(&settings.device) {
            // Virtual and headset cameras are rarely what someone wants to start on.
            let real = devices.iter().find(|d| {
                let d = d.to_lowercase();
                !["virtual", "quest", "broadcast", "camera"].iter().any(|w| d.contains(w))
            });
            settings.device = real.or(devices.first()).cloned().unwrap_or_else(|| TEST_PATTERN.into());
            settings.mode.clear();
        }
        if automation.demo {
            settings.device = TEST_PATTERN.into();
        }
        let show_settings = automation.settings_open;
        settings.show_stats |= automation.stats_open;
        let compare = automation.compare;
        let mut app = App {
            updates: Default::default(),
            show_update: false,
            offered: false,
            settings,
            engine: None,
            libs: install::find(),
            download: Default::default(),
            video: Default::default(),
            audio: None,
            audio_key: String::new(),
            audio_opened: Instant::now(),
            testing: false,
            audio_note: String::new(),
            devices,
            inputs: audio::inputs(),
            show_settings,
            compare,
            split: 0.5,
            last_activity: Instant::now(),
            started: Instant::now(),
            checked_screen: Instant::now() - Duration::from_secs(5),
            last_report: Instant::now(),
            shot_requested: false,
            cycled: 0,
            test_result: Default::default(),
            copied: None,
            logged: Instant::now(),
            logged_status: String::new(),
            logged_settings: Settings::default(),
            logged_view: String::new(),
            hitched: Instant::now(),
            automation,
        };
        if app.automation.fullscreen {
            cc.egui_ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
        }
        log::info!("settings: {:?}", app.settings);
        app.logged_settings = app.settings.clone();
        app.start_engine(&cc.egui_ctx);
        if app.automation.example_update {
            app.updates.lock().unwrap().release = Some(update::Release::example());
        } else if app.settings.check_updates && app.automation.bench.is_none() && app.automation.screenshot.is_none() {
            app.check_for_update(&cc.egui_ctx);
        }
        app
    }

    fn check_for_update(&self, ctx: &egui::Context) {
        let state = self.updates.clone();
        let ctx = ctx.clone();
        {
            let mut u = state.lock().unwrap();
            if u.busy {
                return;
            }
            (u.busy, u.note) = (true, "Checking...".into());
        }
        std::thread::spawn(move || {
            let result = update::latest();
            let mut u = state.lock().unwrap();
            u.busy = false;
            match result {
                Ok(r) => {
                    u.note = if r.is_newer() {
                        format!("Version {} is available", r.tag_name)
                    } else {
                        "You have the latest version".into()
                    };
                    u.release = Some(r);
                }
                Err(e) => {
                    log::error!("update check: {e:#}");
                    u.note = format!("Update check failed: {e}");
                }
            }
            ctx.request_repaint();
        });
    }

    fn install_update(&self, release: update::Release, ctx: &egui::Context) {
        log::info!("pressed: install update {}", release.tag_name);
        let state = self.updates.clone();
        let ctx = ctx.clone();
        {
            let mut u = state.lock().unwrap();
            (u.busy, u.note) = (true, "Downloading the update...".into());
        }
        std::thread::spawn(move || {
            let result = update::install(&release);
            let mut u = state.lock().unwrap();
            u.busy = false;
            match result {
                Ok(()) => u.installed = true,
                Err(e) => {
                    log::error!("update: {e:#}");
                    u.note = format!("Update failed: {e:#}");
                }
            }
            ctx.request_repaint();
        });
    }

    /// Patch notes, and the button that installs a newer version.
    fn update_window(&mut self, ctx: &egui::Context) {
        let (release, note, busy, installed) = {
            let u = self.updates.lock().unwrap();
            (u.release.clone(), u.note.clone(), u.busy, u.installed)
        };
        if installed {
            // This runs every frame until the window closes: start the new copy once.
            self.updates.lock().unwrap().installed = false;
            // Releases the capture card before the new copy asks for it.
            self.restart(ctx);
            return;
        }
        let Some(release) = release else { return };
        // Offer a newer version once per start.
        if release.is_newer() && !self.offered {
            (self.offered, self.show_update) = (true, true);
        }
        let t = ctx.animate_bool_with_time(Id::new("update"), self.show_update, 0.2);
        if t <= 0.0 {
            return;
        }
        egui::Area::new(Id::new("update window"))
            .anchor(Align2::CENTER_CENTER, vec2(0.0, (1.0 - t) * 24.0))
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                ui.set_opacity(t);
                card().inner_margin(20.0).show(ui, |ui| {
                    ui.set_width(420.0);
                    let newer = release.is_newer();
                    let title = if newer { "Update available" } else { "What's new" };
                    ui.label(RichText::new(title).size(20.0).strong());
                    caption(ui, &format!("{}  (you have v{})", release.tag_name, update::VERSION));
                    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        for line in release.body.as_deref().unwrap_or("No notes.").lines() {
                            match line.strip_prefix("## ") {
                                Some(head) => ui.label(RichText::new(head).strong()),
                                None => ui.label(line.replace("- ", "•  ").replace("**", "")),
                            };
                        }
                    });
                    if busy || note.starts_with("Update failed") {
                        caption(ui, &note);
                    }
                    if note.starts_with("Update failed") {
                        self.copy_log_button(ui);
                    }
                    ui.horizontal(|ui| {
                        if newer && ui.add_enabled(!busy, egui::Button::new("Install and restart")).clicked() {
                            self.install_update(release.clone(), ctx);
                        }
                        if ui.button(if newer { "Later" } else { "Close" }).clicked() {
                            self.show_update = false;
                        }
                    });
                });
            });
    }

    fn start_engine(&mut self, ctx: &egui::Context) {
        let Some(libs) = self.libs.clone() else { return };
        let repaint = ctx.clone();
        self.engine = Some(Engine::start(libs, self.settings.clone(), move || repaint.request_repaint()));
        self.audio_key.clear();
    }

    fn save(&mut self) {
        let _ = std::fs::create_dir_all(install::data_dir());
        if let Ok(json) = serde_json::to_vec_pretty(&self.settings) {
            let _ = std::fs::write(settings_path(), json);
        }
        if let Some(engine) = &mut self.engine {
            engine.update(&self.settings);
        }
    }

    /// What the app is doing right now, for the report.
    fn state(&self) -> String {
        let mut text = format!("Settings: {:?}\n", self.settings);
        text += &format!("Capture devices: {:?}\nSound inputs: {:?}\n", self.devices, self.inputs);
        if let Some(engine) = &self.engine {
            let status = engine.shared.status.lock().unwrap().clone();
            let (modes, used) = engine.shared.modes.lock().unwrap().clone();
            text += &format!("Capture mode: {used} of {modes:?}\n");
            text += &format!("Screen: {} Hz, {} lines\n", engine.shared.refresh.load(Relaxed), engine.shared.screen.load(Relaxed));
            text += &format!("Messages: capture [{}] AI [{}] sound [{}]\n", status.capture, status.ai, self.audio_note);
            text += &figures(&engine.shared.stats.lock().unwrap());
        }
        if let Some(test) = self.test_result.lock().unwrap().as_deref() {
            text += &format!("\nSelf-test: {test}");
        }
        text
    }

    fn copy_log_button(&mut self, ui: &mut egui::Ui) {
        let fresh = self.copied.is_some_and(|t| t.elapsed().as_secs() < 3);
        if ui.button(if fresh { "Copied. Paste it to the developer" } else { "Copy log" }).clicked() {
            self.copy_log(ui.ctx());
        }
    }

    fn copy_log(&mut self, ctx: &egui::Context) {
        log::info!("pressed: copy log");
        if let Some(audio) = &self.audio {
            log::info!("{}", audio.summary());
        }
        ctx.copy_text(diag::report(&self.state()));
        self.copied = Some(Instant::now());
    }

    /// Notes changes as they happen, and the figures once a minute.
    fn record(&mut self, ctx: &egui::Context) {
        // Once the mouse is let go, so dragging a slider writes one line.
        if self.settings != self.logged_settings && !ctx.input(|i| i.pointer.any_down()) {
            log::info!("settings changed: {:?}", self.settings);
            self.logged_settings = self.settings.clone();
        }
        let Some(engine) = &self.engine else { return };
        // What the user is looking at. Window size only once the mouse is let go.
        if !ctx.input(|i| i.pointer.any_down()) {
            let view = ctx.input(|i| {
                let v = i.viewport();
                let size = i.screen_rect().size() * i.pixels_per_point();
                format!(
                    "window {:.0}x{:.0}, fullscreen {}, minimised {}, focused {}",
                    size.x,
                    size.y,
                    v.fullscreen.unwrap_or(false),
                    v.minimized.unwrap_or(false),
                    v.focused.unwrap_or(true)
                )
            });
            let view = format!(
                "{view}, settings panel {}, compare {}, screen {} Hz {} lines",
                self.show_settings,
                self.compare,
                engine.shared.refresh.load(Relaxed),
                engine.shared.screen.load(Relaxed)
            );
            if view != self.logged_view {
                log::info!("view: {view}");
                self.logged_view = view;
            }
        }
        // Stutters are over too quickly for the once-a-minute figures.
        if self.hitched.elapsed().as_secs() >= 10 {
            self.hitched = Instant::now();
            let h = std::mem::take(&mut engine.shared.stats.lock().unwrap().hitches);
            if h.late_input + h.late_output + h.repeated + h.raw_late + h.quiet + h.unready + h.undrawn + h.unseen > 0 {
                log::info!(
                    "stutter, last 10 s: {} late captured frames (worst {:.0} ms), {} late shown frames (worst {:.0} ms), {} captured frames identical to the one before; from the device: {} frames, {} late, pictures sent once/twice/3+ times: {}/{}/{}, {} taken on small movement; {} not ready in time (worst {:.0} ms over), {} drawn late (worst {:.0} ms over), {} never drawn",
                    h.late_input,
                    h.worst_input,
                    h.late_output,
                    h.worst_output,
                    h.repeated,
                    h.raw,
                    h.raw_late,
                    h.runs[0],
                    h.runs[1],
                    h.runs[2],
                    h.quiet,
                    h.unready,
                    h.worst_unready,
                    h.undrawn,
                    h.worst_undrawn,
                    h.unseen
                );
            }
        }
        let status = engine.shared.status.lock().unwrap().clone();
        let now = format!("capture [{}] AI [{}] sound [{}]", status.capture, status.ai, self.audio_note);
        if now != self.logged_status {
            log::info!("status: {now}");
            self.logged_status = now;
        }
        let every = self.logged.elapsed().as_secs() >= 60;
        // An early line too, so a short session still has figures.
        let early = self.started.elapsed().as_secs() < 12 && self.logged.elapsed().as_secs() >= 10;
        if every || early {
            self.logged = Instant::now();
            log::info!("{}", figures(&engine.shared.stats.lock().unwrap()));
            if let Some(audio) = &self.audio {
                log::info!("{}", audio.summary());
            }
        }
    }

    /// Closes the card and starts a fresh copy of the app.
    fn restart(&mut self, ctx: &egui::Context) {
        log::info!("restarting");
        self.audio = None;
        self.engine = None;
        if let Err(e) = update::restart() {
            log::error!("restart: {e:#}");
        }
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    fn update_audio(&mut self) {
        let key = format!("{}|{}", self.settings.audio, self.settings.device);
        // A failed stream is reopened, at most every two seconds.
        if self.audio.as_ref().is_some_and(|a| a.failed.load(Relaxed)) && self.audio_opened.elapsed().as_secs() >= 2 {
            self.audio_key.clear();
        }
        if key != self.audio_key {
            self.audio_opened = Instant::now();
            self.audio_key = key;
            self.audio = None;
            self.audio_note.clear();
            let name = match self.settings.audio.as_str() {
                "none" => None,
                "auto" => {
                    let found = match_audio(&self.settings.device, &self.inputs);
                    if found.is_none() && self.settings.device != TEST_PATTERN {
                        self.audio_note = "No matching sound input found. Pick one in Settings.".into();
                    }
                    found
                }
                other => Some(other.to_string()),
            };
            if let Some(name) = name {
                match audio::Audio::open(&name) {
                    Ok(a) => self.audio = Some(a),
                    Err(e) => {
                        log::error!("sound passthrough: {e:#}");
                        self.audio_note = format!("Sound is off: {e}");
                    }
                }
            }
        }
        if let (Some(audio), Some(engine)) = (&self.audio, &self.engine) {
            let delay = if self.settings.av_sync { engine.shared.stats.lock().unwrap().total.mean() / 1000.0 } else { 0.0 };
            let volume = if self.settings.mute { 0.0 } else { self.settings.volume as f32 / 100.0 };
            audio.set(delay, self.settings.audio_offset_ms as f64 / 1000.0, volume);
        }
    }

    fn toggle_fullscreen(&self, ctx: &egui::Context) {
        let full = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!full));
    }

    fn keys(&mut self, ctx: &egui::Context) {
        let (f, f1, esc, p, c, m) = ctx.input(|i| {
            use egui::Key;
            (
                i.key_pressed(Key::F11) || i.key_pressed(Key::F),
                i.key_pressed(Key::F1) || i.key_pressed(Key::S),
                i.key_pressed(Key::Escape),
                i.key_pressed(Key::P),
                i.key_pressed(Key::C),
                i.key_pressed(Key::M),
            )
        });
        if f {
            self.toggle_fullscreen(ctx);
        }
        if f1 {
            self.show_settings = !self.show_settings;
        }
        if esc {
            if self.show_settings {
                self.show_settings = false;
            } else {
                ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
            }
        }
        if p {
            self.settings.show_stats = !self.settings.show_stats;
            self.save();
        }
        if c {
            self.compare = !self.compare;
        }
        if m {
            self.settings.mute = !self.settings.mute;
            self.save();
        }
    }

    fn video_area(&mut self, ui: &mut egui::Ui) {
        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0.0, Color32::BLACK);
        let response = ui.interact(full, Id::new("video"), Sense::click_and_drag());
        if response.double_clicked() {
            self.toggle_fullscreen(ui.ctx());
        } else if response.clicked() && self.show_settings {
            self.show_settings = false;
        }
        let size = self.video.lock().unwrap().size();
        let Some((w, h)) = size else { return };
        let scale = (full.width() / w as f32).min(full.height() / h as f32);
        let rect = Rect::from_center_size(full.center(), vec2(w as f32, h as f32) * scale);
        if self.compare && response.dragged() {
            if let Some(p) = response.interact_pointer_pos() {
                self.split = ((p.x - rect.left()) / rect.width()).clamp(0.02, 0.98);
            }
        }
        let video = self.video.clone();
        let split = self.compare.then_some(self.split);
        ui.painter().add(egui::PaintCallback {
            rect,
            callback: Arc::new(eframe::egui_glow::CallbackFn::new(move |info, painter| {
                video.lock().unwrap().paint(painter.gl(), info.viewport_in_pixels(), split);
            })),
        });
        if self.compare {
            let x = rect.left() + rect.width() * self.split;
            let p = ui.painter();
            p.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(2.0, ACCENT));
            p.circle_filled(pos2(x, rect.center().y), 9.0, ACCENT);
            for (text, dx, align) in [("Original", -12.0, Align2::RIGHT_BOTTOM), ("Enhanced", 12.0, Align2::LEFT_BOTTOM)] {
                p.text(pos2(x + dx, rect.bottom() - 86.0), align, text, FontId::proportional(15.0), TEXT);
            }
        }
    }

    fn status_pill(&self, ctx: &egui::Context, alpha: f32) {
        let Some(engine) = &self.engine else { return };
        let stats = engine.shared.stats.lock().unwrap();
        if stats.source.0 == 0 || alpha <= 0.0 {
            return;
        }
        let text = format!(
            "{}p  →  {}p    {:.0} fps    {:.0} ms",
            stats.source.1,
            stats.output.1,
            stats.output_gap.fps(),
            stats.total.mean()
        );
        drop(stats);
        egui::Area::new(Id::new("pill")).anchor(Align2::LEFT_TOP, vec2(14.0, 14.0)).interactable(false).show(ctx, |ui| {
            ui.set_opacity(alpha);
            card().show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (dot, _) = ui.allocate_exact_size(vec2(9.0, 18.0), Sense::hover());
                    ui.painter().circle_filled(dot.center(), 4.0, ACCENT);
                    ui.add(egui::Label::new(RichText::new(text).size(13.0)).extend());
                });
            });
        });
    }

    fn performance(&self, ctx: &egui::Context) {
        let t = ctx.animate_bool_with_time(Id::new("perf"), self.settings.show_stats, 0.2);
        let Some(engine) = &self.engine else { return };
        if t <= 0.0 {
            return;
        }
        egui::Area::new(Id::new("performance"))
            .anchor(Align2::LEFT_TOP, vec2(14.0 - (1.0 - t) * 40.0, 62.0))
            .show(ctx, |ui| {
                ui.set_opacity(t);
                card().show(ui, |ui| {
                    ui.set_width(250.0);
                    let s = engine.shared.stats.lock().unwrap();
                    metric(ui, "OUTPUT", format!("{:.0}", s.output_gap.fps()), "fps", s.output_gap.values());
                    metric(ui, "INPUT", format!("{:.0}", s.input_gap.fps()), "fps", s.input_gap.values());
                    metric(ui, "AI PROCESSING", format!("{:.1}", s.ai.mean()), "ms", s.ai.values());
                    metric(ui, "DELAY, CAPTURE TO DRAW", format!("{:.1}", s.total.mean()), "ms", s.total.values());
                    caption(
                        ui,
                        &format!(
                            "Slowest 1% of frame gaps: {:.1} ms\nSkipped: {} captured, {} output\n{}x{}  →  {}x{}",
                            s.output_gap.percentile(0.99),
                            s.skipped_input,
                            s.skipped_output,
                            s.source.0,
                            s.source.1,
                            s.output.0,
                            s.output.1
                        ),
                    );
                    if let Some(a) = &self.audio {
                        caption(ui, &format!("Sound buffer: {:.0} ms", a.buffered_ms()));
                    }
                    caption(ui, "From receiving a frame to drawing it, not console to screen.");
                });
            });
    }

    fn toolbar(&mut self, ctx: &egui::Context, alpha: f32) {
        if alpha <= 0.0 {
            return;
        }
        egui::Area::new(Id::new("toolbar"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -16.0 + (1.0 - alpha) * 30.0))
            .show(ctx, |ui| {
                ui.set_opacity(alpha);
                card().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if tool(ui, "Settings", self.show_settings) {
                            self.show_settings = !self.show_settings;
                        }
                        if tool(ui, "Performance", self.settings.show_stats) {
                            self.settings.show_stats = !self.settings.show_stats;
                            self.save();
                        }
                        if tool(ui, "Compare", self.compare) {
                            self.compare = !self.compare;
                        }
                        if tool(ui, if self.settings.mute { "Muted" } else { "Mute" }, self.settings.mute) {
                            self.settings.mute = !self.settings.mute;
                            self.save();
                        }
                        let full = ui.input(|i| i.viewport().fullscreen.unwrap_or(false));
                        if tool(ui, "Fullscreen", full) {
                            self.toggle_fullscreen(ui.ctx());
                        }
                    });
                });
            });
    }

    fn settings_panel(&mut self, ctx: &egui::Context) {
        let t = ctx.animate_bool_with_time(Id::new("settings"), self.show_settings, 0.22);
        if t <= 0.0 {
            return;
        }
        let eased = 1.0 - (1.0 - t).powi(3);
        let screen = ctx.screen_rect();
        let before = self.settings.clone();
        let mut rescan = false;
        let mut test = false;
        egui::Area::new(Id::new("panel"))
            .fixed_pos(pos2(screen.right() - PANEL * eased, screen.top()))
            .constrain(false)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new().fill(CARD).inner_margin(16.0).show(ui, |ui| {
                    ui.set_width(PANEL - 32.0);
                    ui.set_height(screen.height() - 32.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Settings").size(20.0).strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Close").clicked() {
                                self.show_settings = false;
                            }
                        });
                    });
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        ui.set_width(PANEL - 44.0);
                        self.source_settings(ui, &mut rescan);
                        self.preset_settings(ui);
                        self.picture_settings(ui);
                        self.sound_settings(ui);

                        heading(ui, "Display");
                        switch(ui, "VSync (after restart)", &mut self.settings.vsync);
                        switch(ui, "Lower settings if the GPU is too slow", &mut self.settings.auto_reduce);

                        heading(ui, "Updates");
                        switch(ui, "Check for updates at start", &mut self.settings.check_updates);
                        ui.horizontal(|ui| {
                            if ui.button("Check now").clicked() {
                                self.offered = false;
                                self.check_for_update(ctx);
                            }
                            let known = self.updates.lock().unwrap().release.is_some();
                            if ui.add_enabled(known, egui::Button::new("Patch notes")).clicked() {
                                self.show_update = true;
                            }
                        });
                        let note = self.updates.lock().unwrap().note.clone();
                        caption(ui, &format!("Version {}. {note}", update::VERSION));

                        heading(ui, "Help");
                        caption(ui, "Something wrong? Copy the log and send it to the developer.");
                        self.copy_log_button(ui);
                        ui.horizontal(|ui| {
                            test = ui.button("Self-test").clicked();
                            if ui.button("Open log folder").clicked() {
                                let _ = std::process::Command::new("explorer").arg(install::data_dir()).spawn();
                            }
                        });
                        if let Some(result) = self.test_result.lock().unwrap().as_deref() {
                            caption(ui, result);
                        }
                        caption(ui, "Keys: F fullscreen, S settings, P performance, C compare, M mute.");
                    });
                });
            });
        if rescan {
            log::info!("pressed: rescan devices");
            self.devices = capture::devices();
            self.inputs = audio::inputs();
            self.audio_key.clear();
            if let Some(engine) = &mut self.engine {
                engine.restart_capture();
            }
        }
        if test {
            self.run_self_test(ctx);
        }
        if self.settings != before {
            // Choosing an upscale or clean-up setting asks to try it again.
            let (scale, cleanup) = (self.settings.scale, self.settings.cleanup);
            let turned_on = (scale, cleanup) != (before.scale, before.cleanup) && (scale > 0 || cleanup > 0);
            if turned_on && engine::upscaling_blocked() && !engine::gpu_broken() {
                engine::retry_upscaling();
            }
            if self.settings.device != before.device {
                self.settings.mode.clear();
                if let Some(e) = &self.engine {
                    *e.shared.modes.lock().unwrap() = Default::default();
                }
            }
            self.save();
        }
    }

    fn source_settings(&mut self, ui: &mut egui::Ui, rescan: &mut bool) {
        heading(ui, "Source");
        egui::ComboBox::from_id_salt("device")
            .width(ui.available_width())
            .selected_text(self.settings.device.clone())
            .show_ui(ui, |ui| {
                for d in self.devices.iter().map(String::as_str).chain([TEST_PATTERN]) {
                    ui.selectable_value(&mut self.settings.device, d.to_string(), d);
                }
            });
        let (modes, used) = self.engine.as_ref().map(|e| e.shared.modes.lock().unwrap().clone()).unwrap_or_default();
        if !modes.is_empty() {
            egui::ComboBox::from_id_salt("mode")
                .width(ui.available_width())
                .selected_text(if self.settings.mode.is_empty() { used } else { self.settings.mode.clone() })
                .show_ui(ui, |ui| {
                    for m in &modes {
                        ui.selectable_value(&mut self.settings.mode, m.clone(), m);
                    }
                });
        }
        *rescan = ui.button("Rescan devices").clicked();
    }

    fn preset_settings(&mut self, ui: &mut egui::Ui) {
        heading(ui, "Frame rate");
        caption(ui, "What your game runs at, and what you want to see");
        let s = &mut self.settings;
        ui.horizontal_wrapped(|ui| {
            for (label, thirty, multiplier) in
                [("30 → 60", true, 2), ("30 → 90", true, 3), ("30 → 120", true, 4), ("60 → 120", false, 2), ("Lowest delay", false, 1)]
            {
                let chosen = s.game_30 == thirty && s.multiplier == multiplier;
                if ui.selectable_label(chosen, label).clicked() {
                    preset(s, thirty, multiplier);
                }
            }
        });
        switch(ui, "30 fps game (drop repeats)", &mut s.game_30);
        let (game_30, multiplier) = (s.game_30, s.multiplier);
        let refresh = self.engine.as_ref().map_or(0, |e| e.shared.refresh.load(Relaxed));
        let output = if game_30 { 30 } else { 60 } * multiplier;
        // A screen that is not a multiple of the frame rate shows some frames longer than others.
        if multiplier > 1 && refresh > 0 && (refresh + 1) % output > 2 {
            caption(ui, &format!("{output} fps does not divide evenly into your {refresh} Hz screen, so motion can judder."));
        }
        let mode = self.engine.as_ref().map(|e| e.shared.modes.lock().unwrap().1.clone()).unwrap_or_default();
        if game_30 && mode.contains("@ 30 fps") {
            caption(ui, "Tip: pick a 60 fps capture mode above. At 30 fps the card can repeat or miss game frames.");
        }
    }

    fn picture_settings(&mut self, ui: &mut egui::Ui) {
        let source = self.engine.as_ref().map(|e| e.shared.stats.lock().unwrap().source).unwrap_or_default();
        let self_screen = self.engine.as_ref().map_or(0, |e| e.shared.screen.load(Relaxed));
        let s = &mut self.settings;
        heading(ui, "AI upscaling (optional)");
        let screen = self_screen;
        if screen > 0 && source.1 > 0 && fill_screen(screen, source.1) > 0 && ui.button("Fill my screen").clicked() {
            s.scale = fill_screen(screen, source.1);
        }
        let names: Vec<&str> = SCALES.iter().map(|x| x.1).collect();
        segmented(ui, "scale", &names, &mut s.scale);
        if source.0 > 0 {
            let used = fit_scale(s.scale, source.0, source.1);
            let (w, h) = scaled(used, source.0, source.1);
            let limit = if used != s.scale { " (4K limit)" } else { "" };
            caption(ui, &format!("{}x{}  →  {w}x{h}{limit}", source.0, source.1));
        }
        caption(ui, "Quality");
        segmented(ui, "quality", &QUALITY, &mut s.quality);
        if s.scale > 0 {
            switch(ui, "Natural look", &mut s.natural);
            caption(ui, "NVIDIA's model for clean sources. Turn it off for a stronger, processed look.");
        }
        if s.scale == 0 || (source.0 > 0 && fit_scale(s.scale, source.0, source.1) == 0) {
            caption(ui, "Clean up at the same resolution");
            segmented(ui, "cleanup", &CLEANUP, &mut s.cleanup);
        }

        heading(ui, "Frame generation");
        let mut index = s.multiplier as usize - 1;
        segmented(ui, "multiplier", &["Off", "2x", "3x", "4x"], &mut index);
        s.multiplier = index as u32 + 1;
        if s.multiplier > 1 {
            caption(ui, "Quality");
            segmented(ui, "fg_quality", &FG_QUALITY, &mut s.fg_quality);
            switch(ui, "Generate before upscaling (lighter)", &mut s.fg_first);
            switch(ui, "Smooth pacing", &mut s.smooth);
            caption(ui, "Evens out frames that arrive unevenly. Adds about 17 ms of delay.");
        }
    }

    fn sound_settings(&mut self, ui: &mut egui::Ui) {
        heading(ui, "Sound");
        let s = &mut self.settings;
        let shown = match s.audio.as_str() {
            "auto" => "Automatic (match the capture device)",
            "none" => "None",
            other => other,
        }
        .to_string();
        egui::ComboBox::from_id_salt("audio").width(ui.available_width()).selected_text(shown).show_ui(ui, |ui| {
            ui.selectable_value(&mut s.audio, "auto".into(), "Automatic (match the capture device)");
            ui.selectable_value(&mut s.audio, "none".into(), "None");
            for name in &self.inputs {
                ui.selectable_value(&mut s.audio, name.clone(), name);
            }
        });
        ui.spacing_mut().slider_width = 156.0;
        ui.add(egui::Slider::new(&mut s.volume, 0..=150).suffix("%").text("Volume"));
        switch(ui, "Mute", &mut s.mute);
        switch(ui, "Sync sound to picture automatically", &mut s.av_sync);
        ui.add(egui::Slider::new(&mut s.audio_offset_ms, -100..=200).suffix(" ms").text("Offset"));
    }

    /// Runs in the background so the window stays responsive.
    fn run_self_test(&mut self, ctx: &egui::Context) {
        if self.testing {
            return;
        }
        log::info!("pressed: self-test");
        self.testing = true;
        // The test needs the GPU to itself; the engine restarts when it is done.
        let engine = self.engine.take();
        let libs = self.libs.clone();
        let result = self.test_result.clone();
        *result.lock().unwrap() = Some("Running self-test...".into());
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            drop(engine);
            let text = std::panic::catch_unwind(|| match libs.map(|l| crate::nv::Runtime::load(&l)) {
                Some(Ok(rt)) => crate::engine::self_test(&rt).0,
                Some(Err(e)) => format!("Self-test FAILED: {e:#}"),
                None => "NVIDIA's files are not installed.".into(),
            })
            .unwrap_or_else(|_| "Self-test crashed, see the log.".into());
            *result.lock().unwrap() = Some(text);
            ctx.request_repaint();
        });
    }

    fn notices(&mut self, ctx: &egui::Context) {
        let Some(engine) = &self.engine else { return };
        let status = engine.shared.status.lock().unwrap().clone();
        let audio_note = self.audio_note.clone();
        let lines: Vec<&str> = [status.capture.as_str(), status.ai.as_str(), audio_note.as_str()]
            .into_iter()
            .filter(|l| !l.is_empty())
            .collect();
        if status.loading {
            egui::Area::new(Id::new("loading")).anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0)).show(ctx, |ui| {
                card().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().color(ACCENT).size(20.0));
                        ui.add(egui::Label::new("Loading AI models").extend());
                    });
                });
            });
        }
        let (broken, blocked) = (engine::gpu_broken(), engine::upscaling_blocked());
        let (mut restart, mut retry) = (false, false);
        if !lines.is_empty() {
            egui::Area::new(Id::new("notices")).anchor(Align2::CENTER_TOP, vec2(0.0, 58.0)).show(ctx, |ui| {
                card().show(ui, |ui| {
                    ui.set_max_width((ctx.screen_rect().width() - 80.0).min(560.0));
                    for line in lines {
                        ui.label(RichText::new(line).size(13.0).color(WARN));
                    }
                    ui.horizontal(|ui| {
                        self.copy_log_button(ui);
                        if broken {
                            restart = ui.button("Restart now").clicked();
                        } else if blocked {
                            retry = ui.button("Try upscaling again").clicked();
                        }
                    });
                });
            });
        }
        if retry {
            engine::retry_upscaling();
        }
        if restart {
            self.restart(ctx);
        }
    }

    /// First run: ask before downloading NVIDIA's files.
    fn setup_screen(&mut self, ctx: &egui::Context) {
        let finished = self.download.lock().unwrap().result.clone();
        if let Some(Ok(libs)) = &finished {
            self.libs = Some(libs.clone());
            self.start_engine(ctx);
            return;
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() - 300.0).max(20.0) / 2.0);
                ui.label(RichText::new("CaptureBoost").size(34.0).strong());
                ui.label(RichText::new("One download before the first start").color(MUTED));
                ui.add_space(18.0);
                ui.set_max_width(460.0);
                ui.label(
                    "NVIDIA's video effects (about 420 MB) will be downloaded from pypi.nvidia.com. \
                     NVIDIA's license terms apply; copies are saved next to the files.",
                );
                if install::missing_vc_runtime() {
                    ui.add_space(8.0);
                    ui.colored_label(WARN, "Install the Microsoft Visual C++ 2015-2022 x64 runtime first, then reopen.");
                    ui.hyperlink("https://aka.ms/vs/17/release/vc_redist.x64.exe");
                }
                ui.add_space(18.0);
                let d = self.download.lock().unwrap();
                if d.running {
                    let fraction = if d.total > 0 { d.done as f32 / d.total as f32 } else { 0.0 };
                    ui.add(egui::ProgressBar::new(fraction).fill(ACCENT.gamma_multiply(0.7)).show_percentage());
                    caption(ui, &d.step);
                    ctx.request_repaint_after(Duration::from_millis(100));
                    return;
                }
                if let Some(Err(e)) = &d.result {
                    ui.colored_label(WARN, e);
                }
                let failed = matches!(d.result, Some(Err(_)));
                drop(d);
                if failed {
                    self.copy_log_button(ui);
                }
                if ui.add(egui::Button::new(RichText::new("Download and start").size(16.0))).clicked() {
                    *self.download.lock().unwrap() = Download { running: true, ..Default::default() };
                    let state = self.download.clone();
                    std::thread::spawn(move || {
                        let progress = state.clone();
                        let result = install::install(move |done, total, step| {
                            let mut d = progress.lock().unwrap();
                            (d.done, d.total, d.step) = (done, total, step.into());
                        });
                        if let Err(e) = &result {
                            log::error!("install: {e:#}");
                        }
                        let mut d = state.lock().unwrap();
                        d.running = false;
                        d.result = Some(result.map_err(|e| format!("{e:#}")));
                    });
                }
            });
        });
    }

    fn screen_refresh(&mut self, frame: &eframe::Frame) {
        if self.checked_screen.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.checked_screen = Instant::now();
        if let (Some(engine), Some((hz, height))) = (&self.engine, screen_mode(frame)) {
            engine.shared.refresh.store(hz, Relaxed);
            engine.shared.screen.store(height, Relaxed);
        }
    }

    fn automate(&mut self, ctx: &egui::Context) {
        let elapsed = self.started.elapsed().as_secs_f64();
        if self.automation.copy_log && elapsed > 8.0 {
            self.automation.copy_log = false;
            self.copy_log(ctx);
            println!("--- log copied");
        }
        if self.automation.self_test && elapsed > 6.0 {
            self.automation.self_test = false;
            println!("--- self-test started");
            self.run_self_test(ctx);
        }
        let step = (elapsed / 6.0) as u64;
        if self.automation.cycle && step != self.cycled {
            self.cycled = step;
            let s = &mut self.settings;
            match step % 8 {
                1 => (s.scale, s.multiplier) = (3, 2),
                2 => (s.scale, s.multiplier) = (5, 4),
                3 => (s.scale, s.multiplier, s.cleanup) = (0, 1, 1),
                4 => (s.scale, s.multiplier, s.fg_first) = (2, 3, true),
                5 => s.device = TEST_PATTERN.into(),
                6 => s.device = self.devices.first().cloned().unwrap_or_default(),
                7 => self.compare = !self.compare,
                _ => ctx.send_viewport_cmd(ViewportCommand::Fullscreen(step % 16 == 8)),
            }
            let s = self.settings.clone();
            println!("--- step {step}: {} scale={} x{} cleanup={}", s.device, s.scale, s.multiplier, s.cleanup);
            if let Some(engine) = &mut self.engine {
                engine.update(&s);
            }
        }
        if let Some(seconds) = self.automation.bench {
            if self.last_report.elapsed() > Duration::from_secs(2) || elapsed > seconds {
                self.last_report = Instant::now();
                if let Some(e) = &self.engine {
                    let s = e.shared.stats.lock().unwrap();
                    let status = e.shared.status.lock().unwrap().clone();
                    println!(
                        "t={elapsed:.0}s in={:.1} out={:.1} gap_p99={:.1}ms ai={:.1}ms delay={:.1}ms convert={:.1}ms total={:.1}ms skipped={}/{} {:?}->{:?} full={} [{}|{}]",
                        s.input_gap.fps(), s.output_gap.fps(), s.output_gap.percentile(0.99), s.ai.mean(), s.delay.mean(), s.convert.mean(), s.total.mean(),
                        s.skipped_input, s.skipped_output, s.source, s.output,
                        ctx.input(|i| i.viewport().fullscreen.unwrap_or(false)), status.capture, status.ai
                    );
                }
            }
            if elapsed > seconds {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        if let Some(path) = self.automation.screenshot.clone() {
            if elapsed > self.automation.after && !self.shot_requested {
                self.shot_requested = true;
                ctx.send_viewport_cmd(ViewportCommand::Screenshot(Default::default()));
            }
            let image = ctx.input(|i| {
                i.events.iter().find_map(|e| match e {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
            });
            if let Some(image) = image {
                if let Err(e) = save_png(&path, &image) {
                    log::error!("screenshot: {e:#}");
                }
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

fn save_png(path: &std::path::Path, image: &egui::ColorImage) -> anyhow::Result<()> {
    let mut encoder = png::Encoder::new(std::fs::File::create(path)?, image.size[0] as u32, image.size[1] as u32);
    encoder.set_color(png::ColorType::Rgba);
    let bytes: Vec<u8> = image.pixels.iter().flat_map(|p| [p.r(), p.g(), p.b(), 255]).collect();
    encoder.write_header()?.write_image_data(&bytes)?;
    Ok(())
}

fn figures(s: &engine::Stats) -> String {
    format!(
        "figures: in {:.1} fps, out {:.1} fps, AI {:.1} ms, delay {:.1} ms, convert {:.1} ms, worst gap {:.1} ms, skipped {}/{}, {:?} -> {:?}",
        s.input_gap.fps(),
        s.output_gap.fps(),
        s.ai.mean(),
        s.total.mean(),
        s.convert.mean(),
        s.output_gap.percentile(0.99),
        s.skipped_input,
        s.skipped_output,
        s.source,
        s.output
    )
}

fn card() -> egui::Frame {
    egui::Frame::new().fill(CARD).corner_radius(14.0).inner_margin(10.0).stroke(Stroke::new(1.0, LINE))
}

/// Paints the Windows title bar black so it runs into the picture. Windows 10 only gets dark mode.
fn dark_title_bar(window: &impl raw_window_handle::HasWindowHandle) {
    use raw_window_handle::RawWindowHandle;
    use windows::Win32::Foundation::{BOOL, COLORREF, HWND};
    use windows::Win32::Graphics::Dwm::*;
    let Ok(handle) = window.window_handle() else { return };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else { return };
    let hwnd = HWND(handle.hwnd.get() as *mut _);
    fn set<T>(hwnd: HWND, attribute: DWMWINDOWATTRIBUTE, value: T) {
        // Older Windows refuses what it does not know, which is fine.
        let _ = unsafe { DwmSetWindowAttribute(hwnd, attribute, &value as *const T as *const _, std::mem::size_of::<T>() as u32) };
    }
    set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, BOOL(1));
    set(hwnd, DWMWA_CAPTION_COLOR, COLORREF(0));
    set(hwnd, DWMWA_BORDER_COLOR, COLORREF(0x0026_1e1c));
    set(hwnd, DWMWA_TEXT_COLOR, COLORREF(0x00a8_a09c));
}

/// Refresh rate and height of the screen the window is on.
fn screen_mode(frame: &eframe::Frame) -> Option<(u32, u32)> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::*;
    let RawWindowHandle::Win32(handle) = frame.window_handle().ok()?.as_raw() else { return None };
    unsafe {
        let monitor = MonitorFromWindow(HWND(handle.hwnd.get() as *mut _), MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(monitor, &mut info.monitorInfo).as_bool() {
            return None;
        }
        let mut mode = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        let device = windows::core::PCWSTR(info.szDevice.as_ptr());
        EnumDisplaySettingsW(device, ENUM_CURRENT_SETTINGS, &mut mode).as_bool().then_some((mode.dmDisplayFrequency, mode.dmPelsHeight))
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.automate(ctx);
        if self.libs.is_none() {
            self.setup_screen(ctx);
            return;
        }
        if let Some(new) = self.engine.as_ref().and_then(Engine::take_frame) {
            self.video.lock().unwrap().frame = Some(new);
        }
        if let Some(engine) = &self.engine {
            engine.drawn(self.video.lock().unwrap().drawn.drain(..));
        }
        if self.testing && self.test_result.lock().unwrap().as_deref() != Some("Running self-test...") {
            self.testing = false;
            self.start_engine(ctx);
        }
        self.screen_refresh(frame);
        self.record(ctx);
        self.update_audio();
        self.keys(ctx);

        if ctx.input(|i| i.pointer.delta() != egui::Vec2::ZERO || i.pointer.any_down()) {
            self.last_activity = Instant::now();
        }
        // Controls fade away while you watch.
        let awake = self.show_settings || self.automation.screenshot.is_some() || self.last_activity.elapsed().as_secs_f32() < 2.5;
        let alpha = ctx.animate_bool_with_time(Id::new("chrome"), awake, 0.25);
        if !awake && ctx.input(|i| i.viewport().fullscreen.unwrap_or(false)) {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }

        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| self.video_area(ui));
        self.status_pill(ctx, if self.settings.show_stats { 1.0 } else { alpha });
        self.performance(ctx);
        self.notices(ctx);
        self.toolbar(ctx, if self.show_settings { 0.0 } else { alpha });
        self.settings_panel(ctx);
        self.update_window(ctx);
        // Keeps the figures and the fade timer moving even if no video arrives.
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.audio = None;
        self.engine = None;
        // A run without this line ended in a crash or was killed.
        log::info!("closed normally");
    }
}
