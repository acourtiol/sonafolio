import { captionSpeaker, transcriptParagraphs } from "./live-transcript.js";
import { captureTransportError, createCaptureTransport, mediaReplyStatus, NativeChannel, nativeErrorCode, nativeStatus } from "./native-channel.js";
import test from "node:test";
import assert from "node:assert/strict";
import { providerFor, normalizedCrop, difference, jpegPayload, MAX_IMAGE_BYTES, captureOptions, audioPacketSamples, AudioInputActivity, pendingAudioPacketLimit } from "./capture-utils.js";
import fs from "node:fs";
import { createHash } from "node:crypto";
import { Pcm16Chunker } from "./pcm-encoder.js";
import { setTimeout as delay } from "node:timers/promises";

test("only HTTPS Meet meeting codes and exact Teams origins are accepted", () => {
  assert.equal(providerFor("https://meet.google.com/A-bC-def/"), "Google Meet");
  assert.equal(providerFor("https://meet.google.com/a1-bc-def"), null);
  assert.equal(providerFor("https://meet.google.com/abc-defg-hij"), "Google Meet");
  assert.equal(providerFor("https://teams.microsoft.com/v2/"), "Teams web");
  assert.equal(providerFor("https://teams.live.com/meet/123"), "Teams web");
  for (const address of ["http://meet.google.com/abc-defg-hij", "https://meet.google.com/about", "https://meet.google.com.evil.test/abc-defg-hij", "https://teams.microsoft.com.evil.test", "https://user@teams.microsoft.com/", "https://teams.microsoft.com:8443/", "file:///slide.jpg", "garbage"]) {
    assert.equal(providerFor(address), null, address);
  }
});

test("crop clamps to video bounds and rejects empty or tiny selections", () => {
  assert.deepEqual(normalizedCrop({ x: 900, y: 450 }, { x: 100, y: 50 }, 1000, 500), { x: 0.1, y: 0.1, width: 0.8, height: 0.8 });
  assert.deepEqual(normalizedCrop({ x: -40, y: -50 }, { x: 1200, y: 700 }, 1000, 500), { x: 0, y: 0, width: 1, height: 1 });
  assert.equal(normalizedCrop({ x: 20, y: 20 }, { x: 30, y: 30 }, 1000, 500), null);
});

test("change metric distinguishes stable frames and changed content", () => {
  assert.equal(difference(null, [1, 2]), 1);
  assert.equal(difference([0, 30], [0, 30]), 0);
  assert.equal(difference([0, 0], [255, 255]), 1);
});

test("only size-bounded JPEG payloads leave capture page", () => {
  assert.equal(jpegPayload("data:image/jpeg;base64,/9j/2Q=="), "/9j/2Q==");
  assert.throws(() => jpegPayload("data:image/png;base64,abc"));
  assert.throws(() => jpegPayload("data:image/jpeg;base64," + "a".repeat(Math.ceil((MAX_IMAGE_BYTES + 10) / 3) * 4)));
});

test("manifest limits capture permission to explicit active-tab grants", () => {
  const manifest = JSON.parse(fs.readFileSync(new URL("manifest.json", import.meta.url)));
  assert.equal(manifest.manifest_version, 3);
  assert.deepEqual(manifest.permissions.sort(), ["activeTab", "nativeMessaging", "offscreen", "scripting", "sidePanel", "storage", "tabCapture"]);
  assert.equal(manifest.host_permissions, undefined);
  assert.equal(manifest.content_scripts, undefined);
  const hash = createHash("sha256").update(Buffer.from(manifest.key, "base64")).digest("hex").slice(0, 32);
  const id = [...hash].map(character => String.fromCharCode(97 + parseInt(character, 16))).join("");
  assert.equal(id, "dpcehelioamjefefinbbbmmglebpobae");
});

test("48 kHz stereo is ordered mono PCM16 in exact 200ms packets", () => {
  const packets = [];
  const encoder = new Pcm16Chunker(48000, packet => packets.push(packet));
  encoder.process([new Float32Array(19200).fill(0.75), new Float32Array(19200).fill(-0.25)], 1, 48000);
  assert.equal(packets.length, 2);
  assert.deepEqual(packets.map(packet => [packet.sequence, packet.sampleOffset]), [[0, 0], [1, 3200]]);
  assert.equal(packets[0].pcm.byteLength, 6400);
  assert.equal(new DataView(packets[0].pcm).getInt16(0, true), 8192);
  assert.equal(packets[0].endTime, 1.2);
  assert.equal(packets[1].endTime, 1.4);
});

test("fractional 44.1kHz conversion spans worklet blocks without losing samples", () => {
  const packets = [];
  const encoder = new Pcm16Chunker(44100, packet => packets.push(packet));
  for (let offset = 0; offset < 17640; offset += 128) {
    const block = new Float32Array(Math.min(128, 17640 - offset)).fill(-1);
    encoder.process([block], offset / 44100, 44100);
  }
  assert.equal(packets.length, 2);
  assert.equal(packets[1].sampleOffset, 3200);
  assert.equal(new DataView(packets[1].pcm).getInt16(6398, true), -32768);
});

test("audio-only is explicit and slides remain the default", () => {
  assert.deepEqual(captureOptions(), { audio: false, slides: true });
  assert.deepEqual(captureOptions("slides-audio"), { audio: true, slides: true });
  assert.deepEqual(captureOptions("audio-only"), { audio: true, slides: false });
  assert.throws(() => captureOptions("unknown"));
  assert.equal(audioPacketSamples({ audioPacketSamples: 800 }), 800);
  assert.equal(audioPacketSamples({}), 3200);
  assert.equal(audioPacketSamples({ audioPacketSamples: 1 }), 3200);
});
test("negotiated 50ms packets bound unflushed tail below 50ms without post-stop flush", () => {
  const packets = [];
  const encoder = new Pcm16Chunker(48000, packet => packets.push(packet), 800);
  encoder.process([new Float32Array(47999).fill(.25)], 0, 48000);
  assert.equal(packets.length, 19);
  assert.equal(packets[0].pcm.byteLength, 1600);
  assert.equal(packets.at(-1).sampleOffset, 18 * 800);
  assert.equal(packets.at(-1).endTime, .95);
  assert.equal(encoder.count, 799); // 49.9375ms retained; never pad or flush after revocation.
  assert.throws(() => new Pcm16Chunker(48000, () => {}, 400));
});

test("audio activity distinguishes silence, real input and stalled transport without retaining PCM", () => {
  const activity = new AudioInputActivity(0);
  assert.match(activity.describe(0), /Waiting for this tab’s audio/);
  const silent = new ArrayBuffer(1600);
  activity.observe(silent, 50);
  assert.match(activity.describe(50), /Pauses between speakers are normal/);
  for (let now = 100; now <= 10000; now += 50) activity.observe(silent, now);
  assert.match(activity.describe(10000), /No sound from this tab yet/);
  assert.match(activity.describe(10000), /stop capture and reconnect the tab/);
  const sound = new ArrayBuffer(1600); new DataView(sound).setInt16(0, 1000, true);
  activity.observe(sound, 10100);
  assert.match(activity.describe(10100), /Receiving this tab/);
  for (let now = 10150; now <= 20200; now += 50) activity.observe(silent, now);
  assert.match(activity.describe(20200), /This tab is quiet/);
  assert.match(activity.describe(23000), /Waiting for audio from this tab/);
  assert.deepEqual(Object.keys(activity).sort(), ["lastPacketAt", "lastSoundAt", "startedAt"]);
});

test("native host authorization failures have actionable English and French copy", () => {
  const forbidden = "Access to the specified native messaging host is forbidden.";
  assert.equal(nativeErrorCode(forbidden), "host-forbidden");
  assert.match(nativeStatus[nativeErrorCode(forbidden)][0], /Update the desktop app.*Repair Chrome connection/);
  assert.match(nativeStatus[nativeErrorCode(forbidden)][1], /Mettez à jour.*Réparer la connexion Chrome/);
  assert.equal(nativeErrorCode("Specified native messaging host not found."), "host-missing");
  assert.equal(nativeErrorCode("unknown runtime failure"), "bridge-disconnected");
});

function fakeNativeChannel(t, disconnected) {
  const chrome = globalThis.chrome;
  const sent = [];
  let reply, disconnect;
  globalThis.chrome = {
    runtime: {
      connectNative: () => ({
        onMessage: { addListener: listener => { reply = listener; } },
        onDisconnect: { addListener: listener => { disconnect = listener; } },
        postMessage: message => sent.push(message),
        disconnect() {},
      }),
    },
  };
  const channel = new NativeChannel(disconnected);
  t.after(() => {
    channel.close();
    globalThis.chrome = chrome;
  });
  return {
    channel,
    sent,
    acknowledge: () => reply({ ok: true }),
    disconnect: () => disconnect?.(),
  };
}

test("short PCM packets can absorb brief native delays without reordering", async t => {
  assert.equal(pendingAudioPacketLimit(800), 8);
  assert.equal(pendingAudioPacketLimit(3200), 4);
  assert.ok(pendingAudioPacketLimit(800) * 50 < 1000);
  assert.ok(pendingAudioPacketLimit(3200) * 200 < 1000);
  const { channel, sent, acknowledge } = fakeNativeChannel(t);
  const first = channel.send({ kind: "audio", sequence: 0, sampleOffset: 0, captureAgeMs: 5 });
  const second = channel.send({ kind: "audio", sequence: 1, sampleOffset: 800, captureAgeMs: 5 });
  await delay(120);
  assert.equal(sent.length, 1);
  acknowledge();
  assert.deepEqual(sent.map(message => [message.sequence, message.sampleOffset]), [[0, 0], [1, 800]]);
  assert.ok(sent[1].captureAgeMs >= 115, JSON.stringify(sent[1]));
  acknowledge();
  await Promise.all([first, second]);
});

test("an expired queued PCM packet ends the binding without skipping its sequence", async t => {
  const reasons = [];
  const { channel, sent, acknowledge } = fakeNativeChannel(t, reason => reasons.push(reason));
  const first = channel.send({ kind: "audio", sequence: 0, sampleOffset: 0, captureAgeMs: 5 });
  const stale = assert.rejects(channel.send({ kind: "audio", sequence: 1, sampleOffset: 800, captureAgeMs: 990 }), /stale-capture/);
  const next = assert.rejects(channel.send({ kind: "audio", sequence: 2, sampleOffset: 1600, captureAgeMs: 5 }), /stale-capture/);
  await delay(30);
  acknowledge();
  await Promise.all([first, stale, next]);
  assert.deepEqual(sent.map(message => message.sequence), [0]);
  assert.deepEqual(reasons, ["stale-capture"]);
});

test("legacy capture queue cleanup drops waiting PCM but retains control messages", async t => {
  const { sent, acknowledge } = fakeNativeChannel(t);
  const transport = createCaptureTransport(false, () => {});
  const start = transport.send({ kind: "audio-start" });
  const dropped = assert.rejects(transport.send({ kind: "audio", sequence: 0 }), /Audio capture stopped/);
  const stop = transport.send({ kind: "stop" });
  transport.discardAudio();
  await dropped;
  acknowledge();
  await delay(10);
  assert.deepEqual(sent.map(message => message.kind), ["audio-start", "stop"]);
  acknowledge();
  await Promise.all([start, stop]);
});

test("queued speaker messages report their full age through the shared channel", async t => {
  const { channel, sent, acknowledge } = fakeNativeChannel(t);
  const start = channel.send({ kind: "audio-start" });
  const speaker = channel.send({ kind: "speaker", captureAgeMs: 10 });
  await delay(60);
  acknowledge();
  await delay(10);
  assert.ok(sent[1].captureAgeMs >= 60);
  acknowledge();
  await Promise.all([start, speaker]);
});

test("legacy capture transport uses the shared stale-packet and disconnect handling", async t => {
  const reasons = [];
  const chrome = globalThis.chrome;
  let reply;
  globalThis.chrome = {
    runtime: {
      connectNative: () => ({
        onMessage: { addListener: listener => { reply = listener; } },
        onDisconnect: { addListener() {} },
        postMessage() {},
        disconnect() {},
      }),
    },
  };
  t.after(() => {
    globalThis.chrome = chrome;
  });
  const transport = createCaptureTransport(true, reason => reasons.push(reason));
  await delay(0);
  const start = transport.send({ kind: "audio-start" });
  const stale = assert.rejects(transport.send({ kind: "audio", sequence: 1, captureAgeMs: 990 }), /arrivé trop tard/);
  await delay(30);
  reply({ ok: true });
  await start;
  await stale;
  assert.deepEqual(reasons, ["stale-capture"]);
});

test("legacy capture transport preserves host-disconnect errors", async t => {
  const reasons = [];
  const chrome = globalThis.chrome;
  let disconnect;
  globalThis.chrome = {
    runtime: {
      connectNative: () => ({
        onMessage: { addListener() {} },
        onDisconnect: { addListener: listener => { disconnect = listener; } },
        postMessage() {},
        disconnect() {},
      }),
    },
  };
  t.after(() => {
    globalThis.chrome = chrome;
  });
  const transport = createCaptureTransport(true, reason => reasons.push(reason));
  const pending = assert.rejects(transport.send({ kind: "audio-start" }), /Dans les paramètres de Sonafolio/);
  globalThis.chrome.runtime.lastError = { message: "Specified native messaging host not found" };
  disconnect();
  delete globalThis.chrome.runtime.lastError;
  await pending;
  assert.deepEqual(reasons, ["host-missing"]);
});

test("native disconnect rejects the current and queued requests", async t => {
  const reasons = [];
  const { channel, disconnect } = fakeNativeChannel(t, reason => reasons.push(reason));
  const current = assert.rejects(channel.send({ kind: "audio-start" }), /host-missing/);
  const queued = assert.rejects(channel.send({ kind: "stop" }), /host-missing/);
  globalThis.chrome.runtime.lastError = { message: "Specified native messaging host not found" };
  disconnect();
  delete globalThis.chrome.runtime.lastError;
  await Promise.all([current, queued]);
  assert.deepEqual(reasons, ["host-missing"]);
});

test("native channel reconnects on the next send after disconnect", async t => {
  const chrome = globalThis.chrome;
  const ports = [];
  globalThis.chrome = {
    runtime: {
      connectNative: () => {
        const port = {
          onMessage: { addListener: listener => { port.reply = listener; } },
          onDisconnect: { addListener: listener => { port.disconnectListener = listener; } },
          postMessage() {},
          disconnect() {},
        };
        ports.push(port);
        return port;
      },
    },
  };
  const channel = new NativeChannel();
  t.after(() => {
    channel.close();
    globalThis.chrome = chrome;
  });
  const first = assert.rejects(channel.send({ kind: "status" }), /host-missing/);
  globalThis.chrome.runtime.lastError = { message: "Specified native messaging host not found" };
  ports[0].disconnectListener();
  delete globalThis.chrome.runtime.lastError;
  await first;
  const second = channel.send({ kind: "status" });
  assert.equal(ports.length, 2);
  ports[1].reply({ ok: true });
  assert.deepEqual(await second, { ok: true });
});

test("native media diagnostics describe the IPC stage and handle older hosts", () => {
  assert.equal(mediaReplyStatus({ status: "app-unavailable" }), "capture-disconnected");
  assert.equal(mediaReplyStatus({ status: "no-recording" }), "no-recording");
  for (const stage of ["connect", "send", "reply"]) {
    const status = mediaReplyStatus({ status: "app-unavailable", bridgeFailure: stage });
    assert.equal(status, "bridge-" + stage + "-failed");
    assert.match(nativeStatus[status][0], /reconnect this tab/);
    assert.match(nativeStatus[status][1], /reconnectez cet onglet/);
  }
});

test("capture transport errors are localized and punctuated", () => {
  assert.equal(captureTransportError(new Error("bridge-timeout"), true).message,
    "La liaison avec le navigateur a expiré.");
  assert.equal(captureTransportError(new Error("bridge-busy"), true).message,
    "La liaison avec le navigateur est occupée.");
  assert.equal(captureTransportError(new Error("capture-ended"), true).message,
    "La capture audio est arrêtée.");
});

test("live transcript joins short pauses and keeps timestamps for late captions", () => {
  const caption = (mic, atMs, endMs, text) => ({ mic, atMs, endMs, text });
  const result = transcriptParagraphs([
    caption(true, 1700, 2000, " ça va marcher."),
    caption(false, 2300, 2400, "Oui."),
    caption(true, 0, 900, "Bonjour, je pense que "),
    caption(true, 950, 1000, " "),
    caption(false, 4001, 4200, "Autre sujet."),
  ]);
  assert.deepEqual(result.map(row => row.text), ["Bonjour, je pense que ça va marcher.", "Oui.", "Autre sujet."]);
  assert.deepEqual(result[0].starts, [0, 1700]);
  const long = "é".repeat(280);
  assert.equal(transcriptParagraphs([caption(true, 0, 900, long), caption(true, 1000, 2000, "suite")]).length, 2);
});

test("late speaker spans label captions and separate speakers in the same meeting track", () => {
  const spans = [
    { startMs: 1000, endMs: 2200, speaker: 1 },
    { startMs: 2200, endMs: 3200, speaker: "Camille" },
  ];
  const rows = [
    { mic: false, atMs: 1200, endMs: 2050, text: "Bonjour." },
    { mic: false, atMs: 2200, endMs: 3200, text: "Salut." },
  ].map(row => ({ ...row, speaker: captionSpeaker(spans, row.atMs, row.endMs) }));
  assert.deepEqual(transcriptParagraphs(rows).map(row => row.speaker), [1, "Camille"]);
  assert.equal(captionSpeaker(spans, 1800, 2600), undefined);
});

test("one caption can span multiple voice windows without guessing ties", () => {
  const spans = [
    { startMs: 0, endMs: 3000, speaker: 1 },
    { startMs: 3000, endMs: 5000, speaker: "1" },
    { startMs: 5000, endMs: 8000, speaker: 1 },
  ];
  assert.equal(captionSpeaker(spans, 0, 10000), 1);
  assert.equal(captionSpeaker(spans, 0, 11000), undefined);
  assert.equal(captionSpeaker(spans, 2000, 6000), undefined);
  assert.equal(captionSpeaker(spans, 3000, 5000), "1");
});
