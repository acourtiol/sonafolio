"""Exercise the same OpenSSL and Ed25519 format used in the signing job."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from assets import UPDATE_CHANNELS, installer_inputs
import update_feeds


@unittest.skipUnless(shutil.which("openssl") and
                     subprocess.check_output(["openssl", "version"]).startswith(b"OpenSSL "),
                     "OpenSSL 3 is required for signing")
class InstallerFeedTests(unittest.TestCase):
    def test_signed_native_feed_binds_both_architectures_and_the_bundle(self):
        with tempfile.TemporaryDirectory() as work:
            source = Path(work)
            dest = source / "out"
            dest.mkdir()
            release = "1.2.0"
            for name in installer_inputs(release).values():
                (dest / name).write_bytes(name.encode())
            for channel in UPDATE_CHANNELS:
                name = f"SonafolioDesktop-{release}-{channel}-full.nupkg"
                data = name.encode()
                (source / name).write_bytes(data)
                metadata = {"PackageId": "SonafolioDesktop", "Version": release, "Type": "Full",
                            "Size": len(data), "SHA256": hashlib.sha256(data).hexdigest(), "FileName": name}
                (source / f"releases.{channel}.json").write_text(json.dumps({"Assets": [metadata]}))
            key = subprocess.check_output(["openssl", "genpkey", "-algorithm", "ed25519"])
            public = subprocess.check_output(["openssl", "pkey", "-pubout", "-outform", "DER"], input=key)
            with patch.dict(os.environ, CATALOG_SIGNING_KEY=key.decode(),
                            SONAFOLIO_UPDATE_PUBLIC_KEY=public[-32:].hex()):
                update_feeds.collect(source, dest, release)
            feed = dest / "releases.installers.json"
            payload = source / "message"
            payload.write_bytes(b"Sonafolio updates v1\nreleases.installers.json\n" + feed.read_bytes())
            subprocess.run(["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER",
                            "-inkey", "/dev/stdin", "-in", payload, "-sigfile", feed.with_suffix(".json.sig")],
                           input=public, check=True)
            pins = json.loads(feed.read_bytes())
            self.assertEqual(set(pins), {"Sonafolio-1.2.0-windows.msixbundle",
                                         "Sonafolio-1.2.0-linux-x64.AppImage",
                                         "Sonafolio-1.2.0-linux-arm64.AppImage"})
            for name, pin in pins.items():
                self.assertEqual(pin, {"bytes": len(name), "sha256": hashlib.sha256(name.encode()).hexdigest()})
