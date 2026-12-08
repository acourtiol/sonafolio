#!/usr/bin/env python3
"""Build the pinned whisper.cpp CLI runtime used by the desktop app."""

from __future__ import annotations

import argparse
import hashlib
import os
import pathlib
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
from typing import NoReturn
import urllib.error
import urllib.request


BASELINE_VERSION = "1.9.6"
UPSTREAM_VERSION = os.environ.get("SONAFOLIO_WHISPER_VERSION", BASELINE_VERSION)
UPSTREAM_COMMIT = os.environ.get(
    "SONAFOLIO_WHISPER_COMMIT", "96ec4d9823e9d0211944172da35f9f29134af990"
)
SOURCE_SHA256 = os.environ.get(
    "SONAFOLIO_WHISPER_SOURCE_SHA256",
    "4d46e659151f31535b3947e322a58b0c604d3cbe93dfb284294e989a19d25ad7",
)
SOURCE_URL = f"https://github.com/ggml-org/whisper.cpp/archive/{UPSTREAM_COMMIT}.tar.gz"


def fail(message: str) -> NoReturn:
    raise SystemExit(f"build-whisper: {message}")


def download_source(
    destination: pathlib.Path, source_archive: pathlib.Path | None = None
) -> pathlib.Path:
    archive = destination / "whisper.cpp.tar.gz"
    cached = source_archive is not None and source_archive.exists()
    if cached:
        shutil.copyfile(source_archive, archive)
    else:
        for attempt in range(3):
            try:
                with urllib.request.urlopen(SOURCE_URL, timeout=60) as response:
                    with archive.open("wb") as output:
                        shutil.copyfileobj(response, output, length=1024 * 1024)
                break
            except (urllib.error.URLError, TimeoutError) as error:
                if attempt == 2:
                    fail(f"could not download pinned source archive: {error}")
                time.sleep(2 ** attempt)
    with archive.open("rb") as source:
        actual = hashlib.file_digest(source, "sha256").hexdigest()
    if actual != SOURCE_SHA256:
        fail(f"source archive SHA-256 mismatch: expected {SOURCE_SHA256}, got {actual}")
    if source_archive is not None and not cached:
        with tempfile.NamedTemporaryFile(dir=source_archive.parent, delete=False) as copy:
            temporary_archive = pathlib.Path(copy.name)
        try:
            shutil.copyfile(archive, temporary_archive)
            temporary_archive.replace(source_archive)
        finally:
            temporary_archive.unlink(missing_ok=True)

    source_root = destination / "source"
    source_root.mkdir()
    try:
        with tarfile.open(archive, "r:gz") as tar:
            for member in tar:
                relative = pathlib.PurePosixPath(member.name)
                if relative.is_absolute() or ".." in relative.parts:
                    fail(f"unsafe path in source archive: {member.name}")
                # This source archive needs only directories and regular files.
                # Reject links and special files rather than following archive paths.
                if not (member.isdir() or member.isfile()):
                    fail(f"unsupported entry in source archive: {member.name}")
                target = source_root.joinpath(*relative.parts)
                if member.isdir():
                    target.mkdir(parents=True, exist_ok=True)
                    continue
                target.parent.mkdir(parents=True, exist_ok=True)
                extracted = tar.extractfile(member)
                if extracted is None:
                    fail(f"could not read source file: {member.name}")
                with extracted, target.open("wb") as output:
                    shutil.copyfileobj(extracted, output)
                target.chmod(member.mode & 0o755)
    except (tarfile.TarError, OSError) as error:
        fail(f"could not extract pinned source archive: {error}")

    roots = list(source_root.iterdir())
    if len(roots) != 1 or not roots[0].is_dir():
        fail("pinned archive did not contain exactly one source directory")
    return roots[0]


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--backend",
        required=True,
        choices=("metal", "coreml", "vulkan", "rocm", "cpu"),
    )
    parser.add_argument(
        "--output",
        required=True,
        type=pathlib.Path,
        help="runtime directory, normally target/release/runtimes/whisper/<backend>",
    )
    parser.add_argument(
        "--cmake-prefix-path",
        help="optional CMake prefix path for externally installed SDKs, such as HIP",
    )
    parser.add_argument(
        "--source-archive",
        type=pathlib.Path,
        help="reuse the pinned source archive across builds, checking its SHA-256 each time",
    )
    parser.add_argument(
        "--amdgpu-targets",
        help="optional AMD GPU architecture list for ROCm, e.g. gfx1201 or gfx1100;gfx1201",
    )
    args = parser.parse_args()

    if args.backend in ("metal", "coreml"):
        if sys.platform != "darwin" or platform.machine() not in ("arm64", "aarch64"):
            fail(f"the {args.backend} runtime must be built natively on Apple Silicon macOS")
    elif args.backend == "cpu":
        if sys.platform not in ("darwin", "win32", "linux"):
            fail("the CPU runtime must be built on macOS, Windows, or Linux")
    elif sys.platform != "win32":
        fail(f"the {args.backend} runtime must be built on Windows")
    if args.backend != "rocm" and args.amdgpu_targets:
        fail("--amdgpu-targets is only valid with --backend rocm")

    cmake = shutil.which("cmake")
    if not cmake:
        fail("cmake was not found on PATH")

    with tempfile.TemporaryDirectory(prefix="sonafolio-whisper-") as temporary:
        temp = pathlib.Path(temporary)
        source = download_source(temp, args.source_archive)
        build = temp / "build"
        options = [
            "-DBUILD_SHARED_LIBS=OFF",
            "-DGGML_BACKEND_DL=OFF",
            "-DGGML_NATIVE=OFF",
            "-DWHISPER_BUILD_TESTS=OFF",
            "-DWHISPER_BUILD_EXAMPLES=ON",
            "-DWHISPER_BUILD_SERVER=OFF",
            "-DWHISPER_CURL=OFF",
            "-DWHISPER_SDL2=OFF",
        ]
        if args.backend == "metal":
            options.extend(("-DGGML_METAL=ON", "-DGGML_METAL_EMBED_LIBRARY=ON"))
        elif args.backend == "coreml":
            # Core ML replaces the encoder. Keep Metal available for decoding.
            options.extend(("-DWHISPER_COREML=ON", "-DGGML_METAL=ON", "-DGGML_METAL_EMBED_LIBRARY=ON"))
        elif args.backend == "vulkan":
            options.append("-DGGML_VULKAN=ON")
        elif args.backend == "cpu":
            if sys.platform == "darwin":
                options.append("-DGGML_METAL=OFF")
            if sys.platform == "win32":
                # CMP0091 must be NEW before the pinned project's first project()
                # call for CMake to honor this static MSVC CRT selection.
                options.extend(
                    (
                        "-DCMAKE_POLICY_DEFAULT_CMP0091=NEW",
                        "-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded",
                    )
                )
        elif args.backend == "rocm":
            options.extend(("-DGGML_HIP=ON", "-DGGML_HIP_GRAPHS=OFF"))
            if args.amdgpu_targets:
                options.append(f"-DAMDGPU_TARGETS={args.amdgpu_targets}")
        if args.cmake_prefix_path:
            options.append(f"-DCMAKE_PREFIX_PATH={args.cmake_prefix_path}")

        subprocess.run(
            [cmake, "-S", str(source), "-B", str(build), *options], check=True
        )
        subprocess.run(
            [cmake, "--build", str(build), "--config", "Release", "--target", "whisper-cli"],
            check=True,
        )

        binary_name = "whisper-cli.exe" if os.name == "nt" else "whisper-cli"
        matches = list(build.rglob(binary_name))
        matches = [path for path in matches if path.is_file()]
        if len(matches) != 1:
            fail(f"expected one built {binary_name}, found {len(matches)}")

        output = args.output.resolve()
        output.mkdir(parents=True, exist_ok=True)
        binary = output / binary_name
        shutil.copy2(matches[0], binary)
        if os.name != "nt":
            binary.chmod(0o755)
        upstream_license = source / "LICENSE"
        if not upstream_license.is_file():
            fail("pinned whisper.cpp source archive is missing its LICENSE")
        shutil.copy2(upstream_license, output / "whisper.cpp-LICENSE")
        print(f"Installed {binary}")
        print(f"Source: whisper.cpp v{UPSTREAM_VERSION} ({UPSTREAM_COMMIT})")
        print(f"Source archive SHA-256: {SOURCE_SHA256}")


if __name__ == "__main__":
    main()
