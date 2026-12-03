import { providerFor, normalizedCrop, difference, jpegPayload, captureOptions, audioPacketSamples, AudioInputActivity } from "./capture-utils.js";

const targetId = Number(new URL(location.href).searchParams.get("tab"));
const ui = Object.fromEntries([...document.querySelectorAll("[id]")].map(element => [element.id, element]));
const video = document.createElement("video");
video.muted = true;
const preview = ui.preview.getContext("2d");
let stream, binding, targetUrl, crop, dragging, timer, lastSaved, candidate, candidateAt, lastHint;
let active = false;
let confirmed = false;
let busy = false;
let stopped = false;
let paused = false;
let nativePort, nativePending;
const nativeQueue = [];
let audioContext, playback, audioNode;
let pendingAudio = 0;
let options = captureOptions();
let packetSamples = 3200;
let audioActivity;

function status(message) { ui.status.textContent = message; }

async function native(kind, extra = {}) {
  if (kind === "audio" && (!active || stopped)) throw new Error("Audio capture stopped");
  const message = {
    version: 1, kind, url: targetUrl, bindingToken: binding?.bindingToken,
    sessionId: binding?.sessionId, ...extra
  };
  if (!nativePort) {
    nativePort = chrome.runtime.connectNative("ai.localscribe.meeting");
    nativePort.onMessage.addListener(reply => {
      const request = nativePending;
      nativePending = undefined;
      clearTimeout(request?.timeout);
      request?.resolve(reply);
      pumpNative();
    });
    nativePort.onDisconnect.addListener(() => {
      nativePort = undefined;
      const error = new Error(chrome.runtime.lastError?.message || "Browser bridge disconnected");
      clearTimeout(nativePending?.timeout);
      nativePending?.reject(error);
      nativePending = undefined;
      nativeQueue.splice(0).forEach(item => item.reject(error));
      if (active) void stop("Browser bridge disconnected. Microphone recording continues. / Liaison interrompue, le micro continue.");
    });
  }
  if (nativeQueue.length >= 8) throw new Error("Browser bridge backpressure");
  return new Promise((resolve, reject) => {
    nativeQueue.push({ message, resolve, reject, enqueuedAt: performance.now() });
    pumpNative();
  });
}

function pumpNative() {
  if (nativePending || !nativePort || !nativeQueue.length) return;
  nativePending = nativeQueue.shift();
  nativePending.timeout = setTimeout(() => nativePort?.disconnect(), nativePending.message.kind === "audio-start" ? 35000 : 5000);
  if (nativePending.message.kind === "audio" || nativePending.message.kind === "speaker")
    nativePending.message.captureAgeMs += Math.round(performance.now() - nativePending.enqueuedAt);
  nativePort.postMessage(nativePending.message);
}

function showAudioActivity() {
  if (!audioActivity) return;
  const text = audioActivity.describe(performance.now());
  if (ui["audio-activity"].textContent !== text) ui["audio-activity"].textContent = text;
}

async function startTabAudio() {
  audioActivity = new AudioInputActivity(performance.now());
  ui["audio-activity"].hidden = false;
  showAudioActivity();
  const track = stream.getAudioTracks()[0];
  if (!track) throw new Error("The selected tab provided no audio / L’onglet ne fournit pas d’audio");
  playback = new Audio();
  playback.srcObject = new MediaStream([track]);
  const output = ui["audio-output"].value;
  if (typeof playback.setSinkId !== "function" && output !== "default") throw new Error("Output selection unavailable");
  if (playback.setSinkId) await playback.setSinkId(output);
  await playback.play();
  audioContext = new AudioContext();
  await audioContext.audioWorklet.addModule(chrome.runtime.getURL("pcm-worklet.js"));
  const source = audioContext.createMediaStreamSource(new MediaStream([track]));
  audioNode = new AudioWorkletNode(audioContext, "localscribe-pcm", { processorOptions: { packetSamples } });
  const silent = audioContext.createGain();
  silent.gain.value = 0;
  source.connect(audioNode).connect(silent).connect(audioContext.destination);
  audioNode.port.onmessage = async event => {
    if (!active || stopped) return;
    if (pendingAudio >= 2) return void stop("Tab audio transport is too slow. Re-pair to continue. / Transport audio saturé, reconnectez l’onglet.");
    pendingAudio++;
    const packet = event.data;
    audioActivity.observe(packet.pcm, performance.now());
    showAudioActivity();
    try {
      const bytes = new Uint8Array(packet.pcm);
      const pcmBase64 = btoa(String.fromCharCode(...bytes));
      const reply = await native("audio", { pcmBase64, sequence: packet.sequence, sampleOffset: packet.sampleOffset,
        captureAgeMs: Math.max(0, Math.round((audioContext.currentTime - packet.endTime) * 1000)) });
      if (!reply.ok) await stop(`Tab audio stopped / Audio de l’onglet arrêté (${reply.status})`);
    } catch { await stop("Tab audio connection lost. Microphone continues. / Audio de l’onglet interrompu, le micro continue."); }
    finally { pendingAudio--; }
  };
  await audioContext.resume();
}

ui["capture-mode"].addEventListener("change", () => {
  options = captureOptions(ui["capture-mode"].value);
  ui["audio-options"].hidden = !options.audio;
  ui.start.textContent = options.slides ? "Preview slides / Aperçu des diapositives" : "Start tab audio / Démarrer l’audio de l’onglet";
});
ui["choose-output"].addEventListener("click", async () => {
  try {
    if (navigator.mediaDevices.selectAudioOutput) {
      const device = await navigator.mediaDevices.selectAudioOutput();
      ui["audio-output"].add(new Option(device.label || "Selected headset / Casque sélectionné", device.deviceId));
      ui["audio-output"].value = device.deviceId;
    } else {
      // Chrome versions without the output picker reveal speaker labels only after an
      // explicit device permission gesture. No samples from this probe are consumed.
      const permissionProbe = await navigator.mediaDevices.getUserMedia({ audio: true, video: false });
      permissionProbe.getTracks().forEach(track => track.stop());
      const outputs = (await navigator.mediaDevices.enumerateDevices()).filter(device => device.kind === "audiooutput");
      for (const device of outputs) {
        if (![...ui["audio-output"].options].some(option => option.value === device.deviceId))
          ui["audio-output"].add(new Option(device.label || "Audio output / Sortie audio", device.deviceId));
      }
      status("Choose an available output. Grant site speaker-selection access in Chrome if your headset is hidden. / Choisissez une sortie autorisée dans Chrome.");
    }
  } catch { status("Output selection cancelled / Sélection de sortie annulée"); }
});

navigator.mediaDevices.addEventListener("devicechange", async () => {
  if (!playback || stopped || ui["audio-output"].value === "default") return;
  const outputs = await navigator.mediaDevices.enumerateDevices();
  if (outputs.some(device => device.kind === "audiooutput" && device.deviceId === ui["audio-output"].value)) return;
  if (!ui["default-output-consent"].checked) return void stop("Headset disconnected. Tab capture stopped. / Casque déconnecté, capture arrêtée.");
  try {
    await playback.setSinkId("default");
    status("Headset disconnected; playback moved to Windows default. / Casque déconnecté, écoute sur la sortie Windows par défaut.");
    await native("hint", { hint: "Browser playback moved to the explicitly permitted default output after headset disconnect." });
  } catch { await stop("Audio output unavailable / Sortie audio indisponible"); }
});

// Executed only in the explicitly selected meeting tab after activeTab permission.
function meetingCue(showIndicator, includeHints, modeLabel, includeSpeaker) {
  let badge = document.getElementById("localscribe-capture-indicator");
  if (!showIndicator) badge?.remove();
  if (showIndicator && !badge) {
    badge = document.createElement("div");
    badge.id = "localscribe-capture-indicator";
    badge.textContent = "LocalScribe · " + modeLabel;
    badge.setAttribute("role", "status");
    Object.assign(badge.style, {
      position: "fixed", top: "8px", right: "8px", zIndex: "2147483647",
      color: "white", background: "#9b1c1c", border: "2px solid white",
      borderRadius: "8px", padding: "6px 12px", font: "14px system-ui", pointerEvents: "none"
    });
    document.documentElement.appendChild(badge);
  }
  // Read only visible control labels. Never scrape chat, participant lists or transcripts.
  const controls = [...document.querySelectorAll("button[aria-label]")].filter(button => {
    const rect = button.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0 && getComputedStyle(button).visibility !== "hidden";
  });
  const labels = controls.map(button => button.getAttribute("aria-label") || "");
  const inCall = controls.some(button => /call-hangup|hangup-button/.test(button.getAttribute("data-tid") || ""))
    || labels.some(label => /leave call|leave the call|quit(ter|tez).*appel|^leave(?:\s*\(|$)|^quitter(?:\s*\(|$)/i.test(label));
  let speaker = null;
  if (inCall && includeSpeaker) {
    const names = new Set();
    const labelled = document.querySelectorAll("[aria-label]");
    for (let i = 0; i < Math.min(labelled.length, 512); i++) {
      const element = labelled[i];
      const label = element.getAttribute("aria-label") || "";
      if (label.length > 190) continue;
      const match = /^(?:(.+?) is speaking\.?|Speaking: (.+?)|(.+?) parle\.?)$/u.exec(label);
      if (!match) continue;
      const name = (match[1] || match[2] || match[3]).trim();
      if (!name || name.length > 100 || /\p{Cc}/u.test(name)) continue;
      const rect = element.getBoundingClientRect();
      const style = getComputedStyle(element);
      if (element.closest("[hidden],[aria-hidden='true']") ||
          rect.width <= 0 || rect.height <= 0 || rect.bottom <= 0 || rect.right <= 0 ||
          rect.top >= innerHeight || rect.left >= innerWidth ||
          style.visibility !== "visible" || style.opacity === "0") continue;
      names.add(name);
      if (names.size > 1) break;
    }
    if (names.size === 1) speaker = names.values().next().value;
  }
  if (!includeHints) return { inCall, hint: null, speaker };
  const hints = [];
  if (labels.some(label => /turn on microphone|unmute|activer le micro|rétablir le son/i.test(label))) hints.push("Microphone appears muted / Micro coupé");
  if (labels.some(label => /stop presenting|stop sharing|arrêter la présentation|arrêter le partage/i.test(label))) hints.push("Presentation controls visible / Présentation visible");
  return { inCall, hint: hints.join(" · ").slice(0, 180) || null, speaker };
}

async function cue(show, hints = false, speaker = false) {
  const result = await chrome.scripting.executeScript({
    target: { tabId: targetId }, func: meetingCue, args: [show, hints, options.slides ? (options.audio ? "slides + tab audio / diapositives + audio de l’onglet" : "slides / diapositives") : "tab audio only / audio de l’onglet uniquement", speaker]
  });
  return result[0]?.result;
}

function discardQueuedAudio() {
  for (let i = nativeQueue.length - 1; i >= 0; i--)
    if (nativeQueue[i].message.kind === "audio") nativeQueue.splice(i, 1)[0].reject(new Error("Audio capture stopped"));
}

async function stop(reason) {
  if (stopped) return;
  stopped = true;
  active = false;
  ui["speaker-cues"].checked = false;
  ui["speaker-option"].hidden = true;
  clearInterval(timer);
  if (audioActivity) ui["audio-activity"].textContent = "Tab audio stopped / Audio de l’onglet arrêté";
  // Revoke local production immediately. Never flush a tail or send queued PCM after Stop.
  discardQueuedAudio();
  stream?.getTracks().forEach(track => track.stop());
  playback?.pause();
  if (playback) playback.srcObject = null;
  if (audioContext?.state !== "closed") await audioContext?.close().catch(() => {});
  video.srcObject = null;
  preview.clearRect(0, 0, ui.preview.width, ui.preview.height);
  ui.stop.disabled = ui.pin.disabled = ui.confirm.disabled = ui.recrop.disabled = true;
  if (binding) { try { await native("stop"); } catch { /* app can already have exited */ } }
  try { await cue(false); } catch { /* navigation revokes activeTab */ }
  status(reason);
}

function draw() {
  if (!active || !video.videoWidth) return;
  if (ui.preview.width !== video.videoWidth || ui.preview.height !== video.videoHeight) {
    ui.preview.width = video.videoWidth;
    ui.preview.height = video.videoHeight;
  }
  preview.drawImage(video, 0, 0);
  if (crop) {
    preview.strokeStyle = "#ff3636";
    preview.lineWidth = 5;
    preview.strokeRect(crop.x * ui.preview.width, crop.y * ui.preview.height,
      crop.width * ui.preview.width, crop.height * ui.preview.height);
  }
}

function frame() {
  const canvas = document.createElement("canvas");
  const sourceWidth = video.videoWidth * crop.width;
  const sourceHeight = video.videoHeight * crop.height;
  const scale = Math.min(1, 1280 / sourceWidth, 960 / sourceHeight);
  canvas.width = Math.max(32, Math.round(sourceWidth * scale));
  canvas.height = Math.max(32, Math.round(sourceHeight * scale));
  canvas.getContext("2d").drawImage(video, crop.x * video.videoWidth, crop.y * video.videoHeight,
    sourceWidth, sourceHeight, 0, 0, canvas.width, canvas.height);
  return canvas;
}

function signature(canvas) {
  const tiny = document.createElement("canvas");
  tiny.width = 32;
  tiny.height = 18;
  const context = tiny.getContext("2d", { willReadFrequently: true });
  context.drawImage(canvas, 0, 0, 32, 18);
  const data = context.getImageData(0, 0, 32, 18).data;
  const pixels = new Uint8Array(32 * 18 * 3);
  for (let i = 0; i < 32 * 18; i++) {
    pixels[i * 3] = data[i * 4];
    pixels[i * 3 + 1] = data[i * 4 + 1];
    pixels[i * 3 + 2] = data[i * 4 + 2];
  }
  return pixels;
}

async function save(kind, canvas, capturedAt = performance.now()) {
  const payload = jpegPayload(canvas.toDataURL("image/jpeg", 0.78));
  const reply = await native(kind, { imageBase64: payload, width: canvas.width, height: canvas.height,
    captureAgeMs: Math.round(performance.now() - capturedAt) });
  if (reply.ok) {
    lastSaved = signature(canvas);
    status("Slide saved locally / Diapositive enregistrée localement");
  } else if (reply.status === "paused") {
    await stop("Recording paused. Pair again after resuming. / Enregistrement en pause. Reconnectez après la reprise.");
  } else if (reply.status !== "rate-limited") {
    await stop(`Capture stopped / Capture arrêtée (${reply.status})`);
  }
}

async function tick() {
  if (!active || busy) return;
  busy = true;
  try {
    showAudioActivity();
    const tab = await chrome.tabs.get(targetId);
    if (tab.url !== targetUrl || !providerFor(tab.url)) return await stop("Meeting navigation detected / Navigation détectée");
    const reply = await native("status");
    if (!reply.ok) {
      if (reply.status !== "paused") return await stop(`Capture stopped / Capture arrêtée (${reply.status})`);
      return await stop("Recording paused. Pair again after resuming. / Enregistrement en pause. Reconnectez après la reprise.");
    }
    paused = false;
    ui.pin.disabled = !confirmed;
    if (options.slides) draw();
    const observed = performance.now();
    const meeting = await cue(true, confirmed && ui.cues.checked, ui["speaker-cues"].checked);
    if (!meeting?.inCall) return await stop("Call controls unavailable. Tab capture stopped; microphone recording continues. / Commandes d’appel indisponibles. Capture arrêtée, le micro continue.");
    const hint = meeting.hint;
    if (hint && hint !== lastHint) {
      const saved = await native("hint", { hint });
      if (saved.ok) lastHint = hint;
    }
    const speakerAge = Math.round(performance.now() - observed);
    if (meeting.speaker && ui["speaker-cues"].checked && speakerAge <= 2000) {
      await native("speaker", { name: meeting.speaker, captureAgeMs: speakerAge });
    }
    if (!options.slides || !confirmed || !ui.automatic.checked) return;
    const canvas = frame();
    const next = signature(canvas);
    // Two stable samples, at least one second apart, suppress presentation animations.
    const stable = candidate && difference(candidate, next) < 0.025;
    const firstSeen = stable ? candidateAt : performance.now();
    candidate = next;
    candidateAt = performance.now();
    if (stable && difference(lastSaved, next) >= 0.07) await save("slide", canvas, firstSeen);
  } catch {
    await stop("Browser bridge unavailable. Microphone recording continues in LocalScribe. / Capture indisponible, le micro continue.");
  } finally { busy = false; }
}

ui["pair-form"].addEventListener("submit", async event => {
  event.preventDefault();
  if (active || binding) return;
  ui.start.disabled = true;
  try {
    const tab = await chrome.tabs.get(targetId);
    targetUrl = tab.url;
    if (!providerFor(targetUrl)) throw new Error("Open a Meet or Teams web meeting / Ouvrez une réunion Meet ou Teams web");
    const meeting = await cue(false);
    if (!meeting?.inCall) throw new Error("Join the call first. Leave-call controls must be visible. / Rejoignez l’appel avec la commande Quitter visible.");
    const reply = await native("pair", { pairingCode: ui.code.value.toUpperCase() });
    if (!reply.ok) throw new Error(`LocalScribe: ${reply.status}`);
    binding = reply;
    options = captureOptions(ui["capture-mode"].value);
    const withAudio = options.audio;
    const ownTab = await chrome.tabs.getCurrent();
    const streamId = await chrome.tabCapture.getMediaStreamId({ targetTabId: targetId, consumerTabId: ownTab.id });
    const tabConstraints = { mandatory: { chromeMediaSource: "tab", chromeMediaSourceId: streamId } };
    stream = await navigator.mediaDevices.getUserMedia({ audio: withAudio ? tabConstraints : false,
      video: options.slides ? { mandatory: { chromeMediaSource: "tab", chromeMediaSourceId: streamId, maxWidth: 1920, maxHeight: 1080, maxFrameRate: 3 } } : false });
    if (options.slides) { video.srcObject = stream; await video.play(); }
    if (withAudio) {
      const audioReady = await native("audio-start");
      if (!audioReady.ok) throw new Error(`LocalScribe: ${audioReady.status}`);
      packetSamples = audioPacketSamples(audioReady);
    }
    for (const track of stream.getTracks())
      track.addEventListener("ended", () => stop("Tab capture ended / Capture de l’onglet terminée"));
    active = true;
    if (withAudio) await startTabAudio();
    ui["preview-area"].hidden = !options.slides;
    ui["keep-open"].hidden = false;
    ui["speaker-option"].hidden = false;
    ui["pair-form"].hidden = true;
    ui.stop.disabled = false;
    await cue(true);
    if (options.slides) draw();
    status(options.slides
      ? (options.audio ? "Tab audio active; slides need crop confirmation. / Audio de l’onglet actif ; validez la zone des diapositives."
        : "Preview only. Select the slide region, then confirm. / Aperçu. Choisissez et validez la zone.")
      : "Tab audio only is active — no images captured. Microphone stays in LocalScribe. / Audio de l’onglet uniquement actif — aucune image capturée. Le micro reste dans LocalScribe.");
    timer = setInterval(tick, 1000);
  } catch (error) {
    if (binding) await stop(String(error.message));
    else { status(String(error.message)); ui.start.disabled = false; }
  }
});

function point(event) {
  const rect = ui.preview.getBoundingClientRect();
  return { x: (event.clientX - rect.left) * ui.preview.width / rect.width,
    y: (event.clientY - rect.top) * ui.preview.height / rect.height };
}

ui.preview.addEventListener("pointerdown", event => {
  if (confirmed || !active) return;
  dragging = point(event);
  ui.preview.setPointerCapture(event.pointerId);
});
ui.preview.addEventListener("pointermove", event => {
  if (!dragging) return;
  crop = normalizedCrop(dragging, point(event), ui.preview.width, ui.preview.height);
  draw();
});
ui.preview.addEventListener("pointerup", event => {
  if (!dragging) return;
  crop = normalizedCrop(dragging, point(event), ui.preview.width, ui.preview.height);
  dragging = null;
  updateCrop();
});

function updateCrop() {
  ui.confirm.disabled = !crop;
  ui["crop-status"].textContent = crop
    ? `Region / Zone: ${Math.round(crop.width * 100)}% × ${Math.round(crop.height * 100)}%. Confirm before saving / Validez avant l’enregistrement.`
    : "Choose a region at least 32 × 32 pixels / Zone minimale de 32 × 32 pixels";
  draw();
}

ui.preview.addEventListener("keydown", event => {
  if (confirmed || !active || !event.key.startsWith("Arrow")) return;
  event.preventDefault();
  crop ??= { x: 0.1, y: 0.1, width: 0.8, height: 0.8 };
  const dx = event.key === "ArrowLeft" ? -0.01 : event.key === "ArrowRight" ? 0.01 : 0;
  const dy = event.key === "ArrowUp" ? -0.01 : event.key === "ArrowDown" ? 0.01 : 0;
  if (event.shiftKey) {
    crop.width = Math.min(1 - crop.x, Math.max(0.1, crop.width + dx));
    crop.height = Math.min(1 - crop.y, Math.max(0.1, crop.height + dy));
  } else {
    crop.x = Math.min(1 - crop.width, Math.max(0, crop.x + dx));
    crop.y = Math.min(1 - crop.height, Math.max(0, crop.y + dy));
  }
  updateCrop();
});

ui.confirm.addEventListener("click", () => {
  if (!crop || !active) return;
  confirmed = true;
  ui.confirm.disabled = true;
  ui.pin.disabled = paused;
  ui.recrop.disabled = false;
  status("Selected region enabled. Save now or enable automatic changes. / Zone validée. Épinglez ou activez le mode automatique.");
});
ui.recrop.addEventListener("click", () => {
  confirmed = false;
  candidate = lastSaved = undefined;
  ui.pin.disabled = ui.recrop.disabled = true;
  ui.confirm.disabled = !crop;
  status("Choose and confirm the new region / Choisissez et validez la nouvelle zone");
});
ui.pin.addEventListener("click", async () => {
  if (!active || !confirmed || paused || busy) return;
  busy = true;
  try { await save("pinned", frame()); }
  catch { await stop("Capture failed; audio continues / Échec de capture, l’audio continue"); }
  finally { busy = false; }
});
ui.stop.addEventListener("click", () => stop("Tab capture stopped. Microphone recording continues in LocalScribe. / Capture de l’onglet arrêtée, le micro continue."));
chrome.tabs.onRemoved.addListener(id => { if (id === targetId) void stop("Meeting tab closed / Onglet de réunion fermé"); });
chrome.tabs.onUpdated.addListener((id, change) => {
  if (id === targetId && targetUrl && (change.url || change.status === "loading")) {
    void stop("Meeting navigation detected / Navigation détectée");
  }
});
window.addEventListener("pagehide", () => {
  active = false; stopped = true; clearInterval(timer); discardQueuedAudio();
  stream?.getTracks().forEach(track => track.stop());
  playback?.pause();
  if (audioContext?.state !== "closed") void audioContext?.close().catch(() => {});
  void cue(false).catch(() => {});
  if (binding) void native("stop").catch(() => {});
});
