#!/usr/bin/python3
"""Synthetic Chrome protocol peer. Uses only files in this test's temporary profile."""
import base64
import json
import pathlib
import struct
import sys
import time

root = pathlib.Path(__file__).parent
expected_origin = "chrome-extension://dpcehelioamjefefinbbbmmglebpobae/"
if len(sys.argv) < 2 or sys.argv[1] != expected_origin:
    sys.exit(2)
token = None
session = None
url = None
sequence = 0
sample_offset = 0

while True:
    header = sys.stdin.buffer.read(4)
    if not header:
        break
    if len(header) != 4:
        sys.exit(2)
    length = struct.unpack('<I', header)[0]
    if not 0 < length <= 768 * 1024:
        sys.exit(2)
    request = json.loads(sys.stdin.buffer.read(length))
    control = json.loads((root / 'control.json').read_text())
    kind = request.get('kind')
    reply = {'ok': False, 'status': 'binding-expired'}
    if kind == 'pair' and request.get('pairingCode') == 'ABCD1234':
        token = 'fixture-token-' + str(time.monotonic_ns())
        session = control['sessionId']
        url = request['url']
        reply = {'ok': True, 'status': 'paired', 'bindingToken': token, 'sessionId': session}
    elif control.get('paused'):
        token = None
        reply = {'ok': False, 'status': 'paused'}
    elif request.get('bindingToken') == token and token and request.get('sessionId') == session == control['sessionId'] and request.get('url') == url:
        reply = {'ok': True, 'status': 'recording'}
        if kind == 'audio-start':
            sequence = sample_offset = 0
            reply['status'] = 'audio-ready'
            if not control.get('legacyPackets'):
                reply['audioPacketSamples'] = 800
        elif kind == 'audio':
            pcm = base64.b64decode(request['pcmBase64'], validate=True)
            if len(pcm) not in (1600, 6400) or request['sequence'] != sequence or request['sampleOffset'] != sample_offset:
                reply = {'ok': False, 'status': 'invalid-pcm'}
            else:
                samples = struct.unpack('<' + 'h' * (len(pcm) // 2), pcm)
                with (root / (session + '.pcm')).open('ab') as stream:
                    stream.write(pcm)
                sequence += 1
                sample_offset += len(pcm) // 2
                request['fixturePcmSamples'] = len(pcm) // 2
                request['fixturePcmPeak'] = max(map(abs, samples), default=0)
                request['fixturePcmRms'] = round((sum(sample * sample for sample in samples) / max(1, len(samples))) ** 0.5, 2)
                reply['status'] = 'audio-accepted'
        elif kind in ('slide', 'pinned'):
            image = base64.b64decode(request['imageBase64'], validate=True)
            filename = session + '-' + str(time.monotonic_ns()) + '.jpg'
            (root / filename).write_bytes(image)
            request['fixtureFile'] = filename
            reply['status'] = 'saved'
        elif kind == 'stop':
            token = None
            reply['status'] = 'stopped'
    request.pop('imageBase64', None)
    request.pop('pcmBase64', None)
    request['fixtureReceivedMs'] = time.monotonic() * 1000
    request['fixtureAccepted'] = reply['ok']
    with (root / 'events.jsonl').open('a') as log:
        log.write(json.dumps(request) + '\n')
    response = json.dumps(reply).encode()
    sys.stdout.buffer.write(struct.pack('<I', len(response)) + response)
    sys.stdout.buffer.flush()
