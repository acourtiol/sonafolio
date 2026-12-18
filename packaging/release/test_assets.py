"""Contracts between runner artifacts, signed checksums and GitHub Releases."""
import hashlib
import json
import os
from types import SimpleNamespace
from unittest.mock import patch
from pathlib import Path
import tempfile
import unittest

from assets import collect, version
import publish
from publish import verify_assets


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.input = self.root / "collected"
        self.input.mkdir()
        self.value = version()
        self.names = ["Sonafolio-Windows-Setup.exe", "Sonafolio-Windows-ARM64-Setup.exe", "Sonafolio-macOS-Apple-Silicon.dmg",
                      "Sonafolio-linux-x64.AppImage", "Sonafolio-linux-arm64.AppImage"]
        for name in self.names:
            (self.input / name).write_bytes(name.encode())
        self.dest = self.root / "dist"

    def test_updater_requires_all_channels_and_matching_checksums(self):
        collect(self.input, self.dest, self.value)
        (self.dest / "SHA256SUMS.sigstore.json").write_text("bundle")
        for name in ("releases.installers.json", "releases.installers.json.sig"):
            (self.dest / name).write_bytes(name.encode())
            with (self.dest / "SHA256SUMS").open("a") as sums:
                sums.write(f"{hashlib.sha256(name.encode()).hexdigest()}  {name}\n")
        for channel in ("win-x64", "win-arm64", "osx-arm64"):
            for name in (f"releases.{channel}.json", f"releases.{channel}.json.sig",
                         f"SonafolioDesktop-{self.value}-{channel}-full.nupkg"):
                (self.dest / name).write_bytes(name.encode())
                with (self.dest / "SHA256SUMS").open("a") as sums:
                    sums.write(f"{hashlib.sha256(name.encode()).hexdigest()}  {name}\n")
            if channel != "osx-arm64":
                with self.assertRaises(ValueError):
                    publish.checked_files(self.dest, self.value)
        self.assertEqual(len(publish.checked_files(self.dest, self.value)), 18)
        (self.dest / "releases.osx-arm64.json").write_text("tampered")
        with self.assertRaises(ValueError):
            publish.checked_files(self.dest, self.value)

    def test_tag_matches_manifest(self):
        self.assertEqual(version("v" + self.value), self.value)
        with self.assertRaises(ValueError):
            version("v0.0.0-rc1")

    def test_complete_set_is_verified_after_upload(self):
        collect(self.input, self.dest, self.value)
        records = (self.dest / "SHA256SUMS").read_text().splitlines()
        self.assertEqual(len(records), 5)
        for record in records:
            digest, name = record.split("  ")
            self.assertEqual(hashlib.sha256((self.dest / name).read_bytes()).hexdigest(), digest)
        files = list(self.dest.iterdir())
        remote = {"assets": [
            {"name": file.name, "size": file.stat().st_size, "state": "uploaded",
             "digest": "sha256:" + hashlib.sha256(file.read_bytes()).hexdigest()} for file in files]}
        verify_assets(remote, files)
        files[0].write_bytes(b"changed")
        with self.assertRaises(ValueError):
            verify_assets(remote, files)

    def test_resumes_the_exact_draft_and_checks_remote_bytes_before_publication(self):
        collect(self.input, self.dest, self.value)
        (self.dest / "SHA256SUMS.sigstore.json").write_text("test bundle")
        tag = "v" + self.value
        release = {"id": 41, "tag_name": tag, "draft": True}
        calls = []

        def github(*args):
            calls.append(args)
            if args[0] == "release":
                return SimpleNamespace(stdout="")
            if "--paginate" in args:
                return SimpleNamespace(stdout=json.dumps([[release]]))
            if "/commits/" in args[1]:
                return SimpleNamespace(stdout="commit")
            self.assertEqual(args[1], "repos/team/app/releases/41")
            files = [{"name": p.name, "size": p.stat().st_size, "state": "uploaded",
                      "digest": "sha256:" + hashlib.sha256(p.read_bytes()).hexdigest()}
                     for p in self.dest.iterdir()]
            return SimpleNamespace(stdout=json.dumps(dict(release, assets=files)))

        env = {"GITHUB_REPOSITORY": "team/app", "GITHUB_REF_NAME": tag, "GITHUB_SHA": "commit"}
        with patch.dict(os.environ, env), patch("sys.argv", ["publish", str(self.dest)]), patch.object(publish, "gh", github):
            publish.main()
        self.assertIn(("api", "repos/team/app/releases/41", "--method", "PATCH", "-F", "draft=false"), calls)
        self.assertFalse(any("POST" in args for args in calls))

    def test_existing_prerelease_cannot_be_treated_as_a_stable_release(self):
        collect(self.input, self.dest, self.value)
        (self.dest / "SHA256SUMS.sigstore.json").write_text("test bundle")
        tag = "v" + self.value
        release = {"id": 41, "tag_name": tag, "draft": False, "prerelease": True}
        env = {"GITHUB_REPOSITORY": "team/app", "GITHUB_REF_NAME": tag, "GITHUB_SHA": "commit"}
        replies = [SimpleNamespace(stdout="commit"), SimpleNamespace(stdout=json.dumps([[release]]))]
        with patch.dict(os.environ, env), patch("sys.argv", ["publish", str(self.dest)]), \
                patch.object(publish, "gh", side_effect=replies) as github:
            with self.assertRaisesRegex(ValueError, "already names a prerelease"):
                publish.main()
            self.assertEqual(github.call_count, 2)

    def test_missing_and_duplicate_formats_stop_publication(self):
        nested = self.input / "other"
        nested.mkdir()
        bundle = self.names[0]
        (nested / bundle).write_bytes(b"duplicate")
        with self.assertRaises(ValueError):
            collect(self.input, self.dest, self.value)
        (nested / bundle).unlink()
        (self.input / self.names[-1]).unlink()
        with self.assertRaises(ValueError):
            collect(self.input, self.dest, self.value)
        self.assertFalse(self.dest.exists())

    def test_signed_checksums_must_name_the_tagged_version_installers(self):
        collect(self.input, self.dest, self.value)
        (self.dest / "SHA256SUMS.sigstore.json").write_text("test bundle")
        self.assertEqual(len(publish.checked_files(self.dest, self.value)), 7)
        with self.assertRaisesRegex(ValueError, "Unexpected installer in checksums"):
            publish.checked_files(self.dest, "0.0.0")

    def test_rerun_authenticates_the_original_published_installers(self):
        collect(self.input, self.dest, self.value)
        (self.dest / "SHA256SUMS.sigstore.json").write_text("new signature")
        (self.input / self.names[0]).write_bytes(b"first build with a different timestamp")
        original = self.root / "published"
        collect(self.input, original, self.value)
        (original / "SHA256SUMS.sigstore.json").write_text("original signature")
        assets = [{"name": p.name, "size": p.stat().st_size, "state": "uploaded",
                   "digest": "sha256:" + hashlib.sha256(p.read_bytes()).hexdigest()} for p in original.iterdir()]
        tag = "v" + self.value
        release = {"id": 41, "tag_name": tag, "draft": False, "assets": assets}

        def github(*args):
            if "--paginate" in args:
                return SimpleNamespace(stdout=json.dumps([[release]]))
            if args[:2] == ("release", "download"):
                destination = Path(args[args.index("--dir") + 1])
                for p in original.iterdir():
                    (destination / p.name).write_bytes(p.read_bytes())
                return SimpleNamespace(stdout="")
            self.assertEqual(args[1], f"repos/team/app/commits/{tag}")
            return SimpleNamespace(stdout="commit")

        def verify(command, *, check):
            self.assertTrue(check)
            self.assertEqual(command[:2], ["cosign", "verify-blob"])
            self.assertEqual(Path(command[-1]).read_bytes(), (original / "SHA256SUMS").read_bytes())
            self.assertEqual(Path(command[command.index("--bundle") + 1]).read_text(), "original signature")

        env = {"GITHUB_REPOSITORY": "team/app", "GITHUB_WORKFLOW_REF": "team/app/release@" + tag,
               "GITHUB_REF_NAME": tag, "GITHUB_SHA": "commit"}
        with patch.dict(os.environ, env), patch("sys.argv", ["publish", str(self.dest)]), \
                patch.object(publish, "gh", github), patch.object(publish.subprocess, "run", side_effect=verify) as cosign:
            publish.main()
            cosign.assert_called_once()


if __name__ == "__main__":
    unittest.main()
