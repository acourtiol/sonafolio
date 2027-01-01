"""Safety contracts for the one-line macOS and Windows installers."""

import re
import os
import subprocess
import tempfile
import hashlib
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
MAC = (ROOT / "packaging/macos/install.sh").read_text()
WINDOWS = (ROOT / "packaging/windows/install.ps1").read_text()
GUIDE = (ROOT / "docs/install.md").read_text()


class OneLineInstallerTests(unittest.TestCase):
    def test_windows_qualifies_official_release_and_exact_architecture_asset(self):
        self.assertIn("https://api.github.com/repos/acourtiol/sonafolio/releases/latest", WINDOWS)
        self.assertIn("9 { 'x64' }", WINDOWS)
        self.assertIn("12 { 'arm64' }", WINDOWS)
        self.assertIn('"Sonafolio-$version-windows-$architecture.exe"', WINDOWS)
        self.assertIn("$installerAssets[0].browser_download_url -cne $expectedUrl", WINDOWS)
        self.assertIn("$checksumAssets[0].browser_download_url -cne $expectedChecksumsUrl", WINDOWS)

    def test_both_installers_require_one_matching_sha256_before_running_or_installing(self):
        self.assertIn("Get-FileHash -LiteralPath $installerPath -Algorithm SHA256", WINDOWS)
        self.assertLess(WINDOWS.index("if ($actual -cne $expectedHashes[0])"), WINDOWS.index("Start-Process -FilePath $installerPath"))
        self.assertIn("SHA256SUMS", MAC)
        self.assertIn("shasum -a 256", MAC)
        self.assertLess(MAC.index("if [ \"$(printf '%s' \"$actual\""), MAC.index('ditto "$app" "$staged"'))

    def test_macos_restricts_release_and_preserves_a_replaced_app_for_rollback(self):
        self.assertIn("hw.optional.arm64", MAC)
        self.assertIn('if [ "$macos_major" -lt 15 ]', MAC)
        self.assertIn("https://github.com/acourtiol/sonafolio/releases/latest", MAC)
        self.assertRegex(MAC, re.compile(r"releases/tag/v\*"))
        self.assertIn('hdiutil attach -quiet -readonly', MAC)
        self.assertIn('mv "$current" "$previous"', MAC)
        self.assertIn('mv "$previous" "$current"', MAC)

    def test_scripts_do_not_disable_os_protections_or_change_signing(self):
        forbidden = ("xattr -d", "Set-ExecutionPolicy", "-ExecutionPolicy Bypass", "codesign --sign", "sudo ")
        for marker in forbidden:
            self.assertNotIn(marker, MAC)
            self.assertNotIn(marker, WINDOWS)

    def test_guide_shows_commands_and_describes_remaining_platform_blocks(self):
        self.assertIn("curl -fsSL https://raw.githubusercontent.com/acourtiol/sonafolio/main/packaging/macos/install.sh | /bin/sh", GUIDE)
        self.assertIn("irm https://raw.githubusercontent.com/acourtiol/sonafolio/main/packaging/windows/install.ps1 | iex", GUIDE)
        self.assertIn("paid Apple Developer account", GUIDE)
        self.assertIn("Smart App Control can still block unsigned files", GUIDE)

    def test_macos_script_verifies_before_installing_in_a_temporary_home(self):
        version = "1.10.0"
        name = f"Sonafolio-{version}-macos-arm64.dmg"
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            fake_bin = root / "bin"
            fake_bin.mkdir()
            home = root / "home"
            home.mkdir()
            downloads = root / "downloads"
            downloads.mkdir()
            image = downloads / name
            image.write_bytes(b"fixture disk image")
            digest = hashlib.sha256(image.read_bytes()).hexdigest()
            (downloads / "SHA256SUMS").write_text(f"{digest}  {name}\n")

            commands = {
                "uname": "#!/bin/sh\necho Darwin\n",
                "sysctl": "#!/bin/sh\necho 1\n",
                "sw_vers": "#!/bin/sh\necho 15.0\n",
                "curl": """#!/bin/sh
url= out= effective=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --output|-o) out=$2; shift 2 ;;
    --write-out) effective=1; shift 2 ;;
    https://*) url=$1; shift ;;
    *) shift ;;
  esac
done
case "$url" in
  https://github.com/acourtiol/sonafolio/releases/latest)
    [ "$effective" -eq 1 ] && echo https://github.com/acourtiol/sonafolio/releases/tag/v1.10.0 ;;
  */SHA256SUMS) cp "$SONAFOLIO_FIXTURES/SHA256SUMS" "$out" ;;
  */Sonafolio-1.10.0-macos-arm64.dmg) cp "$SONAFOLIO_FIXTURES/Sonafolio-1.10.0-macos-arm64.dmg" "$out" ;;
  *) exit 22 ;;
esac
""",
                "hdiutil": """#!/bin/sh
if [ "$1" = detach ]; then exit 0; fi
mount= source=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -mountpoint) mount=$2; shift 2 ;;
    -*) shift ;;
    *) source=$1; shift ;;
  esac
done
mkdir -p "$mount/Sonafolio.app/Contents/MacOS"
printf fixture > "$mount/Sonafolio.app/Contents/MacOS/sonafolio-desktop"
chmod +x "$mount/Sonafolio.app/Contents/MacOS/sonafolio-desktop"
""",
                "ditto": "#!/bin/sh\ncp -R \"$1\" \"$2\"\n",
                "open": "#!/bin/sh\nexit 0\n",
            }
            for name_, source in commands.items():
                path = fake_bin / name_
                path.write_text(source)
                path.chmod(0o755)
            env = {
                **os.environ,
                "HOME": str(home),
                "TMPDIR": str(root),
                "SONAFOLIO_FIXTURES": str(downloads),
                "PATH": f"{fake_bin}:/usr/bin:/bin",
            }
            result = subprocess.run(["/bin/sh", str(ROOT / "packaging/macos/install.sh")], env=env, text=True, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertTrue((home / "Applications/Sonafolio.app/Contents/MacOS/sonafolio-desktop").is_file())

            (downloads / "SHA256SUMS").write_text(f"{'0' * 64}  {name}\n")
            failed_home = root / "failed-home"
            failed_home.mkdir()
            env["HOME"] = str(failed_home)
            result = subprocess.run(["/bin/sh", str(ROOT / "packaging/macos/install.sh")], env=env, text=True, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse((failed_home / "Applications/Sonafolio.app").exists())
            self.assertFalse((ROOT / "SHA256SUMS").exists())
            self.assertFalse((ROOT / name).exists())


if __name__ == "__main__":
    unittest.main()
