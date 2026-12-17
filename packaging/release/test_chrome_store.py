import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, call, patch
from zipfile import ZipFile

from chrome_store import BUNDLED_ID, ITEM_ID, Store, check_host, check_package


class StoreReleaseTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.archive = Path(temporary.name) / "extension.zip"

    def write_package(self, **fields):
        with ZipFile(self.archive, "w") as archive:
            archive.writestr("manifest.json", json.dumps({
                "manifest_version": 3,
                "version": "0.13.1",
                **fields,
            }))

    def store(self, *replies):
        store = Store("publisher", "test-token")
        store.request = Mock(side_effect=replies)
        return store

    def test_release_tag_matches_keyless_archive(self):
        self.write_package()
        self.assertEqual(check_package(self.archive, "chrome-v0.13.1"), "0.13.1")
        with self.assertRaisesRegex(ValueError, "chrome-v0.13.1"):
            check_package(self.archive, "chrome-v0.13.2")
        self.write_package(key="bundled-public-key")
        with self.assertRaisesRegex(ValueError, "keyless"):
            check_package(self.archive)
        self.write_package(version="0.13.01")
        with self.assertRaisesRegex(ValueError, "Invalid extension version"):
            check_package(self.archive)

    def test_synchronous_upload_submits_for_review_once(self):
        self.write_package()
        store = self.store({}, {"uploadState": "SUCCEEDED", "crxVersion": "0.13.1"}, {"state": "PENDING_REVIEW"})
        self.assertIn("PENDING_REVIEW", store.submit(self.archive, "0.13.1"))
        self.assertEqual(store.request.call_args_list[:2], [
            call("fetchStatus"),
            call("upload", self.archive.read_bytes(), upload=True),
        ])
        operation, payload = store.request.call_args.args
        self.assertEqual(operation, "publish")
        self.assertEqual(json.loads(payload), {"publishType": "DEFAULT_PUBLISH", "skipReview": False})

    def test_async_upload_waits_and_stops_if_processing_fails(self):
        self.write_package()
        store = self.store({}, {"uploadState": "IN_PROGRESS"},
                           {"lastAsyncUploadState": "IN_PROGRESS"}, {"lastAsyncUploadState": "SUCCEEDED"},
                           {"state": "PENDING_REVIEW"})
        sleep = Mock()
        self.assertIn("PENDING_REVIEW", store.submit(self.archive, "0.13.1", sleep=sleep))
        self.assertEqual(sleep.call_count, 2)
        failed = self.store({}, {"uploadState": "IN_PROGRESS"}, {"lastAsyncUploadState": "FAILED"})
        with self.assertRaisesRegex(RuntimeError, "FAILED"):
            failed.submit(self.archive, "0.13.1", sleep=Mock())
        self.assertEqual(failed.request.call_args.args, ("fetchStatus",))

    def test_never_overwrites_a_published_or_pending_revision(self):
        channel = [{"crxVersion": "0.13.1"}]
        for field, state in (("publishedItemRevisionStatus", "PUBLISHED"),
                             ("submittedItemRevisionStatus", "PENDING_REVIEW")):
            store = self.store({field: {"state": state, "distributionChannels": channel}})
            self.assertIn("already", store.submit(self.archive, "0.13.1"))
            store.request.assert_called_once_with("fetchStatus")
        store = self.store({"submittedItemRevisionStatus": {
            "state": "STAGED", "distributionChannels": [{"crxVersion": "0.13.2"}],
        }})
        with self.assertRaisesRegex(RuntimeError, "different revision"):
            store.submit(self.archive, "0.13.1")
        store.request.assert_called_once_with("fetchStatus")

    def test_mismatched_upload_version_is_never_submitted(self):
        self.write_package()
        store = self.store({}, {"uploadState": "SUCCEEDED", "crxVersion": "0.13.2"})
        with self.assertRaisesRegex(RuntimeError, "different uploaded version"):
            store.submit(self.archive, "0.13.1")
        self.assertEqual(store.request.call_count, 2)

    def test_matching_staged_revision_is_not_published_without_package_verification(self):
        store = self.store({"submittedItemRevisionStatus": {
            "state": "STAGED", "distributionChannels": [{"crxVersion": "0.13.1"}],
        }})
        with self.assertRaisesRegex(RuntimeError, "Verify the draft"):
            store.submit(self.archive, "0.13.1")
        store.request.assert_called_once_with("fetchStatus")

    def test_tester_only_or_flagged_items_require_dashboard_attention(self):
        tester = self.store({"publishedItemRevisionStatus": {
            "state": "PUBLISHED_TO_TESTERS", "distributionChannels": [{"crxVersion": "0.13.1"}],
        }})
        with self.assertRaisesRegex(RuntimeError, "only to testers"):
            tester.submit(self.archive, "0.13.1")
        flagged = self.store({"takenDown": True})
        with self.assertRaisesRegex(RuntimeError, "policy warning or takedown"):
            flagged.submit(self.archive, "0.13.1")
        tester.request.assert_called_once_with("fetchStatus")
        flagged.request.assert_called_once_with("fetchStatus")

    def test_native_host_allowlist_is_exact(self):
        origins = [f"chrome-extension://{ITEM_ID}/"]

        def generate(args, **_kwargs):
            if "input" in _kwargs:
                from types import SimpleNamespace
                payload = b'{"ok":false}'
                return SimpleNamespace(stdout=b"" if BUNDLED_ID in args[1] else len(payload).to_bytes(4, "little") + payload)
            Path(args[-1]).write_text(json.dumps({
                "name": "ai.sonafolio.meeting", "type": "stdio", "allowed_origins": origins,
            }))

        with patch("chrome_store.subprocess.run", side_effect=generate):
            check_host(self.archive, ITEM_ID)
            origins.append("chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/")
            with self.assertRaisesRegex(ValueError, "exact Chrome allowlist"):
                check_host(self.archive, ITEM_ID)
