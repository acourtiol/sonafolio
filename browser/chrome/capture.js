import { nativeConnectionError } from "./native-channel.js";
import { providerFor, meetingCue, normalizedCrop, difference, jpegPayload, captureOptions, audioPacketSamples, pendingAudioPacketLimit, AudioInputActivity } from "./capture-utils.js";

const targetId = Number(new URL(location.href).searchParams.get("tab"));
const ui = Object.fromEntries([...document.querySelectorAll("[id]")].map(element => [element.id, element]));
const french = (navigator.language || "").toLowerCase().startsWith("fr");
function localized(pair) {
  const split = pair.indexOf(" / ");
  return split < 0 ? pair : french ? pair.slice(split + 3) : pair.slice(0, split);
}
if (french && document.documentElement) {
  document.documentElement.lang = "fr";
  document.title = "Sonafolio · Onglet de réunion";
  for (const element of document.querySelectorAll("[data-fr]")) element.textContent = element.dataset.fr;
  ui.preview.setAttribute("aria-label", "Aperçu de la présentation");
}
const video = document.createElement("video");
video.muted = true;
const preview = ui.preview.getContext("2d");
let stream, binding, targetUrl, crop, dragging, timer, lastSaved, candidate, candidateAt, lastHint;
let phase = "idle";
let confirmed = false;
let busy = false;
let paused = false;
let nativePort, nativePending, approvalToken;
const nativeQueue = [];
let audioContext, playback, audioNode;
let pendingAudio = 0;
let options = captureOptions();
let packetSamples = 3200;
let audioActivity;
let speakerLive = false;

function status(message) { ui.status.textContent = localized(message); }
function connectionError(code) {
  const messages = {
    "app-unavailable": "Start a recording in Sonafolio, then try again. / Démarrez un enregistrement dans Sonafolio, puis réessayez.",
    "no-recording": "Start a recording in Sonafolio, then try again. / Démarrez un enregistrement dans Sonafolio, puis réessayez.",
    "paused": "Resume the recording in Sonafolio, then try again. / Reprenez l’enregistrement dans Sonafolio, puis réessayez.",
    "request-pending": "Another tab is awaiting approval in Sonafolio. Complete or decline it first. / Un autre onglet attend une autorisation dans Sonafolio. Autorisez-le ou refusez-le d’abord.",
    "approval-expired": "The request was declined or expired. Try again if you want to connect this tab. / La demande a été refusée ou a expiré. Réessayez pour connecter cet onglet.",
    "invalid-code": "That pairing code is incorrect. Check the code in Sonafolio. / Ce code de jumelage est incorrect. Vérifiez le code dans Sonafolio."
  };
  return messages[code] || `Sonafolio: ${code}`;
}

async function native(kind, extra = {}) {
  if (kind === "audio" && (phase !== "active")) throw new Error("Audio capture stopped");
  const message = {
    version: 1, kind, url: targetUrl, bindingToken: binding?.bindingToken,
    sessionId: binding?.sessionId, ...extra
  };
  if (!nativePort) {
    let port;
    try { port = chrome.runtime.connectNative("ai.sonafolio.meeting"); }
    catch (error) { throw nativeConnectionError(error.message, french); }
    nativePort = port;
    port.onMessage.addListener(reply => {
      if (port !== nativePort) return;
      const request = nativePending;
      nativePending = undefined;
      clearTimeout(request?.timeout);
      request?.resolve(reply);
      pumpNative();
    });
    port.onDisconnect.addListener(() => {
      const error = nativeConnectionError(chrome.runtime.lastError?.message, french);
      resetNative(port, error);
    });
  }
  if (nativeQueue.length >= 8) throw new Error("Browser bridge backpressure");
  return new Promise((resolve, reject) => {
    nativeQueue.push({ message, resolve, reject, enqueuedAt: performance.now() });
    pumpNative();
  });
}

function resetNative(port, error) {
  if (port !== nativePort) return;
  nativePort = undefined;
  const request = nativePending;
  nativePending = undefined;
  clearTimeout(request?.timeout);
  request?.reject(error);
  nativeQueue.splice(0).forEach(item => item.reject(error));
  if (phase === "active") void stop("Browser bridge disconnected. Microphone recording continues. / Liaison interrompue, le micro continue.");
}

function pumpNative() {
  if (nativePending || !nativePort || !nativeQueue.length) return;
  const port = nativePort;
  const request = nativeQueue.shift();
  nativePending = request;
  function failed(error) {
    if (nativePending !== request || nativePort !== port) return;
    resetNative(port, error);
    port.disconnect();
  }
  request.timeout = setTimeout(() => failed(new Error("Browser bridge timed out")), request.message.kind === "audio-start" ? 35000 : 5000);
  if (["audio", "speaker", "speaker-clear"].includes(request.message.kind))
    request.message.captureAgeMs += Math.round(performance.now() - request.enqueuedAt);
  try { port.postMessage(request.message); } catch (error) { failed(nativeConnectionError(error.message, french)); }
}

function showAudioActivity() {
  if (!audioActivity) return;
  const text = localized(audioActivity.describe(performance.now()));
  if (ui["audio-activity"].textContent !== text) ui["audio-activity"].textContent = text;
}

async function prepareTabAudio() {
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
  if (phase !== "starting") return;
  await playback.play();
  if (phase !== "starting") return;
  audioContext = new AudioContext();
  await audioContext.audioWorklet.addModule(chrome.runtime.getURL("pcm-worklet.js"));
  if (phase === "starting") await audioContext.resume();
}

function startTabAudio() {
  const track = stream.getAudioTracks()[0];
  const source = audioContext.createMediaStreamSource(new MediaStream([track]));
  audioNode = new AudioWorkletNode(audioContext, "sonafolio-pcm", { processorOptions: { packetSamples } });
  const silent = audioContext.createGain();
  silent.gain.value = 0;
  source.connect(audioNode).connect(silent).connect(audioContext.destination);
  audioNode.port.onmessage = async event => {
    if (phase !== "active") return;
    if (pendingAudio >= pendingAudioPacketLimit(packetSamples)) return void stop("Tab audio transport is too slow. Re-pair to continue. / Transport audio saturé, reconnectez l’onglet.");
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
}

const captureModes = new Set(["slides", "audio-only", "slides-audio"]);
const captureModeKey = "sonafolio.lastConnectedCaptureMode";
try {
  const savedMode = window.localStorage.getItem(captureModeKey);
  if (captureModes.has(savedMode)) ui["capture-mode"].value = savedMode;
} catch { /* Storage can be disabled. The default remains available. */ }
function updateCaptureMode() {
  options = captureOptions(ui["capture-mode"].value);
  ui["audio-options"].hidden = !options.audio;
  ui.start.textContent = localized(options.slides ? "Preview presentation / Aperçu de la présentation" : "Start tab audio / Démarrer l’audio de l’onglet");
}
ui["capture-mode"].addEventListener("change", updateCaptureMode);
updateCaptureMode();
ui["choose-output"].addEventListener("click", async () => {
  try {
    if (navigator.mediaDevices.selectAudioOutput) {
      const device = await navigator.mediaDevices.selectAudioOutput();
      ui["audio-output"].add(new Option(device.label || localized("Selected headset / Casque sélectionné"), device.deviceId));
      ui["audio-output"].value = device.deviceId;
    } else {
      // Chrome versions without the output picker reveal speaker labels only after an
      // explicit device permission gesture. No samples from this probe are consumed.
      const permissionProbe = await navigator.mediaDevices.getUserMedia({ audio: true, video: false });
      permissionProbe.getTracks().forEach(track => track.stop());
      const outputs = (await navigator.mediaDevices.enumerateDevices()).filter(device => device.kind === "audiooutput");
      for (const device of outputs) {
        if (![...ui["audio-output"].options].some(option => option.value === device.deviceId))
          ui["audio-output"].add(new Option(device.label || localized("Audio output / Sortie audio"), device.deviceId));
      }
      status("Choose an available output. Grant site speaker-selection access in Chrome if your headset is hidden. / Choisissez une sortie autorisée dans Chrome.");
    }
  } catch { status("Output selection cancelled / Sélection de sortie annulée"); }
});

navigator.mediaDevices.addEventListener("devicechange", async () => {
  if (!playback || phase === "stopped" || ui["audio-output"].value === "default") return;
  const outputs = await navigator.mediaDevices.enumerateDevices();
  if (outputs.some(device => device.kind === "audiooutput" && device.deviceId === ui["audio-output"].value)) return;
  if (!ui["default-output-consent"].checked) return void stop("Headset disconnected. Tab capture stopped. / Casque déconnecté, capture arrêtée.");
  try {
    await playback.setSinkId("default");
    status("Headset disconnected. Playback moved to the system default. / Casque déconnecté. La lecture utilise la sortie par défaut du système.");
    await native("hint", { hint: "Browser playback moved to the explicitly permitted default output after headset disconnect." });
  } catch { await stop("Audio output unavailable / Sortie audio indisponible"); }
});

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
  if (phase === "idle" || phase === "stopped") return;
  phase = "stopped";
  ui["speaker-cues"].checked = false;
  ui["speaker-option"].hidden = true;
  clearInterval(timer);
  if (audioActivity) ui["audio-activity"].textContent = localized("Tab audio stopped / Audio de l’onglet arrêté");
  // Revoke local production immediately. Never flush a tail or send queued PCM after Stop.
  discardQueuedAudio();
  stream?.getTracks().forEach(track => track.stop());
  playback?.pause();
  if (playback) playback.srcObject = null;
  if (audioContext?.state !== "closed") await audioContext?.close().catch(() => {});
  video.srcObject = null;
  preview.clearRect(0, 0, ui.preview.width, ui.preview.height);
  ui.stop.disabled = ui.pin.disabled = ui.confirm.disabled = ui.recrop.disabled = true;
  if (approvalToken) { try { await native("pair-cancel", { bindingToken: approvalToken }); } catch {} approvalToken = undefined; }
  if (binding && speakerLive) { try { await native("speaker-clear", { captureAgeMs: 0 }); } catch {} speakerLive = false; }
  if (binding) { try { await native("stop"); } catch { /* app can already have exited */ } }
  try { await cue(false); } catch { /* navigation revokes activeTab */ }
  status(reason);
}

function draw() {
  if (phase !== "active" || !video.videoWidth) return;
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
  if (phase !== "active" || busy) return;
  busy = true;
  try {
    showAudioActivity();
    const tab = await chrome.tabs.get(targetId);
    if (tab.url !== targetUrl || !providerFor(tab.url)) return await stop("Meeting navigation detected / Navigation détectée");
    if (phase !== "active") return;
    const reply = await native("status");
    if (phase !== "active") return;
    if (!reply.ok) {
      if (reply.status !== "paused") return await stop(`Capture stopped / Capture arrêtée (${reply.status})`);
      return await stop("Recording paused. Pair again after resuming. / Enregistrement en pause. Reconnectez après la reprise.");
    }
    paused = false;
    ui.pin.disabled = !confirmed;
    if (options.slides) draw();
    const observed = performance.now();
    const meeting = await cue(true, confirmed && ui.cues.checked, ui["speaker-cues"].checked);
    if (phase !== "active") { await cue(false); return; }
    if (!meeting?.inCall) return await stop("Call controls unavailable. Tab capture stopped; microphone recording continues. / Commandes d’appel indisponibles. Capture arrêtée, le micro continue.");
    const hint = meeting.hint;
    if (hint && hint !== lastHint) {
      const saved = await native("hint", { hint });
      if (saved.ok) lastHint = hint;
    }
    const speakerAge = Math.round(performance.now() - observed);
    if (meeting.speaker && ui["speaker-cues"].checked && speakerAge <= 2000) {
      const saved = await native("speaker", { name: meeting.speaker, captureAgeMs: speakerAge });
      speakerLive = !!saved.ok;
      if (speakerLive && !ui["speaker-cues"].checked) {
        await native("speaker-clear", { captureAgeMs: 0 });
        speakerLive = false;
      }
    } else if (speakerLive && speakerAge <= 2000) {
      await native("speaker-clear", { captureAgeMs: speakerAge });
      speakerLive = false;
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
    await stop("Browser bridge unavailable. Microphone recording continues in Sonafolio. / Capture indisponible, le micro continue.");
  } finally { busy = false; }
}

async function checkConnection() {
  try {
    const tab = await chrome.tabs.get(targetId);
    if (!providerFor(tab.url)) return status("Open a supported meeting tab first. / Ouvrez d’abord un onglet de réunion compatible.");
    if (phase !== "idle") return;
    targetUrl = tab.url;
    const reply = await native("health");
    if (phase !== "idle") return;
    if (reply.ok) status("Connected to the active Sonafolio recording. Choose what to capture. / Connecté à l’enregistrement Sonafolio. Choisissez le contenu à capturer.");
    else if (reply.status === "app-unavailable" || reply.status === "no-recording") status("Extension connected. Start a recording in Sonafolio, then return here. / Extension connectée. Démarrez un enregistrement dans Sonafolio, puis revenez ici.");
    else if (reply.status === "paused") status("Resume your Sonafolio recording first. / Reprenez d’abord l’enregistrement Sonafolio.");
    else if (reply.status === "binding-expired") status("Connected to an older Sonafolio version; use the pairing code below. / Ancienne version de Sonafolio connectée ; utilisez le code ci-dessous.");
    else status(`Sonafolio: ${reply.status}`);
  } catch {
    if (phase === "idle") status("Could not reach Sonafolio. Complete Chrome setup in the app, then reopen this page. / Sonafolio est inaccessible. Terminez la configuration Chrome dans l’application puis rouvrez cette page.");
  }
}
void checkConnection();

ui["pair-form"].addEventListener("submit", async event => {
  event.preventDefault();
  if (phase !== "idle") return;
  phase = "starting";
  ui.stop.disabled = false;
  ui.start.disabled = true;
  ui["capture-mode"].disabled = true;
  try {
    const tab = await chrome.tabs.get(targetId);
    if (phase !== "starting") return;
    targetUrl = tab.url;
    if (!providerFor(targetUrl)) throw new Error("Open a Meet or Teams web meeting / Ouvrez une réunion Meet ou Teams web");
    const meeting = await cue(false);
    if (phase !== "starting") return;
    if (!meeting?.inCall) throw new Error("Join the call first. Leave-call controls must be visible. / Rejoignez l’appel avec la commande Quitter visible.");
    const mode = ui["capture-mode"].value;
    let reply;
    if (ui.code.value.trim()) {
      reply = await native("pair", { pairingCode: ui.code.value.toUpperCase() });
    } else {
      const requested = await native("pair-request", { hint: mode });
      if (phase !== "starting") {
        if (requested.bindingToken) await native("pair-cancel", { bindingToken: requested.bindingToken });
        return;
      }
      if (!requested.ok) {
        if (["unsupported-kind", "binding-expired"].includes(requested.status)) throw new Error("This Sonafolio version needs a pairing code. Open the code option below. / Cette version de Sonafolio nécessite un code. Ouvrez l’option ci-dessous.");
        throw new Error(connectionError(requested.status));
      }
      approvalToken = requested.bindingToken;
      if (!approvalToken) throw new Error("Sonafolio did not provide an approval request / Demande d’autorisation indisponible");
      ui.stop.disabled = false;
      status("Allow this meeting tab in Sonafolio to continue. / Autorisez cet onglet dans Sonafolio pour continuer.");
      do {
        await new Promise(resolve => setTimeout(resolve, 750));
        if (phase !== "starting") return;
        reply = await native("pair-approved", { bindingToken: approvalToken });
      } while (!reply.ok && reply.status === "approval-needed");
      approvalToken = undefined;
    }
    if (!reply.ok) throw new Error(connectionError(reply.status));
    binding = reply;
    if (phase !== "starting") { try { await native("stop"); } catch {} return; }
    if ((await chrome.tabs.get(targetId)).url !== targetUrl) throw new Error("Meeting tab changed / L’onglet de réunion a changé");
    if (phase !== "starting") return;
    options = captureOptions(mode);
    const withAudio = options.audio;
    const ownTab = await chrome.tabs.getCurrent();
    if (phase !== "starting") return;
    const streamId = await chrome.tabCapture.getMediaStreamId({ targetTabId: targetId, consumerTabId: ownTab.id });
    if (phase !== "starting") return;
    const tabConstraints = { mandatory: { chromeMediaSource: "tab", chromeMediaSourceId: streamId } };
    const acquired = await navigator.mediaDevices.getUserMedia({ audio: withAudio ? tabConstraints : false,
      video: options.slides ? { mandatory: { chromeMediaSource: "tab", chromeMediaSourceId: streamId, maxWidth: 1920, maxHeight: 1080, maxFrameRate: 3 } } : false });
    if (phase !== "starting") {
      acquired.getTracks().forEach(track => track.stop());
      return;
    }
    stream = acquired;
    for (const track of stream.getTracks())
      track.addEventListener("ended", () => stop("Tab capture ended / Capture de l’onglet terminée"));
    if (withAudio) {
      await prepareTabAudio();
      if (phase !== "starting") return;
    }
    if (options.slides) { video.srcObject = stream; await video.play(); }
    if (phase !== "starting") return;
    if (withAudio) {
      const audioReady = await native("audio-start");
      if (phase !== "starting") return;
      if (!audioReady.ok) throw new Error(`Sonafolio: ${audioReady.status}`);
      packetSamples = audioPacketSamples(audioReady);
      startTabAudio();
    }
    phase = "active";
    ui["preview-area"].hidden = !options.slides;
    ui["keep-open"].hidden = false;
    ui["speaker-option"].hidden = false;
    ui["pair-form"].hidden = true;
    ui.stop.disabled = false;
    await cue(true);
    if (phase !== "active") { await cue(false); return; }
    if (captureModes.has(mode)) {
      try { window.localStorage.setItem(captureModeKey, mode); } catch { /* Optional preference only. */ }
    }
    if (options.slides) draw();
    status(options.slides
      ? (options.audio ? "Tab audio active; slides need crop confirmation. / Audio de l’onglet actif ; validez la zone des diapositives."
        : "Preview only. Select the slide region, then confirm. / Aperçu. Choisissez et validez la zone.")
      : "Tab audio only is active — no images captured. Microphone stays in Sonafolio. / Audio de l’onglet uniquement actif — aucune image capturée. Le micro reste dans Sonafolio.");
    timer = setInterval(tick, 1000);
  } catch (error) {
    if (phase === "stopped") return;
    if (binding) await stop(String(error.message));
    else {
      if (approvalToken) {
        try { await native("pair-cancel", { bindingToken: approvalToken }); } catch {}
        approvalToken = undefined;
      }
      if (phase === "stopped") return;
      phase = "idle";
      status(String(error.message));
      ui.stop.disabled = true;
      ui.start.disabled = false;
      ui["capture-mode"].disabled = false;
    }
  }
});

function point(event) {
  const rect = ui.preview.getBoundingClientRect();
  return { x: (event.clientX - rect.left) * ui.preview.width / rect.width,
    y: (event.clientY - rect.top) * ui.preview.height / rect.height };
}

ui.preview.addEventListener("pointerdown", event => {
  if (confirmed || phase !== "active") return;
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
    ? `${Math.round(crop.width * 100)}% × ${Math.round(crop.height * 100)}%. ${localized("Confirm before saving. / Validez avant l’enregistrement.")}`
    : localized("Choose a region at least 32 × 32 pixels / Zone minimale de 32 × 32 pixels");
  draw();
}

ui.preview.addEventListener("keydown", event => {
  if (confirmed || phase !== "active" || !event.key.startsWith("Arrow")) return;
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
  if (!crop || phase !== "active") return;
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
  if (phase !== "active" || !confirmed || paused || busy) return;
  busy = true;
  try { await save("pinned", frame()); }
  catch { await stop("Capture failed; audio continues / Échec de capture, l’audio continue"); }
  finally { busy = false; }
});
ui["speaker-cues"].addEventListener("change", () => {
  if (!ui["speaker-cues"].checked && speakerLive && binding) {
    speakerLive = false;
    void native("speaker-clear", { captureAgeMs: 0 }).catch(() => {});
  }
});
ui.stop.addEventListener("click", () => stop("Tab capture stopped. Microphone recording continues in Sonafolio. / Capture de l’onglet arrêtée, le micro continue."));
chrome.tabs.onRemoved.addListener(id => { if (id === targetId) void stop("Meeting tab closed / Onglet de réunion fermé"); });
chrome.tabs.onUpdated.addListener((id, change) => {
  if (id === targetId && targetUrl && (change.url || change.status === "loading")) {
    void stop("Meeting navigation detected / Navigation détectée");
  }
});
window.addEventListener("pagehide", () => {
  phase = "stopped"; clearInterval(timer); discardQueuedAudio();
  stream?.getTracks().forEach(track => track.stop());
  playback?.pause();
  if (audioContext?.state !== "closed") void audioContext?.close().catch(() => {});
  void cue(false).catch(() => {});
  if (approvalToken) void native("pair-cancel", { bindingToken: approvalToken }).catch(() => {});
  if (binding && speakerLive) void native("speaker-clear", { captureAgeMs: 0 }).catch(() => {});
  if (binding) void native("stop").catch(() => {});
});
