//! CaptureBoost: live capture card viewer with NVIDIA upscaling and frame generation.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod capture;
mod engine;
mod install;
mod logic;
mod nv;
mod ui;
mod update;
mod video;
mod widgets;

use std::io::Write;
use std::sync::Mutex;

struct Logger(Mutex<Option<std::fs::File>>);

impl log::Log for Logger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        // Only this program's messages and real errors from libraries.
        m.level() <= log::Level::Error || m.target().starts_with("captureboost")
    }

    fn log(&self, r: &log::Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        if let Some(f) = self.0.lock().unwrap().as_mut() {
            let _ = writeln!(f, "{seconds} {} {}", r.level(), r.args());
        }
    }

    fn flush(&self) {}
}

fn start_log() {
    let dir = install::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("captureboost.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1_000_000) {
        let _ = std::fs::rename(&path, dir.join("captureboost.log.1"));
    }
    let file = std::fs::OpenOptions::new().create(true).append(true).open(path).ok();
    if log::set_boxed_logger(Box::new(Logger(Mutex::new(file)))).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
    std::panic::set_hook(Box::new(|info| log::error!("crash: {info}")));
}

fn main() {
    start_log();
    log::info!("--- CaptureBoost {} ---", env!("CARGO_PKG_VERSION"));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let flag = |name: &str| args.iter().any(|a| a == name);

    if flag("--selftest") {
        let (text, passed) = match install::find().map(|l| nv::Runtime::load(&l)) {
            Some(Ok(rt)) => engine::self_test(&rt),
            Some(Err(e)) => (format!("Self-test FAILED: {e:#}"), false),
            None => ("NVIDIA's files are not installed.".into(), false),
        };
        println!("{text}");
        std::process::exit(if passed { 0 } else { 1 });
    }

    if flag("--install") {
        let last = std::cell::Cell::new(u64::MAX);
        let result = install::install(|done, total, step| {
            let percent = done * 100 / total.max(1);
            if last.replace(percent / 10) != percent / 10 {
                println!("{step}: {percent}%");
            }
        });
        match result {
            Ok(libs) => println!("installed to {}", libs.display()),
            Err(e) => {
                println!("install failed: {e:#}");
                std::process::exit(1);
            }
        }
        return;
    }

    let automation = ui::Automation {
        bench: value("--bench").and_then(|v| v.parse().ok()),
        screenshot: value("--screenshot").map(Into::into),
        after: value("--after").and_then(|v| v.parse().ok()).unwrap_or(6.0),
        settings_open: flag("--settings"),
        stats_open: flag("--stats"),
        compare: flag("--compare"),
        fullscreen: flag("--fullscreen"),
        demo: flag("--demo"),
        cycle: flag("--cycle"),
        self_test: flag("--run-self-test"),
        example_update: flag("--example-update"),
    };
    update::clean_up();
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("CaptureBoost")
            .with_inner_size([1280.0, if flag("--tall") { 1180.0 } else { 760.0 }])
            .with_min_inner_size([720.0, 480.0]),
        vsync: ui::saved_vsync(),
        ..Default::default()
    };
    if let Err(e) = eframe::run_native("CaptureBoost", options, Box::new(|cc| Ok(Box::new(ui::App::new(cc, automation))))) {
        log::error!("window: {e}");
        std::process::exit(1);
    }
}
