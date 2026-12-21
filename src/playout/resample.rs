//! Fractional-delay interpolation at the timestamp chosen by the PTP clock.
//! The kernel is centered on the requested frame, so no extra playout delay
//! enters the clock mapping. Missing neighbours never cross a packet gap.
use super::{Frame, Stereo};
use std::f64::consts::PI;

pub(super) const HALF: usize = 16;
const TAPS: usize = HALF * 2;
const PHASES: usize = 1024;

pub(super) struct Filter {
    table: Box<[[f32; TAPS]]>,
    pub downsample: bool,
}

impl Filter {
    // Built on the decoder thread once per source format.
    pub fn new(source: u32, device: u32) -> Self {
        let downsample = device < source;
        let cutoff = if downsample {
            0.90 * f64::from(device) / f64::from(source)
        } else {
            1.0
        };
        let table = (0..=PHASES)
            .map(|phase| {
                let fraction = phase as f64 / PHASES as f64;
                let taps: [f64; TAPS] = std::array::from_fn(|i| {
                    let x = i as f64 - (HALF - 1) as f64 - fraction;
                    let theta = PI * x / HALF as f64;
                    let blackman = 0.42 + 0.5 * theta.cos() + 0.08 * (2.0 * theta).cos();
                    let sinc = if x == 0.0 {
                        cutoff
                    } else {
                        (PI * cutoff * x).sin() / (PI * x)
                    };
                    blackman * sinc
                });
                let sum: f64 = taps.iter().sum();
                taps.map(|t| (t / sum) as f32)
            })
            .collect();
        Self { table, downsample }
    }

    pub fn interpolate(
        &self,
        past: &[Stereo; HALF],
        future: impl Iterator<Item = Frame>,
        fraction: f64,
        timestamp: u32,
    ) -> Option<Stereo> {
        let coefficients = &self.table[(fraction * PHASES as f64).round() as usize];
        let mut out = [0.0; 2];
        for (i, (left, right)) in past.iter().zip(future).enumerate() {
            if right.timestamp != timestamp.wrapping_add(i as u32 + 1) {
                return None;
            }
            for ch in 0..2 {
                out[ch] += left[ch] * coefficients[i] + right.samples[ch] * coefficients[i + HALF];
            }
        }
        Some(out.map(|s| s.clamp(-1., 1.)))
    }
}

pub(super) struct History {
    last: Option<u32>,
    frames: [Stereo; HALF],
    count: usize,
}

impl History {
    pub fn empty() -> Self {
        Self {
            last: None,
            frames: [[0.; 2]; HALF],
            count: 0,
        }
    }

    pub fn push(&mut self, frame: Frame) {
        if self.last != Some(frame.timestamp.wrapping_sub(1)) {
            self.count = 0;
        }
        self.frames.copy_within(1.., 0);
        self.frames[HALF - 1] = frame.samples;
        self.last = Some(frame.timestamp);
        self.count = (self.count + 1).min(HALF);
    }

    pub fn current(&self, timestamp: u32) -> Option<Stereo> {
        (self.last == Some(timestamp)).then_some(self.frames[HALF - 1])
    }

    pub fn full(&self) -> Option<&[Stereo; HALF]> {
        (self.count == HALF).then_some(&self.frames)
    }
}
