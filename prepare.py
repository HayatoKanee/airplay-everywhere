"""Prepare the pinned AirPlay receiver and Windows playback fixes locally."""

import argparse
import hashlib
from importlib.util import find_spec
from pathlib import Path, PurePosixPath
import subprocess
import sys
from urllib.request import urlopen
from zipfile import ZipFile


ROOT = Path(__file__).resolve().parent
RUNTIME = ROOT / '.runtime'
REFERENCE = 'Airplay2PC-0.1.1'
UPSTREAM_REVISION = '6c343d3679ddb561c61566985acaaf587d0a3bd3'
UPSTREAM = f'airplay2-receiver-{UPSTREAM_REVISION}'
PATCHES = ('windows-playback', 'timing-diagnostics', 'output-delay', 'network-discovery')


def unpack(url, digest, expected_dir, destination):
    archive = RUNTIME / f'{expected_dir}.zip'
    if not archive.is_file() or hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
        with urlopen(url, timeout=30) as response:
            data = response.read(10_000_001)
        if hashlib.sha256(data).hexdigest() != digest:
            raise ValueError(f'Checksum mismatch for {expected_dir}')
        archive.write_bytes(data)
    destination = destination.resolve()
    if not destination.is_relative_to(RUNTIME):
        raise ValueError('Receiver extraction path is outside the runtime directory')
    with ZipFile(archive) as source:
        for member in source.infolist():
            relative = PurePosixPath(member.filename).relative_to(expected_dir)
            target = (destination / relative).resolve()
            if not target.is_relative_to(destination):
                raise ValueError('Archive entry escapes the runtime directory')
            if not member.is_dir():
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(source.read(member))


def prepare_native():
    source = ROOT / 'native'
    digest = hashlib.sha256()
    for path in (source / 'Cargo.toml', source / 'Cargo.lock', source / 'pyproject.toml', *sorted((source / 'src').rglob('*.rs'))):
        digest.update(path.relative_to(source).as_posix().encode() + b'\0' + path.read_bytes())
    marker = Path(sys.prefix) / '.airplay-audio-build'
    if find_spec('airplay_audio') and marker.is_file() and marker.read_text() == digest.hexdigest():
        return
    subprocess.run([sys.executable, '-m', 'pip', '--isolated', '--disable-pip-version-check',
                    'install', '--no-deps', '--force-reinstall', str(source)], check=True)
    marker.write_text(digest.hexdigest(), encoding='ascii')


def prepare(*, native=False):
    RUNTIME.mkdir(exist_ok=True)
    reference = RUNTIME / REFERENCE
    if not (reference / 'packaging' / 'apply_patches.py').is_file():
        unpack('https://codeload.github.com/mrk1987/Airplay2PC/zip/refs/tags/v0.1.1',
               '77c6aa1559f2a5be3d537c2359c070280760a7be8ea48bb9c649e8abba0bdc26',
               REFERENCE, reference)

    lines = (reference / 'packaging' / 'requirements-windows.txt').read_text().splitlines()
    requirements = RUNTIME / 'requirements.txt'
    dependencies = [line for line in lines if not line.startswith('netifaces==')]
    dependencies.append('psutil==7.2.2')
    requirements.write_text('\n'.join(dependencies) + '\n', encoding='utf-8')
    # Let pip check the active interpreter, including after a venv is recreated.
    subprocess.run([sys.executable, '-m', 'pip', '--isolated', '--disable-pip-version-check',
                    'install', '--quiet', '-r', str(requirements)], check=True)
    if native:
        prepare_native()

    from integrate import patch_receiver

    inputs = '\n'.join((REFERENCE, UPSTREAM_REVISION, *PATCHES)).encode('ascii')
    revision = hashlib.sha256(inputs + b'\0' + (ROOT / 'integrate.py').read_bytes()).hexdigest()[:12]
    receiver = RUNTIME / f'receiver-{revision}'
    ready = receiver / '.prepared'
    if not ready.is_file():
        unpack(f'https://codeload.github.com/openairplay/airplay2-receiver/zip/{UPSTREAM_REVISION}',
               'b35d21ef303bcc7788cfcbb57e3df7fec12566d39601ed3471b94e73b4953a1c',
               UPSTREAM, receiver)
        subprocess.run([sys.executable, str(reference / 'packaging' / 'apply_patches.py'), str(receiver),
                        *(str(reference / 'patches' / f'{patch}.patch') for patch in PATCHES)], check=True)
        patch_receiver(receiver)
        ready.touch()

    (RUNTIME / 'active-receiver.txt').write_text(receiver.name + '\n', encoding='ascii')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--native', action='store_true', help='Build the Rust shared-clock audio output')
    prepare(native=parser.parse_args().native)
