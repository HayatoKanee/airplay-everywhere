from contextlib import chdir
from fractions import Fraction
import importlib.util
import os
from pathlib import Path
import struct
import sys
from time import monotonic, perf_counter_ns, sleep
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, call, patch

sys.path.insert(0, str(Path(__file__).resolve().parent / '.runtime' / 'Airplay2PC-0.1.1'))

from windows_sync import GroupClock, TimedOutput, end_session, open_stream, play_timed, realtime_anchor, sample_delta
from timing.anchors import BufferedAnchor
from timing.timeline import NS, ClockIdentity, ClockMapping


def group_clock_with_mock_sockets():
    with patch.dict(os.environ, {'AIRPLAY_WINDOWS_DEVICE_ID': '02:00:00:00:00:01'}), patch('windows_sync.socket.socket'):
        return GroupClock('192.0.2.1/24')


def sync_packet(identity, sequence, network_ns):
    seconds, fraction = divmod(network_ns, NS)
    header = struct.pack('!BBHBBHqI10sHBB', 0, 2, 44, 0, 0, 0, 0, 0, identity, sequence, 0, 0)
    return header + seconds.to_bytes(6, 'big') + fraction.to_bytes(4, 'big')


class TimingPeer:
    def __init__(self, address, name, epoch):
        self.address, self.name, self.epoch = address, name, epoch
        self.master = int.from_bytes(name, 'big')

    def sync(self, clock, sequence, now, base):
        packet = sync_packet(self.name + b'\0\x01', sequence, self.epoch + now - base - 2_000_000)
        clock.receive(packet, self.address, now)

    def anchor(self, rtp, *, elapsed=0, buffered=False):
        network_ns = self.epoch + elapsed
        if buffered:
            sec, ns = divmod(network_ns, NS)
            return BufferedAnchor(self.master, rtp, sec, (ns << 64) // NS, Fraction(1))
        return realtime_anchor(rtp, (rtp + 77_175) & 0xffffffff, network_ns, self.name)


PHONE = TimingPeer('192.0.2.2', b'PTPphone', 1_730_000_000 * NS)
SPEAKER = TimingPeer('192.0.2.3', b'PTPspkr2', 900 * NS)


class DiscoveryTests(unittest.TestCase):
    def test_status_updates_reuse_the_selected_interface(self):
        runtime = Path(__file__).resolve().parent / '.runtime'
        checkout = runtime / (runtime / 'active-receiver.txt').read_text().strip()
        spec = importlib.util.spec_from_file_location('prepared_receiver', checkout / 'ap2-receiver.py')
        receiver = importlib.util.module_from_spec(spec)
        # Upstream creates its log files on import.
        with chdir(runtime), patch.object(sys, 'path', [str(checkout), *sys.path]):
            spec.loader.exec_module(receiver)
        receiver.IPV4 = '192.0.2.1'
        receiver.SCR_LOG = Mock()
        receiver.mdns_props = {}
        receiver.Zeroconf = Mock()
        args = ('02:00:00:00:00:01', 'Study', [bytes((192, 0, 2, 1))])
        receiver.MDNS_OBJ = receiver.register_mdns(*args)
        service, info = receiver.register_mdns(*args)
        self.assertEqual(info.server, 'airplay-020000000001.local.')
        receiver.Zeroconf.assert_called_once_with(interfaces=[receiver.IPV4], ip_version=receiver.IPVersion.V4Only)
        service.register_service.assert_called_once()
        service.update_service.assert_called_once()


class SharedClockTests(unittest.TestCase):
    def test_decoder_retries_a_full_queue_before_reading_another_packet(self):
        audio, control, reader = Mock(), Mock(), Mock()
        packets = [SimpleNamespace(timestamp=100), SimpleNamespace(timestamp=200)]
        audio.socket.fileno.side_effect = [1, 1, -1]
        audio.rtp_buffer.size.side_effect = lambda: len(packets)
        audio.rtp_buffer.pop.side_effect = lambda: packets.pop(0)
        audio.process.side_effect = [b'first', b'second']
        audio.windows_output.push.side_effect = [False, True, True]
        control.poll.side_effect = [True, False, False, False]
        control.recv.return_value = ('anchor', SimpleNamespace(master_id=1, rate=1))
        reader.poll.return_value = False
        with patch.dict(os.environ, {'AIRPLAY_WINDOWS_LAN': '192.0.2.1/24'}), patch('windows_sync.GroupClock'):
            play_timed(audio, control, reader)
        self.assertEqual(audio.process.call_count, 2)
        self.assertEqual(audio.windows_output.push.call_args_list, [
            call(100, b'first'), call(100, b'first'), call(200, b'second'),
        ])
        audio.windows_output.device.close.assert_called_once_with()

    def test_clock_bind_failure_releases_the_audio_device(self):
        audio = Mock()
        with patch.dict(os.environ, {'AIRPLAY_WINDOWS_LAN': '192.0.2.1/24'}):
            with patch('windows_sync.GroupClock', side_effect=OSError('port in use')):
                play_timed(audio, None, None)
        audio.windows_output.device.close.assert_called_once_with()

    def test_replacement_releases_the_old_stream_before_spawning_and_owns_its_cleanup(self):
        server = SimpleNamespace(streams=[])
        first = SimpleNamespace(server=server)
        second = SimpleNamespace(server=server)
        spec = {'type': 96}
        lifecycle = Mock()
        older = SimpleNamespace(teardown=lifecycle.stop_older)
        newer = SimpleNamespace(teardown=lifecycle.stop_newer)
        lifecycle.create.side_effect = (older, newer)
        with patch.dict(os.environ, {'AIRPLAY_WINDOWS_SHARED_CLOCK': '1'}), patch('windows_sync.attach_peers'):
            open_stream(first, lifecycle.create, spec)
            open_stream(second, lifecycle.create, spec)
            self.assertFalse(end_session(first))
            self.assertEqual(server.streams, [newer])
            self.assertTrue(end_session(second))
            self.assertEqual(server.streams, [])
            self.assertFalse(end_session(second))
        self.assertEqual(lifecycle.mock_calls, [
            call.create(spec), call.stop_older(), call.create(spec), call.stop_newer(),
        ])

    def test_follows_only_the_clock_named_by_the_audio_anchor(self):
        source = b'PTPclock' + b'\0\x01'
        master = int.from_bytes(source[:8], 'big')
        clock = group_clock_with_mock_sockets()
        clock.set_peers(['192.0.2.2', '198.51.100.2'])
        self.assertEqual(clock.peers, {'192.0.2.2'})
        clock.select_master(master)

        observed = 0
        with patch.object(clock, 'request_delay'):
            for sequence in range(24):
                observed = 10_000_000_000 + sequence * 125_000_000
                clock.receive(sync_packet(b'badclock\0\x01', sequence, observed + 900_000_000), '192.0.2.2', observed)
                late = 13_000_000 if sequence % 4 == 1 else 0
                clock.receive(sync_packet(source, sequence, observed + 500_000_000 - 2_000_000 - late), '192.0.2.2', observed)
                if sequence >= 5:
                    self.assertIsNotNone(clock.mapping(observed), 'One late packet must not reset the clock')
        mapping = clock.mapping(observed)
        self.assertEqual(mapping.identity.master_id, master)
        self.assertEqual(mapping.master_ns - mapping.local_ns, 500_000_000)
        self.assertIsNone(clock.mapping(observed + 3_000_000_000))

    def test_realtime_anchor_retains_the_sender_latency(self):
        anchor = realtime_anchor(0xfffffff0, 0x20, 10_000_000_000, b'PTPclock')
        self.assertEqual(anchor.latency_samples, 48)
        self.assertIsNone(realtime_anchor(0, 0, 0, None))

    def test_native_schedule_converts_ptp_to_the_dac_clock_and_mutes_on_expiry(self):
        master_id = int.from_bytes(b'PTPclock', 'big')
        local = 12_000_000_000
        master = 1_748_123_456_123_456_789
        at_device = 7_000_000_000
        identity = ClockIdentity(master_id, 0, 0)
        mapping = ClockMapping(identity, local, master, Fraction(1), local + 3_000_000_000, 100)
        anchor = realtime_anchor(30_000, 40_000, master - 1_000_000, b'PTPclock')
        with patch('airplay_audio.Output') as factory, patch.dict(os.environ, {'AIRPLAY_WINDOWS_REALTIME_MS': '250'}):
            native = factory.return_value
            native.device_rate = 48_000
            native.clock_ns.return_value = at_device
            output = TimedOutput(SimpleNamespace(sample_rate=44_100, channel_count=2))
            with patch('windows_sync.perf_counter_ns', side_effect=[local - 200, local + 200]):
                output.update(anchor, mapping, local)
                output.update(anchor, mapping, local + 1000)
            reference, until, rtp, rate, reset = native.schedule.call_args.args
            self.assertEqual((reference, until, rate, reset), (at_device, at_device + 1_000_000_200, 1.0, True))
            self.assertAlmostEqual(rtp, 30_000 - 11_025 + 44.1)
            native.schedule.assert_called_once()
            with patch('windows_sync.perf_counter_ns', side_effect=[local*2, local*2 + 2_000_000]):
                output.update(anchor, mapping, local*2)
            native.mute.assert_called_once_with(True)
            output.update(None, None, local*2)
            self.assertEqual(native.mute.call_args_list, [call(True), call(False)])
            output.flush()
            native.flush.assert_called_once_with()


class HandoffTests(unittest.TestCase):
    base = 10 * NS
    origin = (1 << 32) - 44_100

    def setUp(self):
        self.now = self.base
        self.clock = group_clock_with_mock_sockets()
        self.clock.set_peers([PHONE.address, SPEAKER.address])
        self.clock.select_master(PHONE.master)
        self.probe = self.enterContext(patch.object(self.clock, 'request_delay'))
        self.enterContext(patch('windows_sync.perf_counter_ns', lambda: self.now))
        self.enterContext(patch.dict(os.environ, {'AIRPLAY_WINDOWS_REALTIME_MS': '0'}))
        self.device = self.enterContext(patch('airplay_audio.Output')).return_value
        self.device.device_rate = 48_000
        self.device.clock_ns.side_effect = lambda: self.now
        self.output = TimedOutput(SimpleNamespace(sample_rate=44_100, channel_count=2))

    def update(self, anchor):
        self.clock.select_master(anchor.master_id)
        mapping = self.clock.mapping(self.now)
        self.output.update(anchor, mapping, self.now, changing_peers=self.clock.changing_peers(self.now))
        return mapping

    def start_audio(self, *, warm=False, buffered=False):
        for seq in range(8):
            self.now = self.base + seq * NS // 8
            PHONE.sync(self.clock, seq, self.now, self.base)
            if warm:
                SPEAKER.sync(self.clock, seq, self.now, self.base)
        self.assertTrue(self.output.push(self.origin, bytes(44_100 * 3 * 4)))
        self.assertIsNotNone(self.update(PHONE.anchor(self.origin, buffered=buffered)))
        self.assertTrue(self.device.schedule.call_args.args[-1])
        self.device.schedule.reset_mock()

    def test_warm_peer_is_passive_and_ready_at_the_first_new_anchor(self):
        self.start_audio(warm=True)
        self.assertTrue(all(c.args[0][0] == PHONE.address for c in self.probe.call_args_list))
        origin = (self.origin + 8) & 0xffffffff
        self.assertEqual(self.update(SPEAKER.anchor(origin)).identity.master_id, SPEAKER.master)
        self.assertFalse(self.device.schedule.call_args.args[-1])
        self.device.mute.assert_not_called()
        self.clock.set_peers([PHONE.address])
        self.assertIsNone(self.clock.mapping(self.now))
        self.clock.set_peers([PHONE.address, SPEAKER.address])
        self.assertIsNone(self.clock.mapping(self.now))

    def test_announce_on_the_same_port_discards_the_previous_fit_and_unpaired_sync(self):
        self.start_audio()
        port = PHONE.name + b'\0\x01'
        first = bytearray(sync_packet(port, 40, 0))
        first[6] = 2
        self.clock.receive(first, PHONE.address, self.now)

        announce = bytearray(64)
        announce[:4] = bytes((11, 2, 0, 64))
        announce[20:30] = port
        announce[53:61] = SPEAKER.name
        self.clock.receive(announce, PHONE.address, self.now)
        self.assertIsNone(self.clock.mapping(self.now))
        self.clock.select_master(SPEAKER.master)
        follow = bytearray(sync_packet(port, 40, SPEAKER.epoch))
        follow[0] = 8
        self.clock.receive(follow, PHONE.address, self.now)
        for seq in range(6):
            self.now += NS // 8
            packet = sync_packet(port, seq, SPEAKER.epoch + self.now - self.base - 2_000_000)
            self.clock.receive(packet, PHONE.address, self.now)
            self.assertEqual(self.clock.mapping(self.now) is not None, seq == 5)
        self.assertEqual(self.clock.mapping(self.now).identity.master_id, SPEAKER.master)

    def test_cold_clock_keeps_the_old_timeline_until_sixth_sync_across_rtp_wrap(self):
        self.start_audio()
        transition = self.now
        anchor = SPEAKER.anchor(self.origin)
        for seq in range(6):
            self.now = transition + seq * NS // 8
            SPEAKER.sync(self.clock, seq, self.now, self.base)
            mapping = self.update(anchor)
            self.assertEqual(mapping is not None, seq == 5)
            self.assertEqual(self.output.schedule.mapping.identity.master_id, SPEAKER.master if seq == 5 else PHONE.master)
            expected = self.origin + Fraction((self.now - self.base) * 44_100, NS)
            self.assertEqual(sample_delta(self.output.schedule.position(self.now, 44_100), expected), 0)
            self.assertGreater(self.output.valid_until, self.now)
            self.assertFalse(any(c.args[-1] for c in self.device.schedule.call_args_list))
        self.device.mute.assert_not_called()
        self.assertEqual(self.now - transition, 625_000_000)

    def test_peer_replacement_before_the_buffered_anchor_keeps_playing(self):
        self.start_audio(buffered=True)
        self.clock.set_peers([SPEAKER.address])
        self.assertIsNone(self.update(PHONE.anchor(self.origin, buffered=True)))
        self.now += NS // 4
        rtp = (self.origin + 11_025) & 0xffffffff
        self.assertIsNone(self.update(SPEAKER.anchor(rtp, elapsed=NS // 4, buffered=True)))
        self.device.mute.assert_not_called()
        self.assertFalse(self.output.muted)
        self.assertFalse(any(c.args[-1] for c in self.device.schedule.call_args_list))

    def test_refreshing_anchors_cannot_extend_the_three_second_handoff(self):
        self.start_audio()
        transition = self.now
        for seq in range(25):
            elapsed = seq * NS // 8
            self.now = transition + elapsed
            if seq == 16:
                self.output.push((self.origin + 3 * 44_100) & 0xffffffff, bytes(2 * 44_100 * 4))
            rtp = (self.origin + round(elapsed * 44_100 / NS)) & 0xffffffff
            self.assertIsNone(self.update(SPEAKER.anchor(rtp, elapsed=elapsed)))
            self.assertEqual(self.output.muted, seq == 24)
        self.device.mute.assert_called_once_with(False)

    def test_partial_clock_measurements_cannot_interrupt_continuous_audio(self):
        self.start_audio()
        anchor = SPEAKER.anchor(self.origin, elapsed=NS)
        for seq in range(6):
            self.now += NS // 8
            SPEAKER.sync(self.clock, seq, self.now, self.base)
            self.assertEqual(self.update(anchor) is not None, seq == 5)
            self.assertFalse(self.output.muted)
        self.assertTrue(self.device.schedule.call_args.args[-1])

    def test_confirmed_seek_reanchors_to_the_new_play_position(self):
        self.start_audio(warm=True)
        self.update(SPEAKER.anchor((self.origin + 22_050) & 0xffffffff))
        self.assertTrue(self.device.schedule.call_args.args[-1])

    def test_a_gap_in_future_pcm_keeps_the_current_audio_available(self):
        self.start_audio()
        self.output.push(99_999, bytes(352 * 4))
        self.update(SPEAKER.anchor(self.origin))
        self.device.mute.assert_not_called()
        self.now = self.base + 3 * NS
        self.update(SPEAKER.anchor(self.origin))
        self.device.mute.assert_called_once_with(False)

    def test_pause_and_flush_end_a_handoff_immediately(self):
        self.start_audio(buffered=True)
        anchor = SPEAKER.anchor(self.origin, buffered=True)
        self.update(anchor)
        self.assertFalse(self.output.muted)
        self.update(BufferedAnchor(anchor.master_id, anchor.rtp_timestamp, anchor.seconds, 0, Fraction(0)))
        self.assertTrue(self.output.muted)
        self.output.flush()
        self.update(anchor)
        self.assertIsNone(self.output.schedule)
        self.assertFalse(self.output.pcm_runs)


@unittest.skipUnless(os.environ.get('AIRPLAY_TEST_DEVICE') == '1', 'requires a real default audio output')
class DeviceTests(unittest.TestCase):
    def test_real_device_outputs_every_frame_during_cold_and_warm_handoffs(self):
        clock = group_clock_with_mock_sockets()
        clock.set_peers([PHONE.address])
        clock.select_master(PHONE.master)
        output = TimedOutput(SimpleNamespace(sample_rate=44_100, channel_count=2))
        try:
            # Silence exercises the real DAC without making an audible test tone.
            # Two independent counters distinguish clock muting from PCM underrun.
            origin = (1 << 32) - 22_050
            self.assertTrue(output.push(origin, bytes(44_100 * 3 * 4)))
            base = perf_counter_ns()
            for seq in range(8):
                PHONE.sync(clock, seq, base - 2_500_000_000 - (7 - seq) * NS // 8, base)
            anchors = [p.anchor(origin, buffered=True) for p in (PHONE, SPEAKER)]
            output.update(anchors[0], clock.mapping(base), base)
            sleep(0.2)
            _, _, start_frames, start_missing = output.device.stats()
            start_unscheduled = output.device.unscheduled_frames
            self.assertGreater(start_frames, 0)

            clock.set_peers([PHONE.address, SPEAKER.address])
            sequence = 0
            # The phone's previous fix expires 0.5 s after base. The new
            # speaker starts PTP late, and its RTCP anchor arrives separately.
            next_sync = base + NS
            deadline = base + 2 * NS
            while (now := perf_counter_ns()) < deadline:
                if now >= next_sync:
                    SPEAKER.sync(clock, sequence, now, base)
                    next_sync += NS // 8
                    sequence += 1
                anchor = anchors[int(now >= base + 1_250_000_000)]
                clock.select_master(anchor.master_id)
                output.update(anchor, clock.mapping(now), now, changing_peers=clock.changing_peers(now))
                sleep(0.005)
            self.assertEqual(output.schedule.mapping.identity.master_id, SPEAKER.master)
            self.assertGreaterEqual(sequence, 6)

            now = perf_counter_ns()
            for seq in range(8):
                PHONE.sync(clock, seq + 8, now - (7 - seq) * NS // 8, base)
            clock.select_master(PHONE.master)
            output.update(anchors[0], clock.mapping(now), now)
            self.assertEqual(output.schedule.mapping.identity.master_id, PHONE.master)
            sleep(0.15)
            _, _, end_frames, end_missing = output.device.stats()
            missing = end_missing - start_missing
            unscheduled = output.device.unscheduled_frames - start_unscheduled
            rendered = end_frames - start_frames
            self.assertGreater(rendered, output.device.device_rate)
            self.assertEqual((missing, unscheduled), (0, 0))
            print(f'Device handoffs: {rendered} rendered, {missing} missing, {unscheduled} unscheduled output frames')
        finally:
            output.device.close()
            clock.close()

    def test_real_device_renders_scheduled_silence(self):
        from airplay_audio import Output

        device = Output(44_100, 2)
        try:
            source_frames = 44_100 // 2
            # Allow one device period for callback jitter at the end of the
            # finite clip. The headless renderer tests cover exact boundaries.
            self.assertTrue(device.push(0, bytes((source_frames + 441) * 4)))
            start = device.clock_ns() + 150_000_000
            end = start + 500_000_000
            device.schedule(start, end, 0.0, 1.0, True)
            deadline = monotonic() + 3
            while device.clock_ns() <= end + 100_000_000 and monotonic() < deadline:
                sleep(0.01)
            callbacks, signal, rendered, missing = device.stats()
            self.assertGreater(callbacks, 5)
            self.assertGreater(rendered, 0.40 * device.device_rate)
            self.assertEqual((signal, missing), (0, 0))
            print(f'Native device: {device.device_rate} Hz, {callbacks} callbacks, {rendered} rendered, {missing} missing')
        finally:
            device.close()
        device.close()
        with self.assertRaises(RuntimeError):
            device.push(0, b'')


if __name__ == '__main__':
    unittest.main()
