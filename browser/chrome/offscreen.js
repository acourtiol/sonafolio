import { audioPacketSamples, AudioInputActivity, difference, jpegPayload, pendingAudioPacketLimit } from "./capture-utils.js";

const port = chrome.runtime.connect({ name: "capture-media" });
let active;

function send(state, kind, payload = {}) {
  if (active === state) port.postMessage({ kind, generation: state.generation, ...payload });
}

function stop(state) {
  if (active !== state) return;
  active = undefined;
  clearInterval(state.timer);
  state.stream?.getTracks().forEach(track => track.stop());
  state.video?.pause();
  if (state.video) state.video.srcObject = null;
  if (state.context?.state !== "closed") void state.context?.close().catch(() => {});
}

function end(state, status) {
  send(state, "ended", { status });
  stop(state);
}

async function acquire(message) {
  if (active) stop(active);
  const state = active = {
    generation: message.generation, pending: 0, slidePending: false,
    output: message.output, allowDefault: message.allowDefault
  };
  try {
    const mandatory = { chromeMediaSource: "tab", chromeMediaSourceId: message.streamId };
    const stream = await navigator.mediaDevices.getUserMedia({
      audio: message.options.audio ? { mandatory } : false,
      video: message.options.slides ? { mandatory: { ...mandatory, maxWidth: 1920, maxHeight: 1080, maxFrameRate: 3 } } : false
    });
    if (active !== state) {
      stream.getTracks().forEach(track => track.stop());
      return;
    }
    state.stream = stream;
    for (const track of stream.getTracks()) track.addEventListener("ended", () => end(state, "capture-ended"));
    if (message.options.audio) {
      const audio = stream.getAudioTracks()[0];
      if (!audio) throw new Error("capture-unavailable");
      const context = state.context = new AudioContext();
      if (state.output !== "default") {
        if (typeof context.setSinkId !== "function") throw new Error("output-unavailable");
        await context.setSinkId(state.output);
      }
      const source = state.source = context.createMediaStreamSource(new MediaStream([audio]));
      source.connect(context.destination);
      await context.audioWorklet.addModule(chrome.runtime.getURL("pcm-worklet.js"));
      await context.resume();
      if (context.state !== "running") throw new Error("output-unavailable");
    }
    if (message.options.slides) {
      const video = state.video = document.createElement("video");
      video.muted = true;
      video.srcObject = stream;
      await video.play();
    }
    send(state, "ready");
  } catch (error) {
    send(state, "ready", { error: error.message });
    stop(state);
  }
}

function produce(state, samples) {
  if (state.context && !state.worklet) {
    const context = state.context;
    const packetSamples = audioPacketSamples({ audioPacketSamples: samples });
    const pendingLimit = pendingAudioPacketLimit(packetSamples);
    const node = state.worklet = new AudioWorkletNode(context, "sonafolio-pcm", {
      processorOptions: { packetSamples }
    });
    const mute = context.createGain();
    mute.gain.value = 0;
    state.source.connect(node).connect(mute).connect(context.destination);
    state.activity = new AudioInputActivity(performance.now());
    node.port.onmessage = ({ data }) => {
      if (active !== state) return;
      if (state.pending >= pendingLimit) return end(state, "audio-backpressure");
      state.pending++;
      state.activity.observe(data.pcm, performance.now());
      send(state, "audio", {
        pcmBase64: btoa(String.fromCharCode(...new Uint8Array(data.pcm))),
        sequence: data.sequence, sampleOffset: data.sampleOffset,
        captureAgeMs: Math.max(0, Math.round((context.currentTime - data.endTime) * 1000))
      });
    };
  }
  state.timer = setInterval(() => {
    if (state.activity) {
      const status = state.activity.describe(performance.now());
      if (state.lastActivity !== status) send(state, "activity", { status });
      state.lastActivity = status;
    }
    if (!state.automatic || !state.crop || state.slidePending) return;
    const canvas = frame(state, state.crop);
    if (!canvas) return;
    const thumbnail = document.createElement("canvas");
    thumbnail.width = 32;
    thumbnail.height = 24;
    const ctx = thumbnail.getContext("2d", { willReadFrequently: true });
    ctx.drawImage(canvas, 0, 0, 32, 24);
    const next = ctx.getImageData(0, 0, 32, 24).data;
    const now = performance.now();
    const stable = state.candidate && difference(state.candidate, next) < 0.025;
    const at = stable ? state.candidateAt : now;
    state.candidate = next;
    state.candidateAt = now;
    if (stable && difference(state.lastSaved, next) >= 0.07) {
      if (sendSlide(state, "slide", canvas, at)) state.lastSaved = next;
    }
  }, 1000);
}

function frame(state, crop) {
  const v = state.video;
  if (!v?.videoWidth) return null;
  const sourceWidth = v.videoWidth * crop.width;
  const sourceHeight = v.videoHeight * crop.height;
  const scale = Math.min(1, 1280 / sourceWidth, 960 / sourceHeight);
  const canvas = document.createElement("canvas");
  canvas.width = Math.max(1, Math.round(sourceWidth * scale));
  canvas.height = Math.max(1, Math.round(sourceHeight * scale));
  canvas.getContext("2d").drawImage(v, crop.x * v.videoWidth, crop.y * v.videoHeight,
    sourceWidth, sourceHeight, 0, 0, canvas.width, canvas.height);
  return canvas;
}

function sendSlide(state, kind, canvas, at = performance.now()) {
  if (!canvas || state.slidePending) return false;
  try {
    const imageBase64 = jpegPayload(canvas.toDataURL("image/jpeg", 0.76));
    state.slidePending = true;
    send(state, kind, { imageBase64, width: canvas.width, height: canvas.height,
      captureAgeMs: Math.max(0, Math.round(performance.now() - at)) });
    return true;
  } catch { return false; }
}

port.onMessage.addListener(message => {
  if (message.kind === "acquire") return void acquire(message);
  const state = active;
  if (!state || message.generation && message.generation !== state.generation) return;
  switch (message.kind) {
    case "produce": produce(state, message.samples); break;
    case "stop": stop(state); break;
    case "ack":
      if (message.mediaKind === "audio") state.pending = Math.max(0, state.pending - 1);
      else state.slidePending = false;
      break;
    case "slide-preview": {
      const preview = frame(state, { x: 0, y: 0, width: 1, height: 1 });
      if (preview) send(state, "preview", { src: preview.toDataURL("image/jpeg", 0.6) });
      break;
    }
    case "crop": {
      const c = message.crop;
      if (c && [c.x, c.y, c.width, c.height].every(Number.isFinite)
        && c.x >= 0 && c.y >= 0 && c.width > 0.01 && c.height > 0.01
        && c.x + c.width <= 1.00001 && c.y + c.height <= 1.00001) {
        state.crop = c;
        state.candidate = state.lastSaved = undefined;
        send(state, "slide-settings", { cropConfirmed: true, autoSlides: !!state.automatic });
      }
      break;
    }
    case "pin": if (state.crop) sendSlide(state, "pinned", frame(state, state.crop)); break;
    case "auto-slides":
      state.automatic = !!message.enabled && !!state.crop;
      send(state, "slide-settings", { cropConfirmed: !!state.crop, autoSlides: state.automatic });
      break;
  }
});
port.onDisconnect.addListener(() => { if (active) stop(active); });
navigator.mediaDevices.addEventListener("devicechange", async () => {
  const state = active;
  if (!state?.context || state.output === "default") return;
  const devices = await navigator.mediaDevices.enumerateDevices();
  if (active !== state || devices.some(device => device.kind === "audiooutput" && device.deviceId === state.output)) return;
  if (!state.allowDefault) return end(state, "headset-disconnected");
  try {
    await state.context.setSinkId("");
    state.output = "default";
  } catch { end(state, "headset-disconnected"); }
});
