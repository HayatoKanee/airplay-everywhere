//! PTPv2 follower. Each path keeps its own samples, sequence space and
//! propagation delay. We never set the OS clock or elect a grandmaster.
use super::{LEASE, MAX_PHASE, SECOND};
use std::collections::{HashMap, VecDeque};
use std::net::Ipv4Addr;

const MAX_DELAY: i128 = 4_000_000;
const MAX_PATHS: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Path {
    ip: Ipv4Addr,
    port: [u8; 10],
    domain: u8,
    transport: u8,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Fit {
    pub master: u64,
    pub local: u64,
    pub network: i128,
    pub speed: f64,
    error: i128,
}

impl Fit {
    pub fn valid(&self, now: u64) -> bool {
        (self.local..self.local + LEASE).contains(&now)
            && self.error.abs() + MAX_DELAY <= MAX_PHASE as i128
    }
}

#[derive(Default)]
struct Filter {
    offsets: VecDeque<(u64, i128)>,
    fit: Option<Fit>,
}

impl Filter {
    fn observe(&mut self, master: u64, local: u64, offset: i128, delay: i128) -> bool {
        if let Some(&(prev, _)) = self.offsets.back() {
            if local <= prev {
                return false;
            }
            if local - prev >= LEASE {
                *self = Self::default();
            }
        }
        if self.offsets.len() == 32 {
            self.offsets.pop_front();
        }
        self.offsets.push_back((local, offset));
        if self.offsets.len() < 6 {
            return true;
        }
        // Late arrivals reduce the measured offset. Ignore the slow tail.
        let mut offsets = [0i128; 32];
        for (slot, &(_, value)) in offsets.iter_mut().zip(&self.offsets) {
            *slot = value;
        }
        let slots = &mut offsets[..self.offsets.len()];
        slots.sort_unstable();
        let target = local as i128 + slots[slots.len() * 3 / 4] + delay;
        let network = match self.fit {
            None => target,
            Some(fit) => fit.network + ((local - fit.local) as f64 * fit.speed).round() as i128,
        };
        let error = target - network;
        if error.abs() > 100_000_000 {
            *self = Self::default();
            return false;
        }
        let ppm = (error as f64 / 2000.0).round().clamp(-500., 500.);
        self.fit = Some(Fit {
            master,
            local,
            network,
            speed: 1. + ppm / 1_000_000.,
            error,
        });
        true
    }
}

struct Message {
    path: Path,
    kind: u8,
    seq: u16,
    two_step: bool,
    timestamp: i128,
    correction: i128,
}

impl Message {
    fn parse(ip: Ipv4Addr, packet: &[u8]) -> Option<Self> {
        let len = u16::from_be_bytes(packet.get(2..4)?.try_into().ok()?) as usize;
        let p = packet.get(..len)?;
        let kind = p.first()? & 15;
        let min = match kind {
            0 | 8 => 44,
            9 => 54,
            11 => 64,
            _ => return None,
        };
        if len < min || p[1] & 15 != 2 {
            return None;
        }
        let correction = i64::from_be_bytes(p[8..16].try_into().ok()?);
        if correction == i64::MAX {
            return None;
        }
        let nanos = u32::from_be_bytes(p[40..44].try_into().ok()?);
        if kind != 11 && nanos >= SECOND as u32 {
            return None;
        }
        let secs = p[34..40].iter().fold(0i128, |n, &b| (n << 8) + b as i128);
        Some(Self {
            path: Path {
                ip,
                port: p[20..30].try_into().ok()?,
                domain: p[4],
                transport: p[0] & 0xf0,
            },
            kind,
            seq: u16::from_be_bytes([p[30], p[31]]),
            two_step: p[6] & 2 != 0,
            timestamp: secs * SECOND as i128 + nanos as i128,
            correction: correction.into(),
        })
    }
}

struct Half {
    seq: u16,
    seen: u64,
    sync: bool,
    value: i128,
}

#[derive(Default)]
struct Source {
    master: u64,
    seen: u64,
    filter: Filter,
    pending: VecDeque<Half>,
    done: VecDeque<(u16, u64)>,
    delays: VecDeque<i128>,
}

impl Source {
    fn observe(&mut self, m: Message, now: u64) -> Option<(u64, i128)> {
        self.pending.retain(|p| now.saturating_sub(p.seen) < SECOND);
        self.done.retain(|&(_, t)| now.saturating_sub(t) < SECOND);
        if self.done.iter().any(|&(seq, _)| seq == m.seq) {
            return None;
        }
        let (local, origin, correction) = if m.kind == 0 && !m.two_step {
            (now, m.timestamp, m.correction)
        } else {
            // Match either arrival order. Only the Sync receive instant matters.
            let sync = m.kind == 0;
            let index = self.pending.iter().position(|p| p.seq == m.seq);
            let Some(index) = index else {
                if self.pending.len() == 32 {
                    self.pending.pop_front();
                }
                self.pending.push_back(Half {
                    seq: m.seq,
                    seen: now,
                    sync,
                    value: if sync {
                        m.correction
                    } else {
                        m.timestamp * 65536 + m.correction
                    },
                });
                return None;
            };
            if self.pending[index].sync == sync {
                return None;
            }
            let first = self.pending.remove(index)?;
            if sync {
                (now, 0, first.value + m.correction)
            } else {
                (first.seen, m.timestamp, first.value + m.correction)
            }
        };
        if self.done.len() == 32 {
            self.done.pop_front();
        }
        self.done.push_back((m.seq, now));
        let offset = origin + (correction + 32768).div_euclid(65536) - local as i128;
        let delay = self.delays.iter().copied().min().unwrap_or(MAX_DELAY / 2);
        self.filter
            .observe(self.master, local, offset, delay)
            .then_some((local, offset))
    }
}

struct Request {
    path: Path,
    seq: u16,
    sent: u64,
    offset: i128,
}

#[derive(Default)]
pub(super) struct Clock {
    paths: HashMap<Path, Source>,
    active: Option<Path>,
    request: Option<Request>,
    seq: u16,
    pub changing_until: u64,
}

impl Clock {
    pub fn retain(&mut self, allowed: &[Ipv4Addr]) {
        self.paths.retain(|path, _| allowed.contains(&path.ip));
        if self.active.is_some_and(|s| !self.paths.contains_key(&s)) {
            self.active = None;
            self.request = None;
        }
    }

    pub fn receive(
        &mut self,
        ip: Ipv4Addr,
        packet: &[u8],
        now: u64,
        identity: [u8; 10],
        master: Option<u64>,
    ) -> Option<[u8; 44]> {
        let m = Message::parse(ip, packet)?;
        let path = m.path;
        if m.kind == 9 {
            let req = self.request.as_ref()?;
            if req.path != path
                || req.seq != m.seq
                || packet[44..54] != identity
                || now.saturating_sub(req.sent) > SECOND
            {
                return None;
            }
            let trip = m.timestamp - req.sent as i128 - req.offset - m.correction / 65536;
            if (0..=2 * MAX_DELAY).contains(&trip) {
                let s = self.paths.get_mut(&path)?;
                if s.delays.len() == 8 {
                    s.delays.pop_front();
                }
                s.delays.push_back(trip / 2);
                self.request = None;
            }
            return None;
        }
        if self.paths.len() >= MAX_PATHS && !self.paths.contains_key(&path) {
            let oldest = self
                .paths
                .iter()
                .filter(|(k, _)| Some(**k) != self.active)
                .min_by_key(|(_, s)| s.seen)
                .map(|(&k, _)| k)?;
            self.paths.remove(&oldest);
        }
        let src = self.paths.entry(path).or_insert_with(|| Source {
            master: u64::from_be_bytes(path.port[..8].try_into().unwrap()),
            ..Source::default()
        });
        if m.kind == 11 {
            let announced = u64::from_be_bytes(packet[53..61].try_into().ok()?);
            if announced != src.master {
                if self.active == Some(path) {
                    self.changing_until = now + LEASE + super::HANDOFF;
                    self.active = None;
                    self.request = None;
                }
                *src = Source {
                    master: announced,
                    ..Source::default()
                };
            }
            src.seen = now;
            return None;
        }
        src.seen = now;
        let (_, offset) = src.observe(m, now)?;
        if master != Some(src.master) {
            return None;
        }
        if self.active.is_none() {
            self.active = Some(path);
        }
        if self.active != Some(path)
            || self
                .request
                .as_ref()
                .is_some_and(|r| now.saturating_sub(r.sent) < SECOND)
        {
            return None;
        }
        self.seq = self.seq.wrapping_add(1);
        self.request = Some(Request {
            path,
            seq: self.seq,
            sent: now,
            offset,
        });
        let mut out = [0; 44];
        out[..8].copy_from_slice(&[path.transport | 1, 2, 0, 44, path.domain, 0, 4, 0]);
        out[20..30].copy_from_slice(&identity);
        out[30..32].copy_from_slice(&self.seq.to_be_bytes());
        out[32..34].copy_from_slice(&[1, 127]);
        Some(out)
    }

    pub fn mapping(&mut self, master: u64, now: u64) -> Option<Fit> {
        if let Some(path) = self.active
            && let Some(src) = self.paths.get(&path)
        {
            if src.master != master {
                self.active = None;
                self.request = None;
            } else if let Some(f) = src.filter.fit.filter(|f| f.valid(now)) {
                return Some(f);
            }
        }
        let (&path, fit) = self
            .paths
            .iter()
            .filter_map(|(key, src)| {
                src.filter
                    .fit
                    .filter(|f| f.master == master && f.valid(now))
                    .map(|f| (key, f))
            })
            .max_by_key(|(_, f)| f.local)?;
        self.active = Some(path);
        self.request = None;
        Some(fit)
    }
}
