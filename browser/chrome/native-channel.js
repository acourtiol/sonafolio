const HOST = "ai.sonafolio.meeting";
const MAX_PCM_AGE_MS = 1000;

const nativeErrors = {
  "access to the specified native messaging host is forbidden": "host-forbidden",
  "specified native messaging host not found": "host-missing",
  "failed to start native messaging host": "host-start-failed",
  "native host has exited": "bridge-disconnected",
};

export function nativeErrorCode(message) {
  const key = String(message ?? "").trim().toLowerCase().replace(/\.$/, "");
  return Object.hasOwn(nativeErrors, key) ? nativeErrors[key] : "bridge-disconnected";
}

export const nativeStatus = {
  "host-forbidden": [
    "Chrome can’t connect to this version of Sonafolio. Update the desktop app, then open Settings → Connections → Repair Chrome connection.",
    "Chrome ne peut pas se connecter à cette version de Sonafolio. Mettez à jour l’application de bureau, puis ouvrez Paramètres → Connexions → Réparer la connexion Chrome.",
  ],
  "host-missing": [
    "Open Sonafolio and choose Settings → Connections → Add to Chrome.",
    "Ouvrez Sonafolio, puis choisissez Paramètres → Connexions → Ajouter à Chrome.",
  ],
  "host-start-failed": [
    "Chrome couldn’t start the Sonafolio connection. Open Sonafolio and try again.",
    "Chrome n’a pas pu établir la connexion. Ouvrez Sonafolio et réessayez.",
  ],
  "bridge-disconnected": [
    "The connection to Sonafolio was interrupted. Try again.",
    "La connexion à Sonafolio a été interrompue. Réessayez.",
  ],
  "bridge-timeout": [
    "Sonafolio did not respond in time. Reconnect this tab.",
    "Sonafolio n’a pas répondu à temps. Reconnectez cet onglet.",
  ],
  "bridge-connect-failed": [
    "Chrome could not reach the recorder. After updating Sonafolio, restart Chrome or use Repair Chrome connection, then reconnect this tab.",
    "Chrome n’a pas pu joindre l’enregistreur. Après la mise à jour, redémarrez Chrome ou utilisez Réparer la connexion Chrome, puis reconnectez cet onglet.",
  ],
  "bridge-send-failed": [
    "The recorder stopped receiving tab audio. Check the recording in Sonafolio, then reconnect this tab.",
    "L’enregistreur ne reçoit plus le son de l’onglet. Vérifiez l’enregistrement dans Sonafolio, puis reconnectez cet onglet.",
  ],
  "bridge-reply-failed": [
    "The recorder’s response was interrupted. Check the recording in Sonafolio, then reconnect this tab.",
    "La réponse de l’enregistreur a été interrompue. Vérifiez l’enregistrement dans Sonafolio, puis reconnectez cet onglet.",
  ],
};

export function mediaReplyStatus(reply) {
  if (reply.status !== "app-unavailable") return reply.status;
  switch (reply.bridgeFailure) {
    case "connect": return "bridge-connect-failed";
    case "send": return "bridge-send-failed";
    case "reply": return "bridge-reply-failed";
    default: return "capture-disconnected";
  }
}

export function nativeConnectionError(message, french) {
  const code = nativeErrorCode(message);
  if (message) console.warn("Sonafolio native messaging:", message);
  return new Error(nativeStatus[code][french ? 1 : 0]);
}

// Native messaging preserves order. Give media and UI independent ports so a
// loading view or large note edit cannot run ahead of PCM in the same queue.
export class NativeChannel {
  #port;
  #waiting = [];
  #current;

  constructor(disconnected) {
    this.disconnected = disconnected;
  }

  send(message, deadline = 3500) {
    if (this.#waiting.length >= 8) return Promise.reject(new Error("bridge-busy"));
    return new Promise((resolve, reject) => {
      this.#waiting.push({ message, deadline, resolve, reject, queuedAt: performance.now() });
      this.#pump();
    });
  }

  #pump() {
    if (this.#current || !this.#waiting.length) return;
    if (!this.#port) {
      try {
        const port = chrome.runtime.connectNative(HOST);
        this.#port = port;
        port.onMessage.addListener(reply => {
          if (this.#port !== port || !this.#current) return;
          const item = this.#current;
          this.#current = undefined;
          clearTimeout(item.timer);
          item.resolve(reply);
          this.#pump();
        });
        port.onDisconnect.addListener(() => {
          const message = chrome.runtime.lastError?.message;
          if (this.#port === port) this.#fail(message);
        });
      } catch (error) {
        this.#fail(error.message);
        return;
      }
    }
    const item = this.#current = this.#waiting.shift();
    let message = item.message;
    if (message.kind === "audio" && Number.isInteger(message.captureAgeMs)) {
      // Include time queued behind an earlier audio packet or an image. An
      // expired packet ends this binding rather than creating a sequence gap.
      const captureAgeMs = message.captureAgeMs + Math.ceil(performance.now() - item.queuedAt);
      if (captureAgeMs > MAX_PCM_AGE_MS) {
        this.close("stale-capture");
        return;
      }
      message = { ...message, captureAgeMs };
    }
    item.timer = setTimeout(() => this.close("bridge-timeout"), item.deadline);
    try { this.#port.postMessage(message); }
    catch (error) { this.#fail(error.message); }
  }

  #fail(message) {
    if (message) console.warn("Sonafolio native messaging:", message);
    this.close(nativeErrorCode(message));
  }

  discardWaiting(reason = "capture-ended") {
    for (const item of this.#waiting.splice(0)) item.reject(new Error(reason));
  }

  close(reason = "bridge-closed") {
    const port = this.#port;
    this.#port = undefined;
    const pending = this.#current;
    this.#current = undefined;
    if (pending) {
      clearTimeout(pending.timer);
      pending.reject(new Error(reason));
    }
    this.discardWaiting(reason);
    port?.disconnect();
    this.disconnected?.(reason);
  }
}
