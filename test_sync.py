from contextlib import chdir
from fractions import Fraction
import importlib.util
import os
from pathlib import Path
import struct
import sys
from time import monotonic, sleep
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, call, patch

sys.path.insert(0, str(Path(__file__).resolve().parent / '.runtime' / 'Airplay2PC-0.1.1'))

from windows_sync import (
    GroupClock, WasapiOutput, end_session, open_stream, play_timed, realtime_anchor,
)
from timing.timeline import ClockIdentity, ClockMapping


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
        service, _ = receiver.register_mdns(*args)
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
        audio.windows_output.device.push.side_effect = [False, True, True]
        control.poll.side_effect = [True, False, False, False]
        control.recv.return_value = ('anchor', SimpleNamespace(master_id=1, rate=1))
        reader.poll.return_value = False
        with patch.dict(os.environ, {'AIRPLAY_WINDOWS_LAN': '192.0.2.1/24'}), patch('windows_sync.GroupClock'):
            play_timed(audio, control, reader)
        self.assertEqual(audio.process.call_count, 2)
        self.assertEqual(audio.windows_output.device.push.call_args_list, [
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
        with patch.dict(os.environ, {'AIRPLAY_WINDOWS_DEVICE_ID': '02:00:00:00:00:01'}):
            with patch('windows_sync.socket.socket'):
                clock = GroupClock('192.0.2.1/24')
        clock.set_peers(['192.0.2.2', '198.51.100.2'])
        self.assertEqual(clock.peers, {'192.0.2.2'})
        clock.select_master(master)

        def sync(identity, sequence, network_ns):
            seconds, fraction = divmod(network_ns, 1_000_000_000)
            header = struct.pack('!BBHBBHqI10sHBB', 0, 2, 44, 0, 0, 0, 0, 0, identity, sequence, 0, 0)
            return header + seconds.to_bytes(6, 'big') + fraction.to_bytes(4, 'big')

        observed = 0
        with patch.object(clock, 'request_delay'):
            for sequence in range(24):
                observed = 10_000_000_000 + sequence * 125_000_000
                clock.receive(sync(b'badclock\0\x01', sequence, observed + 900_000_000), '192.0.2.2', observed)
                late = 13_000_000 if sequence % 4 == 1 else 0
                clock.receive(sync(source, sequence, observed + 500_000_000 - 2_000_000 - late), '192.0.2.2', observed)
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
            output = WasapiOutput(SimpleNamespace(sample_rate=44_100, channel_count=2))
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


@unittest.skipUnless(os.environ.get('AIRPLAY_TEST_DEVICE') == '1', 'requires a real default audio output')
class DeviceTests(unittest.TestCase):
    def test_real_device_renders_scheduled_silence(self):
        from airplay_audio import Output

        device = Output(44_100, 2)
        try:
            source_frames = 44_100 // 2
            self.assertTrue(device.push(0, bytes((source_frames + 1) * 4)))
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
