//! One active stream, with separate network and sound-card ownership.
//! The callback only reads a triple buffer and the renderer's SPSC queue.
#[cfg(test)]
mod loopback;
mod ptp;
#[cfg(test)]
mod tests;
mod timeline;

use crate::playout;
use anyhow::{Context, Result};
use plist::Value;
use shairplay::raop::TimedSession;
use std::{
    net::{IpAddr, Ipv4Addr},
    sync::{Arc, Mutex},
    time::Instant,
};
use timeline::{Anchor, Calibration, Flush, Track};
use tokio::{net::UdpSocket, task::JoinHandle};

const SECOND: u64 = 1_000_000_000;
const LEASE: u64 = 3 * SECOND;
const HANDOFF: u64 = 3 * SECOND;
const MAX_PHASE: u64 = 15_000_000;

pub type Reader = triple_buffer::Output<Option<playout::Renderer>>;
pub struct Group {
    epoch: Instant,
    inner: Mutex<Inner>,
}
struct Inner {
    lan: Option<Lan>,
    dac: u32,
    tx: triple_buffer::Input<Option<playout::Renderer>>,
    session: Option<Session>,
    generation: u64,
    calibration: Calibration,
    task: Option<JoinHandle<()>>,
}
impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

#[derive(Clone, Copy)]
struct Lan {
    ip: Ipv4Addr,
    mask: Ipv4Addr,
}

impl Lan {
    fn includes(self, ip: Ipv4Addr) -> bool {
        let mask = u32::from(self.mask);
        let addr = u32::from(ip);
        ip != self.ip
            && ip.is_private()
            && addr & mask == u32::from(self.ip) & mask
            && addr & !mask != 0
            && addr & !mask != !mask
    }
}

struct Session {
    peer: Ipv4Addr,
    allowed: Vec<Ipv4Addr>,
    realtime: bool,
    clock: ptp::Clock,
    anchor: Option<Anchor>,
    track: Option<Track>,
    pending: Vec<Flush>,
    dropped: u64,
}

impl Session {
    fn peers(&mut self, value: &Value, lan: Lan, now: u64) {
        let mut peers = vec![self.peer];
        let mut add = |v: &Value| {
            if let Some(ip) = v.as_string().and_then(|s| s.parse().ok())
                && lan.includes(ip)
                && peers.len() < 17
                && !peers.contains(&ip)
            {
                peers.push(ip);
            }
        };
        let items = value
            .as_array()
            .map_or_else(|| std::slice::from_ref(value), Vec::as_slice);
        for v in items.iter().take(16) {
            if let Some(addresses) = v
                .as_dictionary()
                .and_then(|d| d.get("Addresses"))
                .and_then(Value::as_array)
            {
                addresses.iter().take(16).for_each(&mut add);
            } else {
                add(v);
            }
        }
        peers.sort_unstable();
        if peers != self.allowed {
            self.clock.retain(&peers);
            if self.track.is_some() {
                self.clock.changing_until = now + LEASE + HANDOFF;
            }
            self.allowed = peers;
        }
    }

    fn update(&mut self, now: u64, cal: Calibration) {
        if let Some(track) = &mut self.track {
            let fit = self.anchor.and_then(|a| self.clock.mapping(a.master, now));
            track.update(self.anchor, fit, now < self.clock.changing_until, cal, now);
        }
    }
}

pub fn group(dac: u32) -> (Arc<Group>, Reader) {
    let (tx, reader) = triple_buffer::TripleBuffer::default().split();
    (
        Arc::new(Group {
            epoch: Instant::now(),
            inner: Mutex::new(Inner {
                lan: None,
                dac,
                tx,
                session: None,
                generation: 0,
                calibration: Calibration::default(),
                task: None,
            }),
        }),
        reader,
    )
}

impl Group {
    fn now(&self) -> u64 {
        self.epoch.elapsed().as_nanos() as u64
    }

    pub fn enabled(&self) -> bool {
        self.inner.lock().unwrap().lan.is_some()
    }

    pub fn calibrate(&self, device_clock: impl FnOnce() -> u128) {
        let before = self.now();
        let device = device_clock();
        let now = self.now();
        if now - before > 1_000_000 {
            return;
        }
        let cal = Calibration {
            offset: device as i128 - i128::from(before + (now - before) / 2),
            until: now + SECOND,
        };
        let mut inner = self.inner.lock().unwrap();
        inner.calibration = cal;
        if let Some(s) = &mut inner.session {
            s.update(now, cal);
        }
    }

    pub fn status(&self) -> Option<String> {
        let inner = self.inner.lock().unwrap();
        inner.lan?;
        let Some(s) = &inner.session else {
            return Some("PTP idle".into());
        };
        let mode = if s.realtime { "realtime" } else { "buffered" };
        let Some(track) = &s.track else {
            return Some(format!("PTP {mode}, waiting for decoded audio"));
        };
        let state = if s.anchor.is_none() {
            "paused or waiting for anchor"
        } else {
            track.status(self.now())
        };
        Some(format!(
            "PTP {mode} {state}, queued frames: {}, dropped: {}",
            track.written, s.dropped
        ))
    }

    pub fn session(self: &Arc<Self>, peer: IpAddr, kind: u64) -> Option<Arc<dyn TimedSession>> {
        let IpAddr::V4(peer) = peer else { return None };
        let mut inner = self.inner.lock().unwrap();
        if !inner.lan?.includes(peer) || !matches!(kind, 96 | 103) {
            return None;
        }
        inner.generation += 1;
        inner.tx.write(None);
        inner.session = Some(Session {
            peer,
            allowed: vec![peer],
            realtime: kind == 96,
            clock: ptp::Clock::default(),
            anchor: None,
            track: None,
            pending: Vec::new(),
            dropped: 0,
        });
        Some(Arc::new(Handle {
            group: self.clone(),
            id: inner.generation,
        }))
    }

    fn packet(&self, ip: Ipv4Addr, p: &[u8], now: u64, id: [u8; 10]) -> Option<[u8; 44]> {
        let mut inner = self.inner.lock().unwrap();
        let cal = inner.calibration;
        let s = inner.session.as_mut()?;
        if !s.allowed.contains(&ip) {
            return None;
        }
        let req = s.clock.receive(ip, p, now, id, s.anchor.map(|a| a.master));
        s.update(now, cal);
        req
    }

    pub async fn start(self: &Arc<Self>, ip: Ipv4Addr, name: &str) -> Result<()> {
        let mask = if_addrs::get_if_addrs()?
            .into_iter()
            .find_map(|i| match i.addr {
                if_addrs::IfAddr::V4(a) if a.ip == ip => Some(a.netmask),
                _ => None,
            })
            .context("Missing interface mask")?;
        let mac =
            u64::from_str_radix(name.split('@').next().unwrap_or_default(), 16)?.to_be_bytes();
        let id = [
            mac[2], mac[3], mac[4], 0xff, 0xfe, mac[5], mac[6], mac[7], 0, 1,
        ];
        let bind = |port: u16| async move {
            let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))
                .await
                .with_context(|| format!("PTP needs UDP {port}"))?;
            socket.join_multicast_v4(Ipv4Addr::new(224, 0, 1, 129), ip)?;
            Ok::<_, anyhow::Error>(socket)
        };
        let events = bind(319).await?;
        let general = bind(320).await?;
        let weak = Arc::downgrade(self);
        let mut inner = self.inner.lock().unwrap();
        inner.lan = Some(Lan { ip, mask });
        inner.task = Some(tokio::spawn(async move {
            let (mut a, mut b) = ([0; 2048], [0; 2048]);
            loop {
                let (received, packet) = tokio::select! {
                    result=events.recv_from(&mut a)=>(result,&a),
                    result=general.recv_from(&mut b)=>(result,&b)
                };
                let Some(group) = weak.upgrade() else { break };
                let now = group.now();
                let Ok((size, source)) = received else { break };
                let IpAddr::V4(peer) = source.ip() else {
                    continue;
                };
                if let Some(req) = group.packet(peer, &packet[..size], now, id) {
                    let _ = events.send_to(&req, (peer, 319)).await;
                }
            }
        }));
        Ok(())
    }

    pub fn healthy(&self) -> bool {
        self.inner
            .lock()
            .unwrap()
            .task
            .as_ref()
            .is_none_or(|task| !task.is_finished())
    }
}

struct Handle {
    group: Arc<Group>,
    id: u64,
}
impl Handle {
    fn change(&self, update: impl FnOnce(&mut Session, Lan, u64)) {
        let mut inner = self.group.inner.lock().unwrap();
        if inner.generation != self.id {
            return;
        }
        let cal = inner.calibration;
        let now = self.group.now();
        let Some(lan) = inner.lan else { return };
        if let Some(s) = &mut inner.session {
            update(s, lan, now);
            s.update(now, cal);
        }
    }
}

impl TimedSession for Handle {
    fn stop(&self) {
        let mut inner = self.group.inner.lock().unwrap();
        if inner.generation == self.id {
            inner.session = None;
            inner.tx.write(None);
        }
    }

    fn control(&self, method: &str, value: &Value) {
        self.change(|s, lan, now| match method {
            "SETUP" | "SETPEERS" => s.peers(value, lan, now),
            "SETRATEANCHORTIME" if !s.realtime => s.anchor = Anchor::buffered(value),
            "FLUSHBUFFERED"
                if !s.realtime
                    && let Some(range) = Flush::parse(value)
                    && s.pending.len() < 8 =>
            {
                if range.from.is_none() {
                    s.anchor = None;
                    s.pending.clear();
                }
                if let Some(t) = &mut s.track {
                    t.trim(range);
                }
                s.pending.push(range);
            }
            "FLUSHBUFFERED" | "FLUSH" => {
                s.pending.clear();
                s.anchor = None;
                if let Some(t) = &mut s.track {
                    t.flush();
                }
            }
            _ => {}
        });
    }

    fn rtcp(&self, p: &[u8]) {
        if let Some(a) = Anchor::realtime(p) {
            self.change(|s, _, _| {
                if s.realtime {
                    s.anchor = Some(a);
                }
            });
        }
    }

    fn pcm(&self, rtp: u32, rate: u32, channels: u8, samples: &[f32]) -> bool {
        if samples.is_empty()
            || !(8_000..=384_000).contains(&rate)
            || !matches!(channels, 1 | 2)
            || !samples.len().is_multiple_of(channels as usize)
            || samples.len() > rate as usize * channels as usize
        {
            return true;
        }
        let mut inner = self.group.inner.lock().unwrap();
        if inner.generation != self.id {
            return true;
        }
        let Inner {
            session: Some(s),
            tx,
            dac,
            calibration,
            ..
        } = &mut *inner
        else {
            return true;
        };
        if s.track
            .as_ref()
            .is_none_or(|t| t.rate != rate || t.channels != channels)
        {
            let (track, reader) = Track::new(rate, channels, *dac);
            s.track = Some(track);
            tx.write(Some(reader));
            s.update(self.group.now(), *calibration);
        }
        let track = s.track.as_mut().unwrap();
        let accepted = if s.realtime {
            track.push(rtp, samples)
        } else {
            track.push_buffered(&mut s.pending, rtp, samples)
        };
        if !accepted && s.realtime {
            s.dropped += (samples.len() / channels as usize) as u64;
        }
        accepted || s.realtime
    }
}
