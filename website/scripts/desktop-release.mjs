import { mkdir, writeFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const output = resolve(root, ".generated/desktop-release.json");
const tagPattern = /^v((?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*))$/;

export function qualifyRelease(release) {
  if (!release || release.draft || release.prerelease || !tagPattern.test(release.tag_name ?? "")) return null;

  if (release.html_url !== `https://github.com/acourtiol/sonafolio/releases/tag/${release.tag_name}`) return null;
  const version = release.tag_name.slice(1);
  const [major, minor, patch] = version.split(".").map(Number);
  const arm64 = major > 1 || (major === 1 && (minor > 1 || (minor === 1 && patch >= 2)));
  const hasAppImages = major > 1 || (major === 1 && minor >= 2);
  const installers = hasAppImages ? [
    { platform: "macOS · Apple silicon", name: `Sonafolio-${version}-macos-arm64.dmg`, format: "dmg" },
    { platform: "Windows 11 · x64", name: `Sonafolio-${version}-windows-x64.exe`, format: "exe" },
    { platform: "Windows 11 · ARM64", name: `Sonafolio-${version}-windows-arm64.exe`, format: "exe-arm64" },
    { platform: "Linux · x64", name: `Sonafolio-${version}-linux-x64.AppImage`, format: "appimage" },
    { platform: "Linux · ARM64", name: `Sonafolio-${version}-linux-arm64.AppImage`, format: "appimage-arm64" },
  ] : [
    { platform: "Windows 11 · x64", name: `Sonafolio-${version}-windows-x64.exe`, format: "exe" },
    { platform: "macOS · Apple silicon", name: `Sonafolio-${version}-macos-arm64.dmg`, format: "dmg" },
    { platform: "Ubuntu 24.04 · x64", name: `sonafolio_${version}_amd64.deb`, format: "deb" },
    { platform: "Fedora 44 · x64", name: `sonafolio-${version}-1.x86_64.rpm`, format: "rpm" },
  ];
  if (arm64 && !hasAppImages) {
    installers.splice(1, 0, { platform: "Windows 11 · ARM64", name: `Sonafolio-${version}-windows-arm64.exe`, format: "exe-arm64" });
    installers.push(
      { platform: "Ubuntu 24.04 · ARM64", name: `sonafolio_${version}_arm64.deb`, format: "deb-arm64" },
      { platform: "Fedora 44 · ARM64", name: `sonafolio-${version}-1.aarch64.rpm`, format: "rpm-arm64" },
    );
  }
  const required = [...installers.map(item => item.name), "SHA256SUMS", "SHA256SUMS.sigstore.json"];
  if (!Array.isArray(release.assets) || new Set(release.assets.map(asset => asset?.name)).size !== release.assets.length) return null;
  const assets = new Map(release.assets.filter((asset) => asset?.state === "uploaded").map((asset) => [asset.name, asset]));
  if (required.some((name) => {
    const asset = assets.get(name);
    return !asset || !Number.isSafeInteger(asset.size) || asset.size <= 0 || !/^sha256:[0-9a-f]{64}$/i.test(asset.digest ?? "");
  })) return null;

  const links = Object.fromEntries(required.map((name) => {
    const url = assets.get(name).browser_download_url;
    const expected = `https://github.com/acourtiol/sonafolio/releases/download/${release.tag_name}/${name}`;
    return [name, url === expected ? url : null];
  }));
  if (Object.values(links).some((url) => !url)) return null;

  return {
    available: true,
    version,
    tag: release.tag_name,
    installers: installers.map(item => ({ ...item, url: links[item.name] })),
    checksums: links.SHA256SUMS,
    signature: links["SHA256SUMS.sigstore.json"],
  };
}

async function fetchReleasePage(url, headers, fetchPage) {
  for (let attempt = 1; ; attempt++) {
    let response;
    try {
      response = await fetchPage(url, { headers, signal: AbortSignal.timeout(10_000) });
    } catch (error) {
      if (attempt === 3) throw error;
    }
    if (response?.ok) return response;
    if (response) {
      const { status, headers } = response;
      const retryable = status >= 500 || status === 429
        || (status === 403 && (headers.has("retry-after") || headers.get("x-ratelimit-remaining") === "0"));
      if (!retryable || attempt === 3) throw new Error(`GitHub returned ${status}`);
    }
    await delay(250 * attempt);
  }
}

export async function findDesktopRelease(repository, fetchPage = fetch) {
  let latest = null;
  const headers = {
    accept: "application/vnd.github+json",
    "user-agent": "sonafolio-pages-release-discovery",
    ...(process.env.GH_TOKEN ? { authorization: `Bearer ${process.env.GH_TOKEN}` } : {}),
  };
  for (let page = 1; page <= 10; page++) {
    const url = new URL(`https://api.github.com/repos/${repository}/releases`);
    url.search = new URLSearchParams({ per_page: "100", page: String(page) });
    const response = await fetchReleasePage(url, headers, fetchPage);
    const releases = await response.json();
    if (!Array.isArray(releases)) throw new Error("GitHub returned invalid release metadata");
    for (const release of releases) {
      const qualified = qualifyRelease(release);
      if (qualified && (!latest || qualified.version.localeCompare(latest.version, "en", { numeric: true }) > 0)) {
        latest = qualified;
      }
    }
    if (!response.headers.get("link")?.includes('rel="next"')) return latest;
  }
  if (latest) return latest;
  throw new Error("The official release feed exceeds its page limit");
}

export async function waitForDesktopRelease(repository, expectedTag, find = findDesktopRelease, wait = delay) {
  if (!tagPattern.test(expectedTag)) throw new Error("Expected a stable desktop release tag");
  const expectedVersion = expectedTag.slice(1);
  for (let attempt = 0; attempt < 6; attempt++) {
    if (attempt) await wait(5_000);
    const release = await find(repository);
    if (release?.version.localeCompare(expectedVersion, "en", { numeric: true }) >= 0) return release;
  }
  throw new Error(`The complete desktop release ${expectedTag} is not available in GitHub's release feed`);
}

async function main() {
  let result = { available: false };
  const repository = process.env.GITHUB_REPOSITORY;
  const expectedTag = process.env.EXPECTED_DESKTOP_TAG;
  if (repository === "acourtiol/sonafolio") {
    try {
      result = expectedTag
        ? await waitForDesktopRelease(repository, expectedTag)
        : await findDesktopRelease(repository) ?? result;
    } catch (error) {
      // A failing discovery job leaves the last published Pages artifact in place.
      if (expectedTag || (process.env.GITHUB_ACTIONS === "true" && process.env.GITHUB_REF === "refs/heads/main")) {
        throw error;
      }
      console.warn(`Desktop release metadata unavailable; keeping the installation guide fallback (${error.message}).`);
    }
  }
  await mkdir(dirname(output), { recursive: true });
  await writeFile(output, `${JSON.stringify(result, null, 2)}\n`);
  console.log(result.available ? `Qualified desktop release ${result.tag}.` : "No qualified desktop release; using the installation guide fallback.");
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) await main();
