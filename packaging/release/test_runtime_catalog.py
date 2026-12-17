import os
import shutil
import subprocess
import unittest
from unittest.mock import patch

import runtime_catalog as catalog


class RuntimeCatalog(unittest.TestCase):
    def test_rejects_standalone_mcp(self):
        with self.assertRaisesRegex(ValueError, "built into"):
            catalog.check({"LinuxAarch64/mcp": {}})

    def test_requires_full_coverage(self):
        records = {f"{target}/{component}": {
            "entry": "bin/tool", "revision": 1,
            "assets": [{"url": "https://github.com/example/tool", "bytes": 10, "sha256": "a" * 64}]}
            for target in catalog.TARGETS
            for component in ("speakers-pack", "media-ffmpeg", "speech-cpu", "speech-metal",
                              "assistant-metal", "assistant-cpu")}
        catalog.check(records)
        del records["WindowsAarch64/speakers-pack"]
        with self.assertRaisesRegex(ValueError, "WindowsAarch64/speakers-pack"):
            catalog.check(records)

    @unittest.skipUnless(shutil.which("openssl") and subprocess.check_output(["openssl", "version"]).startswith(b"OpenSSL"), "OpenSSL required")
    def test_signed_catalog_rejects_modified_metadata(self):
        private = subprocess.check_output(["openssl", "genpkey", "-algorithm", "ed25519"])
        public = subprocess.check_output(["openssl", "pkey", "-pubout", "-outform", "DER"], input=private)
        with patch.dict(os.environ, SONAFOLIO_RUNTIME_PUBLIC_KEY=public[-32:].hex()):
            sig = catalog.signature(b"{}", private.decode())
            with self.assertRaises(subprocess.CalledProcessError):
                catalog.signature(b"[]", signature=sig)
