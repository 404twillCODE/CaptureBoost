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

/// Holds a chosen amount of sound so the delay cannot creep upwards.
struct Ring {
    data: VecDeque<f32>, // interleaved stereo at the output rate
    rate: f64,
    target: f64,
    filling: bool,
    volume: f32,
}

impl Ring {
    fn samples(&self, seconds: f64) -> usize {
        (seconds * self.rate) as usize * 2
    }

    fn push(&mut self, left: f32, right: f32) {
        self.data.push_back(left);
        self.data.push_back(right);
    }

    fn trim(&mut self) {
        if self.data.len() > self.samples(self.target + 0.04) {
            let excess = self.data.len() - self.samples(self.target + 0.01);
            self.data.drain(..excess & !1);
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
        (!self.filling).then(|| self.data.drain(..need).collect())
    }
}

pub struct Audio {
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
    Ok(device.build_input_stream(
        config,
        move |data: &[T], _| {
            let mut ring = ring.lock().unwrap();
            for frame in data.chunks_exact(channels) {
                let left = f32::from_sample(frame[0]);
                let right = f32::from_sample(frame[(channels > 1) as usize]);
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
        let ring = Arc::new(Mutex::new(Ring { data: VecDeque::new(), rate, target: 0.02, filling: true, volume: 1.0 }));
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
        log::info!("sound from {name}");
        Ok(Audio { ring, _input: input_stream, _output: output_stream, failed })
    }

    /// Match sound to picture; `offset` is the user's manual correction (seconds).
    pub fn set(&self, video_delay: f64, offset: f64, volume: f32) {
        let mut ring = self.ring.lock().unwrap();
        // About 20 ms is spent in the Windows shared-mode buffers.
        ring.target = (video_delay - 0.02 + offset).max(0.01);
        ring.volume = volume;
    }

    pub fn buffered_ms(&self) -> f64 {
        let ring = self.ring.lock().unwrap();
        ring.data.len() as f64 / 2.0 / ring.rate * 1000.0
    }
}
