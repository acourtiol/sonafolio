import hashlib
import json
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

    def test_expiration_is_bounded_and_bound_to_catalog_revision(self):
        payload = b'{"records":{}}'
        expiry = catalog.expiration(payload, 42, now=1_000)
        metadata = json.loads(expiry)
        self.assertEqual(metadata["revision"], 42)
        self.assertEqual(metadata["catalog_sha256"], hashlib.sha256(payload).hexdigest())
        self.assertEqual(metadata["issued_at_unix"], 1_000)
        self.assertEqual(metadata["expires_at_unix"], 1_000 + catalog.CATALOG_LIFETIME)

    def test_legacy_catalog_without_sidecar_is_upgraded_and_verify_rejects_it(self):
        self.assertFalse(catalog.expiration_assets_present([]))
        self.assertTrue(catalog.publication_needed({}, {}, None, now=1_000))
        records = {f"{target}/{component}": {
            "entry": "bin/tool", "revision": 1,
            "assets": [{"url": "https://github.com/example/tool", "bytes": 10,
                        "sha256": "a" * 64}]}
            for target in catalog.TARGETS
            for component in ("speakers-pack", "media-ffmpeg", "speech-cpu", "speech-metal",
                              "assistant-metal", "assistant-cpu")}
        with self.assertRaisesRegex(ValueError, "sidecar"):
            catalog.verify_catalog(records, None, now=1_000)

    def test_unchanged_catalog_only_renews_near_expiry(self):
        self.assertFalse(catalog.publication_needed({}, {}, 1_000 + catalog.RENEWAL_WINDOW + 1, now=1_000))
        self.assertTrue(catalog.publication_needed({}, {}, 1_000 + catalog.RENEWAL_WINDOW, now=1_000))

    def test_previous_verifies_existing_signed_sidecar(self):
        data = b"{}"
        metadata = catalog.expiration(data, 7, now=1_000)
        assets = [catalog.FILE, catalog.FILE + ".sig", catalog.EXPIRY_FILE,
                  catalog.EXPIRY_FILE + ".sig"]

        def gh(args):
            if args[2] == "list":
                return json.dumps([{"tagName": "runtime-catalog-v1-7", "isPrerelease": False,
                                    "isDraft": False}]).encode()
            if args[2] == "view":
                return json.dumps({"assets": [{"name": name} for name in assets]}).encode()
            name = args[args.index("-p") + 1]
            return {catalog.FILE: data, catalog.FILE + ".sig": b"catalog-sig",
                    catalog.EXPIRY_FILE: metadata,
                    catalog.EXPIRY_FILE + ".sig": b"expiry-sig"}[name]

        with patch.object(catalog.subprocess, "check_output", side_effect=gh) as command, \
             patch.object(catalog, "signature") as verify_signature:
            records, expires_at = catalog.previous()
        self.assertEqual(records, {})
        self.assertEqual(expires_at, 1_000 + catalog.CATALOG_LIFETIME)
        self.assertEqual(verify_signature.call_count, 2)
        self.assertEqual(verify_signature.call_args_list[1].kwargs["filename"], catalog.EXPIRY_FILE)
        self.assertTrue(any("release" in call.args[0] and "view" in call.args[0] for call in command.call_args_list))

    @unittest.skipUnless(shutil.which("openssl") and subprocess.check_output(["openssl", "version"]).startswith(b"OpenSSL"), "OpenSSL required")
    def test_expiration_signature_uses_its_own_domain(self):
        private = subprocess.check_output(["openssl", "genpkey", "-algorithm", "ed25519"])
        public = subprocess.check_output(["openssl", "pkey", "-pubout", "-outform", "DER"], input=private)
        payload = catalog.expiration(b"{}", 4, now=100)
        with patch.dict(os.environ, SONAFOLIO_RUNTIME_PUBLIC_KEY=public[-32:].hex()):
            signature = catalog.signature(payload, private.decode(), filename=catalog.EXPIRY_FILE)
            catalog.signature(payload, signature=signature, filename=catalog.EXPIRY_FILE)
            with self.assertRaises(subprocess.CalledProcessError):
                catalog.signature(payload, signature=signature, filename=catalog.FILE)

    @unittest.skipUnless(shutil.which("openssl") and subprocess.check_output(["openssl", "version"]).startswith(b"OpenSSL"), "OpenSSL required")
    def test_signed_catalog_rejects_modified_metadata(self):
        private = subprocess.check_output(["openssl", "genpkey", "-algorithm", "ed25519"])
        public = subprocess.check_output(["openssl", "pkey", "-pubout", "-outform", "DER"], input=private)
        with patch.dict(os.environ, SONAFOLIO_RUNTIME_PUBLIC_KEY=public[-32:].hex()):
            sig = catalog.signature(b"{}", private.decode())
            with self.assertRaises(subprocess.CalledProcessError):
                catalog.signature(b"[]", signature=sig)
