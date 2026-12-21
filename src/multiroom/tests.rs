//! No device or external traffic. The receiver's monotonic clock starts at 0.
use super::*;
use crate::Options;
use clap::Parser;
use plist::Dictionary;

pub(super) const PEER: Ipv4Addr = Ipv4Addr::new(192, 168, 0, 8);
const MASTER: u64 = 0xff00_1234_5678_9abc;
const ID: [u8; 10] = [22; 10];
const EPOCH: u64 = 1_800_000_000 * SECOND;

fn message(kind: u8, seq: u16, stamp: u64) -> Vec<u8> {
    let size = match kind {
        11 => 64,
        9 => 54,
        _ => 44,
    };
    let mut p = vec![0; size];
    p[..5].copy_from_slice(&[0x10 | kind, 2, 0, size as u8, 7]);
    p[20..28].copy_from_slice(&MASTER.to_be_bytes());
    p[28..30].copy_from_slice(&1u16.to_be_bytes());
    p[30..32].copy_from_slice(&seq.to_be_bytes());
    p[34..40].copy_from_slice(&(stamp / SECOND).to_be_bytes()[2..]);
    p[40..44].copy_from_slice(&((stamp % SECOND) as u32).to_be_bytes());
    p
}

pub(super) fn buffered(rtp: u32) -> Value {
    Value::Dictionary(Dictionary::from_iter([
        ("rate".to_string(), Value::Real(1.0)),
        (
            "networkTimeTimelineID".into(),
            Value::Integer((MASTER as i64).into()),
        ),
        (
            "networkTimeSecs".into(),
            Value::Integer((EPOCH / SECOND).into()),
        ),
        ("networkTimeFrac".into(), Value::Integer(i64::MIN.into())),
        ("rtpTime".into(), Value::Integer(rtp.into())),
    ]))
}
pub(super) fn realtime(rtp: u32) -> Vec<u8> {
    let mut p = vec![0x90, 0xd7, 0, 6];
    p.extend(rtp.to_be_bytes());
    p.extend((EPOCH + SECOND / 2).to_be_bytes());
    p.extend(rtp.wrapping_add(11025).to_be_bytes());
    p.extend(MASTER.to_be_bytes());
    p
}

pub(super) fn setup() -> (Arc<Group>, Reader) {
    let (g, rx) = group(8_000);
    let mut i = g.inner.lock().unwrap();
    i.lan = Some(Lan {
        ip: Ipv4Addr::new(192, 168, 0, 1),
        mask: Ipv4Addr::new(255, 255, 255, 0),
    });
    i.calibration = Calibration {
        offset: i128::from(SECOND),
        until: 9 * SECOND,
    };
    drop(i);
    (g, rx)
}

#[test]
fn two_step_out_of_order_replays_and_clock_expiry() {
    let mut clock = ptp::Clock::default();
    for seq in 0..6 {
        let now = u64::from(seq) * SECOND / 10;
        let mut sync = message(0, seq, 0);
        sync[6] = 2;
        let follow = message(8, seq, EPOCH + now - 2_000_000);
        let (a, b) = if seq % 2 == 0 {
            (&sync, &follow)
        } else {
            (&follow, &sync)
        };
        clock.receive(PEER, a, now, ID, Some(MASTER));
        clock.receive(PEER, b, now, ID, Some(MASTER));
        clock.receive(PEER, a, now + 3, ID, Some(MASTER));
        clock.receive(PEER, b, now + 4, ID, Some(MASTER));
        if seq < 5 {
            assert!(clock.mapping(MASTER, now + 5).is_none());
        }
    }
    let fit = clock.mapping(MASTER, SECOND / 2).unwrap();
    assert_eq!(fit.network, i128::from(EPOCH + SECOND / 2));
    assert!(clock.mapping(MASTER + 1, SECOND / 2).is_none());
    assert!(clock.mapping(MASTER, SECOND / 2 + LEASE).is_none());
}

#[test]
fn delay_response_requires_matching_port_identity_and_sequence() {
    let mut clock = ptp::Clock::default();
    let sync = message(0, 1, EPOCH - 1_000_000);
    let req = clock.receive(PEER, &sync, 0, ID, Some(MASTER)).unwrap();
    assert_eq!(&req[..5], &[0x11, 2, 0, 44, 7]);
    assert_eq!(req[20..30], ID);
    let seq = u16::from_be_bytes(req[30..32].try_into().unwrap());
    let mut reply = message(9, seq, EPOCH);
    clock.receive(PEER, &reply, 2, ID, Some(MASTER));
    reply[44..].copy_from_slice(&ID);
    reply[31] = reply[31].wrapping_add(1);
    clock.receive(PEER, &reply, 3, ID, Some(MASTER));
    reply[30..32].copy_from_slice(&seq.to_be_bytes());
    reply[40..44].copy_from_slice(&1_000_000u32.to_be_bytes());
    clock.receive(PEER, &reply, 2_000_000, ID, Some(MASTER));
    for seq in 2..=6 {
        let now = u64::from(seq) * SECOND / 10;
        clock.receive(
            PEER,
            &message(0, seq, EPOCH + now - 1_000_000),
            now,
            ID,
            Some(MASTER),
        );
    }
    let fit = clock.mapping(MASTER, SECOND).unwrap();
    assert_eq!(fit.network, i128::from(EPOCH + fit.local));
    let mut announce = message(11, 7, 0);
    announce[53..61].copy_from_slice(&42u64.to_be_bytes());
    clock.receive(PEER, &announce, SECOND, ID, Some(MASTER));
    assert!(clock.mapping(MASTER, SECOND).is_none());
}

#[test]
fn reject_malformed_or_incomplete_timing_data() {
    let mut clock = ptp::Clock::default();
    let p = message(11, 1, 0);
    for end in 0..64 {
        assert!(
            clock
                .receive(PEER, &p[..end], 1, ID, Some(MASTER))
                .is_none()
        );
    }
    let mut rtcp = realtime(7);
    assert_eq!(Anchor::realtime(&rtcp).unwrap().rtp, 7);
    rtcp[0] |= 0x20;
    assert!(Anchor::realtime(&rtcp).is_none());
    let mut value = buffered(42);
    let a = Anchor::buffered(&value).unwrap();
    assert_eq!(
        (a.master, a.network),
        (MASTER, i128::from(EPOCH + SECOND / 2))
    );
    value
        .as_dictionary_mut()
        .unwrap()
        .remove("networkTimeTimelineID");
    assert!(Anchor::buffered(&value).is_none());
}

#[test]
fn setup_peers_are_scoped_and_new_session_ignores_late_teardown() {
    let (g, mut rx) = setup();
    assert!(g.session(Ipv4Addr::new(10, 0, 1, 2).into(), 96).is_none());
    let old = g.session(PEER.into(), 96).unwrap();
    let session = g.session(PEER.into(), 103).unwrap();
    let v = Value::Array(
        [
            "192.168.0.10",
            "192.168.0.1",
            "192.168.0.255",
            "172.18.1.1",
            "::1",
            "192.168.0.10",
        ]
        .into_iter()
        .map(Value::from)
        .collect(),
    );
    session.control("SETPEERS", &v);
    old.stop();
    session.pcm(0, 8_000, 1, &[0.1; 32]);
    assert_eq!(
        g.inner.lock().unwrap().session.as_ref().unwrap().allowed,
        [PEER, Ipv4Addr::new(192, 168, 0, 10)]
    );
    assert!(rx.read().is_some());
    session.stop();
    assert!(rx.read().is_none());
}

fn clock_samples(g: &Group) {
    for seq in 0..6 {
        let now = u64::from(seq) * SECOND / 10;
        g.packet(PEER, &message(0, seq, EPOCH + now - 2_000_000), now, ID);
    }
}
fn read(rx: &mut Reader, now: u64) -> [f32; 8] {
    rx.update();
    let mut out = [0.; 8];
    rx.output_buffer_mut()
        .as_mut()
        .unwrap()
        .render(&mut out, 1, now + SECOND);
    out
}

#[test]
fn both_streams_render_at_the_same_dac_time_then_mute_on_flush() {
    for kind in [96, 103] {
        let (mut g, mut rx) = setup();
        Arc::get_mut(&mut g).unwrap().epoch =
            Instant::now() - std::time::Duration::from_millis(510);
        let s = g.session(PEER.into(), kind).unwrap();
        let start = u32::MAX - 3;
        if kind == 96 {
            s.rtcp(&realtime(start.wrapping_add(2000)));
        } else {
            s.control("SETRATEANCHORTIME", &buffered(start));
        }
        assert!(s.pcm(start, 8_000, 1, &[0.5; 128]));
        assert_eq!(read(&mut rx, SECOND / 2), [0.; 8]);
        clock_samples(&g);
        assert_eq!(read(&mut rx, SECOND / 2), [0.5; 8]);
        assert!(g.status().unwrap().contains("locked"));
        s.control(
            if kind == 96 { "FLUSH" } else { "FLUSHBUFFERED" },
            &Value::Array(Vec::new()),
        );
        assert_eq!(read(&mut rx, SECOND / 2 + 1_000_000), [0.; 8]);
    }
}

#[test]
fn clock_handoff_is_bounded_and_pause_is_immediate() {
    let mut clock = ptp::Clock::default();
    for seq in 0..6 {
        let now = u64::from(seq) * SECOND / 10;
        clock.receive(
            PEER,
            &message(0, seq, EPOCH + now - 2_000_000),
            now,
            ID,
            Some(MASTER),
        );
    }
    let start = SECOND / 2;
    let (mut track, mut rx) = Track::new(8_000, 1, 8_000);
    let a = Anchor::buffered(&buffered(0)).unwrap();
    let mut next = a;
    next.master = 7;
    let cal = Calibration {
        offset: 0,
        until: 10 * SECOND,
    };
    track.push(0, &[0.25; 24000]);
    track.update(Some(a), clock.mapping(MASTER, start), false, cal, start);
    let mut out = [0.; 8];
    assert!(rx.render(&mut out, 1, start).signal);
    track.update(Some(next), None, false, cal, start + 1_000_000);
    assert_eq!(track.status(start + 1_000_000), "handoff");
    assert!(rx.render(&mut out, 1, start + 1_000_000).signal);
    track.update(Some(next), None, false, cal, start + 2 * SECOND);
    assert_eq!(
        track.status(start + HANDOFF + 1_000_000),
        "waiting for clock"
    );
    track.update(None, None, true, cal, start + 2 * SECOND);
    assert!(!rx.render(&mut out, 1, start + 2 * SECOND).signal);
}

#[test]
fn default_and_explicit_modes_survive_login() {
    assert!(Options::try_parse_from(["airplay", "--multiroom", "--classic"]).is_err());
    let opts =
        Options::try_parse_from(["airplay", "install", "--multiroom", "--name", "书房"]).unwrap();
    assert!(opts.login_args().iter().any(|s| s == "--multiroom"));
    assert!(Options::try_parse_from(["airplay"]).unwrap().synchronized());
    for flag in ["--single-room", "--classic"] {
        let opt = Options::try_parse_from(["airplay", flag]).unwrap();
        assert!(!opt.synchronized());
        let saved =
            Options::try_parse_from(std::iter::once("airplay".into()).chain(opt.login_args()))
                .unwrap();
        assert_eq!(
            (saved.single_room, saved.classic),
            (opt.single_room, opt.classic)
        );
        assert!(!saved.synchronized());
        assert!(Options::try_parse_from(["airplay", flag, "--multiroom"]).is_err());
    }
}

fn seek(from: Option<u32>, until: u32) -> Value {
    let mut d = Dictionary::new();
    if let Some(start) = from {
        d.insert("flushFromTS".into(), Value::from(start));
    }
    d.insert("flushUntilTS".into(), Value::from(until));
    Value::Dictionary(d)
}

#[test]
fn buffered_seek_retains_decoded_tail_and_waits_for_a_new_anchor() {
    let (mut g, mut rx) = setup();
    Arc::get_mut(&mut g).unwrap().epoch = Instant::now() - std::time::Duration::from_millis(510);
    let s = g.session(PEER.into(), 103).unwrap();
    let first = u32::MAX - 7;
    s.control("SETRATEANCHORTIME", &buffered(first));
    assert!(s.pcm(first, 8000, 1, &[0.3; 8]));
    assert!(s.pcm(0, 8000, 1, &[0.7; 8]));
    clock_samples(&g);
    s.control("FLUSHBUFFERED", &seek(None, 0));
    assert_eq!(read(&mut rx, SECOND / 2), [0.; 8]);
    s.control("SETRATEANCHORTIME", &buffered(0));
    assert_eq!(read(&mut rx, SECOND / 2), [0.7; 8]);
}

#[test]
fn deferred_flush_handles_wrapped_ranges_before_or_after_decode() {
    for queued in [0, 3, 8] {
        let (mut g, mut rx) = setup();
        Arc::get_mut(&mut g).unwrap().epoch =
            Instant::now() - std::time::Duration::from_millis(510);
        let s = g.session(PEER.into(), 103).unwrap();
        let first = u32::MAX - 3;
        s.control("SETRATEANCHORTIME", &buffered(first));
        let pcm = [0.125, 0.25, 0.375, 0.5, 0.625, 0.75, 0.875, 1.];
        assert!(s.pcm(first, 8000, 1, &pcm[..queued]));
        s.control("FLUSHBUFFERED", &seek(Some(u32::MAX - 1), 2));
        assert!(s.pcm(first.wrapping_add(queued as u32), 8000, 1, &pcm[queued..]));
        clock_samples(&g);
        assert_eq!(
            read(&mut rx, SECOND / 2),
            [0.125, 0.25, 0., 0., 0., 0., 0.875, 1.]
        );
    }
}

#[test]
fn buffered_retry_never_publishes_partial_packets_during_a_seek() {
    let (mut track, mut rx) = Track::new(8, 1, 8);
    assert!(track.push(0, &[0.25; 24]));
    let flush = Flush::parse(&seek(None, 26)).unwrap();
    track.trim(flush);
    let mut pending = vec![flush];
    assert!(!track.push_buffered(&mut pending, 24, &[0.5; 8]));
    assert_eq!(track.written, 24);
    assert_eq!(pending.len(), 1);
    rx.render(&mut [0f32; 4], 1, 0);
    assert!(track.push_buffered(&mut pending, 24, &[0.5; 8]));
    assert_eq!(track.written, 30);
    assert!(pending.is_empty());
    assert!(Flush::parse(&seek(Some(11), 10)).is_none());
}
