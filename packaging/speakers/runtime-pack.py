#!/usr/bin/env python3
"""Resolve compatible publisher releases and assemble independently versioned speaker packs."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import sys
import tarfile
import tempfile
import urllib.request

ROOT = Path(__file__).resolve().parents[2]
PUBLISHER = "k2-fsa/sherpa-onnx"
SOURCE = f"https://raw.githubusercontent.com/{PUBLISHER}"
PINS = json.loads((ROOT / "build/SpeakerRuntime.json").read_text())
BASE = PINS["version"]


def get(url):
    headers = {"User-Agent": "sonafolio-runtime-qualification"}
    if url.startswith(f"https://api.github.com/repos/{PUBLISHER}/") and os.getenv("GH_TOKEN"):
        headers["Authorization"] = f"Bearer {os.environ['GH_TOKEN']}"
    with urllib.request.urlopen(urllib.request.Request(url, headers=headers), timeout=45) as response:
        return response.read(4 * 1024 * 1024)


def version(value):
    return tuple(map(int, value.split(".")))


def abi(header, functions):
    """Compare only declarations reachable from the helper's dynamic symbols."""
    header = re.sub(r"/\*.*?\*/|//[^\n]*", "", header, flags=re.S)
    declarations = dict(
        (name, body)
        for body, name in re.findall(
            r"(typedef\s+struct\s+\w+\s*(?:\{[^}]*\}\s*)?(SherpaOnnx\w+)\s*;)",
            header,
        )
    )
    declarations.update(
        (name, body)
        for body, name in re.findall(
            r"(typedef\s+\w+\s*\(\s*\*\s*(SherpaOnnx\w+)\s*\)\s*\([^;]*\)\s*;)",
            header,
        )
    )
    signatures = set()
    for function in functions:
        match = re.search(
            rf"SHERPA_ONNX_API\s+([^;#]*?\b{re.escape(function)}\s*\([^;]*?\))\s*;",
            header,
        )
        if match is None:
            raise ValueError(f"Sherpa C API is missing {function}")
        signatures.add(match[1])
    pending = list(signatures)
    while pending:
        for name in re.findall(r"\bSherpaOnnx\w+\b", pending.pop()):
            body = declarations.get(name)
            if body is not None and body not in signatures:
                signatures.add(body)
                pending.append(body)
    return sorted(re.sub(r"\s+", "", body) for body in signatures)


def resolved_pins():
    releases = json.loads(get(f"https://api.github.com/repos/{PUBLISHER}/releases?per_page=5"))
    candidates = [row for row in releases if not row["draft"] and not row["prerelease"]
                  and re.fullmatch(r"v\d+\.\d+\.\d+", row["tag_name"])]
    if not candidates:
        return dict(version=BASE, runtimes=PINS["runtimes"])
    release = max(candidates, key=lambda row: version(row["tag_name"][1:]))
    tag = release["tag_name"]
    baseline = dict(version=BASE, runtimes=PINS["runtimes"])
    if (
        release["draft"] or release["prerelease"]
        or not re.fullmatch(r"v\d+\.\d+\.\d+", tag)
        or version(tag[1:]) <= version(BASE)
    ):
        return baseline
    names = {
        name
        for path in ("native.rs", "parakeet.rs")
        for name in re.findall(r'b"(SherpaOnnx\w+)"', (ROOT / "crates/speakers/src" / path).read_text())
    }
    reference = abi(get(f"{SOURCE}/v{BASE}/sherpa-onnx/c-api/c-api.h").decode(), names)
    assets = {asset["name"]: asset for asset in release["assets"] if asset["state"] == "uploaded"}
    runtimes = {}
    for platform, pinned in PINS["runtimes"].items():
        filename = pinned["filename"].replace(f"v{BASE}-", f"{tag}-")
        url = f"https://github.com/{PUBLISHER}/releases/download/{tag}/{filename}"
        asset = assets.get(filename, {})
        digest = re.fullmatch(r"sha256:([a-f0-9]{64})", asset.get("digest") or "")
        if not digest or asset["browser_download_url"] != url or not 0 < asset["size"] < (64 << 20):
            print(f"Skipping {tag}: missing a verified {platform} SDK")
            return baseline
        runtimes[platform] = dict(filename=filename, url=url, size=asset["size"], sha256=digest[1])
    header = get(f"{SOURCE}/{tag}/sherpa-onnx/c-api/c-api.h").decode()
    try:
        if abi(header, names) == reference:
            return dict(version=tag[1:], runtimes=runtimes)
    except ValueError as error:
        print(error)
    print(f"Skipping {tag}: the helper's C API declarations changed")
    return baseline


def resolve(output):
    output.mkdir(parents=True, exist_ok=True)
    (output / "SPEAKERS.json").write_text(json.dumps(resolved_pins(), indent=2) + "\n")
    sources = [
        "Cargo.toml", "Cargo.lock", "build/SpeakerRuntime.json", "build/ModelCatalog.json",
        "crates/speakers/Cargo.toml",
        "packaging/build-speakers.py", ".github/workflows/speaker-runtime-packs.yml",
        "packaging/speakers/runtime-pack.py", "assets/sample/pilot.flac",
        *(str(path.relative_to(ROOT)) for path in sorted((ROOT / "crates/speakers").rglob("*.rs"))),
    ]
    contents = [(name, (ROOT / name).read_bytes()) for name in sources]
    contents.append(("SPEAKERS.json", (output / "SPEAKERS.json").read_bytes()))
    (output / "INPUTS.sha256").write_text(
        "".join(f"{hashlib.sha256(data).hexdigest()}  {name}\n" for name, data in contents)
    )


def stage(platform, output, runtime):
    subprocess.run(
        [sys.executable, str(ROOT / "packaging/build-speakers.py"),
         "--platform", platform, "--output", str(runtime), "--resolved", str(output / "SPEAKERS.json")],
        check=True,
    )
    resolved = json.loads((output / "SPEAKERS.json").read_text())
    settings = {"SONAFOLIO_SHERPA_VERSION": resolved["version"]}
    if platform.startswith("windows-"):
        for key, name in [
            ("SONAFOLIO_SHERPA_ORT_SHA256", "onnxruntime.dll"),
            ("SONAFOLIO_SHERPA_ORT_SHARED_SHA256", "onnxruntime_providers_shared.dll"),
        ]:
            with (runtime / "lib" / name).open("rb") as source:
                settings[key] = hashlib.file_digest(source, "sha256").hexdigest()
    with Path(os.environ["GITHUB_ENV"]).open("a", encoding="utf-8") as environment:
        for name, value in settings.items():
            environment.write(f"{name}={value}\n")


def qualify_parakeet(helper, runtime):
    catalog = json.loads((ROOT / "build/ModelCatalog.json").read_text())
    models = [item for item in catalog["components"] if item["id"].startswith("parakeet-v3-")]
    expected = {"encoder.int8.onnx", "decoder.int8.onnx", "joiner.int8.onnx", "tokens.txt"}
    if {Path(item["file"]).name for item in models} != expected or len(models) != len(expected):
        raise ValueError("The Parakeet model catalog no longer matches the helper")
    # Use the same length and SHA-256 checks as the Sherpa publisher downloads.
    staging = runpy.run_path(str(ROOT / "packaging/build-speakers.py"))
    acquire, asset_type = staging["acquire"], staging["Asset"]
    with tempfile.TemporaryDirectory() as working:
        workspace = Path(working)
        for model in models:
            pin = asset_type(Path(model["file"]).name, model["url"], model["bytes"], model["sha256"])
            acquire(pin, None, workspace)
        subprocess.run(
            [helper.resolve(), "--probe-parakeet", runtime.resolve(), workspace,
             (ROOT / "assets/sample/pilot.flac").resolve()],
            check=True,
            timeout=120,
        )



def pack(platform, output, runtime, helper):
    helper_dir = runtime / "bin"
    helper_dir.mkdir()
    installed = helper_dir / helper.name
    installed.write_bytes(helper.read_bytes())
    installed.chmod(0o755)
    if platform == "macos-arm64":
        for library in sorted((runtime / "lib").iterdir()):
            metadata = subprocess.check_output(["otool", "-l", library], text=True)
            if not re.search(r"cmd LC_RPATH\s+cmdsize \d+\s+path @loader_path \(", metadata):
                subprocess.run(["install_name_tool", "-add_rpath", "@loader_path", library], check=True)
        for binary in [installed, *(runtime / "lib").iterdir()]:
            identity = os.getenv("SONAFOLIO_MAC_SIGN_IDENTITY")
            signing = ["--options", "runtime", "--timestamp", "--sign", identity] if identity else ["--sign", "-"]
            subprocess.run(["codesign", "--force", *signing, binary], check=True)
            subprocess.run(["codesign", "--verify", "--strict", binary], check=True)
    subprocess.run(
        [installed.resolve(), "--probe-provider", runtime.resolve(),
         (ROOT / "assets/sample/pilot.flac").resolve(), "diarization"],
        env={**os.environ, "SONAFOLIO_SHERPA_BACKEND": "cpu"},
        check=True,
        timeout=120,
    )
    qualify_parakeet(installed, runtime)
    with tarfile.open(output / f"sonafolio-speakers-v1-{platform}.tar.gz", "w:gz") as archive:
        for name in ("bin", "lib", "THIRD_PARTY_NOTICES.txt", "manifest.json"):
            archive.add(runtime / name, arcname=name)
        # Separate namespace keeps v1 readers that fetch data independently compatible.
        for name in ("models", "licenses"):
            archive.add(runtime / name, arcname=f"resources/{name}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("resolve", "stage", "pack"))
    parser.add_argument("output", type=Path)
    parser.add_argument("--platform", choices=PINS["runtimes"])
    parser.add_argument("--runtime", type=Path)
    parser.add_argument("--helper", type=Path)
    args = parser.parse_args()
    if args.command == "resolve":
        resolve(args.output)
    elif args.command == "stage":
        stage(args.platform, args.output, args.runtime)
    else:
        pack(args.platform, args.output, args.runtime, args.helper)


if __name__ == "__main__":
    main()
