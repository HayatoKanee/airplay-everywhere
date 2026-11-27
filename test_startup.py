"""Start the prepared receiver on loopback and read its advertised name over RTSP."""

from http.client import parse_headers
import os
from pathlib import Path
import plistlib
import shutil
import socket
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import monotonic, sleep
import unittest
from unittest.mock import patch

import psutil
from receiver import default_name


class StartupTests(unittest.TestCase):
    def test_long_hostname_ends_on_a_complete_utf8_character(self):
        with patch('receiver.socket.gethostname', return_value='é' * 32 + '.local'):
            self.assertEqual(default_name(), 'é' * 31)

    def test_receiver_reports_default_and_explicit_names(self):
        project = Path(__file__).resolve().parent
        runtime = project / '.runtime'
        checkout = runtime / (runtime / 'active-receiver.txt').read_text().strip()
        interface = next(name for name, addresses in psutil.net_if_addrs().items()
                         if any(a.family == socket.AF_INET and a.address == '127.0.0.1' for a in addresses))
        with socket.socket() as probe:
            try:
                probe.bind(('127.0.0.1', 7000))
            except OSError as error:
                self.skipTest(f'Loopback RTSP port is in use: {error}')
        with TemporaryDirectory() as work:
            root = Path(work)
            # The launcher stores its identity and pairings next to its entry point.
            stub = root / '.runtime' / checkout.name
            stub.mkdir(parents=True)
            (stub.parent / 'active-receiver.txt').write_text(checkout.name)
            shutil.copy2(project / 'receiver.py', root)
            shutil.copy2(checkout / 'ap2-receiver.py', stub)
            imports = os.pathsep.join(map(str, (project, checkout, runtime / 'Airplay2PC-0.1.1')))
            for names in ([], ['myap2'], ['Music Room 音乐室'], ['乐' * 21]):
                expected = names[0] if names else default_name()
                with self.subTest(name=expected), (root / 'output.log').open('w+b') as log:
                    process = subprocess.Popen([sys.executable, str(root / 'receiver.py'), interface, *names,
                                                '--shared-clock'], cwd=root, env={**os.environ, 'PYTHONPATH': imports},
                                               stdout=log, stderr=subprocess.STDOUT)
                    try:
                        deadline = monotonic() + 15
                        while process.poll() is None and monotonic() < deadline:
                            try:
                                client = socket.create_connection(('127.0.0.1', 7000), timeout=1)
                            except OSError:
                                sleep(0.05)
                                continue
                            with client, client.makefile('rb') as reply:
                                client.settimeout(3)
                                client.sendall(b'GET /info RTSP/1.0\r\nCSeq: 1\r\n\r\n')
                                self.assertIn(b'200 OK', reply.readline())
                                length = int(parse_headers(reply)['Content-Length'])
                                self.assertEqual(plistlib.loads(reply.read(length))['name'], expected)
                            break
                        else:
                            log.seek(0)
                            self.fail(log.read().decode(errors='replace')[-4000:])
                    finally:
                        if process.poll() is None:
                            # The Windows venv launcher starts a separate Python process.
                            children = psutil.Process(process.pid).children(recursive=True)
                            for child in children:
                                child.terminate()
                            process.terminate()
                            psutil.wait_procs(children, timeout=5)
                        process.wait(timeout=10)
