"""Run the AirPlay audio receiver on an IPv4 LAN interface."""

import argparse
import os
from pathlib import Path
import runpy
import secrets
import socket
import sys

import psutil


AF_INET, AF_INET6, AF_LINK = socket.AF_INET, socket.AF_INET6, psutil.AF_LINK
MAX_NAME_BYTES = 63  # A DNS-SD service instance occupies one DNS label.


def default_name():
    hostname = socket.gethostname().split('.', 1)[0] or 'AirPlay'
    return hostname.encode('utf-8')[:MAX_NAME_BYTES].decode('utf-8', errors='ignore')


def interfaces():
    return list(psutil.net_if_addrs())


def ifaddresses(name):
    # The RTSP listener uses the selected LAN IPv4 address. Keep mDNS on the
    # same address family and pair this test receiver under its own identity.
    return {
        AF_INET: [{'addr': a.address} for a in psutil.net_if_addrs()[name] if a.family == AF_INET],
        AF_LINK: [{'addr': os.environ['AIRPLAY_WINDOWS_DEVICE_ID']}],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('interface')
    parser.add_argument('name', nargs='?', default=default_name(),
                        help='AirPlay display name (default: computer name)')
    parser.add_argument('--shared-clock', action='store_true')
    parser.add_argument('--realtime-correction-ms', type=int, default=250)
    args = parser.parse_args()
    if not 1 <= len(args.name.encode('utf-8')) <= MAX_NAME_BYTES:
        parser.error(f'AirPlay display names must be between 1 and {MAX_NAME_BYTES} UTF-8 bytes.')
    adapters = psutil.net_if_addrs()
    address = next((a for a in adapters.get(args.interface, ()) if a.family == AF_INET), None)
    if address is None or not address.netmask:
        parser.error(f'{args.interface!r} must have an IPv4 address')

    runtime = Path(__file__).resolve().parent / '.runtime'
    receiver_dir = (runtime / (runtime / 'active-receiver.txt').read_text().strip()).resolve()
    entry = receiver_dir / 'ap2-receiver.py'
    if receiver_dir.parent != runtime or not entry.is_file():
        raise RuntimeError('Receiver is not prepared. Run prepare.py in the project virtual environment.')
    sys.path[:0] = [str(receiver_dir), str(runtime / 'Airplay2PC-0.1.1')]
    session_dir = runtime / 'session'
    (session_dir / 'pairings').mkdir(parents=True, exist_ok=True)
    device_id = session_dir / 'device-id.txt'
    if not device_id.is_file():
        device_id.write_text((b'\x02' + secrets.token_bytes(5)).hex(':'), encoding='ascii')
    os.environ['AIRPLAY_WINDOWS_DEVICE_ID'] = device_id.read_text(encoding='ascii').strip()
    os.environ['AIRPLAY_WINDOWS_LAN'] = f'{address.address}/{address.netmask}'
    os.chdir(session_dir)
    os.environ['AIRPLAY_WINDOWS_SHARED_CLOCK'] = '1' if args.shared_clock else '0'
    os.environ['AIRPLAY_WINDOWS_REALTIME_MS'] = str(args.realtime_correction_ms)
    sys.argv = [str(entry), '-m', args.name, '-n', args.interface, '-ftor', '61']
    runpy.run_path(str(entry), run_name='__main__')


if __name__ == '__main__':
    main()
