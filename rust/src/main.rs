//! CaptureBoost: live capture card viewer with NVIDIA upscaling and frame generation.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod capture;
mod diag;
mod engine;
mod install;
mod island;
mod logic;
mod nv;
mod ui;
mod update;
mod video;
mod widgets;

fn icon() -> eframe::egui::IconData {
    // Compiled into the program, so a bad file would show up at the first start of any build.
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).unwrap_or_default()
}

fn main() {
    diag::start_log();
    log::info!("--- CaptureBoost {} ---", env!("CARGO_PKG_VERSION"));
    log::info!("system: {}", diag::system().replace('\n', " | "));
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
        copy_log: flag("--copy-log"),
        screen: value("--screen"),
    };
    update::clean_up();
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("CaptureBoost")
            // The app draws its own window buttons, so the picture reaches every edge.
            .with_decorations(false)
            .with_icon(icon())
            .with_inner_size([1280.0, if flag("--tall") { 1180.0 } else { 720.0 }])
            .with_min_inner_size([720.0, 480.0]),
        vsync: ui::saved_vsync(),
        ..Default::default()
    };
    if let Err(e) = eframe::run_native("CaptureBoost", options, Box::new(|cc| Ok(Box::new(ui::App::new(cc, automation))))) {
        log::error!("window: {e}");
        std::process::exit(1);
    }
}
