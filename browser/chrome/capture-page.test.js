// Hardware-free integration of the actual capture page. Audio/Chrome objects are fakes:
// no browser, AudioContext, OS device or playback process is created.
import test, { afterEach } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { captureTransportError, createCaptureTransport } from './native-channel.js';
import * as utils from './capture-utils.js';

const originalChrome = globalThis.chrome;
afterEach(() => {
  globalThis.chrome = originalChrome;
});

async function page(mode, capability = 800, meetingLabels = [], denyMedia = false, language = 'en', approval = false, storage = undefined, selectMode = undefined, fault = undefined) {
  const elements = {};
  let draws = 0, constraints, tick, node, receiver, nativeDisconnect, disconnects = 0, posted = [];
  const ids = [...fs.readFileSync(new URL('capture.html', import.meta.url), 'utf8').matchAll(/id="([^"]+)"/g)].map(m => m[1]);
  for (const id of ids) elements[id] = { id, value: id === 'capture-mode' ? mode : id === 'audio-output' ? 'default' : id === 'code' && approval ? '' : 'ABCD1234',
    hidden: true, checked: false, disabled: true, listeners: {},
    addEventListener(event, handler) { this.listeners[event] = handler; },
    getContext() { return { drawImage() { draws++; }, clearRect() {} }; } };
  const track = { kind: 'audio', stopped: false, addEventListener() {}, stop() { this.stopped = true; } };
  class Stream { constructor(tracks = [track]) { this.tracks = tracks; } getTracks() { return this.tracks; } getAudioTracks() { return this.tracks; } }
  class SilentAudio { async setSinkId() {} async play() {} pause() {} }
  class SilentContext {
    currentTime = 1; state = 'running'; audioWorklet = { async addModule() {} };
    createMediaStreamSource() { return { connect(destination) { return destination; } }; }
    createGain() { return { gain: { value: 0 }, connect() {} }; }
    async resume() {} async close() { this.state = 'closed'; }
  }
  const port = {
    onMessage: { addListener(callback) { receiver = callback; } },
    onDisconnect: { addListener(callback) { nativeDisconnect = callback; } },
    disconnect() { disconnects++; },
    postMessage(request) {
      posted.push(request);
      if (fault === "status-timeout" && request.kind === "status") return;
      queueMicrotask(() => receiver(request.kind === 'pair-request' ? { ok: true, status: 'approval-needed', bindingToken: 'request-token' } : ['pair', 'pair-approved'].includes(request.kind) ? { ok: true, bindingToken: 'token', sessionId: 'session' }
        : { ok: true, status: 'recording', ...(request.kind === 'audio-start' ? { audioPacketSamples: capability } : {}) }));
    }
  };
  const env = {
    ...utils, captureTransportError, createCaptureTransport, URL, location: { href: 'chrome-extension://test/capture.html?tab=7' },
    document: { querySelectorAll: () => Object.values(elements), createElement: tag => {
      if (tag === 'video') return { async play() {} };
      if (tag === 'canvas') return { getContext() { throw new Error('Canvas unavailable'); } };
      return {};
    } },
    chrome: { runtime: { connectNative: () => port, getURL: p => p },
      tabs: { async get() { return { url: 'https://meet.google.com/abc-defg-hij' }; }, async getCurrent() { return { id: 8 }; },
        onRemoved: { addListener() {} }, onUpdated: { addListener() {} } },
      tabCapture: { async getMediaStreamId() { return 'stream'; } },
      scripting: { async executeScript({ func, args }) {
        const element = ({ label, hidden }) => ({
          getAttribute: name => name === 'aria-label' ? label : null,
          getBoundingClientRect: () => ({ top: 0, left: 0, width: 20, height: 20, bottom: 20, right: 20 }),
          closest: () => hidden ? {} : null
        });
        const leaveButton = element({ label: 'Leave call' });
        const target = {
          getElementById: () => ({ remove() {} }),
          querySelectorAll: selector => selector === 'button[aria-label]'
            ? [leaveButton] : [leaveButton, ...meetingLabels.map(element)]
        };
        const style = () => ({ visibility: 'visible', opacity: '1' });
        const result = new Function('document', 'getComputedStyle', 'innerWidth', 'innerHeight', 'args',
          `return (${func})(...args);`)(target, style, 100, 100, args);
        return [{ result }];
      } } },
    navigator: { language, mediaDevices: { addEventListener() {}, async getUserMedia(value) {
      constraints = value;
      if (fault === "stop-during-media") await elements.stop.listeners.click();
      if (denyMedia) throw new Error('Tab capture permission was denied');
      return new Stream();
    } } },
    Audio: SilentAudio, MediaStream: Stream, AudioContext: SilentContext,
    AudioWorkletNode: class { constructor(_context, _name, options) { this.port = {}; this.options = options; node = this; } connect(destination) { return destination; } },
    setInterval(callback) { tick = callback; return 1; }, clearInterval() {},
    setTimeout(callback, ms) { return ms === 750 || (fault === "status-timeout" && posted.at(-1)?.kind === "audio-start" && ms === 5000) ? queueMicrotask(callback) : setTimeout(callback, ms); }, clearTimeout,
    window: { localStorage: storage, addEventListener() {} }, btoa: value => Buffer.from(value, 'binary').toString('base64')
  };
  const source = fs.readFileSync(new URL('capture.js', import.meta.url), 'utf8').replace(/^import .*;\r?\n/gm, '');
  globalThis.chrome = env.chrome;
  new Function(...Object.keys(env), source)(...Object.values(env));
  if (selectMode) elements['capture-mode'].value = selectMode;
  await elements['capture-mode'].listeners.change();
  await elements['pair-form'].listeners.submit({ preventDefault() {} });
  return {
    elements, constraints, posted, node, tick, track,
    disconnects: () => disconnects,
    draws: () => draws,
    disconnectNative() {
      globalThis.chrome.runtime.lastError = { message: 'Native host has exited' };
      nativeDisconnect();
      delete globalThis.chrome.runtime.lastError;
    },
  };
}

test('remembers only a successfully connected allowed capture mode', async () => {
  const values = new Map();
  const storage = { getItem: key => values.get(key), setItem: (key, value) => values.set(key, value) };
  const key = 'sonafolio.lastConnectedCaptureMode';
  const first = await page('audio-only', 800, [], false, 'en', true, storage);
  assert.equal(first.constraints.video, false);
  assert.equal(values.get(key), 'audio-only');
  const returning = await page('slides', 800, [], false, 'en', true, storage);
  assert.equal(returning.elements['capture-mode'].value, 'audio-only');
  assert.equal(returning.constraints.video, false);
  await page('slides', 800, [], true, 'en', true, storage, 'slides-audio');
  assert.equal(values.get(key), 'audio-only');
  values.set(key, 'untrusted');
  const fallback = await page('audio-only', 800, [], false, 'en', true, storage);
  assert.equal(fallback.elements['capture-mode'].value, 'audio-only');
  assert.equal(values.get(key), 'audio-only');
  assert.deepEqual([...values.keys()], [key]);
});

test('blocked storage does not prevent capture and headset disclosure is localized', async () => {
  const storage = { getItem() { throw new Error('blocked'); }, setItem() { throw new Error('blocked'); } };
  const p = await page('audio-only', 800, [], false, 'fr', true, storage);
  assert.match(p.elements.status.textContent, /Seul le son de l’onglet est capturé/);
  const html = fs.readFileSync(new URL('capture.html', import.meta.url), 'utf8');
  assert.match(html, /<details id="audio-options" hidden>/);
  assert.match(html, /data-fr="Options du casque">Headset options/);
});

test('desktop approval requests the selected mode and completes without a code', async () => {
  const p = await page('audio-only', 800, [], false, 'en', true);
  const begin = p.posted.find(m => m.kind === 'pair-request');
  const poll = p.posted.find(m => m.kind === 'pair-approved');
  assert.equal(begin.hint, 'audio-only');
  assert.equal(begin.url, 'https://meet.google.com/abc-defg-hij');
  assert.equal(poll.bindingToken, 'request-token');
  assert.equal(p.posted.some(m => m.kind === 'pair'), false);
  assert.equal(p.constraints.video, false);
  assert.match(p.elements.status.textContent, /This tab is recording audio only/);
});

test('French capture status and actions render in a single language', async () => {
  const view = await page('audio-only', 800, [], false, 'fr-CA');
  assert.match(view.elements.status.textContent, /Seul le son de l’onglet est capturé/);
  assert.equal(view.elements.start.textContent, 'Démarrer l’audio de l’onglet');
  assert.doesNotMatch(view.elements.status.textContent, /This tab is recording audio only|Sonafolio records your microphone/);
});

test('audio-only executes no video/preview/crop/image path and rejects deterministic packets after Stop', async () => {
  const p = await page('audio-only');
  assert.equal(p.constraints.video, false);
  assert.equal(p.constraints.audio.mandatory.chromeMediaSource, 'tab');
  assert.equal(p.elements['preview-area'].hidden, true);
  assert.equal(p.node.options.processorOptions.packetSamples, 800);
  assert.match(p.elements.status.textContent, /This tab is recording audio only/);
  const bytes = new Uint8Array(1600).fill(32);
  await p.node.port.onmessage({ data: { pcm: bytes.buffer, sequence: 0, sampleOffset: 0, endTime: 1 } });
  assert.equal(p.posted.filter(m => m.kind === 'audio').length, 1);
  assert.match(p.elements['audio-activity'].textContent, /Receiving this tab/);
  assert.equal(Buffer.from(p.posted.find(m => m.kind === 'audio').pcmBase64, 'base64').length, 1600);
  await p.tick();
  assert.equal(p.draws(), 0);
  assert.equal(p.posted.filter(m => ['slide', 'pinned'].includes(m.kind)).length, 0);
  await p.elements.stop.listeners.click();
  assert.equal(p.track.stopped, true);
  assert.match(p.elements['audio-activity'].textContent, /Tab audio stopped/);
  await p.node.port.onmessage({ data: { pcm: bytes.buffer, sequence: 1, sampleOffset: 800, endTime: 1 } });
  assert.equal(p.posted.filter(m => m.kind === 'audio').length, 1);
});

test('a fresh companion can pair and deliver PCM after the prior companion stopped', async () => {
  const first = await page('audio-only');
  const bytes = new Uint8Array(1600).fill(32);
  await first.node.port.onmessage({ data: { pcm: bytes.buffer, sequence: 0, sampleOffset: 0, endTime: 1 } });
  assert.equal(first.posted.filter(m => m.kind === 'audio').length, 1);
  await first.elements.stop.listeners.click();

  const reconnected = await page('audio-only');
  assert.notEqual(reconnected.track, first.track);
  assert.equal(reconnected.posted.filter(m => m.kind === 'audio-start').length, 1);
  await reconnected.node.port.onmessage({ data: { pcm: bytes.buffer, sequence: 0, sampleOffset: 0, endTime: 1 } });
  assert.equal(reconnected.posted.filter(m => m.kind === 'audio').length, 1);
  assert.equal(Buffer.from(reconnected.posted.find(m => m.kind === 'audio').pcmBase64, 'base64').length, 1600);
  await reconnected.elements.stop.listeners.click();
});

test('audio-only with an older app keeps the previous 200ms packet protocol', async () => {
  const p = await page('audio-only', null);
  assert.equal(p.node.options.processorOptions.packetSamples, 3200);
  await p.elements.stop.listeners.click();
});

test('a failed tab media permission never requests a desktop audio-source switch', async () => {
  const p = await page('audio-only', 800, [], true);
  assert.equal(p.posted.some(request => request.kind === 'pair'), true);
  assert.equal(p.posted.some(request => request.kind === 'audio-start'), false);
  assert.match(p.elements.status.textContent, /Tab capture permission was denied/);
});

test("a local port timeout rejects the pending request and stops tab capture", async () => {
  const p = await page("audio-only", 800, [], false, "en", false, undefined, undefined, "status-timeout");
  await p.tick();
  assert.equal(p.disconnects(), 1);
  assert.equal(p.track.stopped, true);
});

test("native disconnect says the microphone recording continues", async () => {
  const p = await page("audio-only");
  p.disconnectNative();
  await new Promise(resolve => setTimeout(resolve, 10));
  assert.match(p.elements.status.textContent, /Microphone recording continues/);
});

test("French native disconnect reassurance stays in French", async () => {
  const p = await page("audio-only", 800, [], false, "fr");
  p.disconnectNative();
  await new Promise(resolve => setTimeout(resolve, 10));
  assert.match(p.elements.status.textContent, /Le microphone continue d’enregistrer/);
});

test("Stop during media acquisition releases the late track before switching desktop audio", async () => {
  const p = await page("audio-only", 800, [], false, "en", true, undefined, undefined, "stop-during-media");
  assert.equal(p.track.stopped, true);
  assert.equal(p.posted.some(request => request.kind === "audio-start"), false);
  assert.equal(p.tick, undefined);
});

test('speaker cues require an explicit choice and a single visible speaking name', async () => {
  const speaking = [
    { label: 'Marie parle.' },
    { label: 'Speaking: Marie' },
    { label: 'Hidden Person is speaking', hidden: true }
  ];
  const p = await page('audio-only', 800, speaking);
  assert.equal(p.elements['speaker-option'].hidden, false);
  await p.tick();
  assert.equal(p.posted.some(request => request.kind === 'speaker'), false);

  p.elements['speaker-cues'].checked = true;
  await p.tick();
  const cues = () => p.posted.filter(request => request.kind === 'speaker').map(request => request.name);
  assert.deepEqual(cues(), ['Marie']);
  speaking.push({ label: 'Another Person is speaking' });
  await p.tick();
  assert.deepEqual(cues(), ['Marie']);
  assert.equal(p.posted.filter(request => request.kind === 'speaker-clear').length, 1);
  speaking.pop();
  await p.tick();
  p.elements['speaker-cues'].checked = false;
  await p.elements['speaker-cues'].listeners.change();
  await Promise.resolve();
  assert.equal(p.posted.filter(request => request.kind === 'speaker-clear').length, 2);
  await p.elements.stop.listeners.click();
  assert.equal(p.elements['speaker-cues'].checked, false);
});

test('failed slide pin reports stopped tab audio in both languages', async () => {
  for (const [language, stopped] of [['en', /Tab capture stopped/], ['fr', /capture de l’onglet s’est arrêtée/]]) {
    const { elements, track } = await page('slides-audio', 800, [], false, language);
    assert.equal(track.stopped, false);
    elements.preview.listeners.keydown({ key: 'ArrowRight', preventDefault() {} });
    elements.confirm.listeners.click();
    assert.equal(elements.pin.disabled, false);
    await elements.pin.listeners.click();
    assert.equal(track.stopped, true);
    assert.match(elements.status.textContent, stopped);
  }
});
