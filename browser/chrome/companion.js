import { captionSpeaker, transcriptParagraphs } from "./live-transcript.js";
import { nativeStatus } from "./native-channel.js";
import { normalizedCrop } from "./capture-utils.js";

const ui = Object.fromEntries([...document.querySelectorAll("[id]")].map(node => [node.id, node]));
const header = document.querySelector("header");
const updateHeaderHeight = () => document.documentElement.style.setProperty("--companion-header-height", `${header.getBoundingClientRect().height}px`);
new ResizeObserver(updateHeaderHeight).observe(header);
updateHeaderHeight();
const fr = navigator.language.toLowerCase().startsWith("fr");
const tr = (en, french) => fr ? french : en;
const revealUnsavedNotes = tr("Show the panel content to review your unsaved notes.", "Affichez le contenu du panneau pour vérifier vos notes non enregistrées.");
const revealNotesToCopy = tr("Show content to copy your unsaved notes before closing.", "Affichez le contenu pour copier vos notes non enregistrées avant de fermer.");
let companionUI;
const colorScheme = matchMedia("(prefers-color-scheme: dark)");
function applyUIPalette() {
  if (!companionUI?.colors) return;
  const palette = colorScheme.matches ? companionUI.colors.dark : companionUI.colors.light;
  for (const [key, value] of Object.entries(palette)) document.documentElement.style.setProperty(`--${key.replace(/[A-Z]/g, letter => `-${letter.toLowerCase()}`)}`, value);
}
colorScheme.addEventListener("change", applyUIPalette);
function decorateButton(button, icon) {
  if (!button || !companionUI?.icons?.[icon]) return;
  let mark = button.querySelector(":scope > .action-icon");
  if (!mark) { mark = document.createElement("span"); mark.className = "action-icon"; mark.setAttribute("aria-hidden", "true"); button.prepend(mark); }
  if (mark.dataset.icon === icon) return;
  mark.dataset.icon = icon;
  mark.innerHTML = companionUI.icons[icon];
  mark.firstElementChild?.setAttribute("focusable", "false");
  if (mark.firstElementChild?.getAttribute("stroke") === "black") mark.firstElementChild.setAttribute("stroke", "currentColor");
  mark.querySelectorAll("[stroke='black']").forEach(node => node.setAttribute("stroke", "currentColor"));
}
async function loadCompanionUI() {
  try {
    const response = await fetch(chrome.runtime.getURL("companion-ui.json"));
    if (!response.ok) return;
    companionUI = await response.json();
    applyUIPalette();
    let index = 0;
    for (const tab of companionUI.tabs) {
      const button = ui[`tab-${tab.id}`];
      if (!button) continue;
      button.querySelector(".tab-icon").innerHTML = companionUI.icons[tab.icon] || "";
      button.querySelector(".tab-icon svg")?.setAttribute("focusable", "false");
      button.querySelector(".tab-icon svg")?.setAttribute("aria-hidden", "true");
      if (button.querySelector(".tab-icon svg")?.getAttribute("stroke") === "black") button.querySelector(".tab-icon svg").setAttribute("stroke", "currentColor");
      button.querySelector(".tab-icon svg")?.querySelectorAll("[stroke='black']").forEach(node => node.setAttribute("stroke", "currentColor"));
      button.lastElementChild.textContent = tab.label[fr ? "fr" : "en"];
      button.title = button.lastElementChild.textContent;
      if (ui.tabs.children[index] !== button) ui.tabs.insertBefore(button, ui.tabs.children[index] ?? null);
      index++;
    }
    for (const [id, icon] of [["start", "record"], ["stop", "stop"], ["pause", phase === "paused" ? "resume" : "pause"], ["privacy", hidden ? "show" : "hide"], ["agenda", "calendar"], ["choose-output", "speaker"], ["retry", "link"], ["trust", "link"], ["open-notebook", "notes"], ["new-meeting", "record"], ["reconnect", "link"], ["ask", "ask"]]) decorateButton(ui[id], icon);
  } catch { /* Keep readable text and CSS defaults if a local UI asset is unavailable. */ }
}
void loadCompanionUI();

function updateText(node, value) {
  if (node.textContent !== value) node.textContent = value;
}

function updateButtonLabel(button, value) {
  const text = button.lastChild;
  if (text?.nodeType === Node.TEXT_NODE) {
    if (text.nodeValue !== value) text.nodeValue = value;
  } else {
    button.append(value);
  }
}

function updateMediaControl(button, icon, label) {
  if (button.getAttribute("aria-label") !== label) {
    button.setAttribute("aria-label", label);
    button.title = label;
    updateText(button.querySelector(".media-label"), label);
  }
  button.dataset.icon = icon;
  decorateButton(button, icon);
}

function updateRecordingStatus(label, elapsed) {
  updateText(ui["phase-label"], label);
  const timer = ui.elapsed;
  timer.hidden = elapsed === undefined;
  if (!timer.hidden) updateText(timer, clock(elapsed));
}

if (fr) {
  document.documentElement.lang = "fr";
  for (const node of document.querySelectorAll("[data-fr]")) node.textContent = node.dataset.fr;
  ui.tabs.setAttribute("aria-label", "Outils de réunion");
}
const statuses = {
  ...nativeStatus,
  "bridge-busy": ["Sonafolio is busy. Try again.", "Sonafolio est occupé. Réessayez."],
  "invalid-message": ["This version uses classic capture.", "Cette version utilise la capture classique."],
  "initializing": ["Sonafolio is opening…", "Sonafolio s’ouvre…"],
  "app-unavailable": ["Looking for Sonafolio…", "Connexion à Sonafolio…"],
  "trust-required": ["Allow this Chrome profile in Sonafolio.", "Autorisez ce profil Chrome dans Sonafolio."],
  "setup-required": ["Finish recording setup in Sonafolio.", "Terminez la configuration dans Sonafolio."],
  "join-first": ["Join the meeting first.", "Rejoignez d’abord la réunion."],
  "approval-needed": ["Allow this tab in Sonafolio.", "Autorisez cet onglet dans Sonafolio."],
  "another-meeting": ["Sonafolio is connected to another meeting.", "Sonafolio est connecté à une autre réunion."],
  "tab-changed": ["Open Sonafolio again from the meeting tab.", "Rouvrez Sonafolio depuis l’onglet de réunion."],
  "capture-unavailable": ["Tab capture is unavailable. Reconnect from this tab.", "La capture est indisponible. Reconnectez cet onglet."],
  "capture-disconnected": ["Tab capture stopped. Reconnect this tab and check the microphone in Sonafolio.", "Capture interrompue. Reconnectez cet onglet et vérifiez le micro dans Sonafolio."],
  "audio-backpressure": ["The recorder could not keep up with tab audio. Reconnect this tab.", "L’enregistreur n’a pas pu suivre le son de l’onglet. Reconnectez cet onglet."],
  "stale-capture": ["Tab audio arrived too late. Reconnect this tab.", "Le son de l’onglet est arrivé trop tard. Reconnectez cet onglet."],
  "audio-binding-expired": ["The tab audio connection expired. Reconnect this tab.", "La connexion audio de l’onglet a expiré. Reconnectez cet onglet."],
  "invalid-pcm": ["The tab sent invalid or out-of-order audio. Reconnect this tab.", "Les données audio envoyées par l’onglet sont invalides ou désordonnées. Reconnectez l’onglet."],
  "capture-ended": ["Tab capture stopped.", "Capture de l’onglet arrêtée."],
  "headset-disconnected": ["Headset disconnected. Tab capture stopped.", "Casque déconnecté. Capture arrêtée."],
  "tab-audio-active": ["Tab audio connected", "Audio de l’onglet connecté"],
  "slides-active": ["Presentation capture connected", "Capture de présentation connectée"],
  "connecting": ["Connecting the tab…", "Connexion de l’onglet…"],
  "live-speakers-unavailable": ["Live speaker labels are unavailable.", "L’identification des intervenants en direct est indisponible."],
  "live-speakers-off": ["Live speaker labels are off for this recording.", "L’identification des intervenants en direct est désactivée pour cet enregistrement."],
  "live-speakers-keep-call-responsive": ["Sonafolio skipped live speaker labels to avoid slowing down the call.", "Sonafolio a désactivé l’identification en direct pour éviter de ralentir l’appel."],
  "capture-deferred": ["Recording audio. Transcription will start when the local model is ready.", "Enregistrement audio en cours. La transcription démarrera dès que le modèle local sera prêt."],
  "captions-live": ["Live transcript", "Transcription en direct"],
  "captions-paused": ["Transcription paused", "Transcription en pause"],
  "caption-gaps": ["Some speech may be missing from the live transcript.", "Il peut manquer des passages dans la transcription en direct."],
  "live-captions-fell-behind": ["Live captions fell behind and may have missed speech. Try a smaller model or record audio and transcribe it later.", "Le sous-titrage en direct a pris du retard et certains passages peuvent manquer. Essayez un modèle plus léger ou enregistrez l’audio pour le transcrire plus tard."],
  "captions-unavailable": ["Live transcription is unavailable.", "La transcription en direct est indisponible."],
  "companion-thinking": ["Working on this device…", "Calcul sur cet appareil…"],
  "companion-model-unavailable": ["Set up the local assistant.", "Configurez l’assistant local."],
  "companion-deferred": ["Waiting for transcription to catch up…", "En attente de la transcription…"],
  "companion-model-failed": ["The local assistant could not finish this request.", "L’assistant local n’a pas pu terminer cette demande."],
  "ask-unavailable": ["Wait for captured speech or for the current answer.", "Attendez la transcription ou la réponse en cours."],
  "desktop-busy": ["Sonafolio is busy. Try again.", "Sonafolio est occupé. Réessayez."],
  "waiting": ["Waiting for captured speech", "En attente de paroles transcrites"]
};
const status = code => {
  if (!code) return "";
  const pair = Object.hasOwn(statuses, code) && statuses[code];
  if (pair) return pair[fr ? 1 : 0];
  const split = code.indexOf(" / ");
  if (split >= 0) return fr ? code.slice(split + 3) : code.slice(0, split);
  return tr("Sonafolio couldn’t complete the request. Try again.", "Sonafolio n’a pas pu terminer cette action. Réessayez.");
};
const clock = ms => {
  const sec = Math.floor(ms / 1000);
  return `${String(Math.floor(sec / 60)).padStart(2, "0")}:${String(sec % 60).padStart(2, "0")}`;
};
const port = chrome.runtime.connect({ name: "meeting-panel" });
const pending = new Map();
let sequence = 0;
let connected = false;
let linked = false;
let showing = "prep";
let cursor = [0, 0];
const transcriptCaptions = [];
const transcriptAnchors = new Map();
let displayedParagraphs = [];
let speakerSnapshot;
let microphoneLabel;
let phase;
let captureMode;
let hidden = false;
let following = true;
let polling = false;
let disconnected = false;
let starting = false;
let mediaActive = false;
let noteBase = "";
let noteRevision = 0;
let noteReady = false;
let notesSaving = false;
let awaitingNoteReceipt = false;
let detachedDraft = false;
let conflict = false;
let questionPending = false;
let answerStatus;
let preview;
let startPoint;
let crop;
let lastRecap;
let lastAnswer;

function call(kind, fields = {}, maxWait = 5000) {
  return new Promise(resolve => {
    const request = ++sequence;
    const timer = setTimeout(() => {
      pending.delete(request);
      resolve({ ok: false, status: "app-unavailable" });
    }, maxWait);
    pending.set(request, reply => {
      clearTimeout(timer);
      resolve(reply);
    });
    try { port.postMessage({ request, kind, ...fields }); }
    catch {
      clearTimeout(timer);
      pending.delete(request);
      resolve({ ok: false, status: "tab-changed" });
    }
  });
}

port.onMessage.addListener(reply => {
  if (reply.request) {
    const resolve = pending.get(reply.request);
    pending.delete(reply.request);
    resolve?.(reply);
  } else if (reply.kind === "activity") {
    updateText(ui["audio-status"], status(reply.status));
  } else if (reply.kind === "media-ended") {
    mediaActive = false;
    updateText(ui["audio-status"], status(reply.status));
    controls();
  } else if (reply.kind === "preview") {
    const image = new Image();
    image.onload = () => {
      preview = image;
      ui.preview.width = image.naturalWidth;
      ui.preview.height = image.naturalHeight;
      ui.preview.hidden = false;
      crop = undefined;
      ui["confirm-crop"].disabled = true;
      drawCrop();
    };
    image.src = reply.src;
  }
});
port.onDisconnect.addListener(() => {
  disconnected = true;
  for (const resolve of pending.values()) resolve({ ok: false, status: "tab-changed" });
  pending.clear();
  ui["setup-status"].textContent = status("tab-changed");
  connected = linked = false;
  clearRecordingStatus();
  ui.workspace.hidden = ui.privacy.hidden = ui.setup.hidden = true;
  if (ui.note.value !== noteBase || awaitingNoteReceipt || conflict) {
    ui["copy-draft"].hidden = false;
    ui.workspace.hidden = hidden;
    ui.privacy.hidden = false;
    select("notes");
    for (const tab of ui.tabs.querySelectorAll("[data-view]")) tab.disabled = tab.dataset.view !== "notes";
    ui.note.readOnly = true;
    ui["note-status"].textContent = tr("Copy your unsaved changes before closing.", "Copiez vos modifications avant de fermer.");
    if (hidden) updateText(ui["setup-status"], revealNotesToCopy);
  }
});

function select(view) {
  showing = view;
  for (const button of ui.tabs.querySelectorAll("button")) {
    const active = button.dataset.view === view;
    button.setAttribute("aria-selected", String(active));
    button.tabIndex = active ? 0 : -1;
    ui[button.dataset.view + "-panel"].hidden = !active;
  }
  if (view === "transcript" && following) jump();
}
select("prep");
function updateModeHint() {
  const hints = {
    "audio-only": tr("Captures audio from this meeting tab and your microphone.", "Capture le son de cet onglet de réunion et votre micro."),
    "slides-audio": tr("Captures meeting audio, your microphone, and presentation changes from this tab.", "Capture le son de la réunion, votre micro et les changements de présentation de cet onglet."),
    slides: tr("Captures presentation changes from the active meeting tab.", "Capture les changements de présentation de l’onglet de réunion actif.")
  };
  ui["mode-hint"].textContent = hints[ui.mode.value] || "";
}
ui.mode.addEventListener("change", updateModeHint);
updateModeHint();
ui.tabs.addEventListener("click", event => {
  const button = event.target.closest("[data-view]");
  if (button) select(button.dataset.view);
});
ui.tabs.addEventListener("keydown", event => {
  const tabs = [...ui.tabs.querySelectorAll("button:not(:disabled)")];
  const index = tabs.indexOf(event.target);
  if (index < 0 || !["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
  event.preventDefault();
  const next = event.key === "Home" ? 0 : event.key === "End" ? tabs.length - 1
    : (index + (event.key === "ArrowRight" ? 1 : -1) + tabs.length) % tabs.length;
  select(tabs[next].dataset.view);
  tabs[next].focus();
});
ui.privacy.addEventListener("click", () => {
  hidden = !hidden;
  ui.workspace.hidden = hidden;
  ui.privacy.setAttribute("aria-expanded", String(!hidden));
  updateButtonLabel(ui.privacy, hidden ? tr("Show content", "Afficher le contenu") : tr("Hide content", "Masquer le contenu"));
  decorateButton(ui.privacy, hidden ? "show" : "hide");
  const prompt = ui["setup-status"].textContent;
  if (!hidden && (prompt === revealUnsavedNotes || prompt === revealNotesToCopy)) {
    updateText(ui["setup-status"], disconnected ? status("tab-changed") : "");
    select("notes");
  }
});

function controls() {
  const live = ["recording", "paused"].includes(phase);
  ui.setup.hidden = live;
  ui.controls.hidden = !live;
  const paused = phase === "paused";
  updateMediaControl(ui.pause, paused ? "resume" : "pause", paused ? tr("Resume", "Reprendre") : tr("Pause", "Pause"));
  ui.reconnect.hidden = !live || phase === "paused" || mediaActive || starting;
  ui["audio-status"].hidden = !live;
  ui["open-notebook"].hidden = phase !== "saved";
  ui["new-meeting"].hidden = phase !== "saved";
  ui["recording-status"].dataset.live = String(phase === "recording");
  ui["recording-status"].dataset.state = phase || "";
  ui.cues.hidden = !live || !mediaActive;
  ui.slides.hidden = !live || !mediaActive || captureMode === "audio-only";
}

function clearRecordingStatus() {
  phase = undefined;
  mediaActive = false;
  controls();
  updateRecordingStatus("");
  updateText(ui["source-name"], "");
  updateText(ui["audio-status"], "");
  ui["capture-input-status"].hidden = true;
}

function showDetachedDraft(draft, canDiscard) {
  if (draft?.after === undefined) return;
  detachedDraft = canDiscard;
  ui["copy-draft"].hidden = false;
  ui.workspace.hidden = hidden;
  ui.privacy.hidden = false;
  ui.note.value = draft.after;
  ui.note.readOnly = true;
  ui["tab-notes"].disabled = false;
  ui["use-saved"].hidden = !canDiscard;
  ui["retry-note"].hidden = true;
  ui["note-status"].textContent = tr("Unsaved draft. Copy it before opening a new meeting.", "Brouillon non enregistré. Copiez-le avant de démarrer une nouvelle réunion.");
  if (hidden) updateText(ui["setup-status"], revealUnsavedNotes);
  else select("notes");
}

async function hello() {
  const reply = await call("hello");
  if (disconnected) return;
  connected = reply.ok;
  ui.trust.hidden = reply.status !== "trust-required";
  ui.legacy.hidden = reply.ok || reply.companion === 1 || reply.status !== "invalid-message";
  ui.retry.hidden = reply.ok || !ui.trust.hidden;
  ui["desktop-install"].hidden = reply.status !== "host-missing";
  if (!reply.ok) {
    linked = false;
    clearRecordingStatus();
    ui.workspace.hidden = ui.privacy.hidden = true;
    const message = reply.status === "host-missing"
      ? tr("Chrome can’t find Sonafolio. If it’s installed, open Settings and choose Repair Chrome connection under Connections.", "Chrome ne trouve pas Sonafolio. Si l’application est installée, ouvrez ses paramètres. Dans Connexions, choisissez Réparer la connexion Chrome.")
      : reply.status === "trust-required"
        ? tr("Connect this Chrome profile, then approve it in the Sonafolio desktop app.", "Connectez ce profil Chrome, puis approuvez-le dans l’application Sonafolio.")
        : status(reply.status);
    updateText(ui["setup-status"], message);
    ui["start-form"].hidden = true;
    showDetachedDraft(reply.draft, true);
    return;
  }
  ui["setup-status"].textContent = "";
  linked = reply.status === "connected";
  if (!linked) {
    clearRecordingStatus();
    ui.workspace.hidden = ui.privacy.hidden = true;
  }
  const provider = reply.provider || "";
  updateText(ui["source-name"], provider);
  if (!linked) updateRecordingStatus(tr("Ready to record", "Prêt à enregistrer"));
  ui["start-form"].hidden = linked;
  updateButtonLabel(ui.start, reply.active ? tr("Connect to recording", "Connecter à l’enregistrement") : tr("Start recording", "Démarrer l’enregistrement"));
  const existing = ui.mode.querySelector('[value="slides"]');
  existing.disabled = !reply.active;
  if (existing.selected && existing.disabled) {
    ui.mode.value = "audio-only";
    updateModeHint();
  }
  if (reply.prep || linked) {
    ui.workspace.hidden = hidden;
    ui.privacy.hidden = false;
    ui.prep.textContent = reply.prep || tr("Choose a meeting in Agenda to see its prep notes.", "Choisissez une réunion dans Agenda pour voir sa fiche de préparation.");
    disableUnavailableTabs(!linked);
    if (!linked) select("prep");
  }
  if (linked && !noteReady) select(reply.view || "notes");
  if (!linked) showDetachedDraft(reply.draft, true);
}

function disableUnavailableTabs(idle) {
  for (const tab of ui.tabs.querySelectorAll("[data-view]")) tab.disabled = idle && tab.dataset.view !== "prep";
}

async function poll() {
  if (polling || disconnected) return;
  polling = true;
  try {
    if (!linked) {
      if (!starting) await hello();
      return;
    }
    const reply = await call("snapshot", { cursor, summary: showing === "summary" && !hidden && !document.hidden, view: showing });
    if (disconnected) return;
    if (!reply.ok) {
      ui["setup-status"].textContent = status(reply.status);
      ui["capture-input-status"].hidden = true;
      if (["session-needed", "trust-required"].includes(reply.status)) {
        linked = false;
        ui.workspace.hidden = true;
        await hello();
      }
      return;
    }
    if (awaitingNoteReceipt && !reply.draft) {
      awaitingNoteReceipt = false;
      ui["note-status"].textContent = tr("Saved on this device", "Enregistré sur cet appareil");
    }
    ui.hints.checked = !!reply.hints;
    ui.speakers.checked = !!reply.speakers;
    ui.auto.checked = !!reply.autoSlides;
    ui.pin.disabled = ui.auto.disabled = !reply.cropConfirmed;
    phase = reply.status;
    // Older desktop versions do not expose microphone controls.
    ui.microphone.hidden = typeof reply.micMuted !== "boolean";
    if (!ui.microphone.hidden) {
      ui.microphone.disabled = !!reply.micPending || changingMic;
      updateMediaControl(ui.microphone, reply.micMuted ? "mic-off" : "mic",
        reply.micMuted ? tr("Unmute in Sonafolio", "Réactiver le micro dans Sonafolio")
          : tr("Mute in Sonafolio", "Couper le micro dans Sonafolio"));
    }
    mediaActive = !!reply.capturing;
    captureMode = reply.mode || captureMode;
    if (reply.media) updateText(ui["audio-status"], status(reply.media));
    controls();
    const audio = ui["capture-input-status"];
    const states = reply.audioState;
    audio.hidden = !Array.isArray(states) || states.length !== 2;
    if (!audio.hidden) {
      const label = (state) => ({
        paused: tr("Paused", "En pause"),
        mute: tr("Muted", "Coupé"),
        stalled: tr("Signal interrupted", "Signal interrompu"),
        quiet: tr("Quiet", "Silencieux"),
        listening: tr("Listening", "En écoute"),
        waiting: tr("Waiting for audio", "En attente de son"),
      })[state] ?? tr("Unknown", "Inconnu");
      const mic = tr("Microphone: ", "Micro : ") + label(states[0]);
      const meeting = tr("Meeting audio: ", "Son de la réunion : ") + label(states[1]);
      const hint = states[1] === "quiet" && mediaActive && captureMode !== "slides" && phase === "recording"
        ? tr("If people are speaking, check that you can hear the tab.", "Si des personnes parlent, vérifiez que vous entendez le son de l’onglet.")
        : "";
      updateText(audio, [mic, meeting, hint].filter(Boolean).join("\n"));
    }
    if (phase === "saved" || phase === "saving") {
      updateRecordingStatus(phase === "saved" ? tr("Recording saved", "Enregistrement sauvegardé") : tr("Saving…", "Enregistrement…"));
      ui["start-form"].hidden = true;
      disableUnavailableTabs(true);
      const hasDraft = reply.draft?.after !== undefined;
      ui.workspace.hidden = hidden || !hasDraft;
      ui.privacy.hidden = !hasDraft;
      if (hasDraft) showDetachedDraft(reply.draft, phase === "saved");
      return;
    }
    if (!Array.isArray(reply.rows)) return;
    detachedDraft = false;
    ui.workspace.hidden = hidden;
    ui.privacy.hidden = false;
    disableUnavailableTabs(false);
    updateRecordingStatus(phase === "paused" ? tr("Paused", "En pause") : tr("Recording", "Enregistrement"), reply.elapsed);
    const captionStatus = reply.captionsFellBehind ? "live-captions-fell-behind" : reply.captionStatus;
    updateText(ui["caption-status"], [status(captionStatus), status(reply.speakerStatus)].filter(Boolean).join("\n"));
    ui.prep.textContent = reply.prep || tr("Choose a meeting in Agenda to see its prep notes.", "Choisissez une réunion dans Agenda pour voir sa fiche de préparation.");
    cursor = reply.cursor;
    appendTranscript(reply.rows, reply.speakerSpans, reply.micName);
    if (!noteReady || !notesSaving && !conflict && ui.note.value === noteBase
      || !notesSaving && !conflict && ui.note.value === reply.notes) {
      noteBase = reply.notes;
      noteRevision = reply.revision;
      if (ui.note.value !== reply.notes) ui.note.value = reply.notes;
    }
    if (!noteReady && reply.draft?.after !== undefined) {
      ui.note.value = reply.draft.after;
      if (reply.draft.before !== reply.notes || reply.draft.revision !== reply.revision) setConflict();
      else if (ui.note.value !== reply.notes) queueMicrotask(() => void saveNote());
    }
    noteReady = true;
    ui.note.readOnly = false;
    renderAssistant(reply, captionStatus);
  } finally { polling = false; }
}

function appendTranscript(rows, spans = [], micName = null) {
  const snapshot = JSON.stringify(spans);
  const speakersChanged = speakerSnapshot !== snapshot;
  if (!rows.length && !speakersChanged && microphoneLabel === micName) return;
  speakerSnapshot = snapshot;
  const microphoneChanged = microphoneLabel !== micName;
  microphoneLabel = micName;
  const list = ui.transcript;
  const listTop = list.getBoundingClientRect().top;
  const anchor = following ? null : [...list.children].find(entry => entry.getBoundingClientRect().bottom > listTop);
  const anchorOffset = anchor ? anchor.getBoundingClientRect().top - listTop : 0;
  const focusedAt = list.contains(document.activeElement) ? document.activeElement.dataset.at : undefined;
  for (const row of rows) transcriptCaptions.push({ ...row, speaker: row.speaker ?? undefined });
  if (speakersChanged && spans.length) {
    for (let index = transcriptCaptions.length - 1; index >= 0; index--) {
      const row = transcriptCaptions[index];
      if (!row.mic && row.speaker === undefined) {
        row.speaker = captionSpeaker(spans, row.atMs, row.endMs);
      }
    }
  }
  const paragraphs = transcriptParagraphs(transcriptCaptions);
  // A new chunk normally changes only the last paragraph. Leave earlier DOM
  // nodes in place so their scroll position and selection survive live updates.
  let first = 0;
  while (first < paragraphs.length && first < displayedParagraphs.length) {
    const next = paragraphs[first];
    const previous = displayedParagraphs[first];
    if ((next.mic && microphoneChanged) || next.text !== previous.text || next.mic !== previous.mic || next.speaker !== previous.speaker
        || next.starts.length !== previous.starts.length
        || !next.starts.every((at, index) => at === previous.starts[index])) break;
    first++;
  }
  for (const previous of displayedParagraphs.slice(first)) {
    const entry = list.children[first];
    for (const at of previous.starts) {
      if (transcriptAnchors.get(at) === entry) transcriptAnchors.delete(at);
    }
    entry.remove();
  }
  const entries = paragraphs.slice(first).map(row => {
    const entry = document.createElement("li");
    entry.dataset.at = row.starts[0];
    entry.tabIndex = -1;
    const label = document.createElement("time");
    const speaker = row.mic
      ? micName === null ? tr("Microphone", "Micro") : micName || tr("You", "Vous")
      : typeof row.speaker === "number" ? tr("Person ", "Personne ") + row.speaker
        : row.speaker || tr("Meeting", "Réunion");
    label.textContent = clock(row.starts[0]);
    const heading = document.createElement("div");
    heading.className = "transcript-heading";
    const name = document.createElement("strong");
    name.textContent = speaker;
    heading.append(name, label);
    entry.append(heading, document.createTextNode(row.text));
    for (const at of row.starts) {
      if (!transcriptAnchors.has(at)) transcriptAnchors.set(at, entry);
    }
    return entry;
  });
  list.append(...entries);
  displayedParagraphs = paragraphs;
  if (anchor) {
    const next = transcriptAnchors.get(Number(anchor.dataset.at));
    if (next) list.scrollTop += next.getBoundingClientRect().top - listTop - anchorOffset;
  }
  if (focusedAt !== undefined && !list.contains(document.activeElement)) {
    transcriptAnchors.get(Number(focusedAt))?.focus({ preventScroll: true });
  }
  if (following && showing === "transcript") jump();
}
function jump() {
  following = true;
  ui.transcript.scrollTop = ui.transcript.scrollHeight;
}
ui.jump.addEventListener("click", jump);
ui.transcript.addEventListener("scroll", () => {
  following = ui.transcript.scrollHeight - ui.transcript.clientHeight - ui.transcript.scrollTop < 35;
});

function items(list, rows) {
  const nodes = rows.map(row => {
    const li = document.createElement("li");
    li.textContent = row.text;
    if (row.at_ms !== null) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "citation";
      button.textContent = clock(row.at_ms);
      button.addEventListener("click", () => {
        following = false;
        select("transcript");
        const line = transcriptAnchors.get(Number(row.at_ms));
        line?.scrollIntoView({ block: "center" });
        line?.focus({ preventScroll: true });
      });
      li.append(button);
    }
    return li;
  });
  list.replaceChildren(...nodes);
}

function renderAssistant(reply, captionStatus) {
  const recap = JSON.stringify(reply.recap);
  const answer = JSON.stringify(reply.answer);
  if (recap !== lastRecap) { lastRecap = recap; items(ui.recap, reply.recap); }
  if (answer !== lastAnswer) { lastAnswer = answer; items(ui.answer, reply.answer); }
  const time = reply.recap.length ? tr("Captured through ", "Transcrit jusqu’à ") + clock(reply.through) : "";
  const captionWarning = ["capture-deferred", "caption-gaps", "live-captions-fell-behind"].includes(captionStatus)
    ? status(captionStatus) : "";
  updateText(ui["summary-status"], [time, status(reply.ai || (!time ? "waiting" : "")),
    captionWarning].filter(Boolean).join("\n"));
  if (reply.ai || reply.answered || reply.question) questionPending = !!reply.question || reply.ai === "companion-thinking";
  updateText(ui["answer-status"], status(reply.ai || answerStatus)
    || (reply.answered && !reply.answer.length ? tr("The captured speech does not answer this question.", "La transcription disponible ne permet pas de répondre.") : ""));
  ui.ask.disabled = questionPending;
  ui["ask-settings"].hidden = ui["summary-settings"].hidden = reply.ai !== "companion-model-unavailable";
}

ui["copy-draft"].addEventListener("click", async () => {
  const draft = ui.note.value;
  try {
    await navigator.clipboard.writeText(draft);
    if (ui.note.value === draft) {
      ui["copy-result"].textContent = tr("Draft copied", "Brouillon copié");
    }
  } catch {
    ui.note.focus();
    ui.note.select();
    ui["copy-result"].textContent = tr("Text selected. Use your keyboard to copy.", "Texte sélectionné. Copiez-le au clavier.");
  }
});

function setConflict() {
  ui["copy-draft"].hidden = false;
  conflict = true;
  ui["note-status"].textContent = tr("The saved notes changed. Your draft is still here.", "Les notes enregistrées ont changé. Votre brouillon est toujours ici.");
  ui["retry-note"].hidden = ui["use-saved"].hidden = false;
}
function clearConflict() {
  conflict = false;
  ui["copy-draft"].hidden = true;
  ui["copy-result"].textContent = "";
  ui["retry-note"].hidden = ui["use-saved"].hidden = true;
}
async function saveNote() {
  if (!noteReady || notesSaving || conflict || ui.note.value === noteBase) return;
  notesSaving = true;
  const after = ui.note.value;
  const reply = await call("notes", { before: noteBase, after, revision: noteRevision });
  notesSaving = false;
  if (disconnected) return;
  if (reply.ok) {
    ui["copy-draft"].hidden = true;
    ui["copy-result"].textContent = "";
    noteBase = after;
    noteRevision = reply.revision;
    awaitingNoteReceipt = !!reply.noteSession && reply.persistedRevision !== reply.revision;
    ui["note-status"].textContent = awaitingNoteReceipt
      ? tr("Saving…", "Enregistrement…")
      : tr("Saved on this device", "Enregistré sur cet appareil");
    if (ui.note.value !== noteBase) void saveNote();
    else if (ui["setup-status"].textContent === revealUnsavedNotes) updateText(ui["setup-status"], "");
  } else if (reply.status === "notes-conflict") {
    setConflict();
  } else {
    ui["note-status"].textContent = tr("Unsaved. Keep the panel open to retry or copy your text.", "Non enregistré. Gardez le panneau ouvert pour réessayer ou copier votre texte.");
    ui["copy-draft"].hidden = false;
    ui["retry-note"].hidden = false;
  }
}
ui.note.addEventListener("input", () => {
  if (!noteReady) return;
  ui["copy-result"].textContent = "";
  void call("draft", { before: noteBase, after: ui.note.value, revision: noteRevision });
  void saveNote();
});
ui.note.addEventListener("blur", () => void saveNote());
ui["retry-note"].addEventListener("click", async () => {
  const reply = await call("snapshot", { cursor, summary: false });
  if (!reply.ok || reply.notes === undefined) return;
  noteBase = reply.notes;
  noteRevision = reply.revision;
  clearConflict();
  await saveNote();
});
ui["use-saved"].addEventListener("click", async () => {
  if (detachedDraft && (await call("drop-draft")).ok) {
    detachedDraft = false;
    clearConflict();
    ui.note.value = noteBase = "";
    awaitingNoteReceipt = false;
    await poll();
    return;
  }
  const reply = await call("snapshot", { cursor, summary: false });
  if (!reply.ok || reply.notes === undefined) return;
  noteBase = ui.note.value = reply.notes;
  noteRevision = reply.revision;
  clearConflict();
  await call("drop-draft");
  ui["note-status"].textContent = "";
});

async function start(kind) {
  starting = true;
  ui.start.disabled = ui.reconnect.disabled = true;
  if (kind === "start" || !captureMode) captureMode = ui.mode.value;
  ui["setup-status"].textContent = status("connecting");
  const reply = await call(kind, { mode: captureMode, output: ui.output.value, allowDefault: ui["allow-default"].checked }, 100000);
  starting = false;
  ui.start.disabled = ui.reconnect.disabled = false;
  if (reply.ok) ui["setup-status"].textContent = "";
  await hello();
  if (!reply.ok) ui["setup-status"].textContent = status(reply.status);
  await poll();
}
ui["start-form"].addEventListener("submit", event => {
  event.preventDefault();
  void start("start");
});
ui.reconnect.addEventListener("click", () => void start("reconnect"));
ui.retry.addEventListener("click", () => void hello());
ui.trust.addEventListener("click", async () => {
  await call("trust");
  ui["setup-status"].textContent = status("trust-required");
});
ui.legacy.addEventListener("click", () => void call("legacy"));
let changingMic = false;
ui.microphone.addEventListener("click", async () => {
  if (changingMic || ui.controls.hidden || ui.microphone.hidden || ui.microphone.disabled) return;
  changingMic = ui.microphone.disabled = true;
  try {
    const reply = await call("microphone", { muted: ui.microphone.dataset.icon === "mic" });
    if (!reply.ok) updateText(ui["setup-status"], status(reply.status));
  } finally {
    changingMic = false;
    await poll();
  }
});

// Keep shortcuts scoped to the side panel. Never intercept the meeting tab.
document.addEventListener("keydown", event => {
  if (event.defaultPrevented || event.isComposing || event.repeat || event.altKey
      || !event.shiftKey || event.ctrlKey === event.metaKey || ui.controls.hidden) return;
  const key = event.key.toLowerCase();
  const control = key === "m" ? ui.microphone : key === "p" ? ui.pause : null;
  if (!control || control.hidden || control.disabled) return;
  event.preventDefault();
  control.click();
});

ui.pause.addEventListener("click", async () => {
  const resume = phase === "paused";
  ui.pause.disabled = true;
  const reply = await call(resume ? "resume" : "pause", {}, 20000);
  ui.pause.disabled = false;
  if (!reply.ok) ui["setup-status"].textContent = status(reply.status);
  await poll();
});
updateMediaControl(ui.stop, "stop", tr("Stop and save", "Arrêter et enregistrer"));
ui.stop.addEventListener("click", async () => {
  if (ui.stop.disabled) return;
  ui.stop.disabled = true;
  try {
    await saveNote();
    if (disconnected) return;
    if (notesSaving || ui.note.value !== noteBase) {
      ui["note-status"].textContent = tr("Save or copy your draft before stopping.", "Enregistrez ou copiez votre brouillon avant d’arrêter.");
      if (hidden) updateText(ui["setup-status"], revealUnsavedNotes);
      else select("notes");
      return;
    }
    const reply = await call("stop");
    if (disconnected) return;
    if (!reply.ok) {
      updateText(ui["setup-status"], status(reply.status));
      return;
    }
    updateText(ui["setup-status"], "");
    phase = "saving";
    updateRecordingStatus(tr("Saving…", "Enregistrement…"));
    controls();
  } finally {
    ui.stop.disabled = false;
  }
});
ui["open-notebook"].addEventListener("click", () => void call("open-notebook"));
ui["new-meeting"].addEventListener("click", async () => {
  const reply = await call("new-meeting");
  if (!reply.ok) {
    if (reply.status === "notes-conflict") updateText(ui["setup-status"], revealUnsavedNotes);
    return;
  }
  linked = noteReady = awaitingNoteReceipt = false;
  phase = undefined;
  cursor = [0, 0];
  displayedParagraphs = [];
  speakerSnapshot = microphoneLabel = undefined;
  transcriptCaptions.length = 0;
  transcriptAnchors.clear();
  ui.transcript.replaceChildren();
  lastRecap = lastAnswer = undefined;
  ui.recap.replaceChildren();
  ui.answer.replaceChildren();
  ui.note.value = noteBase = "";
  clearConflict();
  controls();
  await hello();
});
ui.agenda.addEventListener("click", () => void call("open-setup", { destination: "agenda" }));
for (const control of [ui["summary-settings"], ui["ask-settings"]]) {
  control.addEventListener("click", () => void call("open-setup", { destination: "settings" }));
}
ui["ask-form"].addEventListener("submit", async event => {
  event.preventDefault();
  if (questionPending) return;
  questionPending = true;
  ui.ask.disabled = true;
  const reply = await call("ask", { question: ui.question.value });
  if (reply.ok) { ui.question.value = ""; answerStatus = undefined; }
  else {
    answerStatus = reply.status;
    questionPending = false;
    ui.ask.disabled = false;
    updateText(ui["answer-status"], status(reply.status));
  }
});
ui["choose-output"].addEventListener("click", async () => {
  try {
    if (navigator.mediaDevices.selectAudioOutput) {
      const d = await navigator.mediaDevices.selectAudioOutput();
      ui.output.add(new Option(d.label, d.deviceId));
      ui.output.value = d.deviceId;
    } else {
      const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
      stream.getTracks().forEach(track => track.stop());
      for (const d of await navigator.mediaDevices.enumerateDevices()) {
        if (d.kind === "audiooutput" && ![...ui.output.options].some(option => option.value === d.deviceId)) {
          ui.output.add(new Option(d.label, d.deviceId));
        }
      }
    }
  } catch {
    ui["setup-status"].textContent = tr("Output selection cancelled.", "Sélection de sortie annulée.");
  }
});
ui["preview-button"].addEventListener("click", () => void call("slide-preview"));
function point(event) {
  const bounds = ui.preview.getBoundingClientRect();
  return { x: (event.clientX - bounds.left) * ui.preview.width / bounds.width,
    y: (event.clientY - bounds.top) * ui.preview.height / bounds.height };
}
function drawCrop() {
  const ctx = ui.preview.getContext("2d");
  ctx.drawImage(preview, 0, 0);
  if (crop) {
    ctx.strokeStyle = "#ff3636";
    ctx.lineWidth = 5;
    ctx.strokeRect(crop.x * ui.preview.width, crop.y * ui.preview.height, crop.width * ui.preview.width, crop.height * ui.preview.height);
  }
}
ui.preview.addEventListener("pointerdown", event => {
  startPoint = point(event);
  ui.preview.setPointerCapture(event.pointerId);
});
function drag(event) {
  if (!startPoint) return;
  crop = normalizedCrop(startPoint, point(event), ui.preview.width, ui.preview.height);
  ui["confirm-crop"].disabled = !crop;
  drawCrop();
}
ui.preview.addEventListener("pointermove", drag);
ui.preview.addEventListener("pointerup", event => { drag(event); startPoint = undefined; });
ui.preview.addEventListener("pointercancel", () => { startPoint = undefined; });
ui["confirm-crop"].addEventListener("click", async () => {
  if (!crop) return;
  const reply = await call("crop", { crop });
  if (reply.ok) ui.pin.disabled = ui.auto.disabled = false;
});
ui.pin.addEventListener("click", () => void call("pin"));
ui.auto.addEventListener("change", () => void call("auto-slides", { enabled: ui.auto.checked }));
for (const toggle of [ui.hints, ui.speakers]) toggle.addEventListener("change", () => {
  if (toggle === ui.speakers && ui.speakers.checked) ui.hints.checked = true;
  if (!ui.hints.checked) ui.speakers.checked = false;
  void call("hints", { hints: ui.hints.checked, speakers: ui.speakers.checked });
});

void poll();
setInterval(() => void poll(), 800);
