// Exercise layout, visibility and the actual injected adapter in a disposable browser profile.
import test from "node:test";
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { access, mkdtemp, readFile, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";

const run = promisify(execFile);
const candidates = [process.env.CHROME_BIN, "/usr/bin/google-chrome", "/usr/bin/chromium",
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  process.env.PROGRAMFILES && join(process.env.PROGRAMFILES, "Google/Chrome/Application/chrome.exe")];
let chrome;
for (const path of candidates.filter(Boolean)) {
  try { await access(path); chrome = path; break; } catch { /* try next installation */ }
}

test("Meet and Teams speaking evidence in isolated Chromium tiles", { skip: !chrome && "Set CHROME_BIN to run the real DOM fixtures" }, async () => {
  const sources = new Map([
    ["/tests/speaker-tiles.html", ["text/html", await readFile(new URL("tests/speaker-tiles.html", import.meta.url))]],
    ["/capture-utils.js", ["text/javascript", await readFile(new URL("capture-utils.js", import.meta.url))]],
  ]);
  const server = createServer((request, response) => {
    const source = sources.get(request.url);
    if (!source) return response.writeHead(404).end();
    response.writeHead(200, { "content-type": source[0] + "; charset=utf-8" }).end(source[1]);
  });
  const profile = await mkdtemp(join(tmpdir(), "sonafolio-tiles-"));
  try {
    await new Promise((resolve, reject) => server.once("error", reject).listen(0, "127.0.0.1", resolve));
    const args = ["--headless", "--disable-background-networking", "--disable-component-update", "--disable-gpu",
      "--no-first-run", "--no-default-browser-check", "--disable-dev-shm-usage", "--user-data-dir=" + profile];
    if (process.getuid?.() === 0) args.push("--no-sandbox");
    const url = "http://127.0.0.1:" + server.address().port + "/tests/speaker-tiles.html";
    // Cold Chrome profiles can take longer to launch on hosted Windows runners.
    const timeout = process.platform === "win32" ? 90_000 : 30_000;
    const { stdout } = await run(chrome, [...args, "--dump-dom", url], { timeout });
    const data = stdout.match(/<pre id="results">([^<]+)<\/pre>/);
    assert.ok(data, "browser should render the fixture results");
    const results = JSON.parse(data[1]);
    assert.ok(results.length >= 20);
    assert.equal(new Set(results.map(r => r.fixture)).size, results.length);
    for (const row of results) {
      assert.equal(row.inCall, row.expectedInCall, row.fixture + " call state");
      assert.equal(row.observed, row.expected, row.fixture);
    }
  } finally {
    server.close();
    await rm(profile, { recursive: true, force: true, maxRetries: 3 });
  }
});

test("French companion keeps capture controls and notes usable at narrow widths", { skip: !chrome }, async () => {
  const definition = JSON.parse(await readFile(new URL("companion-ui.json", import.meta.url)));
  const html = (await readFile(new URL("companion.html", import.meta.url), "utf8"))
    .replace('<script type="module" src="companion.js"></script>', "")
    .replace("</body>", `<script>
      const byId = id => document.getElementById(id);
      byId("setup").hidden = true;
      for (const id of ["workspace","controls","privacy"]) byId(id).hidden = false;
      byId("phase-label").textContent = "Enregistrement";
      byId("elapsed").textContent = "02:37";
      byId("privacy").textContent = "Masquer le contenu";
      for (const tab of ${JSON.stringify(definition.tabs)}) {
        const button = byId("tab-" + tab.id);
        button.title = button.lastElementChild.textContent = tab.label.fr;
        button.firstElementChild.innerHTML = ${JSON.stringify(definition.icons)}[tab.icon];
        button.setAttribute("aria-selected", String(tab.id === "notes"));
        byId(tab.id + "-panel").hidden = tab.id !== "notes";
      }
      byId("microphone").hidden = false;
      for (const id of ["stop","pause","microphone"]) byId(id).insertAdjacentHTML("afterbegin", '<span class="action-icon"></span>');
      const results = document.createElement("pre");
      results.id = "results";
      results.textContent = JSON.stringify({
        overflow: document.documentElement.scrollWidth > innerWidth,
        controls: byId("stop").getBoundingClientRect().bottom <= innerHeight,
        readable: byId("note").clientHeight >= 140,
        tabs: byId("tabs").scrollWidth <= byId("tabs").clientWidth
      });
      document.body.append(results);
    </script></body>`);
  const root = await mkdtemp(join(tmpdir(), "sonafolio-layout-"));
  try {
    const { writeFile, copyFile } = await import("node:fs/promises");
    const { pathToFileURL } = await import("node:url");
    await writeFile(join(root, "panel.html"), html);
    for (const file of ["capture.css", "companion.css"]) await copyFile(new URL(file, import.meta.url), join(root, file));
    const { stdout } = await run(chrome, ["--headless", "--no-first-run", "--disable-background-networking",
      "--disable-gpu", "--window-size=320,460", "--user-data-dir=" + join(root, "profile"),
      ...(process.getuid?.() === 0 ? ["--no-sandbox"] : []), "--dump-dom", pathToFileURL(join(root, "panel.html")).href], { timeout: 30000 });
    assert.deepEqual(JSON.parse(stdout.match(/<pre id="results">([^<]+)<\/pre>/)[1]),
      { overflow: false, controls: true, readable: true, tabs: true });
  } finally {
    await rm(root, { recursive: true, force: true, maxRetries: 3 });
  }
});

test("companion keeps a detached draft recoverable and copies only on request", { skip: !chrome }, async () => {
  const root = await mkdtemp(join(tmpdir(), "sonafolio-recovery-"));
  const { writeFile, copyFile } = await import("node:fs/promises");
  const { pathToFileURL } = await import("node:url");
  try {
    for (const file of ["capture.css", "companion.css", "companion.js", "companion-ui.json",
      "live-transcript.js", "native-channel.js", "capture-utils.js"]) {
      await copyFile(new URL(file, import.meta.url), join(root, file));
    }
    const html = (await readFile(new URL("companion.html", import.meta.url), "utf8"))
      .replace('<script type="module" src="companion.js"></script>', `<script>
        let receive, copied;
        Object.defineProperty(navigator, "clipboard", {value: {writeText: async value => { copied = value; }}});
        window.chrome.runtime = {
          getURL: name => new URL(name, location.href).href,
          connect: () => ({
            onMessage: {addListener: callback => {receive = callback;}},
            onDisconnect: {addListener: () => {}},
            postMessage: ({request}) => queueMicrotask(() => receive({
              request, ok:false, status:"app-unavailable", draft:{after:"Keep Friday private"}
            }))
          })
        };
      </script><script type="module">
        import "./companion.js";
        const el = id => document.getElementById(id);
        setTimeout(async () => {
          const button = el("copy-draft");
          const visible = button.getClientRects().length > 0;
          const before = copied === undefined;
          button.click();
          await Promise.resolve();
          const result = document.createElement("pre");
          result.id = "results";
          result.textContent = JSON.stringify({visible, before, copied, draft:el("note").value,
            readOnly:el("note").readOnly, warning:!!el("note-status").textContent});
          document.body.append(result);
        }, 200);
      </script>`);
    await writeFile(join(root, "panel.html"), html);
    const { stdout } = await run(chrome, ["--headless", "--no-first-run", "--disable-background-networking",
      "--disable-gpu", "--allow-file-access-from-files", "--virtual-time-budget=500",
      "--user-data-dir=" + join(root, "profile"), ...(process.getuid?.() === 0 ? ["--no-sandbox"] : []),
      "--dump-dom", pathToFileURL(join(root, "panel.html")).href], { timeout: 30000 });
    assert.deepEqual(JSON.parse(stdout.match(/<pre id="results">([^<]+)<\/pre>/)[1]),
      {visible:true, before:true, copied:"Keep Friday private", draft:"Keep Friday private", readOnly:true, warning:true});
  } finally {
    await rm(root, { recursive:true, force:true, maxRetries:3 });
  }
});
