"""Publish only qualified, immutable component recipes. Run from the repository root."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlsplit

REPOSITORY = "acourtiol/sonafolio-runtimes"
FILE = "runtime-catalog-v1.json"
EXPIRY_FILE = "runtime-catalog-v1.expiry.json"
CATALOG_LIFETIME = 30 * 24 * 60 * 60
RENEWAL_WINDOW = 7 * 24 * 60 * 60
CLOCK_SKEW = 5 * 60
TARGETS = ["LinuxX86_64", "LinuxAarch64", "WindowsX86_64", "WindowsAarch64", "MacosAarch64"]


def check(records):
    if any(key.endswith("/mcp") for key in records):
        raise ValueError("MCP is built into the desktop")
    for platform in TARGETS:
        minimum = ["speakers-pack", "media-ffmpeg", "speech-cpu"]
        minimum.append("assistant-metal" if platform == "MacosAarch64" else "assistant-cpu")
        if platform == "MacosAarch64":
            minimum.append("speech-metal")
        for component in minimum:
            if f"{platform}/{component}" not in records:
                raise ValueError(f"Missing required {platform}/{component}")
    for key, record in records.items():
        if not record["assets"] or not record["entry"] or record["revision"] <= 0:
            raise ValueError(f"Invalid record {key}")
        for asset in record["assets"]:
            if (not re.fullmatch("[a-f0-9]{64}", asset["sha256"]) or
                    not 0 < asset["bytes"] <= 2**31 or urlsplit(asset["url"]).scheme != "https"):
                raise ValueError(f"Invalid asset in {key}")


def signature(data, private=None, signature=None, filename=FILE):
    """Match the desktop's domain-separated Ed25519 verifier."""
    public = bytes.fromhex(os.environ["SONAFOLIO_RUNTIME_PUBLIC_KEY"])
    if len(public) != 32:
        raise ValueError("Invalid catalog public key")
    with tempfile.TemporaryDirectory() as work:
        payload = Path(work, "payload")
        payload.write_bytes(b"Sonafolio updates v1\n" + filename.encode() + b"\n" + data)
        sig = Path(work, "signature")
        if private:
            signature = subprocess.check_output(
                ["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", "/dev/stdin", "-in", payload],
                input=private.encode())
        sig.write_bytes(signature)
        subprocess.run(["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER",
                        "-inkey", "/dev/stdin", "-in", payload, "-sigfile", sig], check=True,
                       input=bytes.fromhex("302a300506032b6570032100") + public)
        return signature


def expiration(data, revision, now=None):
    issued = int(time.time()) if now is None else int(now)
    return (json.dumps({
        "revision": int(revision),
        "catalog_sha256": hashlib.sha256(data).hexdigest(),
        "issued_at_unix": issued,
        "expires_at_unix": issued + CATALOG_LIFETIME,
    }, sort_keys=True, indent=2) + "\n").encode()


def validate_expiration(metadata, data, revision, now=None, allow_expired=False):
    now = int(time.time()) if now is None else int(now)
    value = json.loads(metadata)
    issued = value.get("issued_at_unix")
    expires = value.get("expires_at_unix")
    if (type(value.get("revision")) is not int or value["revision"] != revision or
            value.get("catalog_sha256") != hashlib.sha256(data).hexdigest() or
            type(issued) is not int or type(expires) is not int or
            issued > now + CLOCK_SKEW or expires <= issued or
            expires - issued > CATALOG_LIFETIME or
            (not allow_expired and expires <= now)):
        raise ValueError("Invalid, expired, or mismatched runtime catalog expiration")
    return expires


def expiration_assets_present(names):
    found = {EXPIRY_FILE, EXPIRY_FILE + ".sig"} & set(names)
    if found and len(found) != 2:
        raise ValueError("Incomplete runtime catalog expiration assets")
    return bool(found)


def publication_needed(records, old, expires_at, now=None):
    now = int(time.time()) if now is None else int(now)
    return records != old or expires_at is None or expires_at <= now + RENEWAL_WINDOW


def verify_catalog(records, expires_at, now=None):
    check(records)
    now = int(time.time()) if now is None else int(now)
    if expires_at is None or expires_at <= now:
        raise ValueError("Missing or expired signed runtime catalog sidecar")


def previous():
    tags = subprocess.check_output(["gh", "release", "list", "--limit", "100", "--json",
                                    "tagName,isPrerelease,isDraft"])
    rev = max((int(t["tagName"].split("-")[-1]) for t in json.loads(tags)
               if not t["isPrerelease"] and not t["isDraft"]
               and re.fullmatch("runtime-catalog-v1-[0-9]+", t["tagName"])), default=0)
    if not rev:
        return {}, None
    tag = f"runtime-catalog-v1-{rev}"
    def read(name):
        return subprocess.check_output(["gh", "release", "download", tag,
                                        "-p", name, "-O", "-"])
    data = read(FILE)
    signature(data, signature=read(FILE + ".sig"))
    release = json.loads(subprocess.check_output(["gh", "release", "view", tag, "--json", "assets"]))
    has_expiration = expiration_assets_present(asset["name"] for asset in release["assets"])
    expires_at = None
    if has_expiration:
        metadata = read(EXPIRY_FILE)
        signature(metadata, signature=read(EXPIRY_FILE + ".sig"), filename=EXPIRY_FILE)
        expires_at = validate_expiration(metadata, data, rev, allow_expired=True)
    return json.loads(data), expires_at


def mirror(records, directory, tag):
    """Keep redistributable upstream archives byte-identical and retain provenance."""
    for key, record in records.items():
        if key.split("/")[1] not in {"assistant-metal", "assistant-cpu", "speech-cpu", "assistant-vulkan", "assistant-opencl", "speech-opencl"}:
            continue
        for asset in record["assets"]:
            url = asset["url"]
            if not url.startswith(("https://github.com/ggml-org/llama.cpp/releases/download/",
                                   "https://github.com/ggml-org/whisper.cpp/releases/download/")):
                continue
            name = url.split("/")[-1]
            if not re.fullmatch(r"[a-zA-Z0-9._+-]+", name):
                raise ValueError("Unexpected archive name")
            path = directory / name
            if not path.exists():
                subprocess.run(["curl", "--proto", "=https", "--fail", "--location", "--retry", "3",
                                "--max-filesize", str(asset["bytes"]), "-o", path, url], check=True)
            with path.open("rb") as stream:
                if path.stat().st_size != asset["bytes"] or hashlib.file_digest(stream, "sha256").hexdigest() != asset["sha256"]:
                    raise ValueError(f"Digest mismatch for {name}")
            asset["upstream_url"] = url
            asset["url"] = f"https://github.com/{REPOSITORY}/releases/download/{tag}/{name}"


def main():
    os.environ["GH_REPO"] = REPOSITORY
    private = os.environ.pop("CATALOG_SIGNING_KEY", None)
    old, expires_at = previous()
    if sys.argv[1] == "verify":
        verify_catalog(old, expires_at)
        return
    if not private:
        raise ValueError("Missing SONAFOLIO_RUNTIME_SIGNING_KEY")
    # Retire the separate MCP package. Re-mirror the initial catalog's upstream
    # archives so that removing its obsolete MCP references cannot strand clients.
    records = {k: v for k, v in old.items() if not k.endswith("/mcp")}
    if len(records) != len(old):
        for record in records.values():
            for asset in record["assets"]:
                if "upstream_url" in asset:
                    asset["url"] = asset.pop("upstream_url")
    for path in sorted(Path("resolved").glob("*.json")):
        for key, record in json.loads(path.read_bytes()).items():
            if key not in old or record["revision"] > old[key]["revision"]:
                records[key] = record
    check(records)
    now = int(time.time())
    if not publication_needed(records, old, expires_at, now):
        print("No catalog changes and expiry is more than seven days away")
        return
    tag = "runtime-catalog-v1-" + str(int(os.environ["GITHUB_RUN_NUMBER"]))
    with tempfile.TemporaryDirectory() as directory:
        folder = Path(directory)
        mirror(records, folder, tag)
        data = (json.dumps(records, sort_keys=True, indent=2) + "\n").encode()
        (folder / FILE).write_bytes(data)
        (folder / (FILE + ".sig")).write_bytes(signature(data, private=private))
        expiry = expiration(data, int(os.environ["GITHUB_RUN_NUMBER"]), now=now)
        (folder / EXPIRY_FILE).write_bytes(expiry)
        (folder / (EXPIRY_FILE + ".sig")).write_bytes(
            signature(expiry, private=private, filename=EXPIRY_FILE))
        subprocess.run(["gh", "release", "create", tag, "--target", os.environ["GITHUB_SHA"],
                        "--latest", "--title", tag, "--notes", "Signed Sonafolio runtime catalog",
                        *sorted(folder.iterdir())], check=True)


if __name__ == "__main__":
    main()
