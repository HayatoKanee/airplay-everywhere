use cpal::{FromSample, Sample};
use rtrb::{Consumer, Producer, RingBuffer};
use triple_buffer::{Input, Output};

const RTP_CYCLE: f64 = 4_294_967_296.0;
type Stereo = [i16; 2];

#[cfg(test)]
#[path = "playout/tests.rs"]
mod tests;

#[derive(Clone, Copy)]
struct Frame {
    timestamp: u32,
    samples: Stereo,
}

/// All times here are on the output device's stream clock.
#[derive(Clone, Copy)]
pub(crate) struct Timing {
    pub reference_ns: u64,
    pub until_ns: u64,
    pub rtp: f64,
    pub clock_rate: f64,
}

#[derive(Clone, Copy, Default)]
struct Control {
    timing: Option<Timing>,
    epoch: u64,
    discard_before: u64,
}

pub(crate) struct Writer {
    queue: Producer<Frame>,
    control: Control,
    updates: Input<Control>,
    written: u64,
    channels: usize,
}

/// The desktop receiver decodes floats. The Python extension provides
/// little-endian S16 bytes. Convert directly into the ring in both cases.
pub(crate) trait PcmUnit: Sized {
    const PER_SAMPLE: usize;
    fn read(units: &[Self]) -> i16;
}

impl PcmUnit for u8 {
    const PER_SAMPLE: usize = 2;
    fn read(units: &[Self]) -> i16 {
        i16::from_le_bytes([units[0], units[1]])
    }
}
impl PcmUnit for f32 {
    const PER_SAMPLE: usize = 1;
    fn read(units: &[Self]) -> i16 {
        (units[0] * 32768.).round() as i16
    }
}

impl Writer {
    /// Accept the complete packet or leave it with the decoder for retry.
    pub fn push<T: PcmUnit>(&mut self, timestamp: u32, pcm: &[T]) -> Result<bool, &'static str> {
        let stride = self.channels * T::PER_SAMPLE;
        let count = pcm.len() / stride;
        if !pcm.len().is_multiple_of(stride) || count > self.queue.buffer().capacity() {
            return Err("Invalid PCM packet length");
        }
        if count > self.queue.slots() {
            return Ok(false);
        }
        let frames = pcm.chunks_exact(stride).enumerate().map(|(i, frame)| {
            let left = T::read(frame);
            let right = if self.channels == 2 {
                T::read(&frame[T::PER_SAMPLE..])
            } else {
                left
            };
            Frame {
                timestamp: timestamp.wrapping_add(i as u32),
                samples: [left, right],
            }
        });
        // Only this writer reserves space. Publish the whole packet at once.
        self.queue
            .write_chunk_uninit(count)
            .unwrap()
            .fill_from_iter(frames);
        self.written += count as u64;
        Ok(true)
    }

    pub fn schedule(&mut self, timing: Option<Timing>, reset: bool) {
        if reset || (timing.is_none() && self.control.timing.is_some()) {
            self.control.epoch += 1;
        }
        self.control.timing = timing;
        self.updates.write(self.control);
    }

    pub fn mute(&mut self, same_timeline: bool) {
        // An empty validity interval silences every frame. Keeping the last
        // reference lets the reader retire old PCM while this sender is playing.
        let reference = self
            .control
            .timing
            .filter(|_| same_timeline)
            .map(|t| Timing {
                until_ns: t.reference_ns,
                ..t
            });
        self.schedule(reference, true);
    }

    pub fn flush(&mut self) {
        // The next callback drops exactly the frames published before the flush.
        // Packets arriving between the flush and that callback belong to the new track.
        self.control.discard_before = self.written;
        self.schedule(None, true);
    }
}

#[derive(Default)]
struct Cursor {
    next: Option<f64>,
    error: f64,
}

impl Cursor {
    fn block(
        &mut self,
        target: f64,
        rate: f64,
        source: f64,
        device: f64,
        frames: usize,
    ) -> (f64, f64) {
        let position = self.next.unwrap_or_else(|| target.rem_euclid(RTP_CYCLE));
        let delta = (target - position + RTP_CYCLE / 2.0).rem_euclid(RTP_CYCLE) - RTP_CYCLE / 2.0;
        self.error += 0.02 * (delta - self.error);
        let correction = (self.error / (4.0 * source)).clamp(-0.002, 0.002);
        let step = source / device * (rate + correction);
        self.next = Some((position + frames as f64 * step).rem_euclid(RTP_CYCLE));
        (position, step)
    }
}

pub(crate) struct Renderer {
    queue: Consumer<Frame>,
    updates: Output<Control>,
    consumed: u64,
    left: Option<Frame>,
    cursor: Cursor,
    epoch: u64,
    source_rate: f64,
    device_rate: u32,
}

pub(crate) fn playout(source_rate: u32, channels: usize, device_rate: u32) -> (Writer, Renderer) {
    let (producer, consumer) = RingBuffer::new(source_rate as usize * 3);
    let control = Control::default();
    let (input, output) = triple_buffer::triple_buffer(&control);
    let writer = Writer {
        queue: producer,
        control,
        updates: input,
        written: 0,
        channels,
    };
    let renderer = Renderer {
        queue: consumer,
        updates: output,
        consumed: 0,
        left: None,
        cursor: Cursor::default(),
        epoch: 0,
        source_rate: source_rate.into(),
        device_rate,
    };
    (writer, renderer)
}

#[derive(Default)]
pub(crate) struct Block {
    pub signal: bool,
    pub rendered: usize,
    pub missing: usize,
}

impl Renderer {
    fn advance_to(&mut self, timestamp: u32, visible_end: u64) {
        while self.consumed < visible_end {
            let Ok(next) = self.queue.peek() else { break };
            if next.timestamp.wrapping_sub(timestamp) as i32 > 0 {
                break;
            }
            self.left = self.queue.pop().ok();
            self.consumed += 1;
        }
    }

    fn samples(&mut self, timestamp: u32, weight: f64, visible_end: u64) -> Option<Stereo> {
        // Keep the left neighbour across callbacks and the 32-bit RTP wrap.
        self.advance_to(timestamp, visible_end);
        let a = self.left.filter(|f| f.timestamp == timestamp)?.samples;
        if weight == 0.0 {
            return Some(a);
        }
        if self.consumed >= visible_end {
            return None;
        }
        let next = self.queue.peek().ok()?;
        if next.timestamp != timestamp.wrapping_add(1) {
            return None;
        }
        Some(std::array::from_fn(|ch| {
            let left = f64::from(a[ch]);
            (left + weight * (f64::from(next.samples[ch]) - left)).round_ties_even() as i16
        }))
    }

    pub fn render<T: Sample + FromSample<i16>>(
        &mut self,
        output: &mut [T],
        channels: usize,
        dac_ns: u64,
    ) -> Block {
        // Snapshot the queue before the controls. An old schedule can never
        // consume packets published mid-callback after a concurrent track change.
        let visible_end = self.consumed + self.queue.slots() as u64;
        let control = *self.updates.read();
        if control.epoch != self.epoch {
            self.cursor = Cursor::default();
            self.epoch = control.epoch;
        }
        if control.discard_before > self.consumed {
            let discard = (control.discard_before - self.consumed) as usize;
            self.queue.read_chunk(discard).unwrap().commit_all();
            self.consumed = control.discard_before;
        }
        if self.consumed == control.discard_before {
            self.left = None;
        }
        output.fill(T::EQUILIBRIUM);
        let mut block = Block::default();
        let Some(timing) = control.timing else {
            self.cursor = Cursor::default();
            return block;
        };
        if dac_ns >= timing.until_ns {
            self.cursor = Cursor::default();
            // Leave one second of PCM history in case the next clock fit shifts.
            // Stop extrapolating after 30 s. A stale fit never schedules sound.
            let age = dac_ns.saturating_sub(timing.reference_ns);
            if age < 30_000_000_000 {
                let oldest =
                    timing.rtp + (age as f64 * 1e-9 * timing.clock_rate - 1.0) * self.source_rate;
                self.advance_to(
                    (oldest.rem_euclid(RTP_CYCLE) as u32).wrapping_sub(1),
                    visible_end,
                );
            }
            return block;
        }
        let frames = output.len() / channels;
        // Start and stop at the first output frame on or after each clock boundary.
        let frame_at = |ns: u64| {
            let scaled = u128::from(ns.saturating_sub(dac_ns)) * u128::from(self.device_rate);
            scaled.div_ceil(1_000_000_000).min(frames as u128) as usize
        };
        let first = frame_at(timing.reference_ns);
        let end = frame_at(timing.until_ns);
        if first > 0 {
            self.cursor = Cursor::default();
        }
        if first == end {
            return block;
        }
        let elapsed = (i128::from(dac_ns) - i128::from(timing.reference_ns)) as f64 * 1e-9
            + first as f64 / f64::from(self.device_rate);
        let target = timing.rtp + elapsed * timing.clock_rate * self.source_rate;
        let (start, step) = self.cursor.block(
            target,
            timing.clock_rate,
            self.source_rate,
            self.device_rate.into(),
            end - first,
        );
        let base = start as u32;
        let fraction = start.fract();
        for (index, dest) in output[first * channels..end * channels]
            .chunks_exact_mut(channels)
            .enumerate()
        {
            // Work relative to the block start to preserve fractional precision near wrap.
            let offset = fraction + index as f64 * step;
            let Some([left, right]) = self.samples(
                base.wrapping_add(offset as u32),
                offset.fract(),
                visible_end,
            ) else {
                block.missing += 1;
                continue;
            };
            block.rendered += 1;
            if channels == 1 {
                let mono = ((i32::from(left) + i32::from(right)) / 2) as i16;
                dest[0] = T::from_sample(mono);
                block.signal |= mono != 0;
            } else {
                dest[0] = T::from_sample(left);
                dest[1] = T::from_sample(right);
                block.signal |= left != 0 || right != 0;
            }
        }
        if end < frames {
            self.cursor = Cursor::default();
        }
        block
    }
}
