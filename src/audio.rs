//! Single-speaker output. The protocol engine delivers paced PCM without RTP
//! timestamps. Never invent a clock mapping for the multiroom renderer.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};
use rtrb::{Consumer, Producer, RingBuffer};
use shairplay::{AudioFormat, AudioHandler, AudioSession, ShairplayError};

type Frame = [f32; 2];

#[derive(Default)]
struct State {
    discard_before: AtomicU64,
    gain: AtomicU32,
    callbacks: AtomicU64,
    rendered: AtomicU64,
    signal: AtomicU64,
    dropped: AtomicU64,
    failed: AtomicBool,
}

struct Writer {
    pcm: Producer<Frame>,
    written: u64,
    generation: u64,
}

pub struct Speaker {
    pub rate: u32,
    // Multiple senders can overlap briefly. Only the protocol threads take
    // this lock. The sound card always owns the independent ring reader.
    writer: Mutex<Writer>,
    state: Arc<State>,
}

struct Session {
    speaker: Arc<Speaker>,
    generation: u64,
    channels: usize,
}

pub struct Renderer {
    pcm: Consumer<Frame>,
    consumed: u64,
    prefill: usize,
    playing: bool,
    state: Arc<State>,
}

pub fn pipeline(rate: u32) -> (Arc<Speaker>, Renderer) {
    let (tx, rx) = RingBuffer::new(rate as usize / 2);
    let state = Arc::new(State {
        gain: AtomicU32::new(1.0f32.to_bits()),
        ..State::default()
    });
    let speaker = Speaker {
        rate,
        writer: Mutex::new(Writer {
            pcm: tx,
            written: 0,
            generation: 0,
        }),
        state: state.clone(),
    };
    let renderer = Renderer {
        pcm: rx,
        consumed: 0,
        prefill: rate as usize / 20,
        playing: false,
        state,
    };
    (Arc::new(speaker), renderer)
}

fn gain(db: f32) -> f32 {
    if !db.is_finite() || db <= -144.0 {
        0.0
    } else {
        10.0f32.powf(db.min(0.0) / 20.0)
    }
}

pub struct Handler(pub Arc<Speaker>);

impl AudioHandler for Handler {
    fn audio_init(&self, format: AudioFormat) -> Box<dyn AudioSession> {
        let speaker = &self.0;
        let mut writer = speaker.writer.lock().unwrap();
        writer.generation += 1;
        speaker
            .state
            .discard_before
            .store(writer.written, Ordering::Release);
        let valid = format.sample_rate == speaker.rate && matches!(format.channels, 1 | 2);
        if !valid {
            eprintln!("Unsupported decoded format {format:?}");
        } else {
            eprintln!(
                "Receiving {} Hz, {} channel(s)",
                format.sample_rate, format.channels
            );
        }
        Box::new(Session {
            speaker: speaker.clone(),
            generation: writer.generation,
            channels: if valid { format.channels.into() } else { 0 },
        })
    }

    fn on_volume(&self, db: f32) {
        self.0
            .state
            .gain
            .store(gain(db).to_bits(), Ordering::Relaxed);
    }

    fn on_error(&self, error: &ShairplayError) {
        eprintln!("AirPlay session error: {error}");
    }
}

impl AudioSession for Session {
    fn audio_process(&mut self, samples: &[f32]) {
        if self.channels == 0 || !samples.len().is_multiple_of(self.channels) {
            return;
        }
        let mut writer = self.speaker.writer.lock().unwrap();
        if writer.generation != self.generation {
            return;
        }
        let frames = samples.chunks_exact(self.channels);
        let count = frames.len();
        if count == 0 {
            return;
        }
        let Ok(chunk) = writer.pcm.write_chunk_uninit(count) else {
            self.speaker
                .state
                .dropped
                .fetch_add(count as u64, Ordering::Relaxed);
            return;
        };
        chunk.fill_from_iter(frames.map(|frame| [frame[0], frame[self.channels - 1]]));
        writer.written += count as u64;
    }

    fn audio_flush(&mut self) {
        let writer = self.speaker.writer.lock().unwrap();
        if writer.generation == self.generation {
            self.speaker
                .state
                .discard_before
                .store(writer.written, Ordering::Release);
        }
    }
}

fn bounded(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

impl Renderer {
    pub fn render<T: Sample + FromSample<f32>>(&mut self, out: &mut [T], channels: usize) {
        self.state.callbacks.fetch_add(1, Ordering::Relaxed);
        out.fill(T::EQUILIBRIUM);
        // Snapshot published data first. A concurrent flush can silence this
        // block but must never consume samples from after the flush.
        let mut available = self.pcm.slots();
        let cutoff = self.state.discard_before.load(Ordering::Acquire);
        if cutoff > self.consumed {
            let skip = (cutoff - self.consumed).min(available as u64) as usize;
            let Ok(stale) = self.pcm.read_chunk(skip) else {
                return;
            };
            stale.commit_all();
            self.consumed += skip as u64;
            available -= skip;
            self.playing = false;
        }
        if !self.playing && available < self.prefill {
            return;
        }
        let gain = f32::from_bits(self.state.gain.load(Ordering::Relaxed));
        let count = available.min(out.len() / channels);
        self.playing = count == out.len() / channels;
        let Ok(chunk) = self.pcm.read_chunk(count) else {
            return;
        };
        let mut signal = false;
        for (frame, [l, r]) in out.chunks_exact_mut(channels).zip(chunk) {
            let (l, r) = (bounded(l * gain), bounded(r * gain));
            signal |= l != 0.0 || r != 0.0;
            if channels == 1 {
                frame[0] = T::from_sample((l + r) * 0.5);
            } else {
                frame[0] = T::from_sample(l);
                frame[1] = T::from_sample(r);
            }
        }
        self.consumed += count as u64;
        self.state
            .rendered
            .fetch_add(count as u64, Ordering::Relaxed);
        if signal {
            self.state.signal.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub struct Output {
    _stream: cpal::Stream,
    pub speaker: Arc<Speaker>,
}

fn stream<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut renderer: Renderer,
) -> Result<cpal::Stream> {
    let channels = config.channels as usize;
    let state = renderer.state.clone();
    Ok(device.build_output_stream(
        config,
        move |out: &mut [T], _| renderer.render(out, channels),
        move |err| {
            state.failed.store(true, Ordering::Release);
            eprintln!("Audio device error: {err}");
        },
        None,
    )?)
}

impl Output {
    pub fn open() -> Result<Self> {
        let device = cpal::default_host()
            .default_output_device()
            .context("No default audio output")?;
        let config = device.default_output_config()?;
        ensure!(
            config.channels() > 0 && (8000..=384000).contains(&config.sample_rate()),
            "Unsupported device configuration {config:?}"
        );
        eprintln!(
            "Output: {} ({} Hz, {} channels, {})",
            device.description()?,
            config.sample_rate(),
            config.channels(),
            config.sample_format()
        );
        let (speaker, renderer) = pipeline(config.sample_rate());
        macro_rules! build {
            ($t:ty) => {
                stream::<$t>(&device, config.config(), renderer)
            };
        }
        let stream = match config.sample_format() {
            SampleFormat::F32 => build!(f32),
            SampleFormat::F64 => build!(f64),
            SampleFormat::I8 => build!(i8),
            SampleFormat::I16 => build!(i16),
            SampleFormat::I24 => build!(cpal::I24),
            SampleFormat::I32 => build!(i32),
            SampleFormat::I64 => build!(i64),
            SampleFormat::U8 => build!(u8),
            SampleFormat::U16 => build!(u16),
            SampleFormat::U24 => build!(cpal::U24),
            SampleFormat::U32 => build!(u32),
            SampleFormat::U64 => build!(u64),
            other => bail!("Unsupported device format {other}"),
        }?;
        stream.play()?;
        Ok(Self {
            _stream: stream,
            speaker,
        })
    }

    pub fn callbacks(&self) -> u64 {
        self.speaker.state.callbacks.load(Ordering::Relaxed)
    }

    pub fn healthy(&self) -> bool {
        !self.speaker.state.failed.load(Ordering::Acquire)
    }

    pub fn progress(&self) -> String {
        let writer = self.speaker.writer.lock().unwrap();
        let state = &self.speaker.state;
        format!(
            "Audio sessions: {}, queued frames: {}, rendered frames: {}, non-silent blocks: {}",
            writer.generation,
            writer.written,
            state.rendered.load(Ordering::Relaxed),
            state.signal.load(Ordering::Relaxed)
        )
    }

    pub fn take_dropped(&self) -> u64 {
        self.speaker.state.dropped.swap(0, Ordering::Relaxed)
    }
}
