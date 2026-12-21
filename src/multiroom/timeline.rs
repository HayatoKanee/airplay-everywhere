//! Map sender RTP timestamps onto the local audio device clock.
use super::{HANDOFF, LEASE, MAX_PHASE, SECOND, ptp::Fit};
use crate::playout::{self, Timing};
use plist::Value;
use std::collections::VecDeque;

const CYCLE: f64 = 4_294_967_296.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Anchor {
    pub master: u64,
    pub rtp: u32,
    pub network: i128,
    pub realtime: bool,
}

impl Anchor {
    pub fn buffered(value: &Value) -> Option<Self> {
        let d = value.as_dictionary()?;
        let rate = d.get("rate")?;
        if rate.as_real() != Some(1.) && rate.as_unsigned_integer() != Some(1) {
            return None;
        }
        // Some senders encode the same 64-bit bit pattern as a signed integer.
        let bits = |key: &str| {
            let v = d.get(key)?;
            v.as_unsigned_integer()
                .or_else(|| v.as_signed_integer().map(|n| n as u64))
        };
        let secs = d.get("networkTimeSecs")?.as_unsigned_integer()?;
        let frac = bits("networkTimeFrac")?;
        Some(Self {
            master: bits("networkTimeTimelineID")?,
            network: i128::from(secs) * i128::from(SECOND)
                + ((i128::from(frac) * i128::from(SECOND)) >> 64),
            rtp: d.get("rtpTime")?.as_unsigned_integer()?.try_into().ok()?,
            realtime: false,
        })
    }

    pub fn realtime(p: &[u8]) -> Option<Self> {
        if p.len() != 28 || p[0] & 0xe0 != 0x80 || p[1..4] != [0xd7, 0, 6] {
            return None;
        }
        Some(Self {
            master: u64::from_be_bytes(p[20..28].try_into().ok()?),
            network: u64::from_be_bytes(p[8..16].try_into().ok()?).into(),
            rtp: u32::from_be_bytes(p[4..8].try_into().ok()?),
            realtime: true,
        })
    }

    fn schedule(self, fit: Fit, rate: u32) -> Timing {
        // Keep nanosecond epochs as integers until after subtraction. The
        // original Windows receiver applies 250 ms to realtime streams only.
        let delay = if self.realtime {
            f64::from(rate) * 0.25
        } else {
            0.
        };
        let elapsed = (fit.network - self.network) as f64 / SECOND as f64;
        Timing {
            reference_ns: fit.local,
            until_ns: fit.local + LEASE,
            clock_rate: fit.speed,
            rtp: (f64::from(self.rtp) - delay + elapsed * f64::from(rate)).rem_euclid(CYCLE),
        }
    }
}

fn position(t: Timing, now: u64, rate: u32) -> f64 {
    let ns = i128::from(now) - i128::from(t.reference_ns);
    (t.rtp + ns as f64 * 1e-9 * t.clock_rate * f64::from(rate)).rem_euclid(CYCLE)
}
fn delta(a: f64, b: f64) -> f64 {
    (a - b + CYCLE * 0.5).rem_euclid(CYCLE) - CYCLE * 0.5
}

#[derive(Default, Clone, Copy)]
pub(super) struct Calibration {
    pub offset: i128,
    pub until: u64,
}

/// Buffered flushes specify a half-open RTP interval. Without a start
/// timestamp the sender is seeking immediately and will supply a new anchor.
#[derive(Clone, Copy, Debug)]
pub(super) struct Flush {
    pub from: Option<u32>,
    pub until: u32,
}

impl Flush {
    pub fn parse(value: &Value) -> Option<Self> {
        let d = value.as_dictionary()?;
        let stamp = |v: &Value| u32::try_from(v.as_unsigned_integer()?).ok();
        let until = stamp(d.get("flushUntilTS")?)?;
        let from = match d.get("flushFromTS") {
            Some(v) => Some(stamp(v)?),
            None if d.contains_key("flushFromSeq") => return None,
            None => None,
        };
        if from.is_some_and(|start| until.wrapping_sub(start) as i32 <= 0) {
            return None;
        }
        Some(Self { from, until })
    }
}

struct Run {
    end: u32,
    frames: u64,
    written: u64,
}

pub(super) struct Track {
    writer: playout::Writer,
    pub rate: u32,
    pub channels: u8,
    pub written: u64,
    runs: VecDeque<Run>,
    // Local monotonic time. Translate to the device clock only when publishing.
    schedule: Option<(u64, Timing)>,
    expires: u64,
    hold_until: Option<u64>,
}

impl Track {
    pub fn new(rate: u32, channels: u8, dac: u32) -> (Self, playout::Renderer) {
        let (writer, reader) = playout::playout(rate, channels.into(), dac);
        (
            Self {
                writer,
                rate,
                channels,
                written: 0,
                runs: VecDeque::with_capacity(64),
                schedule: None,
                expires: 0,
                hold_until: None,
            },
            reader,
        )
    }

    // Map an RTP boundary to a position in the ring, including packet splits
    // and holes. Only the last three seconds can still be in the ring.
    fn index_at(&self, stamp: u32) -> u64 {
        for run in &self.runs {
            let before = run.end.wrapping_sub(stamp) as i32;
            if before > 0 {
                return run.written - run.frames.min(before as u64);
            }
        }
        self.written
    }

    pub fn trim(&mut self, flush: Flush) {
        let first = flush.from.map_or(0, |t| self.index_at(t));
        let end = self.index_at(flush.until);
        self.writer.cut(first, end, flush.from.is_none());
        if flush.from.is_none() {
            self.schedule = None;
            self.hold_until = None;
            self.expires = 0;
        }
        let mut retained = VecDeque::with_capacity(64);
        for r in self.runs.drain(..) {
            let begin = r.written - r.frames;
            let prefix = first.min(r.written);
            if prefix > begin {
                retained.push_back(Run {
                    end: r.end.wrapping_sub((r.written - prefix) as u32),
                    frames: prefix - begin,
                    written: prefix,
                });
            }
            let suffix = end.max(begin);
            if r.written > suffix {
                retained.push_back(Run {
                    frames: r.written - suffix,
                    ..r
                });
            }
        }
        while retained.len() > 64 {
            retained.pop_front();
        }
        self.runs = retained;
    }

    /// TCP can still be delivering the frame that was being retried when a
    /// seek arrived. Filter it before publication. Never queue half a retry.
    pub fn push_buffered(&mut self, pending: &mut Vec<Flush>, rtp: u32, samples: &[f32]) -> bool {
        if pending.is_empty() {
            return self.push(rtp, samples);
        }
        let channels = self.channels as usize;
        let frames = samples.len() / channels;
        let offset = |t: u32| (t.wrapping_sub(rtp) as i32).clamp(0, frames as i32) as usize;
        let mut ranges = [(0, 0); 8];
        for (range, flush) in ranges.iter_mut().zip(pending.iter()) {
            *range = (flush.from.map_or(0, offset), offset(flush.until));
        }
        ranges[..pending.len()].sort_unstable();
        let mut keep = [(0, 0); 9];
        let mut start = 0;
        for (i, &(from, until)) in ranges[..pending.len()].iter().enumerate() {
            if from > start {
                keep[i] = (start, from);
            }
            start = start.max(until);
        }
        keep[pending.len()] = (start, frames);
        if keep.iter().map(|(a, b)| b - a).sum::<usize>() > self.writer.available() {
            return false;
        }
        for (a, b) in keep {
            if b > a {
                let ok = self.push(
                    rtp.wrapping_add(a as u32),
                    &samples[a * channels..b * channels],
                );
                debug_assert!(ok);
            }
        }
        let end = rtp.wrapping_add(frames as u32);
        pending.retain(|f| (f.until.wrapping_sub(end) as i32) > 0);
        true
    }

    pub fn push(&mut self, rtp: u32, samples: &[f32]) -> bool {
        match self.writer.push(rtp, samples) {
            Ok(false) => return false,
            Err(_) => return true,
            Ok(true) => {}
        }
        let n = (samples.len() / self.channels as usize) as u64;
        self.written += n;
        let mut frames = n;
        if let Some(run) = self
            .runs
            .pop_back_if(|r| r.end == rtp && r.written == self.written - n)
        {
            frames += run.frames;
        }
        if self.runs.len() == 64 {
            self.runs.pop_front();
        }
        self.runs.push_back(Run {
            end: rtp.wrapping_add(n as u32),
            frames: frames.min(u64::from(self.rate) * 3),
            written: self.written,
        });
        true
    }

    fn contains(&self, rtp: f64) -> bool {
        self.runs.iter().rev().any(|r| {
            let limit = (u64::from(self.rate) * 3).saturating_sub(self.written - r.written);
            (1.0..=r.frames.min(limit) as f64).contains(&delta(f64::from(r.end), rtp))
        })
    }

    pub fn flush(&mut self) {
        self.writer.flush();
        self.runs.clear();
        self.schedule = None;
        self.expires = 0;
        self.hold_until = None;
    }

    pub fn status(&self, now: u64) -> &'static str {
        if now >= self.expires {
            "waiting for clock"
        } else if self.hold_until.is_some() {
            "handoff"
        } else {
            "locked"
        }
    }

    pub fn update(
        &mut self,
        anchor: Option<Anchor>,
        fit: Option<Fit>,
        changing: bool,
        cal: Calibration,
        now: u64,
    ) {
        let old = self.schedule;
        let mut reset = now >= self.expires;
        let next = match (anchor, fit) {
            (Some(a), Some(f)) if a.master == f.master && f.valid(now) && now < cal.until => {
                let next = a.schedule(f, self.rate);
                if let Some((_, prev)) = old {
                    let error = delta(
                        position(next, now, self.rate),
                        position(prev, now, self.rate),
                    );
                    reset |= error.abs() * SECOND as f64 > f64::from(self.rate) * MAX_PHASE as f64;
                }
                self.hold_until = None;
                self.schedule = Some((a.master, next));
                next
            }
            (Some(a), _)
                if let Some((master, prev)) = old
                    && (changing || master != a.master || self.hold_until.is_some())
                    && now < cal.until
                    && self.contains(position(prev, now, self.rate)) =>
            {
                // Repeated anchors must never renew the handoff window.
                let limit = *self
                    .hold_until
                    .get_or_insert((now + HANDOFF).min(prev.until_ns + HANDOFF));
                Timing {
                    until_ns: limit,
                    ..prev
                }
            }
            _ => {
                let same = matches!((anchor,old),(Some(a),Some((m,_))) if a.master==m);
                if self.expires != 0 || (!same && old.is_some()) {
                    self.writer.mute(same);
                }
                if !same {
                    self.schedule = None;
                    self.hold_until = None;
                }
                self.expires = 0;
                return;
            }
        };
        self.expires = next.until_ns.min(cal.until);
        let translate = |ns: u64| (i128::from(ns) + cal.offset).clamp(0, u64::MAX.into()) as u64;
        self.writer.schedule(
            Some(Timing {
                reference_ns: translate(next.reference_ns),
                until_ns: translate(self.expires),
                ..next
            }),
            reset,
        );
    }
}
