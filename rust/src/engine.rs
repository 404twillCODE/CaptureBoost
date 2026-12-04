//! Capture, AI and pacing threads. The window only draws what `Engine::take_frame` returns.

use crate::logic::*;
use crate::{capture, nv};
use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const TEST_PATTERN: &str = "Test pattern (no capture card)";

/// Set for the rest of the process once CUDA has crashed.
static GPU_BROKEN: AtomicBool = AtomicBool::new(false);
/// Upscaling and clean-up stay off after they crashed the GPU, until the user retries.
static SR_BLOCKED: AtomicBool = AtomicBool::new(false);

fn sr_marker() -> PathBuf {
    crate::install::data_dir().join("upscaling-crashed")
}

pub fn gpu_broken() -> bool {
    GPU_BROKEN.load(Relaxed)
}

pub fn upscaling_blocked() -> bool {
    SR_BLOCKED.load(Relaxed)
}

pub fn retry_upscaling() {
    log::info!("upscaling re-enabled by the user");
    let _ = std::fs::remove_file(sr_marker());
    SR_BLOCKED.store(false, Relaxed);
}

/// Devices held by a capture thread: one owner each, so a stuck one blocks only itself.
static DEVICES: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Owner(String);

impl Owner {
    fn claim(device: &str) -> Option<Owner> {
        let mut held = DEVICES.lock().unwrap();
        if held.iter().any(|d| d == device) {
            return None;
        }
        held.push(device.into());
        Some(Owner(device.into()))
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        DEVICES.lock().unwrap().retain(|d| d != &self.0);
    }
}

pub struct Picture {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Changes whenever the pixels do.
    pub id: u64,
}

fn next_id() -> u64 {
    static ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    ID.fetch_add(1, Relaxed)
}

impl Picture {
    fn new(rgba: Vec<u8>, width: u32, height: u32) -> Picture {
        Picture { rgba, width, height, id: next_id() }
    }
}

#[derive(Clone)]
pub struct Frame {
    pub picture: Arc<Picture>,
    /// The captured frame this one came from, for before/after comparison.
    pub original: Arc<Picture>,
    stamp: f64,
    due: f64,
    /// From a still screen, so a long gap before it is no stutter.
    still: bool,
    /// When the capture device handed over the source frame.
    pub arrived: Instant,
    /// The captured picture itself, not one generated in between.
    pub real: bool,
}

#[derive(Default)]
pub struct Series(VecDeque<f64>);

impl Series {
    fn push(&mut self, v: f64) {
        self.0.push_back(v);
        if self.0.len() > 240 {
            self.0.pop_front();
        }
    }

    pub fn values(&self) -> impl Iterator<Item = f64> + '_ {
        self.0.iter().copied()
    }

    pub fn mean(&self) -> f64 {
        self.values().sum::<f64>() / self.0.len().max(1) as f64
    }

    pub fn percentile(&self, p: f64) -> f64 {
        let mut v: Vec<f64> = self.values().collect();
        v.sort_by(f64::total_cmp);
        v.get((v.len().saturating_sub(1) as f64 * p) as usize).copied().unwrap_or(0.0)
    }

    pub fn fps(&self) -> f64 {
        let m = self.mean();
        if m > 0.0 { 1000.0 / m } else { 0.0 }
    }
}

/// Uneven moments since the log last took them.
#[derive(Default)]
pub struct Hitches {
    /// Gaps over one and a half times the usual one.
    pub late_input: u32,
    pub late_output: u32,
    /// Milliseconds.
    pub worst_input: f64,
    pub worst_output: f64,
    /// Passed on although nothing changed: the game, card or a still screen repeated it.
    pub repeated: u32,
    /// Frames from the device before any are dropped, and how many of those came late.
    pub raw: u32,
    pub raw_late: u32,
    /// Pictures the source sent once, twice, or three times or more.
    pub runs: [u32; 3],
    /// Passed on for being overdue although it differed: movement too small to notice.
    pub quiet: u32,
    /// Pictures the AI finished after they were due, and the most it was by, in milliseconds.
    pub unready: u32,
    pub worst_unready: f64,
    /// Pictures the window took over 8 ms after they were due, and the most it was by.
    pub undrawn: u32,
    pub worst_undrawn: f64,
    /// Pictures replaced by the next before the window ever took them.
    pub unseen: u32,
}

#[derive(Default)]
pub struct Stats {
    pub hitches: Hitches,
    /// Milliseconds between frames.
    pub input_gap: Series,
    pub output_gap: Series,
    /// Milliseconds.
    pub ai: Series,
    pub delay: Series,
    /// Device hand-over to the picture being drawn.
    pub total: Series,
    /// The same for captured pictures only, without the generated ones.
    pub real: Series,
    /// The picture's age when the device handed it over, if the driver says.
    pub age: Series,
    /// The playback delay and the smoothing slack in use.
    pub hold: (f64, f64),
    /// Converting the captured frame.
    pub convert: Series,
    pub skipped_input: u64,
    pub skipped_output: u64,
    pub source: (u32, u32),
    pub output: (u32, u32),
    last_input: Option<f64>,
    last_output: Option<f64>,
}

#[derive(Default, Clone)]
pub struct Status {
    pub capture: String,
    pub ai: String,
    pub loading: bool,
}

struct Raw {
    picture: Arc<Picture>,
    stamp: f64,
    period: f64,
    /// The clock's slack, and when the frame was handed on.
    slack: f64,
    published: f64,
    still: bool,
    arrived: Instant,
}

pub struct Shared {
    epoch: Instant,
    libs: PathBuf,
    pub settings: Mutex<Settings>,
    pub stats: Mutex<Stats>,
    pub status: Mutex<Status>,
    /// Capture modes of the open device, and the one in use.
    pub modes: Mutex<(Vec<String>, String)>,
    /// Refresh rate of the screen showing the video.
    pub refresh: AtomicU32,
    /// Height of that screen in pixels.
    pub screen: AtomicU32,
    quit: AtomicBool,
    latest: (Mutex<Option<Raw>>, Condvar),
    queue: (Mutex<VecDeque<Frame>>, Condvar),
    ready: Mutex<Option<Frame>>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn now(&self) -> f64 {
        self.epoch.elapsed().as_secs_f64()
    }

    fn publish(&self, picture: Picture, clock: &mut SourceClock, arrived: Instant, still: bool) {
        let now = self.now();
        self.stats.lock().unwrap().convert.push(arrived.elapsed().as_secs_f64() * 1000.0);
        let stamp = clock.tick(now);
        {
            let mut stats = self.stats.lock().unwrap();
            if let Some(last) = stats.last_input.replace(now) {
                let gap = (now - last) * 1000.0;
                if !still && gap > 1250.0 * clock.period && gap < 1000.0 {
                    stats.hitches.late_input += 1;
                    stats.hitches.worst_input = stats.hitches.worst_input.max(gap);
                }
                stats.input_gap.push(gap);
            }
        }
        let raw = Raw { picture: Arc::new(picture), stamp, period: clock.period, slack: clock.slack, published: now, still, arrived };
        let replaced = self.latest.0.lock().unwrap().replace(raw).is_some();
        if replaced {
            self.stats.lock().unwrap().skipped_input += 1;
        }
        self.latest.1.notify_one();
    }

    fn enqueue(&self, frames: impl IntoIterator<Item = Frame>) {
        let mut dropped = 0;
        {
            let mut queue = self.queue.0.lock().unwrap();
            queue.extend(frames);
            while queue.len() > 16 {
                queue.pop_front();
                dropped += 1;
            }
        }
        self.stats.lock().unwrap().skipped_output += dropped;
        self.queue.1.notify_one();
    }
}

pub struct Engine {
    pub shared: Arc<Shared>,
    capture_stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Engine {
    /// `wake` is called whenever a new frame should be drawn.
    pub fn start(libs: PathBuf, settings: Settings, wake: impl Fn() + Send + Sync + 'static) -> Engine {
        let shared = Arc::new(Shared {
            epoch: Instant::now(),
            libs,
            settings: Mutex::new(settings),
            stats: Default::default(),
            status: Default::default(),
            modes: Default::default(),
            refresh: AtomicU32::new(0),
            screen: AtomicU32::new(0),
            quit: AtomicBool::new(false),
            latest: (Mutex::new(None), Condvar::new()),
            queue: (Mutex::new(VecDeque::new()), Condvar::new()),
            ready: Mutex::new(None),
            wake: Box::new(wake),
        });
        let a = shared.clone();
        let b = shared.clone();
        let threads = vec![std::thread::spawn(move || process(a)), std::thread::spawn(move || pace(b))];
        let mut engine = Engine { shared, capture_stop: Default::default(), threads };
        engine.start_capture();
        engine
    }

    pub fn update(&mut self, settings: &Settings) {
        let old = std::mem::replace(&mut *self.shared.settings.lock().unwrap(), settings.clone());
        if old.device != settings.device || old.mode != settings.mode {
            self.start_capture();
        }
    }

    pub fn drawn(&self, frames: impl IntoIterator<Item = (f64, bool)>) {
        let mut stats = self.shared.stats.lock().unwrap();
        for (milliseconds, real) in frames {
            stats.total.push(milliseconds);
            if real {
                stats.real.push(milliseconds);
            }
        }
    }

    /// The newest frame that is due, if one arrived since the last call.
    pub fn take_frame(&self) -> Option<Frame> {
        let frame = self.shared.ready.lock().unwrap().take()?;
        let now = self.shared.now();
        let mut stats = self.shared.stats.lock().unwrap();
        if let Some(last) = stats.last_output.replace(now) {
            let gap = (now - last) * 1000.0;
            let usual = stats.output_gap.mean();
            if !frame.still && usual > 0.0 && gap > 1.5 * usual && gap < 1000.0 {
                stats.hitches.late_output += 1;
                stats.hitches.worst_output = stats.hitches.worst_output.max(gap);
            }
            stats.output_gap.push(gap);
        }
        stats.delay.push((now - frame.stamp) * 1000.0);
        let waited = (now - frame.due) * 1000.0;
        if waited > 8.0 && waited < 1000.0 {
            stats.hitches.undrawn += 1;
            stats.hitches.worst_undrawn = stats.hitches.worst_undrawn.max(waited);
        }
        Some(frame)
    }

    /// Closes and reopens the device.
    pub fn restart_capture(&mut self) {
        self.start_capture();
    }

    fn start_capture(&mut self) {
        self.capture_stop.store(true, Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        self.capture_stop = stop.clone();
        let shared = self.shared.clone();
        // Not joined: a device with no signal blocks the read until it is unplugged or resumes.
        std::thread::spawn(move || capture_thread(shared, stop));
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.capture_stop.store(true, Relaxed);
        self.shared.quit.store(true, Relaxed);
        self.shared.latest.1.notify_all();
        self.shared.queue.1.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        // Give the capture thread a moment to release the device cleanly.
        for _ in 0..50 {
            if DEVICES.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Asks Windows to run this thread promptly even while a game or browser is busy, as it
/// does for media playback, until the value returned is dropped. Without it nothing breaks.
/// Not for the AI thread: it spins while the GPU works.
fn prompt_thread() -> Option<Prompt> {
    use windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
    let mut task = 0;
    unsafe { AvSetMmThreadCharacteristicsW(windows::core::w!("Playback"), &mut task) }
        .map_err(|e| log::warn!("thread priority: {e}"))
        .ok()
        .map(Prompt)
}

struct Prompt(windows::Win32::Foundation::HANDLE);

impl Drop for Prompt {
    fn drop(&mut self) {
        let _ = unsafe { windows::Win32::System::Threading::AvRevertMmThreadCharacteristics(self.0) };
    }
}

fn capture_thread(shared: Arc<Shared>, stop: Arc<AtomicBool>) {
    let _prompt = prompt_thread();
    let set = |text: String| shared.status.lock().unwrap().capture = text;
    let (device, mode) = {
        let s = shared.settings.lock().unwrap();
        (s.device.clone(), s.mode.clone())
    };
    if device == TEST_PATTERN || device.is_empty() {
        set(String::new());
        *shared.modes.lock().unwrap() = Default::default();
        test_pattern(&shared, &stop);
        return;
    }
    set("Opening the device...".into());
    // Retry until told to stop: unplugging, sleep or a console turning off all recover.
    while !stop.load(Relaxed) {
        let Some(owner) = Owner::claim(&device) else {
            set("Waiting for the device to be released (no signal?)".into());
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        let clock = std::cell::RefCell::new(SourceClock::new(1.0 / 60.0));
        let mut first = true;
        let signal = std::cell::Cell::new(1.0 / 60.0);
        let mut repeats = Repeats::default();
        let mut halved = false;
        let mut previous: Vec<u8> = Vec::new();
        let mut cadence = Cadence::default();
        let listed = |modes: &[capture::Mode]| {
            log::info!("capture modes offered: {}", modes.len());
            let used = modes.iter().find(|m| m.label == mode).or_else(|| capture::preferred(modes));
            if let Some(m) = used {
                signal.set(1.0 / m.fps.max(1.0));
                clock.borrow_mut().period = signal.get();
            }
            *shared.modes.lock().unwrap() =
                (modes.iter().map(|m| m.label.clone()).collect(), used.map(|m| m.label.clone()).unwrap_or_default());
        };
        let stopped = || stop.load(Relaxed);
        let result = capture::run(&device, &mode, listed, stopped, |rgba, width, height, arrived, age| {
            if let Some(age) = age {
                shared.stats.lock().unwrap().age.push(age);
            }
            if std::mem::take(&mut first) {
                set(String::new());
            }
            let (thirty, multiplier, smooth, vsync) = {
                let s = shared.settings.lock().unwrap();
                (s.game_30, s.multiplier, s.smooth, s.vsync)
            };
            // How many signal frames make one 30 fps game frame.
            let every = if thirty { (1.0 / signal.get() / 30.0).round().max(1.0) } else { 1.0 };
            if (every > 1.0) != halved {
                halved = every > 1.0;
                *clock.borrow_mut() = SourceClock::new(signal.get() * every);
            }
            let time = shared.now();
            let sample: Vec<u8> = rgba.iter().skip(1).step_by(4 * 997).copied().collect();
            let (late, ended) = cadence.feed(&rgba, time, signal.get());
            let new = every <= 1.0 || repeats.is_new(&rgba, time, signal.get() * every / 2.0);
            {
                let hitches = &mut shared.stats.lock().unwrap().hitches;
                hitches.raw += 1;
                hitches.raw_late += late as u32;
                if let Some(n) = ended {
                    hitches.runs[n.min(3) as usize - 1] += 1;
                }
                hitches.quiet += (every > 1.0 && repeats.quiet) as u32;
            }
            if !new {
                return;
            }
            if sample == previous {
                shared.stats.lock().unwrap().hitches.repeated += 1;
            }
            previous = sample;
            // One signal frame: the most a picture is late when the one before was held too long.
            // Not without frame generation, including when the screen is too slow to allow it.
            let refresh = shared.refresh.load(Relaxed) as f64;
            let capped = vsync && refresh > 0.0 && refresh * signal.get() * every < 1.9;
            let even = smooth && multiplier > 1 && !capped;
            clock.borrow_mut().slack = if even { signal.get().min(1.0 / 60.0) } else { 0.0 };
            let still = every > 1.0 && repeats.still;
            shared.publish(Picture::new(rgba, width, height), &mut clock.borrow_mut(), arrived, still);
        });
        drop(owner);
        let Err(e) = result else { return };
        if stop.load(Relaxed) {
            return;
        }
        log::error!("capture failed: {e:#}");
        set(format!(
            "Can't capture: {e:#}. Retrying. Close other apps using the card and check Windows camera privacy settings."
        ));
        for _ in 0..20 {
            if stop.load(Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

pub fn test_frame(i: u32, width: u32, height: u32) -> Picture {
    let mut rgba = vec![255u8; (width * height * 4) as usize];
    for (n, px) in rgba.chunks_exact_mut(4).enumerate() {
        let x = n as u32 % width;
        let y = n as u32 / width;
        let line = if x % 80 < 2 || y % 80 < 2 { 22 } else { 0 };
        let shade = (x * 60 / width) as u8 + 18 + line;
        px[..3].copy_from_slice(&[shade, shade, shade + 14]);
    }
    let left = (i * 6) % (width - width / 12);
    for y in height * 3 / 8..height * 5 / 8 {
        for x in left..left + width / 12 {
            let p = ((y * width + x) * 4) as usize;
            rgba[p..p + 3].copy_from_slice(&[118, 185, 0]);
        }
    }
    Picture::new(rgba, width, height)
}

fn test_pattern(shared: &Shared, stop: &AtomicBool) {
    let mut clock = SourceClock::new(1.0 / 60.0);
    let (mut i, mut due) = (0, Instant::now());
    while !stop.load(Relaxed) {
        shared.publish(test_frame(i, 1280, 720), &mut clock, Instant::now(), false);
        i += 1;
        due += Duration::from_micros(16_667);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
    }
}

/// Moves each queued frame to `ready` at its due time and wakes the window.
fn pace(shared: Arc<Shared>) {
    let _prompt = prompt_thread();
    let (lock, signal) = &shared.queue;
    while !shared.quit.load(Relaxed) {
        let mut queue = lock.lock().unwrap();
        let now = shared.now();
        let mut chosen = None;
        let mut dropped = 0;
        while queue.front().is_some_and(|f| f.due <= now + 0.0003) {
            dropped += chosen.is_some() as u64;
            chosen = queue.pop_front();
        }
        if let Some(frame) = chosen {
            drop(queue);
            shared.stats.lock().unwrap().skipped_output += dropped;
            let unseen = shared.ready.lock().unwrap().replace(frame).is_some();
            shared.stats.lock().unwrap().hitches.unseen += unseen as u32;
            (shared.wake)();
            continue;
        }
        match queue.front().map(|f| f.due - now) {
            None => drop(signal.wait_timeout(queue, Duration::from_millis(50)).unwrap()),
            Some(wait) => {
                drop(queue);
                // std's sleep uses a high resolution timer on Windows.
                std::thread::sleep(Duration::from_secs_f64((wait - 0.0002).clamp(0.0002, 0.002)));
            }
        }
    }
}

/// The loaded models for one source size and one set of settings.
pub struct Pipeline {
    pub sr: Option<nv::SuperRes>,
    pub fg: Option<nv::FrameGen>,
    transfer: nv::Transfer,
    pool: Vec<Arc<Picture>>,
    fg_first: bool,
    primed: bool,
    pub notes: Vec<String>,
    /// This pipeline wrote the crash marker and has not yet shown upscaling to work.
    unproven: u32,
}

/// Frames upscaling must survive before its crash guard is removed.
const PROVING: u32 = 30;

impl Drop for Pipeline {
    fn drop(&mut self) {
        // Reached on every orderly exit. A crash that kills the process skips this,
        // so the marker is still there at the next start.
        if self.unproven > 0 {
            let _ = std::fs::remove_file(sr_marker());
        }
    }
}

/// For testing the crash handling: CAPTUREBOOST_FAULT=sr or fg fakes a GPU crash after 120 frames.
fn injected_fault(upscaling: bool) -> Result<()> {
    static FRAMES: AtomicU32 = AtomicU32::new(0);
    let Ok(kind) = std::env::var("CAPTUREBOOST_FAULT") else { return Ok(()) };
    if (kind == "fg" || upscaling) && FRAMES.fetch_add(1, Relaxed) == 120 {
        let step = if kind == "sr" { "running upscaling" } else { "running frame generation" };
        return Err(anyhow::Error::from(nv::GpuBroken("injected for testing".into()))).context(step);
    }
    Ok(())
}

fn fatal(e: &anyhow::Error) -> bool {
    e.downcast_ref::<nv::GpuBroken>().is_some()
}

/// Copies a GPU frame to memory, reusing a picture nobody shows any more.
fn fetch(transfer: &mut nv::Transfer, pool: &mut Vec<Arc<Picture>>, buffer: &nv::Buffer) -> Result<Arc<Picture>> {
    let (width, height) = buffer.size();
    let free = pool.iter().position(|p| Arc::strong_count(p) == 1 && (p.width, p.height) == (width, height));
    let mut picture = match free {
        Some(i) => pool.swap_remove(i),
        None => Arc::new(Picture::new(Vec::new(), width, height)),
    };
    let p = Arc::get_mut(&mut picture).expect("unshared picture");
    transfer.download(buffer, &mut p.rgba)?;
    p.id = next_id();
    if pool.len() < 24 {
        pool.push(picture.clone());
    }
    Ok(picture)
}

impl Pipeline {
    pub fn new(rt: &nv::Runtime, s: &Settings, w: u32, h: u32) -> Result<Pipeline> {
        let mut notes = Vec::new();
        let scale = fit_scale(s.scale, w, h);
        if scale != s.scale {
            notes.push(format!("Upscale set to {}: more would exceed 4K from {w}x{h}", SCALES[scale].1));
        }
        let blocked = upscaling_blocked() && (scale > 0 || s.cleanup > 0);
        if blocked {
            notes.push("Upscaling is off because it crashed the GPU before".into());
        }
        let scale = if blocked { 0 } else { scale };
        let mut output = scaled(scale, w, h);
        // NVIDIA's numbering: upscaling 1-4, denoise from 8, deblur from 12,
        // upscaling of clean (high bitrate) sources from 16.
        let wanted = if blocked {
            None
        } else if scale > 0 {
            Some(s.quality as u32 + if s.natural { 16 } else { 1 })
        } else if s.cleanup > 0 {
            Some(if s.cleanup == 1 { 8 } else { 12 } + s.quality as u32)
        } else {
            None
        };
        let mut sr = None;
        let mut unproven = 0;
        if let Some(level) = wanted {
            if !sr_marker().exists() && std::fs::write(sr_marker(), "the app stopped while upscaling was starting").is_ok() {
                unproven = PROVING;
            }
            // Logged first: a native crash would leave nothing afterwards.
            log::info!("loading upscaling {w}x{h} -> {}x{} level {level}", output.0, output.1);
            match nv::SuperRes::new(rt, (w, h), output, level).context("loading upscaling") {
                Ok(effect) => sr = Some(effect),
                Err(e) if fatal(&e) => return Err(e),
                Err(e) => {
                    if std::mem::take(&mut unproven) > 0 {
                        let _ = std::fs::remove_file(sr_marker());
                    }
                    log::error!("super resolution unavailable: {e:#}");
                    notes.push(format!("Upscaling is off: {e:#}"));
                    output = (w, h);
                }
            }
        }
        let mut fg = None;
        if s.multiplier > 1 {
            let size = if s.fg_first { (w, h) } else { output };
            log::info!("loading frame generation {}x{} mode {}", size.0, size.1, s.fg_quality);
            match nv::FrameGen::new(rt, size.0, size.1, s.fg_quality as u32, s.multiplier).context("loading frame generation") {
                Ok(effect) => fg = Some(effect),
                Err(e) if fatal(&e) => return Err(e),
                Err(e) => {
                    log::error!("frame generation unavailable: {e:#}");
                    notes.push(format!("Frame generation is off (needs an RTX 40 or 50): {e:#}"));
                }
            }
        }
        log::info!(
            "pipeline {w}x{h} -> {}x{} scale={} quality={} cleanup={} sr={} fg={} fgq={} first={} {notes:?}",
            output.0, output.1, SCALES[scale].1, QUALITY[s.quality], CLEANUP[s.cleanup], sr.is_some(),
            fg.is_some(), FG_QUALITY[s.fg_quality], s.fg_first
        );
        Ok(Pipeline { sr, fg, transfer: nv::Transfer::new(rt), pool: Vec::new(), fg_first: s.fg_first, primed: false, notes, unproven })
    }

    /// Hands each picture for this source frame to `emit` as soon as it is ready,
    /// in display order, with its position and how many there will be.
    pub fn process(
        &mut self,
        source: &Arc<Picture>,
        multiplier: u32,
        mut emit: impl FnMut(Arc<Picture>, usize, usize),
    ) -> Result<()> {
        let Pipeline { sr, fg, transfer, pool, fg_first, primed, unproven, .. } = self;
        let mut survived = || {
            if *unproven > 0 {
                *unproven -= 1;
                if *unproven == 0 {
                    let _ = std::fs::remove_file(sr_marker());
                }
            }
        };
        injected_fault(sr.is_some())?;
        let mut generator = fg.as_mut().filter(|_| multiplier > 1);
        let count = if generator.is_some() && *primed { multiplier as usize } else { 1 };

        if *fg_first && generator.is_some() {
            // Interpolate at the capture size, then upscale every frame.
            let fg = generator.take().unwrap();
            fg.advance()?;
            transfer.upload(&source.rgba, &mut fg.current)?;
            for i in 0..count {
                let from = if i + 1 < count {
                    fg.run(i as u32 + 1, multiplier).context("running frame generation")?;
                    &fg.output
                } else {
                    &fg.current
                };
                let picture = match sr.as_mut() {
                    Some(sr) => {
                        transfer.copy(from, &mut sr.input).context("copying into upscaling")?;
                        sr.run().context("running upscaling")?;
                        fetch(transfer, pool, &sr.output).context("reading from upscaling")?
                    }
                    None => fetch(transfer, pool, from)?,
                };
                emit(picture, i, count);
            }
            *primed = true;
            survived();
            return Ok(());
        }

        if let Some(sr) = sr.as_mut() {
            transfer.upload(&source.rgba, &mut sr.input).context("copying into upscaling")?;
            sr.run().context("running upscaling")?;
        }
        match generator {
            Some(fg) => {
                fg.advance()?;
                match sr.as_ref() {
                    Some(sr) => transfer.copy(&sr.output, &mut fg.current)?,
                    None => transfer.upload(&source.rgba, &mut fg.current)?,
                }
                for i in 1..count {
                    fg.run(i as u32, multiplier).context("running frame generation")?;
                    emit(fetch(transfer, pool, &fg.output)?, i - 1, count);
                }
                *primed = true;
            }
            None => *primed = false,
        }
        let real = match sr.as_ref() {
            Some(sr) => fetch(transfer, pool, &sr.output)?,
            None => source.clone(),
        };
        emit(real, count - 1, count);
        survived();
        Ok(())
    }
}

/// Loads both effects on synthetic frames. Returns (report, all passed).
pub fn self_test(rt: &nv::Runtime) -> (String, bool) {
    let s = Settings { scale: 3, multiplier: 2, ..Settings::default() };
    let run = || -> Result<(String, bool)> {
        let mut p = Pipeline::new(rt, &s, 1280, 720)?;
        p.process(&Arc::new(test_frame(0, 1280, 720)), 2, |_, _, _| {})?;
        let next = Arc::new(test_frame(10, 1280, 720));
        let started = Instant::now();
        let mut out = 0;
        p.process(&next, 2, |_, _, _| out += 1)?;
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        let (up, generated) = (p.sr.is_some(), p.fg.is_some() && out == 2);
        let mark = |ok| if ok { "OK" } else { "FAILED" };
        Ok((
            format!(
                "Super resolution: {}\nFrame generation: {}\n720p to 1440p, 2x: {ms:.0} ms\n{}",
                mark(up),
                mark(generated),
                p.notes.join("\n")
            ),
            up && generated,
        ))
    };
    let result = run().unwrap_or_else(|e| (format!("Self-test FAILED: {e:#}"), false));
    log::info!("self-test: {}", result.0);
    result
}

fn process(shared: Arc<Shared>) {
    let runtime = nv::Runtime::load(&shared.libs);
    if let Err(e) = &runtime {
        log::error!("NVIDIA runtime: {e:#}");
    }
    SR_BLOCKED.store(sr_marker().exists(), Relaxed);
    let mut pipeline: Option<Pipeline> = None;
    let mut key = None;
    let mut delay = AutoDelay::default();
    let (mut asked, mut reduced, mut note) = (None, None::<Settings>, String::new());
    let mut costs: VecDeque<f64> = VecDeque::new();
    let mut failures = 0;
    while !shared.quit.load(Relaxed) {
        let raw = {
            let mut slot = shared.latest.0.lock().unwrap();
            if slot.is_none() {
                slot = shared.latest.1.wait_timeout(slot, Duration::from_millis(50)).unwrap().0;
            }
            slot.take()
        };
        let Some(Raw { picture, stamp, period, slack, published, still, arrived }) = raw else { continue };
        let user = shared.settings.lock().unwrap().clone();
        let (w, h) = (picture.width, picture.height);
        let blocked = upscaling_blocked();
        if asked != Some((user.ai_key(), user.multiplier, blocked)) {
            // A new choice cancels earlier reductions and earlier failures.
            (asked, reduced, note, failures) = (Some((user.ai_key(), user.multiplier, blocked)), None, String::new(), 0);
            costs.clear();
        }
        let s = reduced.clone().unwrap_or_else(|| user.clone());
        let plain = |text: String| {
            {
                let mut status = shared.status.lock().unwrap();
                (status.ai, status.loading) = (text, false);
            }
            {
                let mut stats = shared.stats.lock().unwrap();
                (stats.source, stats.output) = ((w, h), (w, h));
                stats.hold = (0.0, 0.0);
            }
            shared.enqueue([Frame { picture: picture.clone(), original: picture.clone(), stamp, due: stamp, still, arrived, real: true }]);
        };
        let rt = match &runtime {
            Ok(rt) => rt,
            Err(e) => {
                plain(format!("AI is unavailable: {e:#}"));
                continue;
            }
        };
        if GPU_BROKEN.load(Relaxed) {
            let advice = if upscaling_blocked() { " Restarting keeps frame generation and leaves upscaling off." } else { "" };
            plain(format!("The GPU's AI processing crashed. Showing plain video until you restart.{advice}"));
            continue;
        }
        if failures >= 4 {
            plain("AI keeps failing, showing plain video (see the log). Change a setting to retry.".into());
            continue;
        }
        // Never make more frames than the screen can show.
        let nominal = (1.0 / period).round().max(1.0);
        let refresh = shared.refresh.load(Relaxed) as f64;
        let mut multiplier = s.multiplier;
        let mut capped = String::new();
        if user.vsync && refresh > 0.0 {
            let allowed = ((refresh / nominal * 1.05) as u32).max(1);
            if multiplier > allowed {
                multiplier = allowed;
                capped = format!("Frame generation limited to {allowed}x by the {refresh:.0} Hz screen");
            }
        }
        // The multiplier is not part of the key, so capping never reloads models.
        let wanted = (s.ai_key(), w, h, blocked);
        let loading = key != Some(wanted);
        // The playback delay is chosen from earlier frames, before this one is ready.
        // With slack the stamp is the frame's place on the even beat, so the work is timed from
        // when the frame came, and the slack is added on top for those that come late.
        let from = if slack > 0.0 { published } else { stamp };
        let wait = delay.value() + slack;
        shared.stats.lock().unwrap().hold = (delay.value() * 1000.0, slack * 1000.0);
        let mut needed = 0.0f64;
        let mut size = (w, h);
        let result = (|| -> Result<f64> {
            if loading {
                shared.status.lock().unwrap().loading = true;
                (shared.wake)();
                pipeline = None; // free GPU memory first
                pipeline = Some(Pipeline::new(rt, &s, w, h)?);
                key = Some(wanted);
            }
            let p = pipeline.as_mut().unwrap();
            let started = Instant::now();
            p.process(&picture, multiplier, |out, i, count| {
                let offset = i as f64 * period / count as f64;
                let now = shared.now();
                needed = needed.max(now - from - offset);
                let over = (now - (stamp + wait + offset)) * 1000.0;
                // Before the first measurements there is no delay to be late against.
                if !loading && wait > slack && over > 1.0 {
                    let hitches = &mut shared.stats.lock().unwrap().hitches;
                    hitches.unready += 1;
                    hitches.worst_unready = hitches.worst_unready.max(over);
                }
                size = (out.width, out.height);
                // Load time would distort the timing, so that frame is not shown.
                if !loading {
                    let original = picture.clone();
                    shared.enqueue([Frame { picture: out, original, stamp, due: stamp + wait + offset, still, arrived, real: i + 1 == count }]);
                }
            })?;
            Ok(started.elapsed().as_secs_f64())
        })();
        match result {
            Ok(cost) => {
                failures = 0;
                let mut notes = pipeline.as_ref().map(|p| p.notes.clone()).unwrap_or_default();
                notes.extend([note.clone(), capped].into_iter().filter(|n| !n.is_empty()));
                {
                    let mut status = shared.status.lock().unwrap();
                    (status.ai, status.loading) = (notes.join(". "), false);
                }
                if loading {
                    *shared.stats.lock().unwrap() = Stats::default();
                    shared.queue.0.lock().unwrap().clear();
                    delay = AutoDelay::default();
                    costs.clear();
                    continue;
                }
                {
                    let mut stats = shared.stats.lock().unwrap();
                    stats.ai.push(cost * 1000.0);
                    stats.source = (w, h);
                    stats.output = size;
                }
                delay.update(needed);
                costs.push_back(cost);
                if costs.len() > 90 {
                    costs.pop_front();
                    let mut sorted: Vec<f64> = costs.iter().copied().collect();
                    sorted.sort_by(f64::total_cmp);
                    if user.auto_reduce && sorted[sorted.len() / 2] > 0.92 * period {
                        if let Some((next, what)) = lighter(&s, w, h) {
                            note = format!("GPU too slow: {what}");
                            log::info!("{note}");
                            reduced = Some(next);
                        }
                        costs.clear();
                    }
                }
            }
            Err(e) => {
                log::error!("processing failed ({w}x{h}, {s:?}): {e:#}");
                failures += 1;
                plain(format!("Processing failed: {e}"));
                if fatal(&e) {
                    GPU_BROKEN.store(true, Relaxed);
                    // Which step reports a GPU crash does not say which one caused it, so
                    // upscaling is blocked whenever it was on: frame generation alone is the safer state.
                    let upscaling = !upscaling_blocked() && (s.cleanup > 0 || fit_scale(s.scale, w, h) > 0);
                    if upscaling {
                        SR_BLOCKED.store(true, Relaxed);
                        if let Err(e) = std::fs::write(sr_marker(), format!("{e:#}")) {
                            log::error!("could not remember the crash: {e}");
                        }
                    } else if !upscaling_blocked() {
                        // Upscaling was not on, so it is not to blame.
                        let _ = std::fs::remove_file(sr_marker());
                    }
                    // Destroying effects on a dead context can crash the process.
                    std::mem::forget(pipeline.take());
                } else {
                    pipeline = None;
                    if user.auto_reduce {
                        if let Some((next, what)) = lighter(&s, w, h) {
                            note = format!("Reduced after an error: {what}");
                            reduced = Some(next);
                        }
                    }
                }
                key = None;
            }
        }
    }
    if GPU_BROKEN.load(Relaxed) {
        std::mem::forget(pipeline);
    }
}
