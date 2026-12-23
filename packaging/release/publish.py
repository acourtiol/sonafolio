"""Publish a complete, verified draft using the current repository's Actions token."""
import json
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from assets import UPDATE_CHANNELS, installer_inputs, version


def gh(*args, check=True):
    return subprocess.run(["gh", *args], capture_output=True, text=True, check=check)


def checked_files(directory, release_version):
    files = sorted(directory.iterdir())
    sums = directory / "SHA256SUMS"
    expected = {"SHA256SUMS", "SHA256SUMS.sigstore.json"}
    remaining = set(installer_inputs(release_version).values())
    if any(p.suffix == ".nupkg" or p.name.startswith("releases.") for p in files):
        remaining.update(["releases.installers.json", "releases.installers.json.sig"])
        for channel in UPDATE_CHANNELS:
            remaining.update([f"SonafolioDesktop-{release_version}-{channel}-full.nupkg",
                              f"releases.{channel}.json", f"releases.{channel}.json.sig"])
    for line in sums.read_text(encoding="ascii").splitlines():
        digest, name = line.split("  ")
        if name not in remaining:
            raise ValueError(f"Unexpected installer in checksums for {release_version}")
        remaining.remove(name)
        with (directory / name).open("rb") as stream:
            if hashlib.file_digest(stream, "sha256").hexdigest() != digest:
                raise ValueError(f"Checksum verification failed for {name}")
        expected.add(name)
    if remaining or {p.name for p in files} != expected:
        raise ValueError("Incomplete or unexpected release files")
    return files


def main():
    directory = Path(sys.argv[1])
    repo = os.environ["GITHUB_REPOSITORY"]
    tag = os.environ["GITHUB_REF_NAME"]
    release_version = version(tag)
    commit = os.environ["GITHUB_SHA"]
    if gh("api", f"repos/{repo}/commits/{tag}", "--jq", ".sha").stdout.strip() != commit:
        raise ValueError("The tag no longer points at this workflow's commit")
    files = checked_files(directory, release_version)
    releases = f"repos/{repo}/releases"
    # Listing with the release token includes drafts. A tag lookup by itself
    # cannot reliably find a draft after a previous run's upload failed.
    pages = json.loads(gh("api", "--paginate", "--slurp", releases + "?per_page=100").stdout)
    matches = [item for page in pages for item in page if item["tag_name"] == tag]
    if len(matches) > 1:
        raise ValueError(f"Multiple releases already use {tag}")
    release = matches[0] if matches else None
    if release is not None and release.get("prerelease"):
        raise ValueError(f"{tag} already names a prerelease. Verify the release before publishing.")
    if release is None:
        highlights = ("Start your next call while the previous meeting finishes transcribing. "
                 "Review related discussions with timestamped references, attach Drive links and create Google Docs from summaries or minutes.\n\n"
                 if release_version == "1.2.0" else "")
        if release_version == "1.2.1":
            highlights = ("On Mac, automatic calendar refreshes and Drive backups now pause if Keychain needs your approval. "
                          "To resume calendar sync, open Agenda and choose Refresh calendar.\n\n")
        if release_version == "1.2.2":
            highlights = ("Choose how quickly you want words to appear during a call and review download sizes before setup. "
                          "French controls now wrap in narrow windows. On Apple silicon, automatic setup downloads Whisper Metal only. "
                          "Right-click the Mac menu bar icon to open recording controls or quit Sonafolio.\n\n")
        if release_version == "1.3.0":
            highlights = (
                "During a meeting, select a line in Notes and choose **Expand selection or line**. "
                "Check the draft against the linked timestamps before adding it. Your original notes stay in place.\n\n"
                "Whisper now catches more language changes after short pauses. On Mac, it can process several clips "
                "without reloading the model.\n\n"
                "In **Settings → Models & hardware**, you can try experimental assistants for Apple silicon, "
                "AMD Ryzen AI, Intel, NVIDIA RTX and Snapdragon X. Sonafolio tests live questions and summaries "
                "separately. Your regular assistant remains available. "
                f"[Hardware and setup guide](https://github.com/{repo}/blob/{tag}/docs/local-engines.md).\n\n"
            )
        notes = (highlights + "If you use 1.1.2 or earlier, install this version manually once. "
                 "Choose the Apple silicon DMG, the Windows Setup executable for your processor, or the Linux AppImage. "
                 f"[Installation and first-launch instructions](https://github.com/{repo}/blob/{tag}/docs/install.md).\n\n"
                 "GitHub Actions signed SHA256SUMS with Sigstore. Use it to verify the five installers. "
                 "The Windows installers have no Authenticode signature.")
        release = json.loads(gh("api", releases, "--method", "POST", "-f", f"tag_name={tag}",
                                "-f", f"target_commitish={commit}", "-f", f"name=Sonafolio {tag}",
                                "-f", f"body={notes}", "-F", "draft=true").stdout)
    elif not release["draft"]:
        # Installer timestamps and keyless certificates can change on a rebuild.
        # Re-verify the original publication without touching any published byte.
        if {asset["name"] for asset in release["assets"]} != {p.name for p in files}:
            raise ValueError("Unexpected files in the published release")
        with tempfile.TemporaryDirectory() as temp:
            original = Path(temp)
            gh("release", "download", tag, "--repo", repo, "--dir", temp)
            verify_assets(release, checked_files(original, release_version))
            subprocess.run(["cosign", "verify-blob", "--bundle", str(original / "SHA256SUMS.sigstore.json"),
                            "--certificate-identity", f"https://github.com/{os.environ['GITHUB_WORKFLOW_REF']}",
                            "--certificate-oidc-issuer", "https://token.actions.githubusercontent.com",
                            str(original / "SHA256SUMS")], check=True)
        return
    gh("release", "upload", tag, "--repo", repo, "--clobber", *map(str, files))
    route = f"{releases}/{int(release['id'])}"
    draft = json.loads(gh("api", route).stdout)
    if draft.get("tag_name") != tag or not draft.get("draft") or draft.get("prerelease"):
        raise ValueError("The release changed while the draft was being prepared")
    verify_assets(draft, files)
    if gh("api", f"repos/{repo}/commits/{tag}", "--jq", ".sha").stdout.strip() != commit:
        raise ValueError("The tag moved while the draft was being prepared")
    gh("api", route, "--method", "PATCH", "-F", "draft=false")


def verify_assets(release, files):
    remote = {asset["name"]: asset for asset in release["assets"]}
    if set(remote) != {p.name for p in files}:
        raise ValueError("GitHub release asset set differs from the verified build")
    for path in files:
        asset = remote[path.name]
        with path.open("rb") as content:
            digest = "sha256:" + hashlib.file_digest(content, "sha256").hexdigest()
        if asset["state"] != "uploaded" or asset["digest"] != digest or asset["size"] != path.stat().st_size:
            raise ValueError(f"GitHub asset verification failed for {path.name}")


if __name__ == "__main__":
    main()
