"""PTP-anchored playback for AirPlay 2 audio."""

from collections import deque
from dataclasses import dataclass
from fractions import Fraction
from ipaddress import IPv4Interface
import os
import select
import socket
import struct
from threading import Lock
from time import perf_counter_ns

from timing.anchors import BufferedAnchor, RealtimeAnchor
from timing.ptp import SyncMatcher, parse_ptp
from timing.timeline import NS, ClockIdentity, ClockMapping


RECEIVE_DELAY_BUDGET_NS = 4_000_000
CLOCK_BUDGET_NS = 15_000_000
CLOCK_TIMEOUT_NS = 3 * NS
MAX_CLOCK_SOURCES = 32
HANDOFF_NS = 3 * NS
RTP_CYCLE = 1 << 32
SESSION_LOCK = Lock()


def enabled():
    return os.environ.get('AIRPLAY_WINDOWS_SHARED_CLOCK') == '1'


def open_stream(handler, factory, spec, **kwargs):
    shared_clock = enabled() and spec['type'] in (96, 103)
    with SESSION_LOCK:
        if shared_clock:
            # Only one worker can own the PTP sockets. Retire the previous
            # stream before spawning its replacement, even on a new connection.
            for stream in tuple(handler.server.streams):
                if getattr(stream, 'windows_session', None) is not None:
                    _stop_stream(handler.server, stream)
        stream = factory(spec, **kwargs)
        if shared_clock:
            stream.windows_session = handler
        handler.server.streams.append(stream)
        attach_peers(handler, stream)
        return stream


def _stop_stream(server, stream):
    server.streams.remove(stream)
    stream.teardown()


def teardown_stream(handler, stream_type, stream_id):
    with SESSION_LOCK:
        for stream in handler.server.streams:
            if stream_type == stream.getStreamType() and stream_id == stream.getStreamID():
                _stop_stream(handler.server, stream)
                return


def _stop_event(handler):
    event = getattr(handler, 'windows_event', None)
    if event is None:
        return
    handler.windows_event = None
    if handler.server.event_proc is event:
        handler.server.event_proc = None
        handler.server.event_port = None
    if event.is_alive():
        event.terminate()
    event.join()


def open_event(handler, spawn, **kwargs):
    shared_clock = enabled()
    with SESSION_LOCK:
        if shared_clock:
            _stop_event(handler)
        port, event = spawn(handler.server.server_address, **kwargs)
        if shared_clock:
            handler.windows_event = event
        handler.server.event_port, handler.server.event_proc = port, event
        return port


def end_session(handler):
    if not enabled():
        return False
    with SESSION_LOCK:
        ended = False
        for stream in tuple(handler.server.streams):
            if getattr(stream, 'windows_session', None) is handler:
                _stop_stream(handler.server, stream)
                ended = True
        _stop_event(handler)
        return ended and not handler.server.streams


def timing_peers(payload):
    if isinstance(payload, dict):
        info = payload.get('timingPeerInfo', payload)
        payload = info.get('Addresses', []) if isinstance(info, dict) else []
    if not isinstance(payload, list):
        return []
    addresses = []
    for peer in payload[:16]:
        if isinstance(peer, str):
            addresses.append(peer)
        elif isinstance(peer, dict) and isinstance(peer.get('Addresses'), list):
            addresses.extend(item for item in peer['Addresses'][:16] if isinstance(item, str))
    return addresses[:16]


def update_peers(handler, payload):
    if not enabled():
        return
    handler.windows_peers = [handler.client_address[0], *timing_peers(payload)]
    for stream in handler.server.streams:
        attach_peers(handler, stream)


def attach_peers(handler, stream):
    if enabled() and stream.getStreamType() in (96, 103) and stream.isInitialized():
        try:
            peers = getattr(handler, 'windows_peers', [handler.client_address[0]])
            stream.getAudioConnection().send(('peers', peers))
        except OSError:
            pass


def send_buffered_anchor(handler, stream, payload):
    if not enabled() or stream.getStreamType() != 103:
        return False
    conn = stream.getAudioConnection()
    try:
        anchor = BufferedAnchor.from_plist(payload)
    except (KeyError, TypeError, ValueError):
        conn.send('missing-ptp-anchor')
    else:
        conn.send(('anchor', anchor))
    return True


def realtime_anchor(sender_rtp, presentation_rtp, network_ns, clock_id):
    if not isinstance(clock_id, bytes) or len(clock_id) != 8:
        return None
    return RealtimeAnchor(sender_rtp, network_ns, presentation_rtp, int.from_bytes(clock_id, 'big'))


def playing(anchor):
    return anchor is not None and (isinstance(anchor, RealtimeAnchor) or bool(anchor.rate))


class ClockDiscipline:
    """Estimate offset from low-delay observations and slew a continuous clock."""

    def __init__(self, master, domain):
        self.identity = ClockIdentity(master, domain, 0)
        self.samples = deque(maxlen=32)
        self.clock = None

    def observe(self, observation, delay):
        now = observation.received_ns
        if self.samples and now <= self.samples[-1][0]:
            return False
        if self.samples and now - self.samples[-1][0] >= CLOCK_TIMEOUT_NS:
            self.samples.clear()
            self.clock = None

        offset = round(observation.master_at_send_ns) - now
        self.samples.append((now, offset))
        if len(self.samples) < 6:
            return True

        # Late Wi-Fi deliveries lower the observed offset. Use the upper
        # quartile so they do not move the clock or invalidate its history.
        offsets = sorted(offset for _, offset in self.samples)
        target = now + offsets[(len(offsets) * 3) // 4] + delay
        if self.clock is None:
            master_now, error = target, 0
        else:
            master_now = self.clock.master_ns + round((now - self.clock.local_ns) * self.clock.rate)
            error = target - master_now
            if abs(error) > 100_000_000:
                # A sustained change on the selected clock requires fresh samples.
                self.samples.clear()
                self.clock = None
                return False

        # At most 500 ppm of phase correction. The next estimate starts at
        # the previous clock's current position so a refit cannot skip audio.
        correction_ppm = max(-500, min(500, round(error / 2000)))
        self.clock = ClockMapping(self.identity, now, master_now, Fraction(1_000_000 + correction_ppm, 1_000_000),
                                  now + CLOCK_TIMEOUT_NS, RECEIVE_DELAY_BUDGET_NS + abs(error))
        return True

    def mapping(self, now):
        if self.clock and self.clock.local_ns <= now < self.clock.valid_until_ns:
            return self.clock
        return None


class PeerClock:
    """Keep Sync/FollowUp pairs and the clock fit on a single network path."""

    def __init__(self, master, domain, received):
        self.follower = ClockDiscipline(master, domain)
        self.matcher = SyncMatcher(capacity=32)
        self.last_seen = received


class GroupClock:
    """Follow the session's master without changing the system clock."""

    def __init__(self, lan):
        interface = IPv4Interface(lan)
        self.network = interface.network
        self.local = str(interface.ip)
        self.peers = set()
        self.master = None
        self.sources = {}
        self.active = None
        self.peer_change_until = 0
        self.pending = None
        self.delay_samples = deque(maxlen=8)
        self.sequence = 0
        mac = bytes.fromhex(os.environ['AIRPLAY_WINDOWS_DEVICE_ID'].replace(':', ''))
        self.port_identity = mac[:3] + b'\xff\xfe' + mac[3:] + b'\0\x01'
        self.sockets = []
        try:
            for port in (319, 320):
                sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
                self.sockets.append(sock)
                if os.name == 'nt':
                    sock.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
                sock.bind(('', port))
                sock.setsockopt(socket.IPPROTO_IP, socket.IP_ADD_MEMBERSHIP,
                                socket.inet_aton('224.0.1.129') + interface.ip.packed)
                sock.setblocking(False)
        except OSError:
            self.close()
            raise

    def close(self):
        for sock in self.sockets:
            sock.close()

    def set_peers(self, addresses):
        peers = set()
        for address in addresses[:17]:
            try:
                peer = IPv4Interface(address).ip
            except ValueError:
                continue
            if peer in self.network and str(peer) != self.local and not peer.is_multicast:
                peers.add(str(peer))
        if self.peers and peers:
            # SETPEERS and the new RTCP anchor can arrive on opposite sides of
            # the old master's timeout. Arm local playout before it expires.
            self.peer_change_until = perf_counter_ns() + CLOCK_TIMEOUT_NS + HANDOFF_NS
        elif not peers:
            self.peer_change_until = 0
        self.peers = peers
        self.sources = {key: state for key, state in self.sources.items() if key[0] in peers}
        if self.active is not None and self.active not in self.sources:
            self.select_source(None)

    def changing_peers(self, now):
        return now < self.peer_change_until

    def select_source(self, source):
        self.active = source
        self.pending = None
        self.delay_samples.clear()

    def select_master(self, master):
        if master != self.master:
            self.master = master
            self.select_source(None)

    def read(self, timeout):
        ready, _, _ = select.select(self.sockets, [], [], timeout)
        for sock in ready:
            for _ in range(16):
                try:
                    packet, (address, _) = sock.recvfrom(2048)
                except (BlockingIOError, ConnectionResetError):
                    break
                received = perf_counter_ns()
                self.receive(packet, address, received)

    def receive(self, packet, address, received):
        if address not in self.peers:
            return
        try:
            message = parse_ptp(packet)
            source = (address, message.source, message.domain, message.transport)
            length = int.from_bytes(packet[2:4], 'big')
            if message.kind == 9 and length >= 54:
                self.delay_response(packet, message, source, received)
                return
            if message.kind not in (0, 8, 11) or (message.kind == 11 and length < 64):
                return
            state = self.sources.get(source)
            if message.kind == 11:
                master = int.from_bytes(packet[53:61], 'big')
            elif state is None:
                master = int.from_bytes(message.source[:8], 'big')
            else:
                master = state.follower.identity.master_id
            if state is None or state.follower.identity.master_id != master:
                if source == self.active:
                    self.peer_change_until = received + CLOCK_TIMEOUT_NS + HANDOFF_NS
                    self.select_source(None)
                if state is None and len(self.sources) >= MAX_CLOCK_SOURCES:
                    oldest = min((key for key in self.sources if key != self.active),
                                 key=lambda key: self.sources[key].last_seen)
                    del self.sources[oldest]
                state = self.sources[source] = PeerClock(master, message.domain, received)
            state.last_seen = received
            if message.kind == 11:
                return
            observation = state.matcher.feed(packet, received)
            if observation is None:
                return
            if master == self.master and self.active is None:
                self.select_source(source)
            delay = min(self.delay_samples) if source == self.active and self.delay_samples else RECEIVE_DELAY_BUDGET_NS // 2
            if state.follower.observe(observation, delay) and source == self.active:
                if self.pending is None or observation.received_ns - self.pending[2] >= NS:
                    self.request_delay(source, observation)
        except ValueError:
            return

    def request_delay(self, source, observation):
        self.sequence = (self.sequence + 1) & 0xffff
        header = struct.pack('!BBHBBHqI10sHBB', (observation.transport << 4) | 1,
                             2, 44, observation.domain, 0, 0x0400, 0, 0,
                             self.port_identity, self.sequence, 1, 0x7f)
        sent = perf_counter_ns()
        try:
            self.sockets[0].sendto(header + bytes(10), (source[0], 319))
        except OSError:
            return
        self.pending = source, self.sequence, sent, observation

    def delay_response(self, packet, message, source, received):
        if self.pending is None or packet[44:54] != self.port_identity:
            return
        expected_source, sequence, sent, sync = self.pending
        if source != expected_source or message.sequence != sequence or received - sent > NS:
            return
        nanoseconds = int.from_bytes(packet[40:44], 'big')
        if nanoseconds >= NS:
            return
        master_received = int.from_bytes(packet[34:40], 'big') * NS + nanoseconds
        trip = (sync.received_ns - sync.master_at_send_ns) + (master_received - sent - message.correction_ns)
        if 0 <= trip <= 2 * RECEIVE_DELAY_BUDGET_NS:
            self.delay_samples.append(round(trip / 2))

    def mapping(self, now):
        current = self.sources[self.active].follower.mapping(now) if self.active is not None else None
        if current is not None and current.uncertainty_ns <= CLOCK_BUDGET_NS:
            return current
        # Standby sources listen passively. Only the sender's named master may drive playback.
        for source, state in self.sources.items():
            if state.follower.identity.master_id == self.master:
                candidate = state.follower.mapping(now)
                if candidate is not None and candidate.uncertainty_ns <= CLOCK_BUDGET_NS:
                    self.select_source(source)
                    return candidate
        return None

def sample_delta(position, reference):
    return (position - reference + RTP_CYCLE // 2) % RTP_CYCLE - RTP_CYCLE // 2


@dataclass(frozen=True)
class PlayoutSchedule:
    mapping: ClockMapping
    anchor: RealtimeAnchor | BufferedAnchor
    reference_rtp: Fraction

    def position(self, local_ns, sample_rate):
        elapsed = (local_ns - self.mapping.local_ns) * self.mapping.rate
        return (self.reference_rtp + elapsed * sample_rate / NS) % RTP_CYCLE


class TimedOutput:
    """Keep a continuous PCM cursor while the sender changes PTP timelines."""

    def __init__(self, audio):
        from airplay_audio import Output

        self.source_rate = audio.sample_rate
        self.frame_bytes = 2 * audio.channel_count
        self.device = Output(audio.sample_rate, audio.channel_count)
        self.realtime_adjustment = -round(int(os.environ.get('AIRPLAY_WINDOWS_REALTIME_MS', '250'))
                                          * self.source_rate / 1000)
        self.clock_offset = 0
        self.calibrated_until = self.next_calibration = 0
        self.schedule = self.last_command = None
        self.valid_until = self.handoff_until = self.written = 0
        self.pcm_runs = deque(maxlen=64)
        self.muted = True
        print(f'Timed AirPlay: Rust output {self.device.device_rate} Hz, stream {self.source_rate} Hz', flush=True)

    def push(self, timestamp, pcm):
        if not self.device.push(timestamp, pcm):
            return False
        frames = len(pcm) // self.frame_bytes
        if frames:
            self.written += frames
            end = (timestamp + frames) % RTP_CYCLE
            if self.pcm_runs and self.pcm_runs[-1][0] == timestamp:
                frames += self.pcm_runs.pop()[1]
            self.pcm_runs.append((end, min(frames, 3 * self.source_rate), self.written))
        return True

    def flush(self):
        self.device.flush()
        self.schedule = self.last_command = None
        self.valid_until = self.handoff_until = self.written = 0
        self.pcm_runs.clear()
        self.muted = True

    def _calibrate(self, now):
        if now >= self.next_calibration:
            before = perf_counter_ns()
            device_ns = self.device.clock_ns()
            after = perf_counter_ns()
            if after - before <= 1_000_000:
                self.clock_offset = device_ns - (before + after) // 2
                self.calibrated_until = after + NS
                self.next_calibration = after + NS // 4
            else:
                self.next_calibration = after + NS // 100

    def _timeline(self, anchor, mapping):
        if isinstance(anchor, RealtimeAnchor):
            bound = anchor.bind(mapping.identity, self.source_rate, sender_adjustment_samples=self.realtime_adjustment)
        else:
            bound = anchor.bind(mapping.identity, self.source_rate)
        # Subtract integer epochs before converting the delta to fractional samples.
        reference = bound.rtp_timestamp + Fraction((mapping.master_ns - bound.master_ns) * self.source_rate, NS)
        return PlayoutSchedule(mapping, anchor, reference % RTP_CYCLE)

    def _publish(self, schedule, until, reset):
        until = min(until, self.calibrated_until)
        command = (schedule, self.clock_offset, until)
        if not reset and command == self.last_command:
            return
        reference = max(schedule.mapping.local_ns, -self.clock_offset)
        self.device.schedule(reference + self.clock_offset, until + self.clock_offset,
                             float(schedule.position(reference, self.source_rate)), float(schedule.mapping.rate), reset)
        self.last_command = command
        self.schedule, self.valid_until, self.muted = schedule, until, False

    def _has_pcm(self, position):
        # A gap in a future packet does not erase audio already queued for now.
        for end, count, written in reversed(self.pcm_runs):
            retained = 3 * self.source_rate - (self.written - written)
            if retained <= 0:
                break
            if 1 <= sample_delta(end, position) <= min(count, retained):
                return True
        return False

    def update(self, anchor, mapping, now, *, changing_peers=False):
        self._calibrate(now)
        old = self.schedule
        active = playing(anchor)
        switching = old is not None and active and old.mapping.identity.master_id != anchor.master_id
        if (not active or mapping is None or mapping.identity.master_id != anchor.master_id
                or mapping.uncertainty_ns > CLOCK_BUDGET_NS
                or not mapping.local_ns <= now < min(mapping.valid_until_ns, self.calibrated_until)):
            if old is None:
                return
            if active and (changing_peers or switching or self.handoff_until) and type(anchor) is type(old.anchor):
                until = self.handoff_until or min(now + HANDOFF_NS, old.mapping.valid_until_ns + HANDOFF_NS)
                if now < min(until, self.calibrated_until) and self._has_pcm(old.position(now, self.source_rate)):
                    if not self.handoff_until:
                        print('PTP: continuing buffered audio during clock handoff', flush=True)
                    self.handoff_until = until
                    self._publish(old, until, self.muted or now >= self.valid_until)
                    return
                if not self.muted:
                    reason = ('holdover expired' if now >= until else 'device calibration expired'
                              if now >= self.calibrated_until else 'no queued PCM at the playback position')
                    print(f'PTP: clock handoff paused ({reason})', flush=True)
            same_timeline = active and not switching
            if not self.muted or not same_timeline:
                self.device.mute(same_timeline)
            self.muted = True
            if not same_timeline:
                self.schedule = None
                self.handoff_until = 0
            return

        schedule = old if old and (old.mapping, old.anchor) == (mapping, anchor) else self._timeline(anchor, mapping)
        reset = self.muted or now >= self.valid_until
        if old is not None and schedule is not old:
            difference = sample_delta(schedule.position(now, self.source_rate), old.position(now, self.source_rate))
            reset |= abs(difference) * NS > self.source_rate * CLOCK_BUDGET_NS
        if switching or self.handoff_until:
            phase_ms = float(difference * 1000 / self.source_rate) if schedule is not old else 0.0
            action = 're-anchored playback' if reset else 'clock handoff kept the PCM cursor'
            print(f'PTP: {action} (phase difference {phase_ms:+.2f} ms)', flush=True)
        self.handoff_until = 0
        until = mapping.valid_until_ns + (HANDOFF_NS if changing_peers else 0)
        self._publish(schedule, until, reset)


# Previously prepared receiver checkouts import this name.
WasapiOutput = TimedOutput


def play_timed(audio, rtsp, reader, packet_type=None):
    """Decode on the player thread and feed the native output queue."""
    output = audio.windows_output
    pending = None
    clock = None
    anchor = None
    last_realtime = None
    last_sequence = None
    locked = False
    decoded = 0
    next_status = perf_counter_ns() + 5 * NS
    last_callbacks = last_signal = 0
    last_missing = last_unscheduled = 0
    try:
        clock = GroupClock(os.environ['AIRPLAY_WINDOWS_LAN'])
        if packet_type is not None:
            audio.socket.setblocking(False)
        while True:
            if packet_type is not None:
                incoming = getattr(audio, 'windows_realtime_anchor', None)
                if incoming != last_realtime:
                    anchor = last_realtime = incoming
                    if anchor is not None:
                        if anchor.master_id != clock.master:
                            print(f'Realtime AirPlay: PTP anchor, {anchor.latency_samples} sender frames', flush=True)
                        clock.select_master(anchor.master_id)
                for _ in range(32):
                    try:
                        data, (peer, _) = audio.socket.recvfrom(4096)
                    except (BlockingIOError, ConnectionResetError):
                        break
                    if peer in clock.peers and len(data) >= 12:
                        audio.rtp_buffer.append(packet_type(data))

            while rtsp.poll():
                message = rtsp.recv()
                if isinstance(message, tuple):
                    kind, value = message
                    if kind == 'peers':
                        clock.set_peers(value)
                    elif kind == 'anchor':
                        anchor = value
                        clock.select_master(anchor.master_id)
                        print(f'Buffered AirPlay: PTP anchor, rate {anchor.rate}', flush=True)
                elif message == 'missing-ptp-anchor':
                    anchor = None
                    print('Buffered AirPlay: sender has no PTP anchor. Use baseline for this sender.', flush=True)
                elif message == 'pause' or message.startswith(('flush_from_until_seq', 'flush_seq_rtptime')):
                    anchor = None
                    last_sequence = None
                    pending = None
                    output.flush()
                    if message.startswith('flush_from_until_seq'):
                        reader.send(message)
                    elif message.startswith('flush_seq_rtptime'):
                        flush_sequence = int(message.split('-')[-2])
                        audio.rtp_buffer.flush(flush_sequence)

            while reader.poll():
                reader.recv()
            if audio.socket.fileno() < 0:
                return
            minimum_packets = 4 if packet_type is not None else 1
            can_decode = pending is None and playing(anchor) and audio.rtp_buffer.size() >= minimum_packets
            clock.read(0 if can_decode else 0.01)
            now = perf_counter_ns()
            mapping = clock.mapping(now)
            if (mapping is not None) != locked:
                locked = mapping is not None
                print('PTP: shared clock acquired' if locked else 'PTP: shared clock lost', flush=True)
            output.update(anchor if clock.peers else None, mapping, now, changing_peers=clock.changing_peers(now))
            if now >= next_status and decoded:
                callbacks, signal, _, missing = output.device.stats()
                unscheduled = output.device.unscheduled_frames
                callback_delta = callbacks - last_callbacks
                signal_delta = signal - last_signal
                missing_delta = missing - last_missing
                print(f'Timed AirPlay: signal in {signal_delta}/{callback_delta} output blocks, '
                      f'{missing_delta} missing PCM frames, {unscheduled - last_unscheduled} unscheduled output frames, '
                      f'PTP {"locked" if locked else "unavailable"}', flush=True)
                last_callbacks, last_signal, last_missing = callbacks, signal, missing
                last_unscheduled = unscheduled
                next_status = now + 5 * NS
            if not playing(anchor):
                continue
            for _ in range(8):
                if pending is None:
                    if audio.rtp_buffer.size() < minimum_packets:
                        break
                    rtp = audio.rtp_buffer.pop() if last_sequence is None else audio.rtp_buffer.pop_next(last_sequence)
                    if rtp is None:
                        break
                    if packet_type is not None:
                        last_sequence = rtp.sequence_no
                    pcm = audio.process(rtp)
                    if not pcm:
                        continue
                    pending = (rtp.timestamp, pcm)
                if not output.push(*pending):
                    break
                pending = None
                decoded += 1
                if decoded == 1:
                    print('Timed AirPlay: decoded first audio packet', flush=True)
    except EOFError:
        pass
    except OSError as error:
        if clock is None:
            print(f'PTP could not bind UDP 319/320: {error}', flush=True)
    finally:
        if clock is not None:
            clock.close()
        output.device.close()
