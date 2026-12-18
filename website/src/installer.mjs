// Pick from the verified release links. Never infer a Linux package format from Linux alone.
export async function preferredInstaller({ userAgentData: hints, userAgent = "", platform = "", maxTouchPoints = 0 }, universal = false) {
  if (hints?.mobile || /Android|iPhone|iPad|iPod|CrOS|Mobile/i.test(userAgent)) return null;
  const os = hints?.platform || platform;
  let cpu;
  try {
    cpu = await hints?.getHighEntropyValues?.(["architecture", "bitness"]);
  } catch {
    // Client hints are optional and can be restricted by browser policy.
  }
  if (/^Mac/i.test(os) || /Macintosh/i.test(userAgent)) {
    // Safari can report Intel even on Apple silicon. Always show the architecture.
    return maxTouchPoints > 1 || cpu?.architecture === "x86" ? null : "dmg";
  }
  if (cpu?.bitness === "32") return null;
  const reported = platform + " " + userAgent;
  const arm = cpu?.architecture ? cpu.architecture === "arm" && cpu.bitness === "64" : /arm64|aarch64/i.test(reported);
  const x64 = cpu?.architecture ? cpu.architecture === "x86" && cpu.bitness === "64" : /Win64|WOW64|x86_64|amd64/i.test(reported);
  const windows = /^Win/i.test(os) || /Windows NT/i.test(userAgent);
  if (windows && universal && !/Windows NT [56]\./i.test(userAgent)) return "msixbundle";
  if (!arm && !x64) return null;
  const suffix = arm ? "-arm64" : "";
  if (windows) return "exe" + suffix;
  if (/Linux/i.test(os + " " + userAgent)) {
    if (universal) return "appimage" + suffix;
    if (/Ubuntu|Debian/i.test(userAgent)) return "deb" + suffix;
    if (/Fedora/i.test(userAgent)) return "rpm" + suffix;
    return "linux" + suffix;
  }
  return null;
}
