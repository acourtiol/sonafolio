// Real isolated Chromium extension/tabCapture qualification against synthetic calls.
// Requires Node 22+, Python 3 and agent-browser. No real meeting or user profile is opened.
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { mkdtemp, mkdir, cp, readFile, writeFile, copyFile, chmod, rename, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import assert from "node:assert/strict";

// Synthetic oscillators may be audible on the host despite a requested null device.
// Never start an audio/browser process without an explicit operator gesture.
const companionSilent = process.argv.includes("--companion-silent");
const slidesSilent = process.argv.includes("--slides-silent");
if (!slidesSilent && !companionSilent && !process.argv.includes("--allow-audio")) {
  console.error("Not started. This test generates synthetic meeting tones that may be audible. Run silent unit tests instead, or explicitly pass --allow-audio when playback is authorized.");
  process.exit(2);
}
const privatePulse = process.argv.includes("--private-pulse");
if (privatePulse && !process.env.PULSE_SERVER?.startsWith("unix:")) {
  console.error("--private-pulse requires an explicitly configured private Unix PULSE_SERVER.");
  process.exit(2);
}

const run = promisify(execFile);
const here = dirname(fileURLToPath(import.meta.url));
let extension = resolve(here, "..");
const id = "dpcehelioamjefefinbbbmmglebpobae";
const root = await mkdtemp(join(tmpdir(), "sonafolio-browser-smoke-"));
const profile = join(root, "profile");
const hostManifest = join(profile, "NativeMessagingHosts", "ai.sonafolio.meeting.json");
const controlFile = join(profile, "control.json");
const session = "sonafolio-smoke-" + process.pid;
const measurements = [];
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
let cdp;

async function ab(...args) {
  // Windows npm shims are .cmd files. Keep test arguments out of a shell.
  const cli = process.env.SONAFOLIO_TEST_BROWSER_CLI;
  const command = cli ? process.execPath : "agent-browser";
  const argv = ["--session", session, ...args];
  if (cli) argv.unshift(cli);
  const { stdout } = await run(command, argv, { maxBuffer: 8 * 1024 * 1024 });
  return stdout.trim();
}

class Protocol {
  constructor(url) {
    this.socket = new WebSocket(url);
    this.sequence = 0;
    this.pending = new Map();
    this.handlers = new Map();
    this.ready = new Promise((resolve, reject) => {
      this.socket.addEventListener("open", resolve, { once: true });
      this.socket.addEventListener("error", reject, { once: true });
    });
    this.socket.addEventListener("message", event => {
      const message = JSON.parse(event.data);
      if (message.id) {
        const request = this.pending.get(message.id);
        this.pending.delete(message.id);
        clearTimeout(request?.timeout);
        if (message.error) request?.reject(new Error(JSON.stringify(message.error)));
        else request?.resolve(message.result);
      } else {
        for (const handler of this.handlers.get(message.method) || []) void handler(message.params, message.sessionId);
      }
    });
  }
  async call(method, params = {}, sessionId) {
    await this.ready;
    return new Promise((resolve, reject) => {
      const id = ++this.sequence;
      const timeout = setTimeout(() => { this.pending.delete(id); reject(new Error("CDP timeout " + method)); }, 15000);
      this.pending.set(id, { resolve, reject, timeout });
      this.socket.send(JSON.stringify({ id, method, params, sessionId }));
    });
  }
  on(method, callback) {
    if (!this.handlers.has(method)) this.handlers.set(method, []);
    this.handlers.get(method).push(callback);
  }
}

async function evaluate(sessionId, expression) {
  const result = await cdp.call("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true, userGesture: true }, sessionId);
  if (result.exceptionDetails) throw new Error(JSON.stringify(result.exceptionDetails));
  return result.result.value;
}
async function waitFor(sessionId, expression, description, milliseconds = 10000) {
  const deadline = Date.now() + milliseconds;
  while (Date.now() < deadline) {
    if (await evaluate(sessionId, expression)) return;
    await sleep(100);
  }
  throw new Error("Timed out waiting for " + description + ": " + await evaluate(sessionId, "globalThis.document?.body?.innerText || ''"));
}
async function click(sessionId, selector) {
  const box = await evaluate(sessionId, `(()=>{const e=document.querySelector(${JSON.stringify(selector)});e.scrollIntoView({block:'center'});const r=e.getBoundingClientRect();return {x:r.x+r.width/2,y:r.y+r.height/2}})()`);
  await cdp.call("Input.dispatchMouseEvent", { type: "mousePressed", ...box, button: "left", clickCount: 1 }, sessionId);
  await cdp.call("Input.dispatchMouseEvent", { type: "mouseReleased", ...box, button: "left", clickCount: 1 }, sessionId);
}
async function targets() { return (await cdp.call("Target.getTargets")).targetInfos; }
async function attach(targetId) { return (await cdp.call("Target.attachToTarget", { targetId, flatten: true })).sessionId; }
async function control(sessionId, paused = false, legacyPackets = false, companion = {}) {
  await writeControl({ sessionId, paused, legacyPackets, ...companion });
}
async function writeControl(settings) {
  const next = join(profile, "control.next.json");
  await writeFile(next, JSON.stringify(settings));
  await rename(next, controlFile);
}
async function events() {
  try { return (await readFile(join(profile, "events.jsonl"), "utf8")).trim().split("\n").filter(Boolean).map(JSON.parse); }
  catch { return []; }
}

async function callPage(url) {
  const targetId = (await cdp.call("Target.createTarget", { url: "about:blank" })).targetId;
  const sessionId = await attach(targetId);
  await cdp.call("Fetch.enable", { patterns: [{ urlPattern: "http*://*/*" }] }, sessionId);
  await cdp.call("Page.navigate", { url }, sessionId);
  await waitFor(sessionId, "Boolean(document.getElementById('stage'))", "synthetic call");
  if (!companionSilent && !slidesSilent) await click(sessionId, "#tone");
  return { targetId, sessionId };
}

async function companion(targetId) {
  await cdp.call("Target.activateTarget", { targetId });
  const source = (await targets()).find(target => target.targetId === targetId);
  const tabs = (await cdp.call("Target.getTargets", { filter: [{ type: "tab", exclude: false }] })).targetInfos;
  const tab = tabs.find(tab => tab.url === source.url);
  await cdp.call("Extensions.triggerAction", { id, targetId: tab?.targetId ?? targetId });
  if (!companionSilent) {
    for (let i = 0; i < 50; i++) {
      const panel = (await targets()).find(target => target.url.includes("/companion.html"));
      if (panel) {
        const panelId = await attach(panel.targetId);
        await waitFor(panelId, "!document.getElementById('legacy').hidden", "older host fallback");
        await click(panelId, "#legacy");
        break;
      }
      if ((await targets()).some(target => target.url.includes("/capture.html"))) break;
      await sleep(100);
    }
  }
  for (let i = 0; i < 50; i++) {
    const target = (await targets()).find(target => target.url.startsWith(`chrome-extension://${id}/capture.html`));
    if (target) {
      const sessionId = await attach(target.targetId);
      await waitFor(sessionId, "Boolean(document.getElementById('code'))", "companion controls");
      return { targetId: target.targetId, sessionId };
    }
    await sleep(100);
  }
  throw new Error("Extension action did not open a companion.");
}

async function openMeetingPanel(targetId) {
  await cdp.call("Target.activateTarget", { targetId });
  // Activating a new target can overlap the previous tab's side-panel teardown.
  const sourceSession = await attach(targetId);
  try {
    await waitFor(sourceSession, "document.visibilityState === 'visible'", "meeting tab activation");
  } finally {
    await cdp.call("Target.detachFromTarget", { sessionId: sourceSession });
  }
  const source = (await targets()).find(target => target.targetId === targetId);
  // Chrome can list the unpacked extension before installing its action listener.
  // Wait for that listener before sending the synthetic toolbar click.
  const workerUrl = `chrome-extension://${id}/background.js`;
  let worker;
  for (let attempt = 0; attempt < 100; attempt++) {
    worker = (await targets()).find(t => t.type === "service_worker" && t.url === workerUrl);
    if (worker) break;
    await sleep(100);
  }
  assert.ok(worker, "The meeting extension worker is running");
  const workerSession = await attach(worker.targetId);
  await waitFor(workerSession, "Boolean(globalThis.chrome?.sidePanel && globalThis.chrome?.action?.onClicked?.hasListeners())", "extension toolbar listener");
  const tabs = (await cdp.call("Target.getTargets", { filter: [{ type: "tab", exclude: false }] })).targetInfos;
  const tab = tabs.find(tab => tab.url === source.url);
  await cdp.call("Extensions.triggerAction", { id, targetId: tab?.targetId ?? targetId });
  const panelUrl = `chrome-extension://${id}/`;
  for (let i = 0; i < 50; i++) {
    const path = await evaluate(workerSession, `(async () => {
      const tab = (await chrome.tabs.query({active: true})).find(tab => tab.url === ${JSON.stringify(source.url)});
      return tab && (await chrome.sidePanel.getOptions({tabId: tab.id})).path;
    })()`);
    const panel = (await targets()).find(target => path && target.url === panelUrl + path);
    if (panel) {
      const sessionId = await attach(panel.targetId);
      await waitFor(sessionId, "Boolean(document.getElementById('trust'))", "side panel document loaded");
      return { targetId: panel.targetId, sessionId };
    }
    await sleep(100);
  }
  throw new Error("Toolbar did not open the meeting side panel: " + JSON.stringify(await targets()));
}

async function activatePanelControl(panel, selector) {
  // Side-panel coordinates can move as Chrome lays out a newly opened panel.
  const activated = await evaluate(panel.sessionId, `(() => {
    const control = document.querySelector(${JSON.stringify(selector)});
    if (!control?.checkVisibility() || control.matches(":disabled")) return false;
    control.click();
    return true;
  })()`);
  assert.ok(activated, "Visible, enabled side-panel control: " + selector);
}

async function exerciseCompanion() {
  await control("companion-silent", false, false, { fault: { delayMs: 160, sequence: 4 } });
  const manifest = JSON.parse(await readFile(hostManifest, "utf8"));
  await rm(hostManifest);
  const source = await callPage("https://meet.google.com/abc-defg-hij");
  let panel = await openMeetingPanel(source.targetId);
  await waitFor(panel.sessionId, "!document.getElementById('desktop-install').hidden && document.getElementById('setup-status').textContent.includes('Repair Chrome connection')", "missing desktop host offers installation and repair");
  await writeFile(hostManifest, JSON.stringify({ ...manifest, allowed_origins: ["chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/"] }));
  await waitFor(panel.sessionId, "document.getElementById('desktop-install').hidden && !document.getElementById('retry').hidden && document.getElementById('setup-status').textContent.includes('Update the desktop app')", "forbidden host offers update and repair");
  await writeFile(hostManifest, JSON.stringify(manifest));
  await waitFor(panel.sessionId, "Boolean(document.querySelector('#tab-notes .tab-icon svg'))", "shared pictogram navigation");
  assert.equal(await evaluate(panel.sessionId, "getComputedStyle(document.documentElement).getPropertyValue('--selected').trim() !== ''"), true, "shared companion palette is loaded");
  await waitFor(panel.sessionId, "!document.getElementById('trust').hidden", "desktop trust action");
  await activatePanelControl(panel, "#trust");
  await waitFor(panel.sessionId, "!document.getElementById('start-form').hidden", "ready to start");
  assert.ok((await evaluate(panel.sessionId, "document.getElementById('mode-hint').textContent")).includes("microphone"), "capture mode explains its sources before Start");
  await waitFor(panel.sessionId, "!document.getElementById('workspace').hidden && ['notes','transcript','summary','ask'].every(name => document.getElementById('tab-' + name).disabled)", "only Prep is available before recording");
  await evaluate(panel.sessionId, "document.getElementById('tab-prep').focus()");
  await cdp.call("Input.dispatchKeyEvent", {
    type: "rawKeyDown", key: "ArrowRight", code: "ArrowRight", windowsVirtualKeyCode: 39,
  }, panel.sessionId);
  assert.equal(await evaluate(panel.sessionId, "document.activeElement.id"), "tab-prep", "arrow keys skip disabled tabs");
  await control("companion-silent", false, false, { rejectPair: true });
  await activatePanelControl(panel, "#start");
  await waitFor(panel.sessionId, "!document.getElementById('start-form').hidden && !document.getElementById('start').disabled", "failed binding returns to the Start form");
  const bindingEvents = await events();
  assert.ok(bindingEvents.some(event => event.kind === "bind" && event.fixtureAccepted));
  assert.ok(bindingEvents.some(event => event.kind === "pair-approved" && event.fixtureStatus === "approval-expired"));
  assert.ok(bindingEvents.some(event => event.kind === "detach" && event.fixtureAccepted));
  const afterFailure = JSON.parse(await readFile(join(profile, "companion.json"), "utf8"));
  assert.equal(afterFailure.phase, "ready", "binding rejection detached the newly started recorder");
  await control("companion-silent", false, false, { fault: { delayMs: 160, sequence: 4 } });
  await activatePanelControl(panel, "#start");
  await waitFor(panel.sessionId, "document.getElementById('recording-status').dataset.live === 'true' && document.getElementById('reconnect').hidden", "active tab audio capture");
  assert.deepEqual(await evaluate(panel.sessionId, `['pause', 'stop'].map(id => {
    const control = document.getElementById(id);
    return [control.getAttribute('aria-label'), control.querySelector('.action-icon')?.dataset.icon,
      getComputedStyle(control.querySelector('.media-label')).display];
  })`), [["Pause", "pause", "none"], ["Stop and save", "stop", "none"]]);
  const delayedDeadline = Date.now() + 5000;
  const passedDelay = async () => (await events()).some(event => event.kind === "audio" && event.fixtureAccepted && event.sequence === 8);
  while (Date.now() < delayedDeadline && !await passedDelay()) await sleep(50);
  if (!await passedDelay()) {
    const packets = (await events()).filter(event => event.kind === "audio").slice(-12)
      .map(({ sequence, captureAgeMs, fixtureReceivedMs, fixtureStatus }) =>
        ({ sequence, captureAgeMs, fixtureReceivedMs, status: fixtureStatus }));
    const status = await evaluate(panel.sessionId, "document.getElementById('setup-status')?.textContent");
    assert.fail("Audio remains ordered after a 160 ms native delay. " + JSON.stringify({ status, packets }));
  }
  const settings = JSON.parse(await readFile(controlFile, "utf8"));
  delete settings.fault;
  await writeControl(settings);
  await waitFor(panel.sessionId, "innerWidth > 0", "visible side-panel viewport");
  await evaluate(panel.sessionId, "document.fonts.ready.then(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true)))))");
  const layout = await evaluate(panel.sessionId, `({
    width: innerWidth, content: document.documentElement.scrollWidth,
    overflow: [...document.querySelectorAll("body *")].filter(el => el.getBoundingClientRect().right > innerWidth).map(el => [el.id || el.tagName, el.getBoundingClientRect().right]).slice(0, 10)
  })`);
  assert.ok(layout.content <= layout.width, "live companion fits the side panel " + JSON.stringify(layout));
  await evaluate(panel.sessionId, "document.getElementById('tab-notes').focus()");
  await cdp.call("Input.dispatchKeyEvent", {
    type: "rawKeyDown", key: "ArrowRight", code: "ArrowRight", windowsVirtualKeyCode: 39,
  }, panel.sessionId);
  await waitFor(panel.sessionId, "document.getElementById('tab-prep').getAttribute('aria-selected') === 'true'", "keyboard navigation to Prep");
  await activatePanelControl(panel, "#tab-notes");
  await activatePanelControl(panel, "#microphone");
  await waitFor(panel.sessionId, "document.getElementById('microphone').dataset.icon === 'mic-off'", "microphone muted");
  await evaluate(panel.sessionId, "document.dispatchEvent(new KeyboardEvent('keydown', {key:'M', ctrlKey:true, shiftKey:true}))");
  await waitFor(panel.sessionId, "document.getElementById('microphone').dataset.icon === 'mic'", "microphone restored via shortcut");
  await control("companion-silent", false, false, { durableNotes: true });
  await evaluate(panel.sessionId, `(()=>{const note=document.getElementById('note');note.value='Fixture private note';note.dispatchEvent(new Event('input'));})()`);
  await waitFor(panel.sessionId, "!document.getElementById('capture-input-status').hidden && document.getElementById('capture-input-status').textContent.includes('Meeting audio: Quiet')", "separate microphone and meeting audio status");
  await waitFor(panel.sessionId, "document.getElementById('note-status').textContent.includes('Saving')", "accepted notes await their durable receipt");
  await control("companion-silent", false, false, { durableNotes: true, persistNotes: true });
  await waitFor(panel.sessionId, "document.getElementById('note-status').textContent.includes('Saved')", "private note acknowledgement");
  await activatePanelControl(panel, "#tab-summary");
  await waitFor(panel.sessionId, "document.getElementById('recap').textContent.includes('Synthetic recap')", "local recap");
  await activatePanelControl(panel, ".citation");
  await waitFor(panel.sessionId, "document.getElementById('transcript').textContent.includes('Synthetic speech')", "cited transcript");
  const worker = (await targets()).find(target => target.type === "service_worker" && target.url === `chrome-extension://${id}/background.js`);
  assert.ok(worker, "The meeting extension worker is running");
  const workerSession = await attach(worker.targetId);
  const tabId = await evaluate(workerSession, "(async()=> (await chrome.tabCapture.getCapturedTabs())[0]?.tabId)()");
  assert.ok(Number.isInteger(tabId), "Chrome reports an active captured tab");
  await evaluate(workerSession, `chrome.sidePanel.close({tabId:${tabId}})`);
  await sleep(1500);
  assert.equal(await evaluate(workerSession, "(async()=> (await chrome.tabCapture.getCapturedTabs())[0]?.status)()"), "active");
  panel = await openMeetingPanel(source.targetId);
  await waitFor(panel.sessionId, "document.getElementById('note')?.value === 'Fixture private note'", "restored private note");
  await activatePanelControl(panel, "#pause");
  await waitFor(panel.sessionId, "document.getElementById('recording-status').dataset.state === 'paused' && document.querySelector('#pause .action-icon')?.dataset.icon === 'resume'", "paused recording with Resume control");
  assert.equal(await evaluate(panel.sessionId, "document.getElementById('pause').getAttribute('aria-label')"), "Resume");
  await waitFor(workerSession, "(async()=> !(await chrome.tabCapture.getCapturedTabs()).some(tab => ['active', 'pending'].includes(tab.status)) && !(await chrome.runtime.getContexts({contextTypes:['OFFSCREEN_DOCUMENT']})).length)()", "capture stopped");
  await activatePanelControl(panel, "#pause");

  await waitFor(workerSession, "(async()=> (await chrome.tabCapture.getCapturedTabs()).some(tab => tab.status === 'active'))()", "tab captured after Resume");
  await control("companion-silent", false, false, { rejectNotes: true, rejectStop: true });
  await activatePanelControl(panel, "#tab-notes");
  await evaluate(panel.sessionId, `(()=>{const note=document.getElementById('note');note.value='Unsent private draft';note.dispatchEvent(new Event('input'));})()`);
  await waitFor(panel.sessionId, "!document.getElementById('use-saved').hidden", "fixture note conflict");
  await activatePanelControl(panel, "#tab-prep");
  await activatePanelControl(panel, "#privacy");
  await waitFor(panel.sessionId, "document.getElementById('workspace').hidden && document.getElementById('privacy').getAttribute('aria-expanded') === 'false' && document.querySelector('#privacy .action-icon')?.dataset.icon === 'show'", "private workspace collapsed");
  await activatePanelControl(panel, "#stop");
  await waitFor(panel.sessionId, "document.getElementById('setup-status').textContent.includes('Show content') && document.getElementById('workspace').hidden", "stopping keeps the unsaved draft hidden");
  await activatePanelControl(panel, "#privacy");
  await waitFor(panel.sessionId, "document.getElementById('tab-notes').getAttribute('aria-selected') === 'true' && !document.getElementById('workspace').hidden && !document.getElementById('setup-status').textContent && document.getElementById('privacy').getAttribute('aria-expanded') === 'true' && document.querySelector('#privacy .action-icon')?.dataset.icon === 'hide'", "show content takes the user to the draft and clears the prompt");
  await activatePanelControl(panel, "#use-saved");
  await waitFor(panel.sessionId, "document.getElementById('note').value === 'Fixture private note'", "discard fixture draft");
  await activatePanelControl(panel, "#stop");
  await waitFor(panel.sessionId, "document.getElementById('setup-status').textContent.includes('busy') && !document.getElementById('stop').disabled", "a failed stop offers a retry");
  await control("companion-silent");
  await activatePanelControl(panel, "#stop");
  await waitFor(panel.sessionId, "!document.getElementById('open-notebook').hidden", "saved notebook");
  await waitFor(workerSession, "(async()=> !(await chrome.tabCapture.getCapturedTabs()).some(tab => ['active', 'pending'].includes(tab.status)) && !(await chrome.runtime.getContexts({contextTypes:['OFFSCREEN_DOCUMENT']})).length)()", "capture stopped");
  const zoom = await callPage("https://app.zoom.us/wc/123456789/join");
  panel = await openMeetingPanel(zoom.targetId);
  await waitFor(panel.sessionId, "!document.getElementById('start-form').hidden", "Zoom web start");
  assert.ok(!(await evaluate(panel.sessionId, "document.body.innerText")).includes("Fixture private note"));
  await waitFor(panel.sessionId, "document.querySelector('#start .action-icon svg') && !document.getElementById('start').disabled", "Zoom web controls ready");
  await activatePanelControl(panel, "#start");
  await waitFor(workerSession, "(async()=> (await chrome.tabCapture.getCapturedTabs()).some(tab => tab.status === 'active'))()", "Zoom web tab captured");
  await cdp.call("Page.navigate", { url: "about:blank" }, zoom.sessionId);
  await waitFor(workerSession, "(async()=> !(await chrome.tabCapture.getCapturedTabs()).some(tab => ['active', 'pending'].includes(tab.status)) && !(await chrome.runtime.getContexts({contextTypes:['OFFSCREEN_DOCUMENT']})).length)()", "navigation revoked capture");
  const recovery = await callPage("https://meet.google.com/xyz-abcd-efg");
  panel = await openMeetingPanel(recovery.targetId);
  await waitFor(panel.sessionId, "!document.getElementById('start-form').hidden && document.querySelector('#start .action-icon svg')", "ready to start recovery fixture");
  await activatePanelControl(panel, "#start");
  await waitFor(panel.sessionId, "document.getElementById('recording-status').dataset.state === 'recording'", "recovery fixture recording");
  await activatePanelControl(panel, "#pause");
  await waitFor(panel.sessionId, "document.getElementById('recording-status').dataset.state === 'paused'", "recovery fixture paused");
  await control("companion-silent", false, false, { requireTrust: true });
  await waitFor(panel.sessionId, "['setup','trust'].every(id => !document.getElementById(id).hidden) && ['controls','workspace','privacy'].every(id => document.getElementById(id).hidden)", "approval visible after losing profile trust");
  console.log("Chrome companion passed silent fixture: trust, keyboard navigation, Start, notes, citations, close/reopen, privacy and draft recovery, Pause, Resume, Stop retry, Zoom web, and navigation/trust revocation.");
}

async function selectCrop(sessionId) {
  await evaluate(sessionId, "document.getElementById('preview').scrollIntoView({block:'center'})");
  // Select what the user actually sees. tabCapture may letterbox a source viewport.
  const box = await evaluate(sessionId, `(()=>{
    const canvas=document.getElementById('preview'), r=canvas.getBoundingClientRect();
    const pixels=canvas.getContext('2d').getImageData(0,0,canvas.width,canvas.height).data;
    let left=canvas.width,top=canvas.height,right=0,bottom=0;
    for(let y=0;y<canvas.height;y+=4)for(let x=0;x<canvas.width;x+=4){
      const i=(y*canvas.width+x)*4;
      if(pixels[i]<100&&pixels[i+1]>120&&pixels[i+2]<150){left=Math.min(left,x);right=Math.max(right,x);top=Math.min(top,y);bottom=Math.max(bottom,y)}
    }
    return {x:r.x,y:r.y,width:r.width,height:r.height,left:(left+16)/canvas.width,right:(right-16)/canvas.width,top:(top+16)/canvas.height,bottom:(bottom-16)/canvas.height};
  })()`);
  assert.ok(box.right > box.left && box.bottom > box.top, "Visible synthetic slide must be present in preview");
  const start = { x: box.x + box.width * box.left, y: box.y + box.height * box.top };
  const end = { x: box.x + box.width * box.right, y: box.y + box.height * box.bottom };
  await cdp.call("Input.dispatchMouseEvent", { type: "mousePressed", ...start, button: "left", clickCount: 1 }, sessionId);
  await cdp.call("Input.dispatchMouseEvent", { type: "mouseMoved", ...end, button: "left", buttons: 1 }, sessionId);
  await cdp.call("Input.dispatchMouseEvent", { type: "mouseReleased", ...end, button: "left", clickCount: 1 }, sessionId);
  if (slidesSilent) {
    await activatePanelControl({ sessionId }, "#confirm-crop");
    return;
  }
  await waitFor(sessionId, "!document.getElementById('confirm').disabled", "crop confirmation");
  await click(sessionId, "#confirm");
}

function toneAmplitude(pcm, hz) {
  let real = 0, imaginary = 0;
  const samples = pcm.length / 2;
  for (let i = 0; i < samples; i++) {
    const value = pcm.readInt16LE(i * 2) / 32768;
    const phase = 2 * Math.PI * hz * i / 16000;
    real += value * Math.cos(phase); imaginary += value * Math.sin(phase);
  }
  return 2 * Math.hypot(real, imaginary) / samples;
}

async function playbackState(sessionId) {
  return evaluate(sessionId, `(()=>{
    const audio = window.__capturePlaybackElement;
    if (!audio?.srcObject) return [];
    return [{paused:audio.paused,currentTime:audio.currentTime,sinkId:audio.sinkId,active:audio.srcObject.active,
      tracks:audio.srcObject.getAudioTracks().map(track=>({readyState:track.readyState,muted:track.muted,enabled:track.enabled}))}];
  })()`);
}

async function exercise(name, url, mode, termination, legacyPackets = false) {
  const audio = mode !== "slides";
  const withSlides = mode !== "audio-only";
  const firstEvent = (await events()).length;
  let firstPcmByte = 0;
  try { firstPcmByte = (await readFile(join(profile, name + ".pcm"))).length; } catch { }
  const runEvents = async () => (await events()).slice(firstEvent).filter(event => event.sessionId === name);
  await control(name, false, legacyPackets, { active: slidesSilent });
  const source = await callPage(url);
  const unrelated = audio ? await callPage("https://meet.google.com/zzz-yyyy-xxx?hz=880") : null;
  if (slidesSilent) {
    const panel = await openMeetingPanel(source.targetId);
    const sid = panel.sessionId;
    await waitFor(sid, "!document.getElementById('trust').hidden || !document.getElementById('start-form').hidden", "trust or ready");
    if (await evaluate(sid, "!document.getElementById('trust').hidden")) await activatePanelControl(panel, "#trust");
    await waitFor(sid, "!document.getElementById('start-form').hidden", "ready");
    await evaluate(sid, "document.getElementById('mode').value='slides';document.getElementById('mode').dispatchEvent(new Event('change'))");
    await activatePanelControl(panel, "#start");
    await waitFor(sid, "!document.getElementById('slides').hidden", "presentation controls");
    await evaluate(sid, "document.getElementById('slides').open=true");
    await activatePanelControl(panel, "#preview-button");
    await waitFor(sid, "!document.getElementById('preview').hidden", "preview");
    assert.ok(!(await runEvents()).some(e => e.fixtureFile));
    await selectCrop(sid);
    await waitFor(sid, "!document.getElementById('auto').disabled", "crop approved");
    if (!(await evaluate(sid, "document.getElementById('auto').checked"))) await activatePanelControl(panel, "#auto");
    await sleep(3200);
    await activatePanelControl(panel, "#pin");
    await sleep(500);
    await evaluate(source.sessionId, "changeSlide('#2060ff')");
    await sleep(3200);
    const frames = (await runEvents()).filter(e => e.fixtureFile);
    assert.ok(frames.filter(e => e.kind === 'slide').length >= 2, JSON.stringify(frames));
    assert.ok(frames.some(e => e.kind === 'pinned'));
    measurements.push({ name, frames: frames.length });
    await activatePanelControl(panel, "#stop");
    await waitFor(sid, "!document.getElementById('open-notebook').hidden", "saved presentation");
    await cdp.call("Target.closeTarget", { targetId: source.targetId });
    for (let attempt = 0; attempt < 50; attempt++) {
      if (!(await targets()).some(t => t.targetId === panel.targetId || t.targetId === source.targetId)) break;
      await sleep(100);
    }
    return;
  }
  const capture = await companion(source.targetId);
  await evaluate(capture.sessionId, "document.getElementById('code').value='ABCD1234'");
  await evaluate(capture.sessionId, `(() => {
    const picker = document.getElementById('capture-mode'); picker.value=${JSON.stringify(mode)}; picker.dispatchEvent(new Event('change'));
    const gum = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices);
    navigator.mediaDevices.getUserMedia = async constraints => {
      const stream = await gum(constraints);
      window.captureRequest = { videoRequested: constraints.video !== false, tracks: stream.getTracks().map(t => t.kind) };
      return stream;
    };
    const play = HTMLMediaElement.prototype.play;
    window.__capturePlaybackElement = null;
    HTMLMediaElement.prototype.play = function(...args) {
      if (this instanceof HTMLAudioElement && this.srcObject) window.__capturePlaybackElement = this;
      return play.apply(this, args);
    };
  })()`);
  await click(capture.sessionId, "#start");
  if (withSlides) {
  await waitFor(capture.sessionId, "!document.getElementById('preview-area').hidden", "real tab stream", 15000);
  await sleep(1200);
  assert.equal((await runEvents()).filter(event => ["slide", "pinned"].includes(event.kind)).length, 0, "No image may leave before crop confirmation");
  await selectCrop(capture.sessionId);
  await click(capture.sessionId, "#automatic");
  await waitFor(capture.sessionId, "document.getElementById('status').textContent.includes('saved locally')", "initial stable slide");
  await sleep(700);
  await click(capture.sessionId, "#pin");
  await sleep(600);
  await evaluate(source.sessionId, "window.changeSlide('#3158c9')");
  await sleep(2800);
  } else {
    await waitFor(capture.sessionId, "document.getElementById('status').textContent.includes('This tab is recording audio only')", "audio-only capture", 15000);
    assert.equal(await evaluate(capture.sessionId, "document.getElementById('preview-area').hidden"), true);
    assert.deepEqual(await evaluate(capture.sessionId, "window.captureRequest"), { videoRequested: false, tracks: ["audio"] });
    await sleep(3500);
  }
  const log = (await runEvents()).filter(event => event.fixtureAccepted);
  const slides = log.filter(event => event.kind === "slide");
  if (withSlides) {
  assert.ok(slides.length >= 2, "Changed rendered slides must be captured");
  assert.ok(log.some(event => event.kind === "pinned"), "Manual pin must be accepted");
  const image = log.find(event => event.fixtureFile);
  const base64 = (await readFile(join(profile, image.fixtureFile))).toString("base64");
  var crop = await evaluate(capture.sessionId, `(async()=>{const image=new Image();image.src='data:image/jpeg;base64,${base64}';await image.decode();const c=document.createElement('canvas');c.width=image.width;c.height=image.height;const x=c.getContext('2d');x.drawImage(image,0,0);const p=x.getImageData(0,0,c.width,c.height).data;let privatePixels=0;for(let i=0;i<p.length;i+=4)if(p[i]>150&&p[i+2]>150&&p[i+1]<100)privatePixels++;return {width:c.width,height:c.height,privatePixels}})()`);
  assert.equal(crop.privatePixels, 0, "Private area outside the selected crop must be excluded");
  } else {
    assert.equal(log.filter(e => ["slide", "pinned"].includes(e.kind)).length, 0, "Audio-only must never emit images");
  }
  const measured = { name, url, mode, crop: crop ?? null, slides: slides.length, manualPins: log.filter(event => event.kind === "pinned").length,
    automaticCaptureAgesMs: slides.map(event => event.captureAgeMs), audio };
  // Keep partial measurements in the failure report. In particular, reconnect failures
  // must retain packet levels and Chrome track state even when a later assertion fails.
  measurements.push(measured);
  if (audio) {
    const packets = log.filter(event => event.kind === "audio");
    const snapshotBytes = packets.reduce((bytes, p) => bytes + p.fixturePcmSamples * 2, 0);
    const pcm = (await readFile(join(profile, name + ".pcm"))).subarray(firstPcmByte, firstPcmByte + snapshotBytes);
    let offset = 0;
    packets.forEach((packet, index) => {
      assert.equal(packet.sequence, index); assert.equal(packet.sampleOffset, offset); offset += packet.fixturePcmSamples;
    });
    measured.packetSamples = [...new Set(packets.map(p => p.fixturePcmSamples))];
    measured.pcmDurationMs = pcm.length / 32;
    measured.pcmPackets = packets.length;
    measured.zeroPcmPackets = packets.filter(packet => packet.fixturePcmPeak === 0).length;
    measured.pcmPeakRange = packets.length
      ? [Math.min(...packets.map(packet => packet.fixturePcmPeak)), Math.max(...packets.map(packet => packet.fixturePcmPeak))] : [];
    measured.pcmRmsRange = packets.length
      ? [Math.min(...packets.map(packet => packet.fixturePcmRms)), Math.max(...packets.map(packet => packet.fixturePcmRms))] : [];
    measured.packetCaptureAgeRangeMs = [Math.min(...packets.map(packet => packet.captureAgeMs)), Math.max(...packets.map(packet => packet.captureAgeMs))];
    measured.arrivalClockDriftMs = packets.at(-1).fixtureReceivedMs - packets[0].fixtureReceivedMs - packets.slice(0, -1).reduce((ms, p) => ms + p.fixturePcmSamples / 16, 0);
    measured.selectedToneAmplitude = toneAmplitude(pcm, 440);
    measured.unrelatedToneAmplitude = toneAmplitude(pcm, 880);
    measured.audioActivity = await evaluate(capture.sessionId, "document.getElementById('audio-activity').textContent");
    measured.playback = await playbackState(capture.sessionId);
    assert.ok(measured.pcmDurationMs > 3000);
    assert.ok(measured.selectedToneAmplitude > .05);
    assert.ok(measured.unrelatedToneAmplitude < measured.selectedToneAmplitude / 20);
    assert.ok(measured.playback.some(player => !player.paused && player.active && player.currentTime > 3));
    measured.pcmPlaybackAlignmentMs = measured.playback[0].currentTime * 1000 - measured.pcmDurationMs;
    assert.ok(Math.abs(measured.arrivalClockDriftMs) < 500, "Short synthetic PCM stream must remain aligned to elapsed time");
  }
  if (termination === "navigation") await cdp.call("Page.navigate", { url: "about:blank" }, source.sessionId);
  else if (termination === "pause") await control(name, true);
  else if (termination === "stop") await click(capture.sessionId, "#stop");
  else await click(source.sessionId, "#leave");
  await waitFor(capture.sessionId, "document.getElementById('stop').disabled", termination + " shutdown");
  await sleep(400);
  const finalLog = (await runEvents()).filter(event => event.fixtureAccepted);
  const count = finalLog.filter(event => event.kind === "audio").length;
  await sleep(500);
  assert.equal((await runEvents()).filter(event => event.fixtureAccepted && event.kind === "audio").length, count);
  measured.termination = termination;
  measured.finalStatus = await evaluate(capture.sessionId, "document.getElementById('status').textContent");
  await cdp.call("Target.closeTarget", { targetId: capture.targetId });
  await cdp.call("Target.closeTarget", { targetId: source.targetId });
  if (unrelated) await cdp.call("Target.closeTarget", { targetId: unrelated.targetId });
}

const windows = process.platform === "win32";
const hostName = windows ? "ai.sonafolio.fixture_" + process.pid : "ai.sonafolio.meeting";
const registryKey = "HKCU\\Software\\Google\\Chrome\\NativeMessagingHosts\\" + hostName;
let registered = false;
try {
  if (windows) {
    assert.equal(process.env.GITHUB_ACTIONS, "true", "Registry fixture requires a disposable runner");
    const isolated = join(root, "extension");
    await cp(extension, isolated, { recursive: true });
    extension = isolated;
    for (const file of ["capture.js", "native-channel.js"]) {
      const path = join(extension, file);
      await writeFile(path, (await readFile(path, "utf8")).replaceAll("ai.sonafolio.meeting", hostName));
    }
  }
  await mkdir(join(profile, "NativeMessagingHosts"), { recursive: true });
  const fixture = join(profile, windows ? "native-fixture.exe" : "native-fixture.py");
  await copyFile(windows ? resolve("dist/native-fixture.exe") : join(here, "native-fixture.py"), fixture);
  await chmod(fixture, 0o700);
  await control("setup");
  await writeFile(hostManifest, JSON.stringify({
    name: hostName, description: "Isolated Sonafolio synthetic test peer", path: fixture,
    type: "stdio", allowed_origins: [`chrome-extension://${id}/`]
  }));
  if (windows) {
    await run("reg.exe", ["add", registryKey, "/ve", "/t", "REG_SZ", "/d", hostManifest, "/f"]);
    registered = true;
  }
  const chromeArgs = ["--window-size=1280,900", "--enable-unsafe-extension-debugging", "--disable-background-networking", "--disable-component-update",
    "--host-resolver-rules=MAP * ~NOTFOUND", "--disable-background-timer-throttling", "--disable-renderer-backgrounding"];
  if (!privatePulse) chromeArgs.push("--alsa-output-device=null");
  await ab(...(companionSilent || slidesSilent ? ["--headed"] : []), "--profile", profile, "--extension", extension, "--args", chromeArgs.join(","), "open", "about:blank");
  const url = await ab("get", "cdp-url");
  cdp = new Protocol(url); await cdp.ready;
  const fixtureHtml = companionSilent
    ? '<!doctype html><meta charset="utf-8"><canvas id="stage"></canvas><button aria-label="Leave call">Leave call</button>'
    : await readFile(join(here, "call.html"), "utf8");
  cdp.on("Fetch.requestPaused", async (event, sessionId) => {
    const requestUrl = new URL(event.request.url);
    if (["meet.google.com", "teams.microsoft.com", "app.zoom.us"].includes(requestUrl.hostname))
      await cdp.call("Fetch.fulfillRequest", { requestId: event.requestId, responseCode: 200,
        responseHeaders: [{ name: "Content-Type", value: "text/html; charset=utf-8" }],
        body: Buffer.from(fixtureHtml).toString("base64") }, sessionId);
    else await cdp.call("Fetch.failRequest", { requestId: event.requestId, errorReason: "BlockedByClient" }, sessionId);
  });
  const info = await cdp.call("Browser.getVersion");
  assert.ok((await cdp.call("Extensions.getExtensions")).extensions.some(extension => extension.id === id));
  if (companionSilent) { await exerciseCompanion(); } else if (slidesSilent) {
    await exercise("meet-slides", "https://meet.google.com/abc-defg-hij", "slides", "navigation");
    await exercise("teams-slides", "https://teams.microsoft.com/v2/", "slides", "leave");
    await exercise("zoom-slides", "https://app.zoom.us/wc/123456789/join", "slides", "stop");
  } else {
  await exercise("meet-slides", "https://meet.google.com/abc-defg-hij", "slides", "navigation");
  await exercise("teams-audio", "https://teams.microsoft.com/v2/", "slides-audio", "leave");
  await exercise("meet-paused", "https://meet.google.com/abc-defg-hij", "slides-audio", "pause");
  await exercise("meet-paused", "https://meet.google.com/abc-defg-hij", "slides-audio", "stop");
  await exercise("meet-audio-only", "https://meet.google.com/abc-defg-hij", "audio-only", "stop");
  await exercise("teams-audio-only", "https://teams.microsoft.com/v2/", "audio-only", "leave");
  await exercise("meet-audio-legacy", "https://meet.google.com/abc-defg-hij", "audio-only", "pause", true);
  }
  console.log(JSON.stringify({ passed: true, browser: info.product, nativePeer: "synthetic profile-scoped Python fixture", measurements }, null, 2));
} catch (error) {
  console.error(JSON.stringify({ passed: false, error: error.stack, measurements, fixtureDirectory: root }, null, 2));
  process.exitCode = 1;
} finally {
  cdp?.socket.close();
  if (registered) await run("reg.exe", ["delete", registryKey, "/f"]);
  await ab("close").catch(() => {});
  if (!process.argv.includes("--keep") && process.exitCode !== 1) await rm(root, { recursive: true, force: true });
}
