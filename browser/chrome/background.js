import { captureOptions, meetingCue, providerFor } from "./capture-utils.js";
import { mediaReplyStatus, NativeChannel, nativeStatus } from "./native-channel.js";

const sessions = new Map();
let capturing;
let offscreen;
let creating;
let releasing;
let profile;
const base = chrome.runtime.getURL("");
const control = new NativeChannel();
const media = new NativeChannel(reason => {
  if (capturing) void release(capturing, transportFailure(reason));
});

function transportFailure(reason) {
  return Object.hasOwn(nativeStatus, reason) || reason === "bridge-busy" || reason === "stale-capture"
    ? reason : "capture-disconnected";
}

chrome.action.onClicked.addListener(tab => {
  if (tab.id === undefined || !providerFor(tab.url)) {
    if (tab.id !== undefined) void chrome.action.setBadgeText({ tabId: tab.id, text: "?" });
    return;
  }
  let session = sessions.get(tab.id);
  if (!session || session.url !== tab.url) {
    session = { id: tab.id, url: tab.url, document: crypto.randomUUID(), view: null };
    sessions.set(tab.id, session);
  }
  const path = `companion.html#${session.document}`;
  void chrome.sidePanel.setOptions({ tabId: tab.id, path, enabled: true }).catch(() => {});
  // The open call must run in the toolbar action gesture, before any await.
  void chrome.sidePanel.open({ tabId: tab.id }).catch(() => openLegacy(tab.id));
});

function openLegacy(tabId) {
  return chrome.windows.create({
    url: chrome.runtime.getURL(`capture.html?tab=${tabId}`), type: "popup",
    width: 900, height: 800, focused: true
  });
}

async function profileKey() {
  profile ??= (async () => {
    await chrome.storage.local.setAccessLevel({ accessLevel: "TRUSTED_CONTEXTS" });
    const data = await chrome.storage.local.get("companionProfile");
    if (data.companionProfile) return data.companionProfile;
    const value = crypto.randomUUID();
    await chrome.storage.local.set({ companionProfile: value });
    return value;
  })().catch(error => { profile = undefined; throw error; });
  return profile;
}

async function command(session, kind, payload = {}) {
  const reply = await control.send({
    companion: 1, profile: await profileKey(), document: session.document,
    url: session.url, ticket: session.ticket, kind, ...payload
  });
  if (reply.ticket) {
    session.ticket = reply.ticket;
    session.controlTimer ??= setInterval(() => {
      void command(session, "heartbeat").then(reply => {
        if (["saved", "session-needed", "trust-required"].includes(reply.status)) {
          clearInterval(session.controlTimer);
          session.controlTimer = undefined;
          if (reply.status !== "saved") session.ticket = undefined;
        }
      }).catch(() => {});
    }, 3500);
  }
  return { ...reply, provider: providerFor(session.url) };
}

function captureCommand(session, kind, payload = {}, deadline) {
  return media.send({
    version: 1, url: session.url, bindingToken: session.binding?.bindingToken,
    sessionId: session.binding?.sessionId, kind, ...payload
  }, deadline);
}

async function selectedTab(session, requireActive = true) {
  const tab = await chrome.tabs.get(session.id);
  if ((requireActive && !tab.active) || tab.url !== session.url || sessions.get(session.id) !== session) {
    throw new Error("tab-changed");
  }
}

async function cue(session, show) {
  const [reply] = await chrome.scripting.executeScript({
    target: { tabId: session.id }, func: meetingCue,
    args: [show, show && !!session.hints, session.mode === "slides" ? "Presentation" : "Tab audio", show && !!session.speakers]
  });
  return reply?.result;
}

chrome.runtime.onConnect.addListener(port => {
  if (port.sender?.id !== chrome.runtime.id) return;
  if (port.name === "capture-media" && port.sender.url === base + "offscreen.html") {
    offscreen = port;
    port.onMessage.addListener(message => offscreenMessage(port, message));
    port.onDisconnect.addListener(() => {
      if (offscreen !== port) return;
      offscreen = undefined;
      if (capturing) void release(capturing, "capture-disconnected");
    });
    return;
  }
  if (port.name !== "meeting-panel" || !port.sender.url?.startsWith(base + "companion.html#")) return;
  const nonce = new URL(port.sender.url).hash.slice(1);
  const session = [...sessions.values()].find(session => session.document === nonce);
  if (!session) return;
  session.view = port;
  port.onMessage.addListener(async message => {
    try {
      if (session.view !== port) return;
      await selectedTab(session, message.kind !== "draft");
      if (session.view !== port) return;
      const reply = await panelCommand(session, message);
      port.postMessage({ request: message.request, ...reply });
    } catch (error) {
      try { port.postMessage({ request: message.request, ok: false, status: error.message }); } catch {}
    }
  });
  port.onDisconnect.addListener(() => {
    if (session.view === port) session.view = null;
  });
});

async function panelCommand(session, message) {
  switch (message.kind) {
    case "hello":
    case "trust":
      return { ...(await command(session, message.kind)), view: session.lastView, draft: session.draft };
    case "snapshot": {
      if (["notes", "prep", "transcript", "summary", "ask"].includes(message.view)) session.lastView = message.view;
      const reply = await command(session, "snapshot", {
        cursor: message.cursor,
        summary: !!message.summary
      });
      const receipt = session.noteReceipt;
      if (receipt && reply.noteSession === receipt.noteSession && reply.persistedRevision === receipt.revision) {
        if (session.draft?.after === receipt.after && session.draft.revision === receipt.revision) session.draft = undefined;
        session.noteReceipt = undefined;
      }
      return { ...reply, media: session.media, capturing: capturing === session && !!session.binding,
        mode: session.mode, draft: session.draft, hints: !!session.hints, speakers: !!session.speakers,
        cropConfirmed: !!session.cropConfirmed, autoSlides: !!session.autoSlides };
    }
    case "draft":
      session.draft = { before: message.before, after: message.after, revision: message.revision };
      return { ok: true };
    case "drop-draft":
      session.draft = undefined;
      session.noteReceipt = undefined;
      return { ok: true };
    case "notes": {
      const draft = { before: message.before, after: message.after, revision: message.revision };
      session.draft ??= draft;
      const reply = await command(session, "notes", draft);
      if (reply.ok && session.draft?.before === draft.before && session.draft.revision === draft.revision) {
        if (reply.noteSession) session.noteReceipt = { after: draft.after, revision: reply.revision, noteSession: reply.noteSession };
        if (session.draft.after === draft.after && !reply.noteSession) session.draft = undefined;
        else {
          session.draft.before = draft.after;
          session.draft.revision = reply.revision;
        }
      }
      return reply;
    }
    case "ask":
      return command(session, "ask", { question: message.question });
    case "open-notebook":
      return command(session, message.kind);
    case "new-meeting": {
      if (session.draft) return { ok: false, status: "notes-conflict" };
      const reply = await command(session, "detach");
      if (reply.ok) {
        session.ticket = undefined;
        session.lastView = undefined;
        session.draft = undefined;
      }
      return reply;
    }
    case "open-setup":
      return command(session, message.kind, { destination: message.destination });
    case "microphone":
      if (typeof message.muted !== "boolean") return { ok: false, status: "unsupported-command" };
      return command(session, "microphone", { muted: message.muted });
    case "pause":
    case "stop":
      if (capturing === session) await release(session, "capture-ended", false);
      return command(session, message.kind);
    case "resume": {
      const resumed = await command(session, "resume");
      if (!resumed.ok || !session.mode || capturing || releasing) return resumed;
      // Resume is explicit approval to recapture the same tab in the same mode.
      await selectedTab(session);
      return start(session, { kind: "reconnect" });
    }
    case "start":
    case "reconnect":
      if (message.kind === "start" && !session.ticket && session.draft) {
        return { ok: false, status: "notes-conflict" };
      }
      if (capturing || releasing) return { ok: false, status: "another-meeting" };
      return start(session, message);
    case "legacy":
      await openLegacy(session.id);
      return { ok: true };
    case "slide-preview":
    case "crop":
    case "pin":
    case "auto-slides":
      if (capturing !== session || !session.binding || !offscreen) return { ok: false, status: "capture-unavailable" };
      offscreen.postMessage({ ...message, generation: session.capture });
      return { ok: true };
    case "hints":
      session.hints = !!message.hints;
      session.speakers = session.hints && !!message.speakers;
      if (!session.speakers && session.binding && session.speakerLive) {
        session.speakerLive = false;
        await captureCommand(session, "speaker-clear", { captureAgeMs: 0 });
      }
      return { ok: true };
    default:
      return { ok: false, status: "unsupported-command" };
  }
}

async function ensureMedia() {
  creating ??= (async () => {
    if (offscreen) return;
    const contexts = await chrome.runtime.getContexts({
      contextTypes: ["OFFSCREEN_DOCUMENT"], documentUrls: [base + "offscreen.html"]
    });
    if (!contexts.length) await chrome.offscreen.createDocument({
      url: "offscreen.html", reasons: ["USER_MEDIA"],
      justification: "Keep approved meeting tab capture and audio playback running when its panel is closed"
    });
    for (let attempt = 0; !offscreen && attempt < 30; attempt++) {
      await new Promise(resolve => setTimeout(resolve, 50));
    }
    if (!offscreen) throw new Error("capture-unavailable");
  })().finally(() => { creating = undefined; });
  return creating;
}

async function start(session, message) {
  const reconnect = message.kind === "reconnect";
  const mode = reconnect ? session.mode : message.mode;
  const options = captureOptions(mode);
  const generation = crypto.randomUUID();
  session.capture = generation;
  session.cropConfirmed = session.autoSlides = false;
  session.startedMedia = false;
  session.startingFresh = false;
  session.mode = mode;
  session.output = message.output || session.output || "default";
  if (!reconnect) session.allowDefault = !!message.allowDefault;
  session.media = "connecting";
  capturing = session;
  const current = () => capturing === session && session.capture === generation;
  try {
    if (!(await cue(session, false))?.inCall) throw new Error("join-first");
    const info = await command(session, "hello");
    if (!info.ok) throw new Error(info.status);
    if (!reconnect && info.active) {
      const requested = await command(session, "start", { mode });
      if (!requested.ok) throw new Error(requested.status);
      await waitForSession(session, current);
    }
    await selectedTab(session);
    await ensureMedia();
    if (!current()) throw new Error("tab-changed");
    const streamId = await chrome.tabCapture.getMediaStreamId({ targetTabId: session.id });
    await new Promise((resolve, reject) => {
      const timeout = setTimeout(() => { session.mediaReady = undefined; reject(new Error("capture-unavailable")); }, 8000);
      session.mediaReady = error => {
        clearTimeout(timeout);
        session.mediaReady = undefined;
        if (error) reject(new Error(error));
        else resolve();
      };
      offscreen.postMessage({ kind: "acquire", generation, streamId, options, output: session.output, allowDefault: session.allowDefault });
    });
    if (!current()) throw new Error("tab-changed");
    if (!session.ticket) {
      session.startingFresh = !reconnect && !info.active;
      const requested = await command(session, "start", { mode });
      if (!requested.ok) throw new Error(requested.status);
      if (!current() && session.ticket) await command(session, "detach");
      await waitForSession(session, current);
    }
    if (!current()) throw new Error("tab-changed");
    let approval;
    for (let attempt = 0; current() && attempt < 32; attempt++) {
      approval = await command(session, "bind");
      if (approval.ok && approval.approval) break;
      if (["trust-required", "session-needed"].includes(approval.status)) break;
      await new Promise(resolve => setTimeout(resolve, 250));
    }
    if (!current() || !approval?.approval) throw new Error("capture-unavailable");
    const bound = await captureCommand(session, "pair-approved", { bindingToken: approval.approval });
    if (!bound.ok) throw new Error(mediaReplyStatus(bound));
    if (!current()) {
      await media.send({ version: 1, kind: "stop", url: session.url, bindingToken: bound.bindingToken, sessionId: bound.sessionId });
      throw new Error("tab-changed");
    }
    session.binding = bound;
    session.supportsMeetingMute = approval.meetingMute === true;
    const audio = options.audio ? await captureCommand(session, "audio-start", {}, 5000) : {};
    if (options.audio && !audio.ok) throw new Error(mediaReplyStatus(audio));
    if (!current()) throw new Error("tab-changed");
    offscreen.postMessage({ kind: "produce", generation, samples: audio.audioPacketSamples });
    session.media = options.audio ? "tab-audio-active" : "slides-active";
    await chrome.action.setBadgeText({ tabId: session.id, text: "REC" });
    session.timer = setInterval(() => void heartbeat(session), 1000);
    return { ok: true, status: session.media };
  } catch (error) {
    if (current()) await release(session, error.message);
    return { ok: false, status: error.message };
  }
}

async function waitForSession(session, current) {
  for (let attempt = 0; attempt < 110 && current(); attempt++) {
    await command(session, "hello");
    if (session.ticket) return;
    await new Promise(resolve => setTimeout(resolve, 700));
  }
  throw new Error("approval-needed");
}

async function heartbeat(session) {
  if (session.checking || capturing !== session || !session.binding) return;
  const generation = session.capture;
  const current = () => capturing === session && session.capture === generation && session.binding;
  session.checking = true;
  try {
    const reply = await captureCommand(session, "status");
    if (!current()) return;
    if (!reply.ok) return await release(session, mediaReplyStatus(reply));
    const meeting = await cue(session, true);
    if (!current()) return;
    // Continue following the bound call if the user closes the side panel.
    if (session.hints && session.supportsMeetingMute) {
      await command(session, "meeting-mute", { muted: meeting?.meetingMuted ?? null });
      if (!current()) return;
    }
    session.missingControls = meeting?.inCall ? 0 : (session.missingControls || 0) + 1;
    if (session.missingControls >= 3) return await retire(session, "call-ended");
    if (meeting?.hint && meeting.hint !== session.lastHint) {
      session.lastHint = meeting.hint;
      await captureCommand(session, "hint", { hint: meeting.hint });
      if (!current()) return;
    }
    if (session.speakers && meeting?.speaker) {
      const speaker = await captureCommand(session, "speaker", { name: meeting.speaker, captureAgeMs: 0 });
      if (current()) session.speakerLive = speaker.ok;
    } else if (session.speakerLive) {
      session.speakerLive = false;
      await captureCommand(session, "speaker-clear", { captureAgeMs: 0 });
    }
  } catch (error) {
    if (current()) await release(session, transportFailure(error.message));
  } finally { session.checking = false; }
}

function offscreenMessage(port, message) {
  const session = capturing;
  if (offscreen !== port || !session || session.capture !== message.generation) return;
  if (message.kind === "ready") {
    session.mediaReady?.(message.error);
    return;
  }
  if (message.kind === "slide-settings") {
    session.cropConfirmed = message.cropConfirmed;
    session.autoSlides = message.autoSlides;
    return;
  }
  if (message.kind === "ended") {
    void release(session, message.status);
    return;
  }
  if (message.kind === "preview" || message.kind === "activity") {
    if (message.kind === "activity") session.media = message.status;
    try { session.view?.postMessage(message); } catch {}
    return;
  }
  if (!session.binding || !["audio", "slide", "pinned"].includes(message.kind)) return;
  const payload = message.kind === "audio"
    ? { pcmBase64: message.pcmBase64, sequence: message.sequence, sampleOffset: message.sampleOffset, captureAgeMs: message.captureAgeMs }
    : { imageBase64: message.imageBase64, width: message.width, height: message.height, captureAgeMs: message.captureAgeMs };
  void captureCommand(session, message.kind, payload).then(reply => {
    if (capturing !== session || session.capture !== message.generation) return;
    if (!reply.ok && reply.status !== "rate-limited") void release(session, mediaReplyStatus(reply));
    else {
      if (reply.ok && message.kind === "audio") session.startedMedia = true;
      port.postMessage({ kind: "ack", generation: message.generation, mediaKind: message.kind });
    }
  }).catch(error => {
    if (capturing === session && session.capture === message.generation) {
      void release(session, transportFailure(error.message));
    }
  });
}

async function release(session, reason = "capture-ended", abortUnconfirmed = true) {
  if (capturing !== session) return releasing;
  releasing = stopCapture(session, reason, abortUnconfirmed);
  try { await releasing; }
  finally { releasing = undefined; }
}

async function stopCapture(session, reason, abortUnconfirmed) {
  if (capturing !== session) return;
  const generation = session.capture;
  capturing = undefined;
  session.capture = undefined;
  clearInterval(session.timer);
  session.media = reason;
  session.mediaReady?.(reason);
  session.speakerLive = false;
  session.cropConfirmed = session.autoSlides = false;
  const abortStartup = abortUnconfirmed && session.startingFresh && !session.startedMedia && session.ticket;
  session.startingFresh = false;
  try { offscreen?.postMessage({ kind: "stop", generation }); } catch {}
  try { session.view?.postMessage({ kind: "media-ended", status: reason }); } catch {}
  void chrome.action.setBadgeText({ tabId: session.id, text: "" }).catch(() => {});
  void cue(session, false).catch(() => {});
  media.discardWaiting();
  if (session.binding) {
    const stopped = captureCommand(session, "stop");
    session.binding = undefined;
    await stopped.catch(() => {});
  }
  media.close();
  if (abortStartup) {
    await command(session, "detach").catch(() => {});
    session.ticket = undefined;
    clearInterval(session.controlTimer);
    session.controlTimer = undefined;
  }
  await creating?.catch(() => {});
  if (offscreen) await chrome.offscreen.closeDocument().catch(() => {});
}

async function retire(session, reason) {
  if (sessions.get(session.id) !== session) return;
  sessions.delete(session.id);
  clearInterval(session.controlTimer);
  session.controlTimer = undefined;
  await release(session, reason);
  try { session.view?.disconnect(); } catch {}
  if (session.ticket) await command(session, "detach").catch(() => {});
  await chrome.sidePanel.setOptions({ tabId: session.id, enabled: false }).catch(() => {});
}

chrome.tabs.onUpdated.addListener((tabId, change) => {
  const session = sessions.get(tabId);
  if (session && (change.status === "loading" || change.url && change.url !== session.url)) {
    void retire(session, "tab-changed");
  }
});
chrome.tabs.onRemoved.addListener(tabId => {
  const session = sessions.get(tabId);
  if (session) void retire(session, "tab-closed");
});
