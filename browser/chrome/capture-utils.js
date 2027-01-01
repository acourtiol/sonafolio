export const MAX_IMAGE_BYTES = 512 * 1024;

export function providerFor(address) {
  try {
    const url = new URL(address);
    if (url.protocol !== "https:" || url.port || url.username || url.password) return null;
    if (url.hostname === "meet.google.com" && url.pathname.replace(/\/$/, "").length <= 129 && /^\/[a-z]+-[a-z]+-[a-z]+\/?$/i.test(url.pathname)) {
      return "Google Meet";
    }
    if ((url.hostname === "zoom.us" || url.hostname.endsWith(".zoom.us"))
        && /^\/wc\/(?:[0-9]{9,11}\/(?:join|start)|join\/[0-9]{9,11})\/?$/.test(url.pathname)) {
      return "Zoom web";
    }
    return ["teams.microsoft.com", "teams.live.com", "teams.cloud.microsoft"].includes(url.hostname)
      ? "Teams web" : null;
  } catch { return null; }
}

export function normalizedCrop(start, end, width, height) {
  const left = Math.max(0, Math.min(start.x, end.x, width));
  const top = Math.max(0, Math.min(start.y, end.y, height));
  const right = Math.max(0, Math.min(Math.max(start.x, end.x), width));
  const bottom = Math.max(0, Math.min(Math.max(start.y, end.y), height));
  if (right - left < 32 || bottom - top < 32) return null;
  return { x: left / width, y: top / height, width: (right - left) / width, height: (bottom - top) / height };
}

export function difference(previous, next) {
  if (!previous || previous.length !== next.length) return 1;
  let total = 0;
  for (let i = 0; i < next.length; i++) total += Math.abs(previous[i] - next[i]);
  return total / (next.length * 255);
}

export function jpegPayload(dataUrl) {
  const prefix = "data:image/jpeg;base64,";
  if (!dataUrl.startsWith(prefix)) throw new Error("Expected JPEG capture.");
  const base64 = dataUrl.slice(prefix.length);
  const bytes = Math.floor(base64.length * 3 / 4) - (base64.endsWith("==") ? 2 : base64.endsWith("=") ? 1 : 0);
  if (bytes > MAX_IMAGE_BYTES) throw new Error("Slide exceeds 512 KiB. Choose a smaller region.");
  return base64;
}

// Slides remain the default. Unknown modes fail closed rather than selecting audio.
export function captureOptions(mode = "slides") {
  if (!["slides", "slides-audio", "audio-only"].includes(mode)) throw new Error("Unknown capture mode");
  return { audio: mode !== "slides", slides: mode !== "audio-only" };
}
export function audioPacketSamples(reply) { return reply?.audioPacketSamples === 800 ? 800 : 3200; }

export function pendingAudioPacketLimit(samples) {
  // Absorb short native-host scheduling stalls without allowing packets to
  // age past NativeChannel's one-second capture deadline. The total stays at
  // eight so the extension never overfills the native channel's waiting queue.
  return samples === 800 ? 8 : 4;
}

// Keeps timestamps/levels only; never retains or logs PCM or changes the audio source.
export class AudioInputActivity {
  constructor(now = 0) { this.startedAt = now; this.lastPacketAt = null; this.lastSoundAt = null; }
  observe(pcm, now) {
    const view = new DataView(pcm);
    let peak = 0;
    for (let offset = 0; offset + 1 < view.byteLength; offset += 2)
      peak = Math.max(peak, Math.abs(view.getInt16(offset, true)));
    this.lastPacketAt = now;
    if (peak >= 16) this.lastSoundAt = now; // Small nonzero device noise need not flicker the indicator.
  }
  describe(now) {
    if (now - (this.lastPacketAt ?? this.startedAt) > 2000)
      return "Waiting for audio from this tab. If sound does not return, stop capture and reconnect the tab. / En attente du signal audio de l’onglet. Si le son ne revient pas, arrêtez la capture et reconnectez l’onglet.";
    if (this.lastSoundAt !== null && now - this.lastSoundAt < 1500)
      return "Receiving this tab’s audio / Réception du son de l’onglet";
    if (now - (this.lastSoundAt ?? this.startedAt) >= 10000)
      return this.lastSoundAt === null
        ? "No sound from this tab yet. If people are speaking, check tab playback, then stop capture and reconnect the tab. / Aucun son reçu de cet onglet. Si des personnes parlent, vérifiez le son de l’onglet, puis arrêtez la capture et reconnectez-le."
        : "This tab is quiet. If you can hear the call, check tab playback, then stop capture and reconnect the tab. / Cet onglet est silencieux. Si vous entendez l’appel, vérifiez le son de l’onglet, puis arrêtez la capture et reconnectez-le.";
    return "Waiting for this tab’s audio. Pauses between speakers are normal. / En attente du son de l’onglet. Les pauses entre les interventions sont normales.";
  }
}

// Executed only in the explicitly selected meeting tab after activeTab permission.
export function meetingCue(showIndicator, includeHints, modeLabel, includeSpeaker) {
  let badge = document.getElementById("sonafolio-capture-indicator");
  if (!showIndicator) badge?.remove();
  if (showIndicator && !badge) {
    badge = document.createElement("div");
    badge.id = "sonafolio-capture-indicator";
    badge.textContent = "Sonafolio (" + modeLabel + ")";
    badge.setAttribute("role", "status");
    Object.assign(badge.style, {
      position: "fixed", top: "8px", right: "8px", zIndex: "2147483647",
      color: "white", background: "#9b1c1c", border: "2px solid white",
      borderRadius: "8px", padding: "6px 12px", font: "14px system-ui", pointerEvents: "none"
    });
    document.documentElement.appendChild(badge);
  }
  function visible(element) {
    if (element.closest("[hidden],[aria-hidden='true'],[inert]")) return false;
    const rect = element.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0 || rect.bottom <= 0 || rect.right <= 0 ||
        rect.top >= innerHeight || rect.left >= innerWidth) return false;
    for (let node = element; node; node = node.parentElement) {
      const style = getComputedStyle(node);
      if (style.display === "none" || style.visibility === "hidden" ||
          style.visibility === "collapse" || style.opacity === "0") return false;
    }
    return true;
  }
  const controls = [...document.querySelectorAll("button[aria-label]")].filter(visible);
  const labels = controls.map(button => button.getAttribute("aria-label") || "");
  const inCall = controls.some(button => /^(?:call-hangup|hangup-button|leave-meeting)$/.test(button.getAttribute("data-tid") || ""))
    || labels.some(label => /leave (?:the )?(?:call|meeting)|quitt(?:er|ez).*(?:appel|réunion)|^leave(?:\s*\(|$)|^quitter(?:\s*\(|$)/i.test(label));

  let speaker = null;
  if (inCall && includeSpeaker) {
    // These are optional adapters. Meet and Teams publish no stable speaker-tile DOM contract.
    const tileSelector = '[data-participant-id],[data-tid="participant-tile"],[data-tid="video-tile"],[data-tid="calling-participant-stream"]';
    const excluded = '[role="log"],[role="listbox"],[role="complementary"],[role="textbox"],[contenteditable="true"],[data-tid*="chat" i],[data-tid*="caption" i],[data-tid*="roster" i],[data-tid*="participant-list" i],[aria-label*="chat" i],[aria-label*="captions" i],[aria-label*="sous-titres" i],[aria-label="Participants" i],[aria-label="People" i]';
    const active = '[data-is-speaking="true"],[data-speaking="true"],[data-active-speaker="true"]';
    const candidates = document.querySelectorAll(active + ',[aria-label*="speaking" i],[aria-label*="parle" i],[aria-label*="parole" i]');
    const names = new Map();
    const tiles = new Set();
    let ambiguous = candidates.length > 512;
    const clean = value => {
      const name = value?.trim();
      return name && name.length <= 100 && !/\p{Cc}/u.test(name) &&
        !/(?:\bis speaking\b|\bspeaking\s*:|\bparle[.!]|\bprend la parole\b)/iu.test(name) &&
        !/^(?:you|me|vous|moi|unknown|inconnu|anonymous|anonyme|the meeting|la réunion)$/iu.test(name) ? name : null;
    };
    for (const element of candidates) {
      if (ambiguous) break;
      if (element.closest(excluded) || !visible(element)) continue;
      const label = (element.getAttribute("aria-label") || "").trim();
      if (label.length > 190) continue;
      const named = /^(?:(.+?) is speaking[.!]?|speaking\s*:\s*(.+?)|(.+?) (?:parle|prend la parole|est en train de parler)[.!]?)$/iu.exec(label);
      const tile = element.closest(tileSelector);
      const state = element.matches?.(active) || /^(?:speaking|en train de parler|prend la parole)[.!]?$/iu.test(label);
      if (!named && !(tile && state)) continue;
      const selfTile = tile?.matches('[data-is-self="true"],[data-self="true"]');
      let name = named ? clean(named[1] || named[2] || named[3]) : null;
      if (tile) {
        const direct = clean(tile.getAttribute("data-participant-name"));
        const labels = new Map();
        if (direct) labels.set(direct.toLowerCase(), direct);
        for (const node of tile.querySelectorAll('[data-participant-name],[data-tid="participant-display-name"],[data-tid="display-name"]')) {
          if (node.closest(tileSelector) !== tile || node.closest(excluded) || !visible(node)) continue;
          const value = clean(node.getAttribute("data-participant-name") || node.textContent);
          if (value) labels.set(value.toLowerCase(), value);
        }
        if (labels.size > 1 || (name && labels.size && !labels.has(name.toLowerCase()))) {
          ambiguous = true;
          break;
        }
        if (!name && labels.size === 1) name = labels.values().next().value;
      }
      if (!name || selfTile) { ambiguous = true; break; }
      names.set(name.toLowerCase(), name);
      if (tile) tiles.add(tile);
      ambiguous = names.size > 1 || tiles.size > 1;
    }
    if (!ambiguous && names.size === 1) speaker = names.values().next().value;
  }
  if (!includeHints) return { inCall, hint: null, speaker };
  const hints = [];
  // Match a single self-control, never a participant action or a substring
  // (for example, "activer" is also part of "désactiver").
  const microphone = [];
  if (inCall) for (const button of controls) {
    if (button.closest('[data-participant-id],[data-tid="participant-tile"],[role="log"],[role="listbox"],[role="complementary"],[data-tid*="roster" i]')) continue;
    const label = button.getAttribute("aria-label").replace(/\s*\([^()]*\)\s*$/u, "").trim();
    if (/^(?:turn on microphone|unmute(?: my)? (?:microphone|mic|audio)|(?:ré)?activer (?:le|mon) micro(?:phone)?)$/iu.test(label)) microphone.push(true);
    if (/^(?:turn off microphone|mute(?: my)? (?:microphone|mic|audio)|(?:désactiver|couper) (?:le|mon) micro(?:phone)?)$/iu.test(label)) microphone.push(false);
  }
  const meetingMuted = microphone.length === 1 ? microphone[0] : undefined;
  if (meetingMuted) hints.push("Microphone appears muted / Micro coupé");
  if (labels.some(label => /stop presenting|stop sharing|arrêter la présentation|arrêter le partage/i.test(label))) hints.push("Presentation controls visible / Présentation visible");
  return { inCall, meetingMuted, hint: hints.join(", ").slice(0, 180) || null, speaker };
}
