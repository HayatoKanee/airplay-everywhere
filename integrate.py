"""Small integration edits against the pinned, separately downloaded receiver."""


def replace_once(text, original, replacement, *, through=None):
    if text.count(original) != 1:
        raise ValueError(f'Expected exactly one upstream occurrence of {original!r}')
    start = text.index(original)
    end = start + len(original)
    if through is not None:
        end = text.index(through, end) + len(through)
    return text[:start] + replacement + text[end:]


def patch_receiver(root):
    entry = root / 'ap2-receiver.py'
    source = entry.read_text(encoding='utf-8')
    source = replace_once(source, 'import netifaces as ni', 'import subprocess\nimport receiver as ni\nimport windows_sync')
    source = replace_once(source, '''server=f"{mac.replace(':', '')}@{receiver_name}._airplay.local."''',
                          '''server=f"airplay-{mac.replace(':', '')}.local."''')
    # An explicitly supplied name must win even if it matches the upstream default.
    source = replace_once(source, 'default="myap2"', 'default=None')
    source = replace_once(source, '    if DISABLE_VM:\n        volume = 0\n    else:\n        volume = get_volume()\n',
                          '''    global DISABLE_VM
    volume = 0
    if not DISABLE_VM:
        try:
            volume = get_volume()
        except (OSError, subprocess.CalledProcessError, IndexError) as error:
            SCR_LOG.warning("Host volume control unavailable: %s", error)
            DISABLE_VM = True
''')
    source = replace_once(source, '    zeroconf = Zeroconf(ip_version=IPVersion.V4Only)\n',
                          '''    if MDNS_OBJ:
        zeroconf = MDNS_OBJ[0]
    else:
        zeroconf = Zeroconf(interfaces=[IPV4], ip_version=IPVersion.V4Only)
''')
    source = replace_once(source, '    def dispatch(self):\n', '''    def finish(self):
        try:
            super().finish()
        finally:
            self.server.connections.pop(self.client_address, None)
            if windows_sync.end_session(self):
                update_status_flags(StatusFlags.getRecvSessActive(StatusFlags))

    def dispatch(self):
''')
    source = replace_once(source, '                if "streams" not in plist:\n', '''                if "streams" not in plist:
                    windows_sync.update_peers(self, plist)
                    event_port = windows_sync.open_event(
                        self, EventGeneric.spawn, name='events', shared_key=self.ecdh_shared_key, isDebug=DEBUG)
                    setup = dict(device_setup, eventPort=event_port)
                    self.logger.debug(self.pp.pformat(setup))
                    res = writePlistToString(setup)
''', through='                    res = writePlistToString(device_setup)\n')
    source = replace_once(source, '    global stream_setup_data\n', '')
    source = replace_once(source, '    stream_setup_data = {\n', '', through='    }\n\n')
    source = replace_once(source, '                    for stream in plist["streams"]:\n', '''                    stream_setup_data = {"streams": []}
                    stream_types = [stream["type"] for stream in plist["streams"]]
                    self.logger.info("SETUP stream types: %s", stream_types)
                    audio_configured = False
                    for stream in plist["streams"]:
                        stream_type = stream["type"]
                        if stream_type == 130:
                            # A PTP session can carry an optional remote-control
                            # setup alongside audio. Acknowledge it without
                            # allocating an audio worker or a second clock.
                            stream_setup_data["streams"].append({
                                "type": 130, "streamID": increase_stream_id(),
                            })
                            continue
                        if stream_type not in (Stream.REALTIME, Stream.BUFFERED):
                            continue
                        s = windows_sync.open_stream(
                            self, Stream, stream, addr=IPADDR,
''', through='                            IPADDR,\n')
    source = replace_once(source, '                        self.server.streams.append(s)\n', '')
    source = replace_once(source, '                        stream_setup_data["streams"].append(\n', '''                        audio_configured = True
                        stream_setup_data["streams"].append(s.getDescriptor())
''', through='                        )\n')
    source = replace_once(source, '                    self.logger.debug(self.pp.pformat(stream_setup_data))\n',
                          '''                    if not stream_setup_data["streams"]:
                        self.send_response(461, "Unsupported Transport")
                        self.send_header("CSeq", self.headers["CSeq"])
                        self.send_header("Content-Length", "0")
                        self.end_headers()
                        return
                    self.logger.debug(self.pp.pformat(stream_setup_data))
''')
    source = replace_once(source, '''                    update_status_flags(StatusFlags.getRecvSessActive(StatusFlags), on=True)
                return
''', '''                    if audio_configured:
                        update_status_flags(StatusFlags.getRecvSessActive(StatusFlags), on=True)
                return
''')
    source = replace_once(source, '                        if len(self.server.streams) > 0:\n', '''                        windows_sync.teardown_stream(self, stream_type, stream_id)
                self.logger.info(self.pp.pformat(plist))
                if plist == {}:
                    if windows_sync.enabled():
                        windows_sync.end_session(self)
                    elif len(self.server.streams) == 0 and self.server.event_proc is not None:
                        self.server.event_proc.terminate()
''', through='                    self.server.event_proc.terminate()\n')
    source = replace_once(source, '                        if plist["rate"] == 1:\n', '''                        if plist["rate"] in (0, 1):
                            for s in self.server.streams:
                                if not (s.isAudio() and s.isInitialized()):
                                    continue
                                if not windows_sync.send_buffered_anchor(self, s, plist):
                                    cmd = "pause" if not plist["rate"] else f"play-{plist['rtpTime']}"
                                    s.getAudioConnection().send(cmd)
''', through='                                    s.getAudioConnection().send("pause")\n')
    for method, end in (('do_SETPEERS', 'do_SETPEERSX'), ('do_SETPEERSX', 'do_FLUSH')):
        before, start, remainder = source.partition(f'    def {method}(self):')
        peer_handler, stop, after = remainder.partition(f'    def {end}(self):')
        if not start or not stop:
            raise ValueError(f'Cannot locate upstream {method}')
        peer_handler = replace_once(peer_handler, '            self.logger.info(self.pp.pformat(plist))',
                                    '            windows_sync.update_peers(self, plist)')
        source = before + start + peer_handler + stop + after
    entry.write_text(source, encoding='utf-8')

    utils_file = root / 'ap2' / 'utils.py'
    utils = utils_file.read_text(encoding='utf-8')
    utils = replace_once(utils, '        from pycaw.pycaw import AudioUtilities, ISimpleAudioVolume',
                         '        from comtypes import COMError\n'
                         '        from pycaw.pycaw import AudioUtilities, ISimpleAudioVolume')
    utils = replace_once(utils, '    for s in AudioUtilities.GetAllSessions():\n', '''    try:
        sessions = AudioUtilities.GetAllSessions()
    except COMError:
        # A Windows machine can start the receiver before an output device is attached.
        return None
    for s in sessions:
''')
    utils_file.write_text(utils, encoding='utf-8')

    audio_file = root / 'ap2' / 'connections' / 'audio.py'
    audio = audio_file.read_text(encoding='utf-8')
    audio = replace_once(audio, 'import pyaudio', 'import pyaudio\nimport windows_sync')
    audio = replace_once(audio, '        self.pa = pyaudio.PyAudio()\n', '''        timed = windows_sync.enabled() and self.streamtype in (96, 103)
        if not timed:
            self.pa = pyaudio.PyAudio()
            self.sink = self.pa.open(format=pyaudio.paInt16, channels=self.channel_count,
                                     rate=self.sample_rate, output=True, frames_per_buffer=4096)
''', through='            exit()\n')
    audio = replace_once(audio, '        audioDevicelatency = ', '''        if timed:
            self.windows_output = windows_sync.TimedOutput(self)
            return
        audioDevicelatency = ''')
    other_audio, buffered_class, buffered = audio.partition('class AudioBuffered(Audio):')
    if not buffered_class:
        raise ValueError('Cannot locate upstream buffered audio')
    other_audio = replace_once(other_audio,
                               '                    self.remoteClockMonotonic_ts, self.remoteClockId = rtsp.getClockAtSender()\n',
                               '                    self.remoteClockMonotonic_ts, self.remoteClockId = rtsp.getClockAtSender()\n'
                               '                    if windows_sync.enabled():\n'
                               '                        self.windows_realtime_anchor = windows_sync.realtime_anchor(\n'
                               '                            self.senderRtpTimestamp, self.playAtRtpTimestamp,\n'
                               '                            self.remoteClockMonotonic_ts, self.remoteClockId)\n')
    other_audio = replace_once(other_audio, '    def play(self, rtspconn, serverconn):\n        self.init_audio_sink()\n',
                               '    def play(self, rtspconn, serverconn):\n        self.init_audio_sink()\n'
                               '        if windows_sync.enabled():\n'
                               '            return windows_sync.play_timed(self, rtspconn, serverconn, RTP_REALTIME)\n')
    buffered = replace_once(buffered, '    def play(self, rtspconn, serverconn):\n',
                            '    def play(self, rtspconn, serverconn):\n'
                            '        if windows_sync.enabled():\n'
                            '            self.init_audio_sink()\n'
                            '            return windows_sync.play_timed(self, rtspconn, serverconn)\n')
    buffered = replace_once(buffered, '        self.init_audio_sink()\n\n        conn, addr = self.socket.accept()',
                            '        if not windows_sync.enabled():\n'
                            '            self.init_audio_sink()\n\n        conn, addr = self.socket.accept()')
    audio_file.write_text(other_audio + buffered_class + buffered, encoding='utf-8')
