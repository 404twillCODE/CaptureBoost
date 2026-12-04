//! Pure decision logic: settings, scale limits, timing.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

pub const SCALES: [(f32, &str); 6] =
    [(1.0, "Off"), (4.0 / 3.0, "1.33x"), (1.5, "1.5x"), (2.0, "2x"), (3.0, "3x"), (4.0, "4x")];
pub const QUALITY: [&str; 4] = ["Low", "Medium", "High", "Ultra"];
pub const FG_QUALITY: [&str; 3] = ["Low", "Medium", "High"];
pub const CLEANUP: [&str; 3] = ["Off", "Denoise", "Sharpen"];

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct Settings {
    pub device: String,
    pub mode: String,
    /// "auto", "none" or a recording device name.
    pub audio: String,
    pub scale: usize,
    pub quality: usize,
    /// Same-resolution clean-up, used when nothing is upscaled.
    pub cleanup: usize,
    pub multiplier: u32,
    pub fg_quality: usize,
    pub fg_first: bool,
    pub vsync: bool,
    pub auto_reduce: bool,
    pub av_sync: bool,
    pub audio_offset_ms: i32,
    pub volume: u32,
    pub mute: bool,
    pub show_stats: bool,
    pub check_updates: bool,
    /// The game renders at 30 fps inside a faster signal, so repeats are dropped.
    pub game_30: bool,
    /// Upscale with NVIDIA's model for clean sources, which repaints less than the usual one.
    pub natural: bool,
    /// Show frames on an even beat, one signal frame later, to hide uneven delivery.
    pub smooth: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            device: String::new(),
            mode: String::new(),
            audio: "auto".into(),
            scale: 0,
            quality: 2,
            cleanup: 0,
            multiplier: 2,
            fg_quality: 1,
            fg_first: false,
            vsync: true,
            auto_reduce: true,
            av_sync: true,
            audio_offset_ms: 0,
            volume: 100,
            mute: false,
            show_stats: false,
            check_updates: true,
            game_30: false,
            natural: true,
            smooth: true,
        }
    }
}

impl Settings {
    /// Keeps values from an edited or older file inside their ranges.
    pub fn sanitised(mut self) -> Self {
        self.scale = self.scale.min(SCALES.len() - 1);
        self.quality = self.quality.min(QUALITY.len() - 1);
        self.cleanup = self.cleanup.min(CLEANUP.len() - 1);
        self.multiplier = self.multiplier.clamp(1, 4);
        self.fg_quality = self.fg_quality.min(FG_QUALITY.len() - 1);
        self.volume = self.volume.min(150);
        self
    }

    /// The parts that decide which models are loaded.
    pub fn ai_key(&self) -> (usize, usize, usize, bool, usize, bool, bool, bool) {
        (self.scale, self.quality, self.cleanup, self.multiplier > 1, self.fg_quality, self.fg_first, self.auto_reduce, self.natural)
    }
}

/// Largest offered upscale, up to the one asked for, that stays within 4K.
pub fn fit_scale(wanted: usize, w: u32, h: u32) -> usize {
    (0..=wanted.min(SCALES.len() - 1))
        .rev()
        .find(|&i| i == 0 || (h as f32 * SCALES[i].0 <= 2160.5 && w as f32 * SCALES[i].0 <= 4096.5))
        .unwrap_or(0)
}

pub fn scaled(i: usize, w: u32, h: u32) -> (u32, u32) {
    ((w as f32 * SCALES[i].0).round() as u32, (h as f32 * SCALES[i].0).round() as u32)
}

/// The next cheaper setting when the GPU cannot keep up.
pub fn lighter(s: &Settings, w: u32, h: u32) -> Option<(Settings, String)> {
    let mut next = s.clone();
    if s.multiplier > 1 && s.fg_quality > 0 {
        next.fg_quality = 0;
        return Some((next, "frame generation quality set to Low".into()));
    }
    if s.multiplier > 2 {
        next.multiplier -= 1;
        return Some((next.clone(), format!("frame generation {}x", next.multiplier)));
    }
    let used = fit_scale(s.scale, w, h);
    if used > 0 {
        next.scale = used - 1;
        return Some((next.clone(), format!("upscale {}", SCALES[next.scale].1)));
    }
    None
}

/// Frame rate presets. Upscaling is a separate choice and is left alone.
pub fn preset(s: &mut Settings, game_30: bool, multiplier: u32) {
    s.game_30 = game_30;
    s.multiplier = multiplier;
    s.fg_quality = 1;
    s.fg_first = false;
}

/// The smallest upscale that fills the screen, within 4K.
pub fn fill_screen(screen: u32, source: u32) -> usize {
    (0..SCALES.len())
        .find(|&i| source as f32 * SCALES[i].0 >= screen.min(2160) as f32 - 1.0)
        .unwrap_or(SCALES.len() - 1)
}

/// Every 97th pixel's green: enough to see motion, cheap enough for 4K.
fn sample(rgba: &[u8]) -> Vec<u8> {
    rgba.iter().skip(1).step_by(4 * 97).copied().collect()
}

/// Whether two samples differ by more than a capture card's noise.
fn moved(a: &[u8], b: &[u8]) -> bool {
    a.len() != b.len() || a.iter().zip(b).filter(|(a, b)| a.abs_diff(**b) > 6).count() > a.len() / 2000
}

/// Decides which frames of a signal are new game frames when the game runs at half its rate.
#[derive(Default)]
pub struct Repeats {
    sample: Vec<u8>,
    taken: Option<f64>,
    /// The picture before was held a signal frame too long, so the next may follow at once.
    owed: bool,
    /// Pictures passed on in a row without clear movement.
    calm: u32,
    /// The last frame was passed on for being overdue, although it did differ from the one
    /// before: a change too small to count as movement.
    pub quiet: bool,
    /// The last frame was passed on only so a still screen keeps coming, so the longer
    /// gap before it is on purpose.
    pub still: bool,
}

/// This many pictures without clear movement and they are passed on at the game's rate.
const CALM: u32 = 3;

impl Repeats {
    /// `period` is half a game frame. A picture with no clear movement is passed on every
    /// third, and after a few of those at the game's own rate: it may be moving too slightly
    /// to tell, and the output must not stay low.
    pub fn is_new(&mut self, rgba: &[u8], time: f64, period: f64) -> bool {
        let sample = sample(rgba);
        let since = self.taken.map_or(f64::MAX, |t| time - t);
        let moved = moved(&sample, &self.sample);
        // A game frame lasts two periods. The margins allow for uneven arrival.
        let soonest = if self.owed { 0.5 } else { 1.3 };
        let overdue = if self.calm < CALM { 2.5 } else { 1.6 };
        let new = (moved && since > soonest * period) || since > overdue * period;
        self.quiet = new && !moved && sample != self.sample;
        self.still = new && !moved;
        if new {
            // Three signal frames for one picture: the next one is usually only sent once.
            // At the faster rate, one taken without movement may be a repeat, with the new
            // picture right behind it.
            self.owed = (moved && since > 2.5 * period && since < 4.0 * period) || (!moved && self.calm >= CALM);
            self.calm = if moved { 0 } else { self.calm.saturating_add(1) };
            (self.sample, self.taken) = (sample, Some(time));
        }
        new
    }
}

/// The furthest a smoothed time may be from the real arrival, in seconds.
const MAX_LAG: f64 = 0.008;

/// What the capture device delivers, before any frame is dropped. For the log only: it tells
/// a frame lost on the way from one the source itself held.
#[derive(Default)]
pub struct Cadence {
    sample: Vec<u8>,
    last: Option<f64>,
    run: u32,
}

impl Cadence {
    /// `period` is one signal frame. Returns whether it arrived late and, when a new picture
    /// begins, for how many frames the one before was sent.
    pub fn feed(&mut self, rgba: &[u8], time: f64, period: f64) -> (bool, Option<u32>) {
        let late = self.last.replace(time).is_some_and(|t| time - t > 1.5 * period);
        let sample = sample(rgba);
        if !moved(&sample, &self.sample) {
            self.run += 1;
            return (late, None);
        }
        let ended = (self.run > 0).then_some(self.run);
        (self.sample, self.run) = (sample, 1);
        (late, ended)
    }
}

/// Smooths frame arrival times, which jitter with USB and scheduling. Times are seconds.
pub struct SourceClock {
    pub period: f64,
    /// How much further than usual a stamp may trail its arrival, so that a late frame keeps
    /// its place on the even beat. The playback delay has to allow for it.
    pub slack: f64,
    t: Option<f64>,
    last: f64,
    gaps: VecDeque<f64>,
}

impl SourceClock {
    pub fn new(period: f64) -> Self {
        SourceClock { period, slack: 0.0, t: None, last: 0.0, gaps: VecDeque::new() }
    }

    pub fn tick(&mut self, arrival: f64) -> f64 {
        let previous = std::mem::replace(&mut self.last, arrival);
        let Some(t) = self.t else {
            self.t = Some(arrival);
            return arrival;
        };
        let expected = t + self.period;
        let error = arrival - expected;
        let now = if error.abs() > 2.5 * self.period {
            self.gaps.push_back(arrival - previous);
            if self.gaps.len() > 9 {
                self.gaps.pop_front();
            }
            let mut sorted: Vec<f64> = self.gaps.iter().copied().collect();
            sorted.sort_by(f64::total_cmp);
            let usual = sorted[sorted.len() / 2];
            // Only a repeated gap means the rate really differs; one hiccup does not.
            if sorted.len() == 9 && usual > 0.0 && usual < 0.1 {
                self.period = usual;
            }
            arrival
        } else {
            // Only jitter teaches the period. A still screen is passed on more slowly, and
            // must not stretch it, or motion resumes against the wrong timing.
            if error.abs() < 0.2 * self.period {
                self.period += 0.002 * error;
            }
            // With slack, no further than the playback delay allows for, or it could not be
            // shown on time.
            let behind = if self.slack > 0.0 { self.slack + 0.002 } else { MAX_LAG };
            // Smoothing is for jitter only. Left to itself the stamp would trail a slower
            // source, or run ahead of a faster one, by tens of milliseconds.
            (expected + 0.05 * error).clamp(arrival - behind, arrival + MAX_LAG)
        };
        self.t = Some(now);
        now
    }
}

/// Smallest playback delay that still lets almost every frame arrive on time.
#[derive(Default)]
pub struct AutoDelay {
    samples: VecDeque<f64>,
    value: f64,
}

impl AutoDelay {
    pub fn value(&self) -> f64 {
        self.value
    }

    pub fn update(&mut self, needed: f64) -> f64 {
        self.samples.push_back(needed.min(0.2));
        if self.samples.len() > 120 {
            self.samples.pop_front();
        }
        let mut sorted: Vec<f64> = self.samples.iter().copied().collect();
        sorted.sort_by(f64::total_cmp);
        let target = sorted[(0.95 * (sorted.len() - 1) as f64) as usize] + 0.002;
        if target > self.value {
            self.value = target;
        } else {
            self.value += 0.01 * (target - self.value);
        }
        self.value
    }
}

/// Finds the sound input that belongs to a capture device by shared words. Never a microphone.
pub fn match_audio(video: &str, inputs: &[String]) -> Option<String> {
    let words = |s: &str| -> Vec<String> {
        s.to_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).map(String::from).collect()
    };
    let ignore = ["video", "audio", "camera", "capture", "device", "virtual", "hdmi"];
    let wanted: Vec<String> = words(video)
        .into_iter()
        .filter(|w| w.len() >= 3 && !w.chars().all(|c| c.is_ascii_digit()) && !ignore.contains(&w.as_str()))
        .collect();
    inputs
        .iter()
        .filter(|n| !words(n).iter().any(|w| w == "mic" || w == "microphone"))
        .map(|n| (words(n).iter().filter(|w| wanted.contains(w)).count(), n))
        .filter(|(score, _)| *score > 0)
        .max_by_key(|(score, _)| *score)
        .map(|(_, n)| n.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_is_capped_at_4k() {
        assert_eq!(SCALES[fit_scale(5, 1280, 720)].1, "3x");
        assert_eq!(SCALES[fit_scale(5, 1920, 1080)].1, "2x");
        assert_eq!(SCALES[fit_scale(5, 2560, 1440)].1, "1.5x");
        assert_eq!(fit_scale(5, 3840, 2160), 0);
    }

    #[test]
    fn upscale_fills_the_screen() {
        for (screen, scale) in [(1080, "Off"), (1440, "1.33x"), (2160, "2x")] {
            assert_eq!(SCALES[fill_screen(screen, 1080)].1, scale);
        }
    }

    #[test]
    fn repeats_are_dropped_and_still_pictures_keep_coming() {
        let p = 1.0 / 60.0;
        let mut r = Repeats::default();
        // A 30 fps game: the picture changes on every second frame.
        let taken: Vec<usize> = (0..12).filter(|&i| r.is_new(&vec![(i / 2 * 40) as u8; 40_000], i as f64 * p, p)).collect();
        assert_eq!(taken, vec![0, 2, 4, 6, 8, 10]);
        // A moving picture is never called still, or real stutters would go unlogged.
        let mut moving = Repeats::default();
        for i in 0..12 {
            if moving.is_new(&vec![(i / 2 * 40) as u8; 40_000], i as f64 * p, p) {
                assert!(!moving.still);
            }
        }
        let mut flagged = Vec::new();
        let still: Vec<usize> = (12..20)
            .filter(|&i| {
                let new = r.is_new(&vec![200; 40_000], i as f64 * p, p);
                if new {
                    flagged.push(r.still);
                }
                new
            })
            .collect();
        assert_eq!(still, vec![13, 16, 19]);
        // It is the picture already on screen, so all of these are repeats of a still one.
        assert_eq!(flagged, vec![true, true, true]);
    }

    #[test]
    fn slight_movement_keeps_the_games_rate() {
        let p = 1.0 / 60.0;
        let mut r = Repeats::default();
        // A 30 fps picture that changes by too little to count as movement.
        let faint = |i: usize| vec![100 + (i / 2) as u8 % 2; 40_000];
        let taken: Vec<usize> = (0..18).filter(|&i| r.is_new(&faint(i), i as f64 * p, p)).collect();
        assert_eq!(taken, vec![0, 3, 6, 9, 11, 13, 15, 17]);
        // Clear movement straight after is taken at once.
        assert!(r.is_new(&vec![200; 40_000], 18.0 * p, p));
    }

    #[test]
    fn a_60_fps_picture_is_halved_and_jitter_is_tolerated() {
        let p = 1.0 / 60.0;
        let mut r = Repeats::default();
        let taken: Vec<usize> = (0..8).filter(|&i| r.is_new(&vec![(i * 30) as u8; 40_000], i as f64 * p, p)).collect();
        assert_eq!(taken, vec![0, 2, 4, 6]);
        let mut r = Repeats::default();
        let jitter = [0.0, 0.004, -0.003, 0.005, -0.004, 0.0];
        let taken = (0..6).filter(|&i| r.is_new(&vec![(i * 40) as u8; 40_000], i as f64 * 2.0 * p + jitter[i], p)).count();
        assert_eq!(taken, 6);
    }

    #[test]
    fn lighter_always_changes_the_effective_setting() {
        let mut s = Settings { scale: 5, multiplier: 2, fg_quality: 0, ..Settings::default() };
        let mut used = vec![fit_scale(s.scale, 2560, 1440)];
        while let Some((n, _)) = lighter(&s, 2560, 1440) {
            used.push(fit_scale(n.scale, 2560, 1440));
            s = n;
        }
        assert_eq!(used, vec![2, 1, 0]);
    }

    #[test]
    fn a_slower_stretch_does_not_leave_the_clock_behind() {
        let p = 1.0 / 30.0;
        let mut c = SourceClock::new(p);
        let (mut t, mut worst) = (0.0, 0.0f64);
        // Steady, then the game dips to 20 and 24 fps, then steady again.
        for (gap, frames) in [(p, 60), (0.05, 60), (p, 60), (1.0 / 24.0, 60), (p, 60)] {
            for _ in 0..frames {
                t += gap;
                worst = worst.max(t - c.tick(t));
            }
        }
        assert!(worst < 0.009, "stamps fell {:.0} ms behind", worst * 1000.0);
        assert!((c.period - p).abs() < 0.002);
    }

    #[test]
    fn cadence_counts_late_frames_and_run_lengths_despite_noise() {
        let p = 1.0 / 60.0;
        let mut c = Cadence::default();
        // (picture, signal slot): sent 2, 3, 2 times; one slot never arrives.
        let frames = [(1, 0), (1, 1), (2, 2), (2, 3), (2, 4), (3, 5), (3, 6), (4, 8)];
        let seen: Vec<(bool, Option<u32>)> = frames
            .iter()
            .map(|&(v, slot)| c.feed(&vec![v * 40 + (slot % 2) as u8; 40_000], slot as f64 * p, p))
            .collect();
        assert_eq!(seen.iter().filter_map(|s| s.1).collect::<Vec<_>>(), vec![2, 3, 2]);
        assert_eq!(seen.iter().filter(|s| s.0).count(), 1);
    }

    #[test]
    fn a_long_still_screen_does_not_disturb_the_clock() {
        let p = 1.0 / 30.0;
        let mut c = SourceClock::new(p);
        let (mut t, mut worst) = (0.0, 0.0f64);
        // Playing, 90 seconds paused (passed on every 50 ms), playing again.
        for (gap, frames) in [(p, 300), (0.05, 1800), (p, 300)] {
            for _ in 0..frames {
                t += gap;
                worst = worst.max((t - c.tick(t)).abs());
            }
        }
        assert!(worst < 0.009, "stamps strayed {:.0} ms", worst * 1000.0);
        assert!((c.period - p).abs() < 0.001);
    }

    #[test]
    fn a_change_too_small_to_see_is_reported_as_quiet() {
        let p = 1.0 / 60.0;
        let mut r = Repeats::default();
        let still = vec![10u8; 400_000];
        assert!(r.is_new(&still, 0.0, p));
        let mut faint = still.clone();
        faint[1] = 12; // below the movement threshold, but not the same picture
        assert!(!r.is_new(&faint, 2.0 * p, p));
        assert!(r.is_new(&faint, 3.0 * p, p) && r.quiet);
    }

    #[test]
    fn a_picture_following_a_long_one_is_taken_at_once() {
        let p = 1.0 / 60.0;
        let mut r = Repeats::default();
        let pictures = [1, 1, 1, 2, 3, 3, 4, 4];
        let taken: Vec<usize> = (0..8).filter(|&i| r.is_new(&vec![pictures[i] * 40; 40_000], i as f64 * p, p)).collect();
        assert_eq!(taken, vec![0, 3, 4, 6]);
    }

    /// As both users' logs show it: some pictures are sent three times and the next once, or
    /// the other way round, while the game itself runs evenly.
    #[test]
    fn uneven_delivery_comes_out_on_an_even_beat() {
        let p = 1.0 / 60.0;
        let (mut r, mut c) = (Repeats::default(), SourceClock::new(2.0 * p));
        c.slack = p;
        let runs = (0..300).map(|i| match i % 40 {
            10 | 31 => 3,
            11 | 30 => 1,
            _ => 2,
        });
        let (mut slot, mut stamps, mut worst_late) = (0, Vec::new(), 0.0f64);
        for (picture, run) in runs.enumerate() {
            for _ in 0..run {
                let time = slot as f64 * p;
                if r.is_new(&vec![(picture % 6 * 40) as u8; 40_000], time, p) {
                    let stamp = c.tick(time);
                    worst_late = worst_late.max(time - stamp);
                    stamps.push(stamp);
                }
                slot += 1;
            }
        }
        assert_eq!(stamps.len(), 300);
        let uneven = stamps.windows(2).map(|w| (w[1] - w[0] - 2.0 * p).abs()).fold(0.0, f64::max);
        assert!(uneven < 0.002, "a gap was off by {:.1} ms", uneven * 1000.0);
        assert!(worst_late < p + 0.003, "a frame came {:.1} ms after its place", worst_late * 1000.0);
    }

    #[test]
    fn with_slack_a_slow_stretch_stays_within_what_the_delay_covers() {
        let p = 1.0 / 30.0;
        let mut c = SourceClock::new(p);
        c.slack = p / 2.0;
        let (mut t, mut worst) = (0.0, 0.0f64);
        for (gap, frames) in [(p, 60), (0.05, 600), (p, 60)] {
            for _ in 0..frames {
                t += gap;
                worst = worst.max(t - c.tick(t));
            }
        }
        assert!(worst < c.slack + 0.0021, "stamps fell {:.0} ms behind", worst * 1000.0);
    }

    #[test]
    fn one_hiccup_keeps_the_period() {
        let mut c = SourceClock::new(1.0 / 60.0);
        let mut t = 0.0;
        for _ in 0..100 {
            t += 1.0 / 60.0;
            c.tick(t);
        }
        c.tick(t + 0.09);
        assert!((c.period - 1.0 / 60.0).abs() < 1e-4);
    }

    #[test]
    fn audio_matching_avoids_microphones() {
        let inputs = vec!["Microphone (2- USB3 Audio)".into(), "Digital Audio Interface (USB3 Audio)".into()];
        assert_eq!(match_audio("USB3 Video", &inputs).as_deref(), Some("Digital Audio Interface (USB3 Audio)"));
        assert_eq!(match_audio("4K60 Pro MK.2", &["Microphone (2- USB Audio Device)".into()]), None);
    }
}
