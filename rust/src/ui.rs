//! The single window: the picture, and an island of controls at its top.

use crate::engine::{Engine, TEST_PATTERN};
use crate::island::{Block, Content, Event, Head, Island, Slider, Tile};
use crate::logic::*;
use crate::video::Video;
use crate::widgets::*;
use crate::{audio, capture, diag, engine, install, update};
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, Id, Key, Rect, Sense, Stroke, Ui, ViewportCommand};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
    /// Open the island on this view, for screenshots.
    pub screen: Option<String>,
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

#[derive(Clone, Copy, PartialEq, Debug)]
enum View {
    Picture,
    Sound,
    Source,
    Help,
    Rate,
    MoreRates,
    Sharpness,
    More,
    Fine,
    FgQuality,
    Quality,
    Cleanup,
    SoundMore,
    SoundFrom,
    Device,
    Mode,
    Stats,
    App,
    Update,
}

/// The four sections, in the order of their icons.
const TABS: [View; 4] = [View::Picture, View::Sound, View::Source, View::Help];

impl View {
    /// What Back leads to; the four sections have nothing behind them.
    fn parent(self) -> Option<View> {
        use View::*;
        match self {
            Picture | Sound | Source | Help => None,
            Rate | Sharpness | More => Some(Picture),
            MoreRates => Some(Rate),
            Fine | FgQuality => Some(More),
            Quality | Cleanup => Some(Fine),
            SoundMore => Some(Sound),
            SoundFrom => Some(SoundMore),
            Device | Mode => Some(Source),
            Stats | App => Some(Help),
            Update => Some(App),
        }
    }

    fn title(self) -> &'static str {
        use View::*;
        match self {
            Picture => "Picture",
            Sound => "Sound",
            Source => "Source",
            Help => "Help",
            Rate => "Frame rate",
            MoreRates => "More rates",
            Sharpness => "Sharpness",
            More => "Picture",
            Fine => "Fine tuning",
            FgQuality => "New frame quality",
            Quality => "Upscale quality",
            Cleanup => "Clean up",
            SoundMore => "Sound",
            SoundFrom => "Sound from",
            Device => "Device",
            Mode => "Capture mode",
            Stats => "Stats",
            App => "App",
            Update => "Update",
        }
    }
}

/// What pressing something in the island does.
#[derive(Clone, PartialEq, Debug)]
enum Cmd {
    Go(View),
    Compare,
    Fullscreen,
    Preset(bool, u32),
    Scale(usize),
    Quality(usize),
    Natural,
    Cleanup(usize),
    FgFirst,
    Smooth,
    FgQuality(usize),
    Game30,
    Vsync,
    AutoReduce,
    ShowStats,
    Volume(i32),
    Mute,
    AvSync,
    Offset(i32),
    SoundFrom(String),
    Device(String),
    Mode(String),
    Rescan,
    CopyLog,
    SelfTest,
    OpenFolder,
    CheckUpdate,
    CheckAtStart,
    Install,
    Later,
    Restart,
    RetryUpscale,
}

fn link(label: &str, value: impl Into<String>, cmd: Cmd) -> Block<Cmd> {
    Block::Link { label: label.into(), value: value.into(), primary: false, cmd }
}

fn into_view(label: &str, value: &str, view: View) -> Block<Cmd> {
    let value = if value.is_empty() { "\u{203a}".into() } else { format!("{value}  \u{203a}") };
    link(label, value, Cmd::Go(view))
}

fn toggle(label: &str, on: bool, cmd: Cmd) -> Block<Cmd> {
    Block::Toggle { label: label.into(), on, cmd }
}

fn choice(label: impl Into<String>, note: &str, chosen: bool, cmd: Cmd) -> Block<Cmd> {
    Block::Choice { label: label.into(), note: note.into(), chosen, cmd }
}

fn tile(label: &str, value: impl Into<String>, width: f32, cmd: Cmd) -> Tile<Cmd> {
    Tile::Press { label: label.into(), value: value.into(), width, cmd }
}

fn more(view: View) -> Tile<Cmd> {
    tile("More", "\u{2026}", 84.0, Cmd::Go(view))
}

fn words(text: impl Into<String>, colour: Color32) -> Block<Cmd> {
    Block::Text { text: text.into(), colour }
}

/// The figures the screens show, copied once per frame.
#[derive(Default)]
struct Now {
    fps: f64,
    input_fps: f64,
    delay: f64,
    ai: f64,
    skipped: u64,
    source: (u32, u32),
    gaps: Vec<f64>,
    screen: u32,
    refresh: u32,
    modes: Vec<String>,
    mode: String,
}

pub struct App {
    updates: Arc<Mutex<Updates>>,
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
    island: Island<Cmd>,
    /// The section last looked at, which hovering brings back.
    tab: usize,
    /// The list open inside that section.
    sub: Option<View>,
    /// A pick was made: go back at this time, so the tick is seen first.
    back_at: Option<Instant>,
    /// When the controls last took a click, so the next one is not read as a double.
    used: Instant,
    /// The warning on screen and since when, and the one that was closed.
    warned: (String, Instant),
    closed: String,
    /// Whether the window was last drawn as a full screen one.
    framed_full: bool,
    compare: bool,
    split: f32,
    last_activity: Instant,
    pointer_at: egui::Pos2,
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
        window_frame(cc, false);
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
        settings.show_stats |= automation.stats_open;
        let start = match automation.screen.as_deref() {
            Some("rate") => Some(View::Rate),
            Some("sharpness") => Some(View::Sharpness),
            Some("motion") => Some(View::More),
            Some("fine") => Some(View::Fine),
            Some("sound") => Some(View::Sound),
            Some("source") => Some(View::Source),
            Some("mode") => Some(View::Mode),
            Some("help") => Some(View::Help),
            Some("stats") => Some(View::Stats),
            Some("app") => Some(View::App),
            Some("update") => Some(View::Update),
            Some(_) => Some(View::Picture),
            None => automation.settings_open.then_some(View::Picture),
        };
        let compare = automation.compare;
        let mut app = App {
            updates: Default::default(),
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
            island: Island::default(),
            tab: 0,
            sub: None,
            back_at: None,
            used: Instant::now(),
            warned: (String::new(), Instant::now()),
            closed: String::new(),
            framed_full: false,
            compare,
            split: 0.5,
            last_activity: Instant::now(),
            pointer_at: egui::Pos2::ZERO,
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
        if let Some(view) = start {
            app.open(view);
        }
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
                "{view}, island {:?}, compare {}, screen {} Hz {} lines",
                self.island.hover.open.then(|| self.view()),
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
                        self.audio_note = "No matching sound input found. Pick one under Sound, More, Sound from.".into();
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

    fn now(&self) -> Now {
        let Some(engine) = &self.engine else { return Now::default() };
        let (modes, mode) = engine.shared.modes.lock().unwrap().clone();
        let s = engine.shared.stats.lock().unwrap();
        let gaps: Vec<f64> = s.output_gap.values().collect();
        Now {
            fps: s.output_gap.fps(),
            input_fps: s.input_gap.fps(),
            delay: s.total.mean(),
            ai: s.ai.mean(),
            skipped: s.skipped_input + s.skipped_output,
            source: s.source,
            gaps: gaps[gaps.len().saturating_sub(52)..].to_vec(),
            screen: engine.shared.screen.load(Relaxed),
            refresh: engine.shared.refresh.load(Relaxed),
            modes,
            mode,
        }
    }

    fn rate_name(&self) -> String {
        let s = &self.settings;
        let game = if s.game_30 { 30 } else { 60 };
        if s.multiplier == 1 {
            format!("{game} fps, lowest delay")
        } else {
            format!("{game} \u{2192} {}", game * s.multiplier)
        }
    }

    fn sharpness_name(&self, now: &Now) -> String {
        let s = &self.settings;
        let used = if now.source.0 > 0 { fit_scale(s.scale, now.source.0, now.source.1) } else { s.scale };
        match (used, s.cleanup) {
            (0, 0) => "As captured".into(),
            (0, c) => CLEANUP[c].into(),
            (i, _) => format!("Upscaled {}", SCALES[i].1),
        }
    }

    fn view(&self) -> View {
        self.sub.unwrap_or(TABS[self.tab])
    }

    /// Shows a view without opening or closing the island.
    fn go(&mut self, view: View) {
        self.back_at = None;
        let mut top = view;
        while let Some(parent) = top.parent() {
            top = parent;
        }
        self.tab = TABS.iter().position(|&t| t == top).unwrap_or(0);
        self.sub = view.parent().map(|_| view);
    }

    /// Opens the island on a view and keeps it open until the picture is clicked.
    fn open(&mut self, view: View) {
        self.go(view);
        self.island.hover.show();
    }

    fn back(&mut self) {
        if let Some(parent) = self.view().parent() {
            self.go(parent);
        }
    }

    fn close(&mut self) {
        self.island.hover.dismiss();
        (self.sub, self.back_at) = (None, None);
    }

    /// The blocks of one view.
    fn blocks(&self, view: View, now: &Now, full: bool) -> Vec<Block<Cmd>> {
        let s = &self.settings;
        let mut out = Vec::new();
        match view {
            View::Picture => {
                out.push(Block::Tiles(vec![
                    tile("Frame rate", self.rate_name(), 0.0, Cmd::Go(View::Rate)),
                    tile("Sharpness", self.sharpness_name(now), 0.0, Cmd::Go(View::Sharpness)),
                    more(View::More),
                ]));
            }
            View::Rate | View::MoreRates => {
                let rates: &[(bool, u32, &str, &str)] = if view == View::Rate {
                    &[
                        (true, 2, "30 \u{2192} 60", "Lightest"),
                        (true, 3, "30 \u{2192} 90", ""),
                        (true, 4, "30 \u{2192} 120", "Smoothest"),
                        (false, 2, "60 \u{2192} 120", "60 fps games"),
                        (false, 1, "Lowest delay", "No new frames"),
                    ]
                } else {
                    &[
                        (false, 3, "60 \u{2192} 180", "180 Hz or faster"),
                        (false, 4, "60 \u{2192} 240", "240 Hz"),
                        (true, 1, "30 fps, lowest delay", "No new frames"),
                    ]
                };
                for &(thirty, multiplier, label, note) in rates {
                    let chosen = s.game_30 == thirty && s.multiplier == multiplier;
                    out.push(choice(label, note, chosen, Cmd::Preset(thirty, multiplier)));
                }
                if view == View::Rate {
                    out.push(into_view("More rates", "", View::MoreRates));
                }
                let output = if s.game_30 { 30 } else { 60 } * s.multiplier;
                if s.multiplier > 1 && now.refresh > 0 && (now.refresh + 1) % output > 2 {
                    let text = format!("{output} fps does not divide evenly into your {} Hz screen, so motion can judder.", now.refresh);
                    out.push(words(text, WARN));
                }
            }
            View::Sharpness => {
                let (w, h) = now.source;
                let fill = (now.screen > 0 && h > 0).then(|| fill_screen(now.screen, h));
                for (i, (_, name)) in SCALES.iter().enumerate() {
                    let label = if i == 0 { "As captured" } else { name };
                    let note = if fill == Some(i) && i > 0 {
                        format!("Fills your {}p screen", now.screen)
                    } else if h > 0 && fit_scale(i, w, h) != i {
                        "Over 4K, limited".into()
                    } else if fill.is_some_and(|f| i > f) {
                        "Larger than your screen".into()
                    } else {
                        String::new()
                    };
                    out.push(choice(label, &note, s.scale == i, Cmd::Scale(i)));
                }
            }
            View::More => {
                out.push(toggle("Smooth pacing", s.smooth, Cmd::Smooth));
                out.push(toggle("Compare with original", self.compare, Cmd::Compare));
                out.push(into_view("New frame quality", FG_QUALITY[s.fg_quality], View::FgQuality));
                out.push(into_view("Fine tuning", "", View::Fine));
                out.push(toggle("Full screen", full, Cmd::Fullscreen));
            }
            View::Fine => {
                out.push(into_view("Upscale quality", QUALITY[s.quality], View::Quality));
                if s.scale > 0 {
                    out.push(toggle("Natural look", s.natural, Cmd::Natural));
                }
                if s.scale == 0 || (now.source.0 > 0 && fit_scale(s.scale, now.source.0, now.source.1) == 0) {
                    out.push(into_view("Clean up", CLEANUP[s.cleanup], View::Cleanup));
                }
                if s.multiplier > 1 {
                    out.push(toggle("Upscale after new frames", s.fg_first, Cmd::FgFirst));
                }
                out.push(toggle("30 fps game", s.game_30, Cmd::Game30));
            }
            View::FgQuality => {
                for (i, name) in FG_QUALITY.iter().enumerate() {
                    out.push(choice(*name, "", s.fg_quality == i, Cmd::FgQuality(i)));
                }
            }
            View::Quality => {
                for (i, name) in QUALITY.iter().enumerate() {
                    out.push(choice(*name, "", s.quality == i, Cmd::Quality(i)));
                }
            }
            View::Cleanup => {
                for (i, name) in CLEANUP.iter().enumerate() {
                    out.push(choice(*name, "", s.cleanup == i, Cmd::Cleanup(i)));
                }
            }
            View::Sound => {
                out.push(Block::Tiles(vec![
                    Tile::Slider(Slider {
                        label: "Volume".into(),
                        value: s.volume as i32,
                        range: (0, 150),
                        shown: format!("{}%", s.volume),
                        cmd: Cmd::Volume,
                    }),
                    tile("Mute", if s.mute { "On" } else { "Off" }, 84.0, Cmd::Mute),
                    more(View::SoundMore),
                ]));
            }
            View::SoundMore => {
                let from = match s.audio.as_str() {
                    "auto" => "Automatic",
                    "none" => "None",
                    other => other,
                };
                out.push(into_view("Sound from", from, View::SoundFrom));
                out.push(toggle("Match sound to picture", s.av_sync, Cmd::AvSync));
                out.push(Block::Slider(Slider {
                    label: "Extra sound delay".into(),
                    value: s.audio_offset_ms,
                    range: (-100, 200),
                    shown: format!("{} ms", s.audio_offset_ms),
                    cmd: Cmd::Offset,
                }));
                if let Some(audio) = &self.audio {
                    out.push(words(format!("Playing, {:.0} ms buffered.", audio.buffered_ms()), MUTED));
                }
            }
            View::SoundFrom => {
                let names = ["auto", "none"].into_iter().map(String::from).chain(self.inputs.iter().cloned());
                for name in names {
                    let label = match name.as_str() {
                        "auto" => "Automatic",
                        "none" => "None",
                        other => other,
                    }
                    .to_string();
                    out.push(choice(label, "", s.audio == name, Cmd::SoundFrom(name)));
                }
            }
            View::Source => {
                let mode = if now.mode.is_empty() { "\u{2013}" } else { &now.mode };
                out.push(Block::Tiles(vec![
                    tile("Device", s.device.clone(), 0.0, Cmd::Go(View::Device)),
                    tile("Capture mode", mode, 0.0, Cmd::Go(View::Mode)),
                ]));
            }
            View::Device => {
                for d in self.devices.iter().map(String::as_str).chain([TEST_PATTERN]) {
                    out.push(choice(d, "", s.device == d, Cmd::Device(d.into())));
                }
                out.push(link("Rescan devices", "", Cmd::Rescan));
            }
            View::Mode => {
                for m in &now.modes {
                    out.push(choice(m.clone(), "", now.mode == *m, Cmd::Mode(m.clone())));
                }
                if now.modes.is_empty() {
                    out.push(words("This source has no capture modes to choose from.", MUTED));
                }
            }
            View::Help => {
                let copied = self.copied.is_some_and(|t| t.elapsed().as_secs() < 3);
                out.push(Block::Tiles(vec![
                    tile("Something wrong?", if copied { "Copied" } else { "Copy log" }, 0.0, Cmd::CopyLog),
                    tile("How it is running", "Stats", 0.0, Cmd::Go(View::Stats)),
                    tile("App", "\u{2026}", 84.0, Cmd::Go(View::App)),
                ]));
                let newer = self.updates.lock().unwrap().release.as_ref().is_some_and(|r| r.is_newer());
                if newer {
                    out.push(into_view("Update available", "", View::Update));
                }
            }
            View::Stats => {
                let stat = |label: &str, value: String| Block::Stat { label: label.into(), value };
                let budget = if now.input_fps > 0.0 { 1000.0 / now.input_fps } else { 0.0 };
                out.push(stat("Delay in the app", format!("{:.0} ms", now.delay)));
                out.push(stat("Graphics card, per frame", format!("{:.0} of {budget:.0} ms", now.ai)));
                out.push(stat("Frames received", format!("{:.0} a second", now.input_fps)));
                out.push(stat("Frames skipped", now.skipped.to_string()));
                out.push(Block::Bars(now.gaps.clone()));
                out.push(link("Self-test", if self.testing { "Running\u{2026}" } else { "" }, Cmd::SelfTest));
                out.push(link("Open log folder", "", Cmd::OpenFolder));
                if let Some(result) = self.test_result.lock().unwrap().as_deref() {
                    out.push(words(result, TEXT));
                }
                out.push(words("The delay is from receiving a frame to drawing it, not console to screen.", MUTED));
            }
            View::App => {
                out.push(toggle("Keep frame rate on screen", s.show_stats, Cmd::ShowStats));
                out.push(toggle("Lower settings if too slow", s.auto_reduce, Cmd::AutoReduce));
                out.push(toggle("VSync (after a restart)", s.vsync, Cmd::Vsync));
                out.push(toggle("Check for updates at start", s.check_updates, Cmd::CheckAtStart));
                let u = self.updates.lock().unwrap();
                let version = format!("Version {}", update::VERSION);
                match &u.release {
                    Some(r) if r.is_newer() => out.push(into_view("Update available", &r.tag_name, View::Update)),
                    release => {
                        out.push(link("Check for updates", version, Cmd::CheckUpdate));
                        if release.is_some() {
                            out.push(into_view("What\u{2019}s new", "", View::Update));
                        }
                    }
                }
                if !u.note.is_empty() {
                    out.push(words(u.note.clone(), MUTED));
                }
                out.push(words("Keys: F full screen, S or Esc controls, P keep fps on screen, C compare, M mute.", MUTED));
            }
            View::Update => {
                let u = self.updates.lock().unwrap();
                let Some(release) = &u.release else { return out };
                let newer = release.is_newer();
                if newer {
                    let label = if u.busy { "Working\u{2026}" } else { "Install and restart" };
                    out.push(Block::Link { label: label.into(), value: release.tag_name.clone(), primary: true, cmd: Cmd::Install });
                    out.push(link("Later", "", Cmd::Later));
                    if u.busy || u.note.starts_with("Update failed") {
                        out.push(words(u.note.clone(), WARN));
                    }
                    if u.note.starts_with("Update failed") {
                        out.push(link("Copy log", "", Cmd::CopyLog));
                    }
                }
                let notes: Vec<String> = release
                    .body
                    .as_deref()
                    .unwrap_or("No notes.")
                    .lines()
                    .map(|l| l.trim_start_matches("## ").replace("- ", "\u{2022}  ").replace("**", ""))
                    .collect();
                let title = format!("{} (you have v{})", release.tag_name, update::VERSION);
                out.push(words(format!("{title}\n\n{}", notes.join("\n")), TEXT));
            }
        }
        if view != View::Update {
            self.problems(&mut out);
        }
        out
    }

    /// Warnings, shown inside the island while it covers the usual notice.
    fn problems(&self, out: &mut Vec<Block<Cmd>>) {
        let Some(engine) = &self.engine else { return };
        let status = engine.shared.status.lock().unwrap().clone();
        let lines: Vec<&str> =
            [status.capture.as_str(), status.ai.as_str(), self.audio_note.as_str()].into_iter().filter(|l| !l.is_empty()).collect();
        if lines.is_empty() || lines.join("\n") == self.closed {
            return;
        }
        out.push(words(lines.join("\n"), WARN));
        if engine::gpu_broken() {
            out.push(link("Restart now", "", Cmd::Restart));
        } else if engine::upscaling_blocked() {
            out.push(link("Try upscaling again", "", Cmd::RetryUpscale));
        }
    }

    /// Draws the island and does what was pressed in it.
    fn controls(&mut self, ui: &mut Ui, full: Rect, now: &Now, alpha: f32) {
        let ctx = ui.ctx().clone();
        if self.back_at.is_some_and(|t| Instant::now() >= t) {
            self.back_at = None;
            self.back();
        }
        let view = self.view();
        let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        let figures = if now.source.0 > 0 {
            format!("{:.0} fps   {:.0} ms", now.fps, now.delay)
        } else {
            "CaptureBoost".into()
        };
        let head = match self.sub {
            None => Head::Home { figures: figures.clone(), tab: self.tab },
            Some(sub) => Head::Back(sub.title().into()),
        };
        let content = Content {
            key: view as u32,
            head,
            blocks: self.blocks(view, now, fullscreen),
            rest: figures,
            idle_alpha: if self.settings.show_stats { 1.0 } else { alpha },
        };
        let was_open = self.island.hover.open;
        let events = self.island.show(ui, full, content);
        // Closing leaves the section, but not the list that was open inside it.
        if was_open && !self.island.hover.open {
            (self.sub, self.back_at) = (None, None);
        }
        if !events.is_empty() {
            self.used = Instant::now();
        }
        for event in events {
            match event {
                Event::Cmd(cmd) => self.run(&ctx, cmd),
                Event::Tab(tab) => (self.tab, self.sub, self.back_at) = (tab, None, None),
                Event::Back => self.back(),
            }
        }
    }

    /// Does what was pressed.
    fn run(&mut self, ctx: &egui::Context, cmd: Cmd) {
        let before = self.settings.clone();
        // A pick from a list goes back by itself.
        let picked = matches!(
            cmd,
            Cmd::Preset(..)
                | Cmd::Scale(_)
                | Cmd::Quality(_)
                | Cmd::Cleanup(_)
                | Cmd::FgQuality(_)
                | Cmd::SoundFrom(_)
                | Cmd::Device(_)
                | Cmd::Mode(_)
        );
        match cmd {
            Cmd::Go(view) => self.go(view),
            Cmd::Later => self.close(),
            Cmd::Compare => {
                self.compare = !self.compare;
                if self.compare {
                    self.close();
                }
            }
            Cmd::Fullscreen => self.toggle_fullscreen(ctx),
            Cmd::Preset(thirty, multiplier) => preset(&mut self.settings, thirty, multiplier),
            Cmd::Scale(i) => self.settings.scale = i,
            Cmd::Quality(i) => self.settings.quality = i,
            Cmd::Natural => self.settings.natural ^= true,
            Cmd::Cleanup(i) => self.settings.cleanup = i,
            Cmd::FgFirst => self.settings.fg_first ^= true,
            Cmd::Smooth => self.settings.smooth ^= true,
            Cmd::FgQuality(i) => self.settings.fg_quality = i,
            Cmd::Game30 => self.settings.game_30 ^= true,
            Cmd::Vsync => self.settings.vsync ^= true,
            Cmd::AutoReduce => self.settings.auto_reduce ^= true,
            Cmd::ShowStats => self.settings.show_stats ^= true,
            Cmd::Volume(v) => self.settings.volume = v.clamp(0, 150) as u32,
            Cmd::Mute => self.settings.mute ^= true,
            Cmd::AvSync => self.settings.av_sync ^= true,
            Cmd::Offset(v) => self.settings.audio_offset_ms = v.clamp(-100, 200),
            Cmd::SoundFrom(name) => self.settings.audio = name,
            Cmd::Device(name) => self.settings.device = name,
            Cmd::Mode(name) => self.settings.mode = name,
            Cmd::Rescan => {
                log::info!("pressed: rescan devices");
                self.devices = capture::devices();
                self.inputs = audio::inputs();
                self.audio_key.clear();
                if let Some(engine) = &mut self.engine {
                    engine.restart_capture();
                }
            }
            Cmd::CopyLog => self.copy_log(ctx),
            Cmd::SelfTest => self.run_self_test(ctx),
            Cmd::OpenFolder => {
                let _ = std::process::Command::new("explorer").arg(install::data_dir()).spawn();
            }
            Cmd::CheckUpdate => {
                self.offered = false;
                self.check_for_update(ctx);
            }
            Cmd::CheckAtStart => self.settings.check_updates ^= true,
            Cmd::Install => {
                let release = {
                    let u = self.updates.lock().unwrap();
                    u.release.clone().filter(|_| !u.busy)
                };
                if let Some(release) = release {
                    self.install_update(release, ctx);
                }
            }
            Cmd::Restart => self.restart(ctx),
            Cmd::RetryUpscale => engine::retry_upscaling(),
        }
        if picked {
            self.back_at = Some(Instant::now() + Duration::from_millis(260));
            ctx.request_repaint_after(Duration::from_millis(270));
        }
        self.changed(before);
    }

    /// Applies and saves whatever differs from `before`.
    fn changed(&mut self, before: Settings) {
        if self.settings == before {
            return;
        }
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

    fn keys(&mut self, ctx: &egui::Context) {
        let pressed = |keys: &[Key]| ctx.input_mut(|i| keys.iter().any(|&k| i.consume_key(egui::Modifiers::NONE, k)));
        // Tab focus would let Space press a button nobody can see is chosen.
        ctx.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
        if pressed(&[Key::F11, Key::F]) {
            self.toggle_fullscreen(ctx);
        }
        let open = self.island.hover.open;
        if pressed(&[Key::Escape, Key::Backspace]) {
            if open && self.sub.is_some() {
                self.back();
            } else if open {
                self.close();
            } else if self.compare {
                self.compare = false;
            } else {
                self.open(TABS[self.tab]);
            }
        }
        if pressed(&[Key::F1, Key::S]) {
            if open {
                self.close();
            } else {
                self.open(TABS[self.tab]);
            }
        }
        if pressed(&[Key::P]) {
            self.settings.show_stats ^= true;
            self.save();
        }
        if pressed(&[Key::C]) {
            self.compare ^= true;
        }
        if pressed(&[Key::M]) {
            self.settings.mute ^= true;
            self.save();
        }
    }

    fn video_area(&mut self, ui: &mut Ui, full: Rect) {
        ui.painter().rect_filled(full, 0.0, Color32::BLACK);
        let response = ui.interact(full, Id::new("video"), Sense::click_and_drag());
        if response.double_clicked() && self.used.elapsed().as_millis() > 400 {
            self.toggle_fullscreen(ui.ctx());
        }
        // Clicking the picture puts the island away; the right button brings it out.
        if response.clicked() && self.island.hover.open {
            self.used = Instant::now();
            self.close();
        }
        if response.secondary_clicked() {
            if self.island.hover.open {
                self.close();
            } else {
                self.open(TABS[self.tab]);
            }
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
            p.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(3.0, ACCENT));
            p.circle_filled(pos2(x, rect.center().y), 14.0, ACCENT);
            let sheet = Sheet::new(p.clone(), full);
            sheet.text(40.0, 664.0, Align2::LEFT_BOTTOM, 22.0, true, TEXT, "Original");
            sheet.text(1240.0, 664.0, Align2::RIGHT_BOTTOM, 22.0, true, TEXT, "Enhanced");
        }
    }

    /// Warnings, and the notice while models load, under the island at rest.
    fn notices(&mut self, ui: &mut Ui, full: Rect) {
        // Open, the island has its own room for these.
        if self.island.hover.open {
            return;
        }
        let Some(engine) = &self.engine else { return };
        let status = engine.shared.status.lock().unwrap().clone();
        let centre = full.center().x;
        let mut top = full.top() + 66.0;
        let painter = ui.painter().clone();
        if status.loading {
            let pill = Rect::from_min_size(pos2(centre - 115.0, top), vec2(230.0, 36.0));
            painter.rect_filled(pill, 18.0, SURFACE);
            painter.text(pill.center(), Align2::CENTER_CENTER, "Loading AI models\u{2026}", font(13.0, false), TEXT);
            top += 44.0;
        }
        let status_only_ai = status.capture.is_empty() && self.audio_note.is_empty();
        let lines: Vec<String> =
            [status.capture, status.ai, self.audio_note.clone()].into_iter().filter(|l| !l.is_empty()).collect();
        if lines.is_empty() {
            self.closed.clear();
            return;
        }
        let (broken, blocked) = (engine::gpu_broken(), engine::upscaling_blocked());
        let text = lines.join("\n");
        if text != self.warned.0 {
            self.warned = (text.clone(), Instant::now());
        }
        // A note that the app lowered a setting needs nothing from you, so it leaves by itself.
        let only_note = !broken && !blocked && status_only_ai;
        if text == self.closed || (only_note && self.warned.1.elapsed().as_secs() >= 8) {
            return;
        }
        let width = (full.width() - 48.0).min(560.0);
        let galley = painter.layout(text.clone(), font(14.0, false), WARN, width - 64.0);
        let card = Rect::from_min_size(pos2(centre - width / 2.0, top), vec2(width, galley.size().y + 68.0));
        let y = card.top() + galley.size().y + 22.0;
        painter.rect_filled(card, 18.0, WARN_BACK);
        painter.galley(card.left_top() + vec2(18.0, 12.0), galley, WARN);
        let cross = Rect::from_center_size(pos2(card.right() - 24.0, card.top() + 22.0), vec2(28.0, 28.0));
        let response = ui.interact(cross, Id::new("notice close"), Sense::click());
        if response.hovered() {
            painter.circle_filled(cross.center(), 14.0, Color32::from_white_alpha(28));
        }
        for side in [1.0, -1.0] {
            let arm = vec2(5.0, 5.0 * side);
            painter.line_segment([cross.center() - arm, cross.center() + arm], Stroke::new(1.6, WARN));
        }
        if response.clicked() {
            self.closed = text;
        }
        let at = |x: f32, w: f32| Rect::from_min_size(pos2(card.left() + x, y), vec2(w, 34.0));
        let copied = self.copied.is_some_and(|t| t.elapsed().as_secs() < 3);
        if pill_button(ui, "notice copy", at(18.0, 130.0), if copied { "Copied" } else { "Copy log" }, false) {
            self.copy_log(ui.ctx());
        }
        if broken {
            if pill_button(ui, "notice restart", at(156.0, 140.0), "Restart now", true) {
                self.restart(ui.ctx());
            }
        } else if blocked && pill_button(ui, "notice retry", at(156.0, 190.0), "Try upscaling again", true) {
            engine::retry_upscaling();
        }
    }

    /// First run: ask before downloading NVIDIA's files.
    fn setup_screen(&mut self, ui: &mut Ui, full: Rect) {
        let ctx = ui.ctx().clone();
        let finished = self.download.lock().unwrap().result.clone();
        if let Some(Ok(libs)) = &finished {
            self.libs = Some(libs.clone());
            self.start_engine(&ctx);
            return;
        }
        ui.painter().rect_filled(full, 0.0, Color32::from_rgb(11, 12, 16));
        let sheet = Sheet::new(ui.painter().clone(), full);
        sheet.text(72.0, 40.0, Align2::LEFT_TOP, 20.0, true, ACCENT, "\u{25b2}");
        sheet.text(100.0, 40.0, Align2::LEFT_TOP, 20.0, true, TEXT, "CaptureBoost");
        sheet.text(72.0, 180.0, Align2::LEFT_TOP, 52.0, true, TEXT, "One download, then play.");
        sheet.paragraph(
            72.0,
            274.0,
            580.0,
            17.0,
            SOFT,
            "NVIDIA's video effects (about 420 MB) will be downloaded from pypi.nvidia.com. NVIDIA's license terms apply; copies are saved next to the files.",
        );
        sheet.text(72.0, 712.0, Align2::LEFT_CENTER, 13.0, false, MUTED, "Frame generation needs an RTX 40 or 50 series card.");
        if install::missing_vc_runtime() {
            sheet.paragraph(72.0, 356.0, 600.0, 15.0, WARN, "Install the Microsoft Visual C++ 2015-2022 x64 runtime first, then reopen.");
            if sheet.button(ui, "runtime", 380.0, 420.0, 220.0, 56.0, "Get the runtime", false) {
                ctx.open_url(egui::OpenUrl::new_tab("https://aka.ms/vs/17/release/vc_redist.x64.exe"));
            }
        }
        let (running, done, total, step, error) = {
            let d = self.download.lock().unwrap();
            (d.running, d.done, d.total, d.step.clone(), d.result.clone().and_then(Result::err))
        };
        if running {
            let fraction = if total > 0 { (done as f32 / total as f32).clamp(0.0, 1.0) } else { 0.0 };
            sheet.fill(72.0, 440.0, 560.0, 12.0, 6.0, EDGE);
            sheet.fill(72.0, 440.0, 560.0 * fraction, 12.0, 6.0, ACCENT);
            let text = format!("{:.0}%  {step}", fraction * 100.0);
            sheet.text(72.0, 470.0, Align2::LEFT_TOP, 15.0, false, MUTED, &text);
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        if let Some(e) = error {
            sheet.paragraph(72.0, 500.0, 600.0, 15.0, WARN, &e);
            if sheet.button(ui, "setup copy", 72.0, 620.0, 160.0, 44.0, "Copy log", false) {
                self.copy_log(&ctx);
            }
        }
        if sheet.button(ui, "download", 72.0, 420.0, 290.0, 56.0, "Download and start", true) {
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
    }

    /// Restarts after an update, and offers a newer version once per start.
    fn updating(&mut self, ctx: &egui::Context) {
        let (installed, newer) = {
            let u = self.updates.lock().unwrap();
            (u.installed, u.release.as_ref().is_some_and(|r| r.is_newer()))
        };
        if installed {
            // This runs every frame until the window closes: start the new copy once.
            self.updates.lock().unwrap().installed = false;
            // Releases the capture card before the new copy asks for it.
            self.restart(ctx);
        } else if newer && !self.offered {
            self.offered = true;
            // Not out from under someone who is busy elsewhere in the island.
            if !self.island.hover.open || self.sub.is_none() {
                self.open(View::Update);
            }
        }
    }

    /// The app draws its own title bar: minimise, maximise and close, plus dragging and
    /// resizing the window.
    fn window_controls(&mut self, ui: &mut Ui, full: Rect, alpha: f32) {
        let ctx = ui.ctx().clone();
        let (fullscreen, maximised) =
            ctx.input(|i| (i.viewport().fullscreen.unwrap_or(false), i.viewport().maximized.unwrap_or(false)));
        if !fullscreen {
            let strip = Rect::from_min_size(full.min, vec2((full.width() - 138.0).max(0.0), 32.0));
            let drag = ui.interact(strip, Id::new("title"), Sense::click_and_drag());
            if drag.double_clicked() && self.used.elapsed().as_millis() > 400 {
                ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximised));
            } else if drag.drag_started_by(egui::PointerButton::Primary) {
                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
            }
        }
        if alpha > 0.0 {
            let mut painter = ui.painter().clone();
            painter.set_opacity(alpha);
            for n in 0..3 {
                let rect = Rect::from_min_size(pos2(full.right() - 46.0 * (n + 1) as f32, full.top()), vec2(46.0, 32.0));
                let response = ui.interact(rect, Id::new(("window button", n)), Sense::click());
                let fill = match (response.hovered(), n) {
                    (true, 0) => Color32::from_rgb(196, 43, 28),
                    (true, _) => Color32::from_white_alpha(40),
                    // A backing so they stay visible over a bright picture.
                    (false, _) => Color32::from_black_alpha(110),
                };
                painter.rect_filled(rect, 0.0, fill);
                let c = rect.center();
                let line = Stroke::new(1.0, TEXT);
                match n {
                    0 => {
                        painter.line_segment([c + vec2(-5.0, -5.0), c + vec2(5.0, 5.0)], line);
                        painter.line_segment([c + vec2(-5.0, 5.0), c + vec2(5.0, -5.0)], line);
                    }
                    1 => {
                        let square = Rect::from_center_size(c, vec2(10.0, 10.0));
                        painter.rect_stroke(square, 0.0, line, egui::StrokeKind::Inside);
                    }
                    _ => {
                        painter.line_segment([c + vec2(-5.0, 0.0), c + vec2(5.0, 0.0)], line);
                    }
                }
                if response.clicked() {
                    ctx.send_viewport_cmd(match n {
                        0 => ViewportCommand::Close,
                        1 if fullscreen => ViewportCommand::Fullscreen(false),
                        1 => ViewportCommand::Maximized(!maximised),
                        _ => ViewportCommand::Minimized(true),
                    });
                }
            }
        }
        if fullscreen || maximised {
            return;
        }
        use egui::viewport::ResizeDirection as Dir;
        const EDGE_WIDTH: f32 = 6.0;
        let (l, t, r, b, e) = (full.left(), full.top(), full.right(), full.bottom(), EDGE_WIDTH);
        let area = |x0, y0, x1, y1| Rect::from_min_max(pos2(x0, y0), pos2(x1, y1));
        // Corners last, so they win over the sides.
        let edges = [
            (area(l, t, r, t + e), Dir::North, CursorIcon::ResizeNorth),
            (area(l, b - e, r, b), Dir::South, CursorIcon::ResizeSouth),
            (area(l, t, l + e, b), Dir::West, CursorIcon::ResizeWest),
            (area(r - e, t, r, b), Dir::East, CursorIcon::ResizeEast),
            (area(l, t, l + e, t + e), Dir::NorthWest, CursorIcon::ResizeNorthWest),
            (area(r - e, t, r, t + e), Dir::NorthEast, CursorIcon::ResizeNorthEast),
            (area(l, b - e, l + e, b), Dir::SouthWest, CursorIcon::ResizeSouthWest),
            (area(r - e, b - e, r, b), Dir::SouthEast, CursorIcon::ResizeSouthEast),
        ];
        for (n, (rect, direction, cursor)) in edges.into_iter().enumerate() {
            let response = ui.interact(rect, Id::new(("resize", n)), Sense::drag()).on_hover_and_drag_cursor(cursor);
            if response.is_pointer_button_down_on() && ctx.input(|i| i.pointer.primary_pressed()) {
                ctx.send_viewport_cmd(ViewportCommand::BeginResize(direction));
            }
        }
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
        "figures: in {:.1} fps, out {:.1} fps, AI {:.1} ms, delay {:.1} ms, convert {:.1} ms, worst gap {:.1} ms, skipped {}/{}, {:?} -> {:?}; real pictures {:.1} ms, held {:.1} + {:.1} ms, age from device {}",
        s.input_gap.fps(),
        s.output_gap.fps(),
        s.ai.mean(),
        s.total.mean(),
        s.convert.mean(),
        s.output_gap.percentile(0.99),
        s.skipped_input,
        s.skipped_output,
        s.source,
        s.output,
        s.real.mean(),
        s.hold.0,
        s.hold.1,
        if s.age.values().next().is_some() { format!("{:.1} ms", s.age.mean()) } else { "unknown".into() }
    )
}

/// A thin dark edge and rounded corners, as Windows draws around a window with a title bar.
/// Full screen has neither, or they show as a line around the picture.
fn window_frame(window: &impl raw_window_handle::HasWindowHandle, full: bool) {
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
    // 0xFFFFFFFE is DWM's "no border".
    set(hwnd, DWMWA_BORDER_COLOR, COLORREF(if full { 0xFFFF_FFFE } else { 0x0026_1e1c }));
    set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, if full { DWMWCP_DONOTROUND } else { DWMWCP_ROUND });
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
        let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        if fullscreen != self.framed_full {
            self.framed_full = fullscreen;
            window_frame(frame, fullscreen);
        }
        if self.libs.is_none() {
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| {
                let full = ui.max_rect();
                self.setup_screen(ui, full);
                self.window_controls(ui, full, 1.0);
            });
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
        self.updating(ctx);

        // More than a twitch of the mouse, so a bumped desk leaves the screen clean.
        // Measured from where it last counted, so that slow movement adds up.
        let (pointer, down) = ctx.input(|i| (i.pointer.latest_pos(), i.pointer.any_down()));
        let moved = pointer.is_some_and(|p| p.distance(self.pointer_at) > 3.0);
        if let Some(p) = pointer.filter(|_| moved) {
            self.pointer_at = p;
        }
        if moved || down {
            self.last_activity = Instant::now();
        }
        // Everything over the picture fades away while you watch, sooner in full screen,
        // and at once when the pointer goes to another screen.
        let gone = fullscreen && ctx.input(|i| !i.pointer.has_pointer());
        let rest = if fullscreen { 1.5 } else { 2.5 };
        let awake = (self.last_activity.elapsed().as_secs_f32() < rest && !gone) || self.automation.screenshot.is_some();
        let alpha = ctx.animate_bool_with_time(Id::new("chrome"), awake, 0.2);
        if !awake && !self.island.hover.open && ctx.input(|i| i.viewport().fullscreen.unwrap_or(false)) {
            ctx.set_cursor_icon(CursorIcon::None);
        }

        let now = self.now();
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| {
            let full = ui.max_rect();
            self.video_area(ui, full);
            self.notices(ui, full);
            self.window_controls(ui, full, if self.island.hover.open && !fullscreen { 1.0 } else { alpha });
            // Last, so it is above the title strip.
            self.controls(ui, full, &now, alpha);
        });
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
