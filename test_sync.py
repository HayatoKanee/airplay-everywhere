import array
from contextlib import chdir
import importlib.util
import os
from pathlib import Path
import struct
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, call, patch

sys.path.insert(0, str(Path(__file__).resolve().parent / '.runtime' / 'Airplay2PC-0.1.1'))

from windows_sync import (
    GroupClock, PcmBuffer, PlayoutCursor, RTP_CYCLE, end_session, open_stream, play_timed, realtime_anchor,
)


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
    def test_clock_bind_failure_releases_the_audio_device(self):
        audio = Mock()
        with patch.dict(os.environ, {'AIRPLAY_WINDOWS_LAN': '192.0.2.1/24'}):
            with patch('windows_sync.GroupClock', side_effect=OSError('port in use')):
                play_timed(audio, None, None)
        audio.windows_output.stream.close.assert_called_once_with()
        audio.pa.terminate.assert_called_once_with()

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

    def test_44k_source_can_fill_48k_output_across_rtp_wrap(self):
        pcm = PcmBuffer(channels=1, capacity=20)
        pcm.append(0xffffffff, array.array('h', (0, 100, 200, 300)).tobytes())
        rendered = array.array('h')
        rendered.frombytes(pcm.render(0xffffffff, 0, 44100 / 48000, 4))
        self.assertEqual(rendered.tolist(), [0, 92, 184, 276])
        self.assertEqual(pcm.take(0, 3).tolist(), [100, 200, 300])

    def test_realtime_anchor_retains_the_sender_latency(self):
        anchor = realtime_anchor(0xfffffff0, 0x20, 10_000_000_000, b'PTPclock')
        self.assertEqual(anchor.latency_samples, 48)
        self.assertIsNone(realtime_anchor(0, 0, 0, None))

    def test_dac_timestamp_jitter_cannot_jump_the_playout_cursor(self):
        cursor = PlayoutCursor(44100, 48000)
        start = RTP_CYCLE - 100
        position, step = cursor.block(start, 1, 480)
        self.assertEqual(position, start)
        for block in range(1, 100):
            expected = (position + 480 * step) % RTP_CYCLE
            jitter = 220 if block % 2 else -220
            position, step = cursor.block(start + block * 441 + jitter, 1, 480)
            self.assertAlmostEqual(position, expected)
            self.assertLess(abs(step - 44100 / 48000), 0.002)


if __name__ == '__main__':
    unittest.main()
