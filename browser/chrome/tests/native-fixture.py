#!/usr/bin/python3
"""Synthetic Chrome protocol peer. Uses only files in this test's temporary profile."""
import base64
import json
import pathlib
import struct
import sys
import time

root = pathlib.Path(sys.executable if getattr(sys, "frozen", False) else __file__).parent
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
    if request.get('companion') == 1:
        file = root / 'companion.json'
        state = json.loads(file.read_text()) if file.exists() else {'phase': 'ready', 'revision': 0, 'notes': '', 'trusted': False}
        phase = state['phase']
        reply = {'companion': 1, 'ok': True, 'status': phase}
        if kind == 'trust':
            state['trusted'] = True
        elif not state['trusted'] or control.get('requireTrust'):
            reply = {'companion': 1, 'ok': False, 'status': 'trust-required'}
        elif kind == 'hello':
            if phase != 'ready' and state.get('document') == request['document']:
                reply.update(status='connected', ticket='fixture-control-ticket')
            else:
                reply.update(status='ready', prep='Fixture agenda', active=control.get('active', False))
        elif kind == 'start':
            state.update(phase='recording', document=request['document'])
            reply.update(status='starting', ticket='fixture-control-ticket')
        elif request.get('ticket') != 'fixture-control-ticket' or state.get('document') != request['document']:
            reply.update(ok=False, status='session-needed')
        elif kind == 'bind':
            reply.update(status='bind', approval='fixture-approval')
        elif kind == 'detach':
            state['phase'] = 'ready'
            reply['status'] = 'detached'
        elif kind == 'snapshot' and phase != 'saved':
            reply.update(micMuted=state.get('micMuted', False), micPending=False,
                         notes=state['notes'], elapsed=12_000, revision=state['revision'],
                         rows=([{'atMs': 1000, 'endMs': 1500, 'mic': False, 'text': 'Synthetic speech'}]
                               if request['cursor'] == [0, 0] else []), cursor=[0, 1],
                         prep='Fixture agenda', recap=[{'text': 'Synthetic recap', 'at_ms': 1000}], through=1500,
                         answer=[], answered=False, captionStatus='captions-live',
                         audioState=['listening', 'quiet'])
        elif kind == 'notes':
            if control.get('rejectNotes') or state['revision'] != request['revision'] or state['notes'] != request['before']:
                reply.update(ok=False, status='notes-conflict')
            else:
                state['notes'] = request['after']
                state['revision'] += 1
                reply['revision'] = state['revision']
        elif kind == 'stop':
            if control.get('rejectStop'):
                reply.update(ok=False, status='bridge-busy')
            else:
                state['phase'] = 'saved'
        elif kind == 'microphone':
            state['micMuted'] = request['muted']
        elif kind == 'pause':
            state['phase'] = 'paused'
        elif kind == 'resume':
            state['phase'] = 'recording'
        if reply['ok'] and control.get('durableNotes') and kind in {'notes', 'snapshot'}:
            reply.update(
                noteSession=state['document'],
                persistedRevision=state['revision'] if control.get('persistNotes') else 0,
            )
        file.write_text(json.dumps(state))
    elif kind == 'pair-approved' and request.get('bindingToken') == 'fixture-approval':
        if control.get('rejectPair'):
            reply = {'ok': False, 'status': 'approval-expired'}
        else:
            token = 'fixture-token-' + str(time.monotonic_ns())
            session = control['sessionId']
            url = request['url']
            reply = {'ok': True, 'status': 'paired', 'bindingToken': token, 'sessionId': session}
    elif kind == 'pair' and request.get('pairingCode') == 'ABCD1234':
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
            fault = control.get('fault') or {}
            if request['sequence'] == fault.get('sequence') and fault.get('delayMs'):
                time.sleep(fault['delayMs'] / 1000)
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
    request['fixtureStatus'] = reply.get('status')
    with (root / 'events.jsonl').open('a') as log:
        log.write(json.dumps(request) + '\n')
    response = json.dumps(reply).encode()
    sys.stdout.buffer.write(struct.pack('<I', len(response)) + response)
    sys.stdout.buffer.flush()
