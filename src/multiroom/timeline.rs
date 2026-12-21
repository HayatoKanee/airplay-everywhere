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
    scratch: Vec<u8>,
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
                scratch: Vec::new(),
            },
            reader,
        )
    }

    pub fn push(&mut self, rtp: u32, samples: &[f32]) -> bool {
        self.scratch.clear();
        self.scratch.extend(
            samples
                .iter()
                .flat_map(|&s| ((s * 32768.).round() as i16).to_le_bytes()),
        );
        match self.writer.push(rtp, &self.scratch) {
            Ok(false) => return false,
            Err(_) => return true,
            Ok(true) => {}
        }
        let n = (samples.len() / self.channels as usize) as u64;
        self.written += n;
        let mut frames = n;
        if self.runs.back().is_some_and(|r| r.end == rtp) {
            frames += self.runs.pop_back().unwrap().frames;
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
