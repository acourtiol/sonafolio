#!/usr/bin/env python3
"""Stage pinned, offline Sherpa-ONNX speaker diarization runtime assets."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import pathlib
import platform
import shutil
import sys
import tarfile
import tempfile
import urllib.request
from dataclasses import dataclass
from typing import NoReturn


PINS = json.loads((pathlib.Path(__file__).resolve().parents[1] / "build/SpeakerRuntime.json").read_text())
VERSION = PINS["version"]
MAX_ARCHIVE_EXPANSION = 128 * 1024 * 1024
MAX_MODEL_ARCHIVE_EXPANSION = 32 * 1024 * 1024


@dataclass(frozen=True)
class Asset:
    filename: str
    url: str
    size: int
    sha256: str


RUNTIMES = {k: Asset(**v) for k, v in PINS["runtimes"].items()}
MODELS = {k: Asset(**v) for k, v in PINS["models"].items()}
LICENSES = {k: Asset(**v) for k, v in PINS["licenses"].items()}
RUNTIME_FILES = PINS["runtime_files"]
RUNTIME_ARCHIVE_MEMBERS = {
    "linux-x64": {
        "sherpa-onnx-v2.0.4-linux-x64-shared-no-tts-lib",
        "sherpa-onnx-v2.0.4-linux-x64-shared-no-tts-lib/lib",
        "sherpa-onnx-v2.0.4-linux-x64-shared-no-tts-lib/lib/libonnxruntime.so",
        "sherpa-onnx-v2.0.4-linux-x64-shared-no-tts-lib/lib/libsherpa-onnx-cxx-api.so",
        "sherpa-onnx-v2.0.4-linux-x64-shared-no-tts-lib/lib/libsherpa-onnx-c-api.so",
    },
    "windows-x64": {
        "sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-no-tts-lib",
        "sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-no-tts-lib/lib",
        "sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-no-tts-lib/lib/onnxruntime.dll",
        "sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-no-tts-lib/lib/onnxruntime.lib",
        "sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-no-tts-lib/lib/onnxruntime_providers_shared.dll",
        "sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-no-tts-lib/lib/sherpa-onnx-c-api.dll",
        "sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-no-tts-lib/lib/sherpa-onnx-c-api.lib",
        "sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-no-tts-lib/lib/sherpa-onnx-cxx-api.dll",
        "sherpa-onnx-v2.0.4-win-x64-shared-MT-Release-no-tts-lib/lib/sherpa-onnx-cxx-api.lib",
    },
    "macos-arm64": {
        "sherpa-onnx-v2.0.4-osx-arm64-shared-no-tts-lib",
        "sherpa-onnx-v2.0.4-osx-arm64-shared-no-tts-lib/lib",
        "sherpa-onnx-v2.0.4-osx-arm64-shared-no-tts-lib/lib/libonnxruntime.dylib",
        "sherpa-onnx-v2.0.4-osx-arm64-shared-no-tts-lib/lib/libsherpa-onnx-cxx-api.dylib",
        "sherpa-onnx-v2.0.4-osx-arm64-shared-no-tts-lib/lib/libsherpa-onnx-c-api.dylib",
    },
}
for arm, x64, old, new in (
    ("linux-arm64", "linux-x64", "linux-x64-shared-no-tts-lib", "linux-aarch64-shared-cpu-lib"),
    ("windows-arm64", "windows-x64", "win-x64-", "win-arm64-"),
):
    RUNTIME_ARCHIVE_MEMBERS[arm] = {
        member.replace(old, new) for member in RUNTIME_ARCHIVE_MEMBERS[x64]
    }


def fail(message: str) -> NoReturn:
    raise SystemExit(f"build-speakers: {message}")


def inferred_platform() -> str:
    machine = platform.machine().lower()
    if sys.platform == "win32" and machine in ("amd64", "x86_64"):
        return "windows-x64"
    if sys.platform == "win32" and machine in ("arm64", "aarch64"):
        return "windows-arm64"
    if sys.platform == "darwin" and machine in ("arm64", "aarch64"):
        return "macos-arm64"
    if sys.platform.startswith("linux") and machine in ("amd64", "x86_64"):
        return "linux-x64"
    if sys.platform.startswith("linux") and machine in ("arm64", "aarch64"):
        return "linux-arm64"
    fail(f"unsupported host platform/architecture: {sys.platform}/{machine}")


def verified_file(path: pathlib.Path, asset: Asset) -> pathlib.Path:
    try:
        size = path.stat().st_size
        if size != asset.size:
            fail(f"{asset.filename} length mismatch: expected {asset.size}, got {size}")
        with path.open("rb") as source:
            digest = hashlib.file_digest(source, "sha256").hexdigest()
    except OSError as error:
        fail(f"could not read {path}: {error}")
    if digest != asset.sha256:
        fail(f"{asset.filename} SHA-256 mismatch: expected {asset.sha256}, got {digest}")
    return path


def acquire(asset: Asset, source_dir: pathlib.Path | None, work: pathlib.Path) -> pathlib.Path:
    if source_dir is not None:
        source = source_dir / asset.filename
        if source.is_file():
            return verified_file(source, asset)
        fail(f"offline source directory is missing {asset.filename}")
    destination = work / asset.filename
    digest = hashlib.sha256()
    total = 0
    try:
        with urllib.request.urlopen(asset.url, timeout=60) as response:
            with destination.open("wb") as output:
                while chunk := response.read(1024 * 1024):
                    total += len(chunk)
                    if total > asset.size:
                        fail(f"download exceeded pinned size for {asset.filename}")
                    digest.update(chunk)
                    output.write(chunk)
    except Exception as error:
        fail(f"could not download {asset.filename}: {error}")
    if total != asset.size:
        fail(f"{asset.filename} length mismatch: expected {asset.size}, got {total}")
    actual = digest.hexdigest()
    if actual != asset.sha256:
        fail(f"{asset.filename} SHA-256 mismatch: expected {asset.sha256}, got {actual}")
    return destination


def checked_members(
    tar: tarfile.TarFile,
    allowed: set[str],
    required_files: set[str],
    limit: int,
) -> dict[str, tarfile.TarInfo]:
    result: dict[str, tarfile.TarInfo] = {}
    total = 0
    for member in tar.getmembers():
        name = member.name
        relative = pathlib.PurePosixPath(name.rstrip("/"))
        if (
            not name
            or "\\" in name
            or "//" in name
            or relative.is_absolute()
            or any(part in ("", ".", "..") for part in relative.parts)
            or name in result
        ):
            fail(f"unsafe or duplicate archive path: {name!r}")
        if not (member.isdir() or member.isfile()):
            fail(f"unsupported link or special archive member: {name}")
        if name not in allowed:
            fail(f"unexpected file in pinned archive: {name}")
        if member.isfile():
            total += member.size
            if member.size < 0 or total > limit:
                fail("archive exceeds the permitted uncompressed size")
        result[name] = member
    missing = required_files - {name for name, member in result.items() if member.isfile()}
    if missing:
        fail(f"pinned archive is missing required files: {', '.join(sorted(missing))}")
    return result


def extract_runtime(
    archive: pathlib.Path, target: str, output: pathlib.Path, version: str
) -> None:
    def versioned(name: str) -> str:
        return name.replace(f"sherpa-onnx-v{VERSION}-", f"sherpa-onnx-v{version}-")

    files = {versioned(name): destination for name, destination in RUNTIME_FILES[target].items()}
    allowed = {versioned(name) for name in RUNTIME_ARCHIVE_MEMBERS[target]}
    try:
        with tarfile.open(archive, "r:bz2") as tar:
            members = checked_members(tar, allowed, set(files), MAX_ARCHIVE_EXPANSION)
            for archive_name, relative in files.items():
                source = tar.extractfile(members[archive_name])
                if source is None:
                    fail(f"could not read {archive_name}")
                destination = output / relative
                destination.parent.mkdir(parents=True, exist_ok=True)
                with source, destination.open("xb") as target_file:
                    shutil.copyfileobj(source, target_file)
    except (OSError, tarfile.TarError) as error:
        fail(f"could not extract pinned Sherpa runtime: {error}")


def extract_segmentation(archive: pathlib.Path, output: pathlib.Path) -> pathlib.Path:
    prefix = "sherpa-onnx-pyannote-segmentation-3-0"
    model_name = f"{prefix}/model.onnx"
    license_name = f"{prefix}/LICENSE"
    expected_names = {
        f"{prefix}/",
        *(f"{prefix}/{name}" for name in (
            "model.int8.onnx", "LICENSE", "vad-onnx.py", "speaker-diarization-torch.py",
            "vad-torch.py", "run.sh", "README.md", "speaker-diarization-onnx.py",
            "model.onnx", "show-onnx.py", "export-onnx.py",
        )),
    }
    try:
        with tarfile.open(archive, "r:bz2") as tar:
            # Tar producers vary between `dir` and `dir/` spelling. Normalize only
            # this known top-level directory before validating member uniqueness.
            normalized = []
            for member in tar.getmembers():
                if member.name == f"{prefix}/":
                    member.name = prefix
                normalized.append(member)
            tar.members = normalized
            allowed = {prefix, *(name for name in expected_names if not name.endswith("/"))}
            members = checked_members(
                tar, allowed, {model_name, license_name}, MAX_MODEL_ARCHIVE_EXPANSION
            )
            for name in (model_name, license_name):
                source = tar.extractfile(members[name])
                if source is None:
                    fail(f"could not read {name}")
                relative = pathlib.Path("models") / prefix / pathlib.PurePosixPath(name).name
                destination = output / relative
                destination.parent.mkdir(parents=True, exist_ok=True)
                with source, destination.open("xb") as target_file:
                    shutil.copyfileobj(source, target_file)
    except (OSError, tarfile.TarError) as error:
        fail(f"could not extract pinned segmentation model: {error}")
    return output / "models" / prefix / "model.onnx"


def copy_verified(source: pathlib.Path, destination: pathlib.Path, asset: Asset) -> None:
    verified_file(source, asset)
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, destination)
    verified_file(destination, asset)


def build(
    target: str,
    output: pathlib.Path,
    source_dir: pathlib.Path | None,
    version: str,
    sdk: Asset,
) -> None:
    output = output.absolute()
    if output.exists() or output.is_symlink():
        fail(f"refusing to overwrite existing output directory: {output}")
    output.parent.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(
        prefix=".sonafolio-speakers-", dir=output.parent
    ) as temporary:
        work = pathlib.Path(temporary)
        stage = work / "package"
        stage.mkdir()
        runtime = acquire(sdk, source_dir, work)
        extract_runtime(runtime, target, stage, version)

        campplus = acquire(MODELS["campplus"], source_dir, work)
        models_dir = stage / "models"
        models_dir.mkdir(parents=True, exist_ok=True)
        copy_verified(
            campplus,
            models_dir / MODELS["campplus"].filename,
            MODELS["campplus"],
        )

        segmentation_source = (
            source_dir / MODELS["segmentation_model"].filename
            if source_dir is not None
            else None
        )
        if segmentation_source is not None and segmentation_source.is_file():
            segmentation_path = models_dir / "sherpa-onnx-pyannote-segmentation-3-0/model.onnx"
            copy_verified(segmentation_source, segmentation_path, MODELS["segmentation_model"])
            local_license = source_dir / "pyannote-LICENSE"
            if not local_license.is_file():
                fail("offline source directory is missing pyannote-LICENSE")
            copy_verified(
                local_license,
                segmentation_path.parent / "LICENSE",
                MODELS["segmentation_license"],
            )
        else:
            segmentation_archive = acquire(MODELS["segmentation_archive"], source_dir, work)
            segmentation_path = extract_segmentation(segmentation_archive, stage)
            verified_file(segmentation_path, MODELS["segmentation_model"])
            verified_file(segmentation_path.parent / "LICENSE", MODELS["segmentation_license"])

        license_dir = stage / "licenses"
        license_dir.mkdir()
        for license_asset in LICENSES.values():
            source = acquire(license_asset, source_dir, work)
            copy_verified(source, license_dir / license_asset.filename, license_asset)

        manifest = {
            "runtime": "sherpa-onnx",
            "version": version,
            "platform": target,
            "runtime_archive": {
                "file": sdk.filename,
                "size": sdk.size,
                "sha256": sdk.sha256,
            },
            "models": {
                "pyannote-segmentation-3-0/model.onnx": {
                    "size": MODELS["segmentation_model"].size,
                    "sha256": MODELS["segmentation_model"].sha256,
                },
                MODELS["campplus"].filename: {
                    "size": MODELS["campplus"].size,
                    "sha256": MODELS["campplus"].sha256,
                },
            },
        }
        (stage / "manifest.json").write_text(
            json.dumps(manifest, indent=2) + "\n", encoding="utf-8"
        )
        notices = (
            "Sonafolio speaker runtime and model notices\n"
            "==============================================\n\n"
            f"Sherpa-ONNX {version} (Apache-2.0) and ONNX Runtime (MIT). "
            f"Sherpa-ONNX source: https://github.com/k2-fsa/sherpa-onnx/tree/v{version}.\n"
            "The bundled Apache license text is in licenses/Apache-2.0.txt.\n\n"
            "The CAM++ model is from the ModelScope 3D-Speaker project; its upstream "
            "Apache license is in licenses/3D-Speaker-Apache-2.0.txt.\n\n"
            "The Pyannote segmentation model includes its upstream MIT license at "
            "models/sherpa-onnx-pyannote-segmentation-3-0/LICENSE.\n"
        )
        (stage / "THIRD_PARTY_NOTICES.txt").write_text(notices, encoding="utf-8")
        try:
            os.replace(stage, output)
        except OSError as error:
            fail(f"could not publish speaker runtime to {output}: {error}")
    print(f"Installed Sherpa-ONNX {version} speaker assets for {target}: {output}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--platform", choices=("auto", *RUNTIMES), default="auto")
    parser.add_argument(
        "--output",
        type=pathlib.Path,
        required=True,
        help="runtime directory, normally target/release/runtimes/speakers",
    )
    parser.add_argument(
        "--source-dir",
        type=pathlib.Path,
        help="use local files matching pinned asset names instead of downloading",
    )
    parser.add_argument("--resolved", type=pathlib.Path, help="CI qualification input")
    args = parser.parse_args()
    target = inferred_platform() if args.platform == "auto" else args.platform
    source_dir = args.source_dir.resolve() if args.source_dir else None
    resolved = json.loads(args.resolved.read_text()) if args.resolved else PINS
    build(target, args.output, source_dir, resolved["version"], Asset(**resolved["runtimes"][target]))


if __name__ == "__main__":
    main()
