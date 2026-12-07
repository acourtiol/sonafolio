const HOST = "ai.sonafolio.meeting";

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
};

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
      this.#waiting.push({ message, deadline, resolve, reject });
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
    item.timer = setTimeout(() => this.close("bridge-timeout"), item.deadline);
    try { this.#port.postMessage(item.message); }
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
