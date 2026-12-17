// Pick from the verified release links. Never infer a Linux package format from Linux alone.
export async function preferredInstaller({ userAgentData: hints, userAgent = "", platform = "", maxTouchPoints = 0 }) {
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
  if (/arm|aarch/i.test(cpu?.architecture || platform + " " + userAgent) || cpu?.bitness === "32") return null;
  if (/^Win/i.test(os) || /Windows NT/i.test(userAgent)) {
    return cpu?.bitness === "64" || /Win64|WOW64|x86_64|amd64/i.test(userAgent) ? "exe" : null;
  }
  if (/Linux/i.test(os + " " + userAgent) && /x86_64|amd64/i.test(platform + " " + userAgent)) {
    if (/Ubuntu|Debian/i.test(userAgent)) return "deb";
    if (/Fedora/i.test(userAgent)) return "rpm";
    return "linux";
  }
  return null;
}
