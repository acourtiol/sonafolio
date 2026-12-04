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
