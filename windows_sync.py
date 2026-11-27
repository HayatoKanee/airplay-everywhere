"""Experimental PTP-anchored WASAPI playback for AirPlay 2 audio."""

from collections import deque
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


class GroupClock:
    """Follow the session's master without changing the Windows system clock."""

    def __init__(self, lan):
        interface = IPv4Interface(lan)
        self.network = interface.network
        self.local = str(interface.ip)
        self.peers = set()
        self.master = None
        self.follower = None
        self.matcher = SyncMatcher()
        self.announcements = {}
        self.observation = None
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
        self.peers = peers
        if self.observation and self.observation[0][0] not in peers:
            self.reset(self.master)

    def reset(self, master):
        self.master = master
        self.follower = None
        self.matcher = SyncMatcher()
        self.announcements.clear()
        self.observation = None
        self.pending = None
        self.delay_samples.clear()

    def select_master(self, master):
        if master != self.master:
            self.reset(master)

    def read(self, timeout):
        ready, _, _ = select.select(self.sockets, [], [], timeout)
        for sock in ready:
            for _ in range(16):
                try:
                    packet, (address, _) = sock.recvfrom(2048)
                except (BlockingIOError, ConnectionResetError):
                    break
                received = perf_counter_ns()
                if address in self.peers:
                    self.receive(packet, address, received)

    def receive(self, packet, address, received):
        try:
            message = parse_ptp(packet)
            source = (address, message.source, message.domain, message.transport)
            length = int.from_bytes(packet[2:4], 'big')
            if message.kind == 11 and length >= 64:
                if len(self.announcements) < 32 or source in self.announcements:
                    self.announcements[source] = int.from_bytes(packet[53:61], 'big')
            elif message.kind == 9 and length >= 54:
                self.delay_response(packet, message, source, received)
            elif message.kind in (0, 8) and self.master is not None:
                clock_id = self.announcements.get(source, int.from_bytes(message.source[:8], 'big'))
                if clock_id != self.master:
                    return
                observation = self.matcher.feed(packet, received)
                if observation is not None:
                    self.observe(source, observation)
        except ValueError:
            return

    def observe(self, source, observation):
        if self.observation and self.observation[0] != source:
            if observation.received_ns - self.observation[1].received_ns < CLOCK_TIMEOUT_NS:
                return
            self.reset(self.master)
        if self.follower is None:
            self.follower = ClockDiscipline(self.master, observation.domain)
        delay = min(self.delay_samples) if self.delay_samples else RECEIVE_DELAY_BUDGET_NS // 2
        if self.follower.observe(observation, delay):
            self.observation = source, observation
            if self.pending is None or observation.received_ns - self.pending[2] >= NS:
                self.request_delay(source, observation)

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
        return self.follower.mapping(now) if self.follower is not None else None


class WasapiOutput:
    """Publish a PTP/RTP mapping in the same clock domain as the native DAC callback."""

    def __init__(self, audio):
        from airplay_audio import Output

        self.source_rate = audio.sample_rate
        self.device = Output(audio.sample_rate, audio.channel_count)
        self.realtime_adjustment = -round(int(os.environ.get('AIRPLAY_WINDOWS_REALTIME_MS', '250'))
                                          * self.source_rate / 1000)
        self.clock_offset = 0
        self.calibrated_until = self.next_calibration = 0
        self.published = None
        self.muted = True
        print(f'Timed AirPlay: Rust WASAPI {self.device.device_rate} Hz, stream {self.source_rate} Hz', flush=True)

    def flush(self):
        self.device.flush()
        self.published = None
        self.muted = True

    def update(self, anchor, mapping, now):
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

        if (not playing(anchor) or mapping is None or mapping.uncertainty_ns > CLOCK_BUDGET_NS
                or now >= min(mapping.valid_until_ns, self.calibrated_until)):
            if self.published is not None:
                same_timeline = playing(anchor) and anchor.master_id == self.published[0].identity.master_id
                if not self.muted or not same_timeline:
                    self.device.mute(same_timeline)
                self.muted = True
                if not same_timeline:
                    self.published = None
            return

        key = (mapping, anchor, self.calibrated_until)
        if key == self.published and not self.muted:
            return
        if isinstance(anchor, RealtimeAnchor):
            bound = anchor.bind(mapping.identity, self.source_rate, sender_adjustment_samples=self.realtime_adjustment)
        else:
            bound = anchor.bind(mapping.identity, self.source_rate)
        reference = mapping.local_ns + self.clock_offset
        until = min(mapping.valid_until_ns, self.calibrated_until) + self.clock_offset
        # Subtract the integer master-clock epochs before converting to fractional samples.
        # A device clock may start at zero well after the latest PTP measurement.
        elapsed = max(0, -reference)
        samples = (mapping.master_ns - bound.master_ns + elapsed * mapping.rate) * self.source_rate / NS
        rtp = (bound.rtp_timestamp + samples) % 2**32
        reset = self.muted or self.published[0].identity != mapping.identity
        self.device.schedule(max(0, reference), until, float(rtp), float(mapping.rate), reset)
        self.published = key
        self.muted = False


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
    last_missing = 0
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
            mapping = clock.mapping(perf_counter_ns())
            if (mapping is not None) != locked:
                locked = mapping is not None
                print('PTP: shared clock acquired' if locked else 'PTP: shared clock lost', flush=True)
            now = perf_counter_ns()
            output.update(anchor, mapping, now)
            if now >= next_status and decoded:
                callbacks, signal, _, missing = output.device.stats()
                callback_delta = callbacks - last_callbacks
                signal_delta = signal - last_signal
                missing_delta = missing - last_missing
                print(f'Timed AirPlay: signal in {signal_delta}/{callback_delta} WASAPI blocks, '
                      f'{missing_delta} missing PCM frames, PTP {"locked" if locked else "unavailable"}', flush=True)
                last_callbacks, last_signal, last_missing = callbacks, signal, missing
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
                if not output.device.push(*pending):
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
