//! Default output for paced audio and, in the experimental build, PTP playback.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
    volume: crate::volume::Volume,
    #[cfg(airplay_timed)]
    missing: AtomicU64,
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
    #[cfg(airplay_timed)]
    pub group: Arc<crate::multiroom::Group>,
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
    #[cfg(airplay_timed)]
    timed: crate::multiroom::Reader,
    consumed: u64,
    prefill: usize,
    playing: bool,
    state: Arc<State>,
}

pub fn pipeline(rate: u32) -> (Arc<Speaker>, Renderer) {
    let (tx, rx) = RingBuffer::new(rate as usize / 2);
    let state = Arc::new(State::default());
    #[cfg(airplay_timed)]
    let (group, timed) = crate::multiroom::group(rate);
    let speaker = Speaker {
        #[cfg(airplay_timed)]
        group,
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
        #[cfg(airplay_timed)]
        timed,
        consumed: 0,
        prefill: rate as usize / 20,
        playing: false,
        state,
    };
    (Arc::new(speaker), renderer)
}

pub struct Handler(pub Arc<Speaker>);

impl AudioHandler for Handler {
    #[cfg(airplay_timed)]
    fn external_clock(&self) -> bool {
        self.0.group.enabled()
    }

    #[cfg(airplay_timed)]
    fn timed_session(
        &self,
        peer: std::net::IpAddr,
        kind: u64,
    ) -> Option<Arc<dyn shairplay::raop::TimedSession>> {
        self.0.group.session(peer, kind)
    }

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

    #[cfg(airplay_timed)]
    fn volume_db(&self) -> f32 {
        self.0.state.volume.db()
    }

    fn on_volume(&self, db: f32) {
        self.0.state.volume.set(db);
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
        let gain = self.state.volume.gain();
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
    #[cfg(airplay_timed)]
    level_file: Option<crate::volume::SavedVolume>,
}

#[cfg(airplay_timed)]
impl Renderer {
    fn timed<T>(&mut self, out: &mut [T], channels: usize, dac_ns: u64) -> bool
    where
        T: Sample + FromSample<i16> + FromSample<f32>,
        f32: FromSample<T>,
    {
        self.timed.update();
        let Some(track) = self.timed.output_buffer_mut() else {
            return false;
        };
        self.state.callbacks.fetch_add(1, Ordering::Relaxed);
        let block = track.render(out, channels, dac_ns);
        self.state
            .missing
            .fetch_add(block.missing as u64, Ordering::Relaxed);
        let gain = self.state.volume.gain();
        if gain != 1. {
            for sample in out {
                *sample = T::from_sample(f32::from_sample(*sample) * gain);
            }
        }
        self.state
            .rendered
            .fetch_add(block.rendered as u64, Ordering::Relaxed);
        if block.signal && gain > 0. {
            self.state.signal.fetch_add(1, Ordering::Relaxed);
        }
        true
    }
}

fn stream<T: SizedSample + FromSample<f32> + FromSample<i16>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut renderer: Renderer,
) -> Result<cpal::Stream>
where
    f32: FromSample<T>,
{
    let channels = config.channels as usize;
    let state = renderer.state.clone();
    Ok(device.build_output_stream(
        config,
        move |out: &mut [T], _info| {
            #[cfg(airplay_timed)]
            if renderer.timed(out, channels, _info.timestamp().playback.as_nanos() as u64) {
                return;
            }
            renderer.render(out, channels)
        },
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
            #[cfg(airplay_timed)]
            level_file: None,
        })
    }

    #[cfg(airplay_timed)]
    pub fn remember_volume(&mut self, path: std::path::PathBuf) {
        self.level_file = Some(crate::volume::SavedVolume::load(
            path,
            &self.speaker.state.volume,
        ));
    }

    #[cfg(airplay_timed)]
    pub fn save_volume(&self) {
        if let Some(file) = &self.level_file
            && let Err(e) = file.save(&self.speaker.state.volume)
        {
            eprintln!("Saving volume failed: {e}");
        }
    }

    #[cfg(airplay_timed)]
    pub fn calibrate(&self) {
        self.speaker
            .group
            .calibrate(|| self._stream.now().as_nanos());
    }

    pub fn callbacks(&self) -> u64 {
        self.speaker.state.callbacks.load(Ordering::Relaxed)
    }

    pub fn healthy(&self) -> bool {
        !self.speaker.state.failed.load(Ordering::Acquire)
    }

    pub fn progress(&self) -> String {
        let state = &self.speaker.state;
        #[cfg(airplay_timed)]
        if let Some(clock) = self.speaker.group.status() {
            return format!(
                "{clock}, volume: {:.1} dB, missing frames: {}, rendered frames: {}, non-silent blocks: {}",
                state.volume.db(),
                state.missing.load(Ordering::Relaxed),
                state.rendered.load(Ordering::Relaxed),
                state.signal.load(Ordering::Relaxed)
            );
        }
        let writer = self.speaker.writer.lock().unwrap();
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

#[cfg(airplay_timed)]
impl Drop for Output {
    fn drop(&mut self) {
        self.save_volume();
    }
}
