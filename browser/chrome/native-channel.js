const HOST = "ai.sonafolio.meeting";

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
          const message = chrome.runtime.lastError?.message || "bridge-disconnected";
          if (this.#port === port) this.close(message);
        });
      } catch (error) {
        this.close(error.message);
        return;
      }
    }
    const item = this.#current = this.#waiting.shift();
    item.timer = setTimeout(() => this.close("bridge-timeout"), item.deadline);
    try { this.#port.postMessage(item.message); }
    catch (error) { this.close(error.message); }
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
