import json
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path


class ChromeReleaseTest(unittest.TestCase):
    def test_store_upload_keeps_the_pilot_assets_and_leaves_identity_to_the_store(self):
        script = Path(__file__).resolve().parents[1] / "build-chrome.py"
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for name, options in [("pilot", []), ("store", ["--store"])]:
                subprocess.run(
                    [sys.executable, script, *options, "--output", root / f"{name}.zip"],
                    check=True,
                )
            with zipfile.ZipFile(root / "pilot.zip") as pilot, zipfile.ZipFile(root / "store.zip") as store:
                self.assertEqual(set(store.namelist()), set(pilot.namelist()))
                self.assertIn("fonts/InstrumentSans.woff2", pilot.namelist())
                self.assertNotIn("fonts/InstrumentSerif-Regular.woff2", pilot.namelist())
                pilot_manifest = json.loads(pilot.read("manifest.json"))
                self.assertTrue(pilot_manifest.pop("key"))
                self.assertEqual(json.loads(store.read("manifest.json")), pilot_manifest)
                for name in set(pilot.namelist()) - {"manifest.json"}:
                    self.assertEqual(store.read(name), pilot.read(name), name)
