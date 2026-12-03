//! Sound passthrough from the capture device to the default output (WASAPI via cpal).

use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

pub fn inputs() -> Vec<String> {
    cpal::default_host()
        .input_devices()
        .map(|d| d.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}

/// Removes what the output rate cannot carry before the rate is lowered; without it,
/// inaudible noise on an analog input folds back as audible tones. (4th order Butterworth.)
#[derive(Clone, Copy)]
struct LowPass {
    stages: [[f32; 5]; 2],
    state: [[f32; 2]; 2],
}

impl LowPass {
    /// None unless the rate is being lowered.
    fn new(input_rate: f64, output_rate: f64) -> Option<LowPass> {
        if input_rate <= output_rate * 1.01 {
            return None;
        }
        let w = std::f64::consts::TAU * output_rate * 0.45 / input_rate;
        let stages = [0.541_196_1, 1.306_563].map(|q: f64| {
            let alpha = w.sin() / (2.0 * q);
            let a0 = 1.0 + alpha;
            let b1 = (1.0 - w.cos()) / a0;
            [b1 / 2.0, b1, b1 / 2.0, -2.0 * w.cos() / a0, (1.0 - alpha) / a0].map(|v| v as f32)
        });
        Some(LowPass { stages, state: Default::default() })
    }

    fn run(&mut self, mut x: f32) -> f32 {
        for ([b0, b1, b2, a1, a2], z) in self.stages.iter().zip(&mut self.state) {
            let y = b0 * x + z[0];
            z[0] = b1 * x - a1 * y + z[1];
            z[1] = b2 * x - a2 * y;
            x = y;
        }
        x
    }
}

/// Holds a chosen amount of sound so the delay cannot creep upwards.
struct Ring {
    data: VecDeque<f32>, // interleaved stereo at the output rate
    rate: f64,
    target: f64,
    filling: bool,
    volume: f32,
    meter: Meter,
}

/// What arrived and what went wrong since the last log line.
#[derive(Default)]
struct Meter {
    frames: u64,
    squares: f64,
    peak: f32,
    /// Sign changes of the left channel: a rough pitch of whatever is coming in.
    crossings: u64,
    positive: bool,
    underruns: u32,
    trimmed: usize,
}

impl Ring {
    fn samples(&self, seconds: f64) -> usize {
        (seconds * self.rate) as usize * 2
    }

    fn measure(&mut self, left: f32, right: f32) {
        let m = &mut self.meter;
        m.frames += 1;
        m.squares += (left as f64 * left as f64 + right as f64 * right as f64) / 2.0;
        m.peak = m.peak.max(left.abs()).max(right.abs());
        let positive = left > 0.0;
        m.crossings += (positive != m.positive) as u64;
        m.positive = positive;
    }

    fn push(&mut self, left: f32, right: f32) {
        self.data.push_back(left);
        self.data.push_back(right);
    }

    fn trim(&mut self) {
        if self.data.len() > self.samples(self.target + 0.04) {
            let excess = self.data.len() - self.samples(self.target + 0.01);
            self.data.drain(..excess & !1);
            self.meter.trimmed += excess / 2;
        }
    }

    fn pop(&mut self, frames: usize) -> Option<Vec<f32>> {
        let need = frames * 2;
        // The picture's delay grew: hold the sound back until the buffer is deep enough.
        if !self.filling && self.data.len() + self.samples(0.025) < self.samples(self.target) {
            self.filling = true;
        }
        if self.filling && self.data.len() < need.max(self.samples(self.target)) {
            return None;
        }
        self.filling = self.data.len() < need;
        self.meter.underruns += self.filling as u32;
        (!self.filling).then(|| self.data.drain(..need).collect())
    }
}

pub struct Audio {
    /// Input rate, for turning sign changes into a pitch.
    input_rate: f64,
    ring: Arc<Mutex<Ring>>,
    _input: cpal::Stream,
    _output: cpal::Stream,
    /// Set when a stream stops, e.g. the output device changed.
    pub failed: Arc<AtomicBool>,
}

fn input_stream<T>(device: &cpal::Device, config: &cpal::StreamConfig, ring: Arc<Mutex<Ring>>, out_rate: f64, failed: Arc<AtomicBool>) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = config.channels as usize;
    let step = config.sample_rate.0 as f64 / out_rate;
    let (mut position, mut last) = (0.0f64, (0.0f32, 0.0f32));
    let mut filters = LowPass::new(config.sample_rate.0 as f64, out_rate).map(|f| [f; 2]);
    Ok(device.build_input_stream(
        config,
        move |data: &[T], _| {
            let mut ring = ring.lock().unwrap();
            for frame in data.chunks_exact(channels) {
                let mut left = f32::from_sample(frame[0]);
                let mut right = f32::from_sample(frame[(channels > 1) as usize]);
                ring.measure(left, right);
                if let Some([a, b]) = &mut filters {
                    (left, right) = (a.run(left), b.run(right));
                }
                // Linear resampling from the input rate to the output rate.
                while position < 1.0 {
                    let t = position as f32;
                    ring.push(last.0 + (left - last.0) * t, last.1 + (right - last.1) * t);
                    position += step;
                }
                position -= 1.0;
                last = (left, right);
            }
            ring.trim();
        },
        move |e| {
            log::error!("sound input: {e}");
            failed.store(true, Relaxed);
        },
        None,
    )?)
}

fn output_stream<T>(device: &cpal::Device, config: &cpal::StreamConfig, ring: Arc<Mutex<Ring>>, failed: Arc<AtomicBool>) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    Ok(device.build_output_stream(
        config,
        move |data: &mut [T], _| {
            let (chunk, volume) = {
                let mut ring = ring.lock().unwrap();
                (ring.pop(data.len() / channels), ring.volume)
            };
            for (i, frame) in data.chunks_exact_mut(channels).enumerate() {
                for (c, sample) in frame.iter_mut().enumerate() {
                    let v = match &chunk {
                        Some(v) if c < 2 => (v[i * 2 + c] * volume).clamp(-1.0, 1.0),
                        _ => 0.0,
                    };
                    *sample = T::from_sample(v);
                }
            }
        },
        move |e| {
            log::error!("sound output: {e}");
            failed.store(true, Relaxed);
        },
        None,
    )?)
}

impl Audio {
    pub fn open(name: &str) -> Result<Audio> {
        let host = cpal::default_host();
        let input = host
            .input_devices()?
            .find(|d| d.name().map(|n| n == name).unwrap_or(false))
            .with_context(|| format!("sound input \"{name}\" not found"))?;
        let output = host.default_output_device().context("no sound output device")?;
        let from = input.default_input_config().context("sound input unavailable (check microphone privacy settings)")?;
        let to = output.default_output_config()?;
        let rate = to.sample_rate().0 as f64;
        let ring = Arc::new(Mutex::new(Ring { data: VecDeque::new(), rate, target: 0.02, filling: true, volume: 1.0, meter: Default::default() }));
        let describe = |c: &cpal::SupportedStreamConfig| format!("{} Hz, {} channels, {:?}", c.sample_rate().0, c.channels(), c.sample_format());
        log::info!("sound input {name}: {}", describe(&from));
        log::info!("sound output {}: {}", output.name().unwrap_or_default(), describe(&to));
        let failed = Arc::new(AtomicBool::new(false));
        let input_stream = match from.sample_format() {
            SampleFormat::I16 => input_stream::<i16>(&input, &from.config(), ring.clone(), rate, failed.clone())?,
            SampleFormat::I32 => input_stream::<i32>(&input, &from.config(), ring.clone(), rate, failed.clone())?,
            _ => input_stream::<f32>(&input, &from.config(), ring.clone(), rate, failed.clone())?,
        };
        let output_stream = match to.sample_format() {
            SampleFormat::I16 => output_stream::<i16>(&output, &to.config(), ring.clone(), failed.clone())?,
            SampleFormat::I32 => output_stream::<i32>(&output, &to.config(), ring.clone(), failed.clone())?,
            _ => output_stream::<f32>(&output, &to.config(), ring.clone(), failed.clone())?,
        };
        input_stream.play()?;
        output_stream.play()?;
        Ok(Audio { input_rate: from.sample_rate().0 as f64, ring, _input: input_stream, _output: output_stream, failed })
    }

    /// Match sound to picture; `offset` is the user's manual correction (seconds).
    pub fn set(&self, video_delay: f64, offset: f64, volume: f32) {
        let mut ring = self.ring.lock().unwrap();
        // About 20 ms is spent in the Windows shared-mode buffers.
        ring.target = (video_delay - 0.02 + offset).max(0.01);
        ring.volume = volume;
    }

    /// Levels and dropouts since the previous call.
    pub fn summary(&self) -> String {
        let mut ring = self.ring.lock().unwrap();
        let m = std::mem::take(&mut ring.meter);
        let db = |v: f64| 20.0 * v.max(1e-6).log10();
        let n = m.frames.max(1) as f64;
        format!(
            "sound: level {:.0} dB, peak {:.0} dB, pitch about {:.0} Hz, dropouts {}, trimmed {} samples, target {:.0} ms",
            db((m.squares / n).sqrt()),
            db(m.peak as f64),
            m.crossings as f64 / 2.0 / (n / self.input_rate),
            m.underruns,
            m.trimmed,
            ring.target * 1000.0
        )
    }

    pub fn buffered_ms(&self) -> f64 {
        let ring = self.ring.lock().unwrap();
        ring.data.len() as f64 / 2.0 / ring.rate * 1000.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gain(hz: f64, input_rate: f64) -> f32 {
        let mut f = LowPass::new(input_rate, 48_000.0).unwrap();
        (0..4000)
            .map(|i| f.run((std::f64::consts::TAU * hz * i as f64 / input_rate).sin() as f32))
            .skip(2000)
            .fold(0.0, |m: f32, v| m.max(v.abs()))
    }

    #[test]
    fn lowering_the_rate_keeps_speech_and_removes_ultrasonic_noise() {
        assert!(LowPass::new(48_000.0, 48_000.0).is_none());
        for rate in [96_000.0, 192_000.0] {
            assert!((gain(1_000.0, rate) - 1.0).abs() < 0.02);
            assert!(gain(40_000.0, rate) < 0.1);
        }
    }
}
