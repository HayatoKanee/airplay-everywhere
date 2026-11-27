mod playout;

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;

use playout::{Renderer, Timing, Writer, playout};

#[derive(Default)]
struct Stats {
    callbacks: AtomicU64,
    signal_blocks: AtomicU64,
    rendered_frames: AtomicU64,
    missing_frames: AtomicU64,
    unscheduled_frames: AtomicU64,
}

fn stream<T: SizedSample + FromSample<i16>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut renderer: Renderer,
    stats: Arc<Stats>,
) -> Result<cpal::Stream, cpal::Error> {
    let channels = usize::from(config.channels);
    device.build_output_stream(
        config,
        move |output: &mut [T], info| {
            let dac_ns = info.timestamp().playback.as_nanos() as u64;
            let block = renderer.render(output, channels, dac_ns);
            stats.callbacks.fetch_add(1, Relaxed);
            stats
                .signal_blocks
                .fetch_add(u64::from(block.signal), Relaxed);
            stats
                .rendered_frames
                .fetch_add(block.rendered as u64, Relaxed);
            stats
                .missing_frames
                .fetch_add(block.missing as u64, Relaxed);
            let unscheduled = output.len() / channels - block.rendered - block.missing;
            if unscheduled > 0 {
                stats
                    .unscheduled_frames
                    .fetch_add(unscheduled as u64, Relaxed);
            }
        },
        |error| eprintln!("AirPlay output device: {error}"),
        None,
    )
}

#[pyclass(module = "airplay_audio")]
struct Output {
    stream: Option<cpal::Stream>,
    // PyO3 permits access from multiple Python threads. Only the decoder uses
    // the writer; the device callback owns the independent queue reader.
    writer: Mutex<Writer>,
    stats: Arc<Stats>,
    #[pyo3(get)]
    device_rate: u32,
}

impl Output {
    fn writer(&mut self) -> PyResult<&mut Writer> {
        if self.stream.is_none() {
            return Err(PyRuntimeError::new_err("Audio output is closed"));
        }
        Ok(self.writer.get_mut().unwrap())
    }
}

#[pymethods]
impl Output {
    #[new]
    fn new(source_rate: u32, channels: usize) -> PyResult<Self> {
        if !(8_000..=384_000).contains(&source_rate) || !(1..=2).contains(&channels) {
            return Err(PyValueError::new_err(
                "Expected 8–384 kHz mono or stereo PCM",
            ));
        }
        let device = cpal::default_host()
            .default_output_device()
            .ok_or_else(|| PyRuntimeError::new_err("No default audio output device"))?;
        let io_error = |e: cpal::Error| PyRuntimeError::new_err(e.to_string());
        let output = device.default_output_config().map_err(io_error)?;
        let device_rate = output.sample_rate();
        let config = output.config();
        let (writer, renderer) = playout(source_rate, channels, device_rate);
        let stats = Arc::new(Stats::default());
        macro_rules! build {
            ($sample:ty) => {
                stream::<$sample>(&device, config, renderer, stats.clone())
            };
        }
        let stream = match output.sample_format() {
            SampleFormat::F32 => build!(f32),
            SampleFormat::F64 => build!(f64),
            SampleFormat::I16 => build!(i16),
            SampleFormat::I24 => build!(cpal::I24),
            SampleFormat::I32 => build!(i32),
            SampleFormat::U16 => build!(u16),
            SampleFormat::U24 => build!(cpal::U24),
            SampleFormat::U32 => build!(u32),
            SampleFormat::I8 => build!(i8),
            SampleFormat::U8 => build!(u8),
            SampleFormat::I64 => build!(i64),
            SampleFormat::U64 => build!(u64),
            other => {
                return Err(PyValueError::new_err(format!(
                    "Unsupported output format {other}"
                )));
            }
        }
        .map_err(io_error)?;
        stream.play().map_err(io_error)?;
        Ok(Self {
            stream: Some(stream),
            writer: Mutex::new(writer),
            stats,
            device_rate,
        })
    }

    fn clock_ns(&self) -> PyResult<u64> {
        self.stream
            .as_ref()
            .map(|s| s.now().as_nanos() as u64)
            .ok_or_else(|| PyRuntimeError::new_err("Audio output is closed"))
    }

    fn push(&mut self, timestamp: u32, pcm: &[u8]) -> PyResult<bool> {
        self.writer()?
            .push(timestamp, pcm)
            .map_err(PyValueError::new_err)
    }

    fn schedule(
        &mut self,
        reference_ns: u64,
        until_ns: u64,
        rtp: f64,
        clock_rate: f64,
        reset: bool,
    ) -> PyResult<()> {
        if until_ns <= reference_ns || !rtp.is_finite() || !(0.99..=1.01).contains(&clock_rate) {
            return Err(PyValueError::new_err("Invalid output clock mapping"));
        }
        self.writer()?.schedule(
            Some(Timing {
                reference_ns,
                until_ns,
                rtp,
                clock_rate,
            }),
            reset,
        );
        Ok(())
    }

    fn mute(&mut self, same_timeline: bool) -> PyResult<()> {
        self.writer()?.mute(same_timeline);
        Ok(())
    }

    fn flush(&mut self) -> PyResult<()> {
        self.writer()?.flush();
        Ok(())
    }

    /// Callbacks, blocks containing signal, rendered output frames and underrun frames.
    fn stats(&self) -> (u64, u64, u64, u64) {
        let s = &self.stats;
        (
            s.callbacks.load(Relaxed),
            s.signal_blocks.load(Relaxed),
            s.rendered_frames.load(Relaxed),
            s.missing_frames.load(Relaxed),
        )
    }

    /// Output frames outside a valid schedule, including before playback starts.
    #[getter]
    fn unscheduled_frames(&self) -> u64 {
        self.stats.unscheduled_frames.load(Relaxed)
    }

    fn close(&mut self) {
        self.stream.take();
    }
}

#[pymodule]
fn airplay_audio(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<Output>()
}
