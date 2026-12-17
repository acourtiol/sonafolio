import test from "node:test";
import assert from "node:assert/strict";
import { preferredInstaller } from "../src/installer.mjs";

for (const [userAgent, expected] of [
  ["Mozilla/5.0 (Windows NT 10.0; Win64; x64)", "exe"],
  ["Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)", "dmg"],
  ["X11; Ubuntu; Linux x86_64", "deb"],
  ["X11; Fedora; Linux x86_64", "rpm"],
  ["X11; Linux x86_64", "linux"],
  ["X11; Linux aarch64", null],
  ["Linux x86_64; Android", null],
  ["Windows NT 6.1", null],
  ["iPhone", null],
  ["", null],
]) test(userAgent || "unknown", async () => assert.equal(await preferredInstaller({ userAgent }), expected));

test("prefer architecture hints and tolerate blocked APIs", async () => {
  const device = { userAgent: "Win64", userAgentData: { platform: "Windows", getHighEntropyValues: async () => ({architecture: "arm", bitness: "64"}) } };
  assert.equal(await preferredInstaller(device), null);
  device.userAgentData.getHighEntropyValues = async () => { throw Error("blocked"); };
  assert.equal(await preferredInstaller(device), "exe");
  assert.equal(await preferredInstaller({platform: "MacIntel", maxTouchPoints: 5}), null);
});
