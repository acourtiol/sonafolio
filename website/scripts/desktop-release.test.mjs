import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import { findDesktopRelease, qualifyRelease, waitForDesktopRelease } from "./desktop-release.mjs";

const repo = "acourtiol/sonafolio";

function release(version) {
  const tag = `v${version}`;
  const names = [
    `Sonafolio-${version}-windows-x64.exe`,
    `Sonafolio-${version}-macos-arm64.dmg`,
    `sonafolio_${version}_amd64.deb`,
    `sonafolio-${version}-1.x86_64.rpm`,
    "SHA256SUMS",
    "SHA256SUMS.sigstore.json",
  ];
  if (!version.startsWith("0.") && version !== "1.0.0") names.push(
    `Sonafolio-${version}-windows-arm64.exe`, `sonafolio_${version}_arm64.deb`, `sonafolio-${version}-1.aarch64.rpm`,
  );
  if (version.localeCompare("1.2.0", "en", { numeric: true }) >= 0) {
    names.splice(0, names.length, `Sonafolio-${version}-macos-arm64.dmg`,
      `Sonafolio-${version}-windows-x64.exe`, `Sonafolio-${version}-windows-arm64.exe`, `Sonafolio-${version}-linux-x64.AppImage`,
      `Sonafolio-${version}-linux-arm64.AppImage`, "SHA256SUMS", "SHA256SUMS.sigstore.json");
  }
  return {
    tag_name: tag,
    html_url: `https://github.com/${repo}/releases/tag/${tag}`,
    assets: names.map((name) => ({
      name, size: 12, state: "uploaded", digest: `sha256:${"1".repeat(64)}`,
      browser_download_url: `https://github.com/${repo}/releases/download/${tag}/${name}`,
    })),
  };
}

test("a release-triggered deploy waits for the expected installer set or a newer one", async () => {
  const discovered = [null, qualifyRelease(release("1.9.0")), qualifyRelease(release("1.11.0"))];
  const latest = await waitForDesktopRelease(repo, "v1.10.0", async () => discovered.shift(), async () => {});
  assert.equal(latest.version, "1.11.0");
  await assert.rejects(
    waitForDesktopRelease(repo, "v1.10.0", async () => null, async () => {}),
    /complete desktop release v1\.10\.0 is not available/,
  );
  await assert.rejects(waitForDesktopRelease(repo, "v1.10.0-rc.1"), /stable desktop release tag/);
});

test("requires a stable release with every uploaded installer and proof at the canonical URLs", () => {
  const stable = release("0.10.0");
  assert.deepEqual(qualifyRelease(stable).installers.map(({ name }) => name), stable.assets.slice(0, 4).map(({ name }) => name));
  assert.equal(qualifyRelease(stable).signature, stable.assets.at(-1).browser_download_url);
  for (const overrides of [
    { draft: true },
    { prerelease: true },
    { tag_name: "v0.10.0-rc.1" },
    { assets: stable.assets.slice(0, 5) },
    { assets: {} },
  ]) {
    assert.equal(qualifyRelease({ ...stable, ...overrides }), null);
  }
  for (const overrides of [{ size: 0 }, { state: "new" }, { browser_download_url: "https://example.com/installer.exe" }]) {
    const [installer, ...rest] = stable.assets;
    assert.equal(qualifyRelease({ ...stable, assets: [{ ...installer, ...overrides }, ...rest] }), null);
  }
});

test("retries a transient failure and picks the largest qualified version across pages", async () => {
  const requests = [];
  const result = await findDesktopRelease(repo, async (url) => {
    assert.equal(url.origin, "https://api.github.com");
    const page = url.searchParams.get("page");
    requests.push(page);
    if (requests.length === 1) return new Response(null, { status: 503 });
    if (page === "1") {
      return Response.json([release("0.9.0")], { headers: { link: '<https://example.com/>; rel="next"' } });
    }
    return Response.json([{ ...release("0.11.0"), prerelease: true }, release("0.10.0")]);
  });
  assert.equal(result.version, "0.10.0");
  assert.deepEqual(requests, ["1", "1", "2"]);
});

test("distinguishes no qualified release from a failed lookup", async () => {
  assert.equal(await findDesktopRelease(repo, async () => Response.json([])), null);
  await assert.rejects(findDesktopRelease(repo, async () => Response.json({})), /invalid release metadata/);
  let requests = 0;
  await assert.rejects(findDesktopRelease(repo, async () => {
    requests++;
    return new Response(null, { status: 429 });
  }), /GitHub returned 429/);
  assert.equal(requests, 3);
});

test("matches the desktop release qualification fixture", async () => {
  const fixtures = JSON.parse(await readFile(new URL("../../packaging/release/desktop-release-fixtures.json", import.meta.url)));
  const result = await findDesktopRelease(repo, async () => Response.json(fixtures));
  assert.equal(result.version, "1.9.0");
});

test("require all seven installers starting with the ARM64 release", () => {
  const full = release("1.1.2");
  assert.equal(qualifyRelease(release("1.0.0")).installers.length, 4);
  const result = qualifyRelease(full);
  assert.equal(result.installers.length, 7);
  for (const format of ["exe-arm64", "deb-arm64", "rpm-arm64"]) {
    const asset = result.installers.find(item => item.format === format);
    assert.ok(asset.url.endsWith(asset.name));
    assert.equal(qualifyRelease({ ...full, assets: full.assets.filter(item => item.name !== asset.name) }), null);
  }
});

test("1.2 requires both Windows installers and both AppImages", () => {
  const full = release("1.2.0");
  assert.deepEqual(qualifyRelease(full).installers.map(i => i.format), ["dmg", "exe", "exe-arm64", "appimage", "appimage-arm64"]);
  for (const asset of full.assets) {
    assert.equal(qualifyRelease({ ...full, assets: full.assets.filter(a => a !== asset) }), null);
  }
});
