export const MAX_IMAGE_BYTES = 512 * 1024;

export function providerFor(address) {
  try {
    const url = new URL(address);
    if (url.protocol !== "https:" || url.port || url.username || url.password) return null;
    if (url.hostname === "meet.google.com" && /^\/[a-z]{3}-[a-z]{4}-[a-z]{3}\/?$/.test(url.pathname)) {
      return "Google Meet";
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
      return "Waiting for tab audio packets. If this continues, stop and pair again. / En attente des paquets audio. Si cela persiste, arrêtez et reconnectez l’onglet.";
    if (this.lastSoundAt !== null && now - this.lastSoundAt < 1500)
      return "Receiving this tab’s sound / Son de cet onglet reçu";
    if (now - (this.lastSoundAt ?? this.startedAt) >= 10000)
      return this.lastSoundAt === null
        ? "No sound received from this tab yet. Silence may be normal. If people are speaking, check this tab’s playback, then stop and pair again. / Aucun son reçu de cet onglet. Le silence peut être normal. Si des personnes parlent, vérifiez l’écoute puis arrêtez et reconnectez l’onglet."
        : "This tab is quiet. If you hear speech but this stays quiet, check playback, then stop and pair again. / Cet onglet est silencieux. Si vous entendez des voix, vérifiez l’écoute puis arrêtez et reconnectez l’onglet.";
    return "Waiting for this tab’s sound — silence is normal between speakers / En attente du son de cet onglet — le silence entre les interventions est normal";
  }
}
