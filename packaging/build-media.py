#!/usr/bin/env python3
"""Build the pinned FFmpeg tools shipped with the LocalScribe macOS bundle."""

import argparse
import hashlib
import os
import pathlib
import platform
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request


VERSION = "9.1"
ARCHIVE = f"ffmpeg-{VERSION}.tar.xz"
SOURCE_URL = f"https://ffmpeg.org/releases/{ARCHIVE}"
SOURCE_SHA256 = "1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433"


def build(output, source_archive):
    with tempfile.TemporaryDirectory(prefix="localscribe-media-") as temporary:
        work = pathlib.Path(temporary)
        archive = work / ARCHIVE
        if source_archive:
            shutil.copyfile(source_archive, archive)
        else:
            with urllib.request.urlopen(SOURCE_URL, timeout=60) as response:
                with archive.open("wb") as destination:
                    shutil.copyfileobj(response, destination)
        with archive.open("rb") as source:
            actual_sha256 = hashlib.file_digest(source, "sha256").hexdigest()
        if actual_sha256 != SOURCE_SHA256:
            raise SystemExit(f"Incorrect FFmpeg SHA-256: {actual_sha256}")
        with tarfile.open(archive, "r:xz") as tar:
            tar.extractall(work, filter="data")
        source = work / f"ffmpeg-{VERSION}"
        options = [
            "--disable-autodetect", "--disable-network", "--disable-doc",
            "--disable-ffplay", "--disable-debug", "--disable-devices",
            "--enable-static", "--disable-shared",
        ]
        if platform.machine() in ("x86_64", "amd64") and not shutil.which("nasm"):
            options.append("--disable-x86asm")
        subprocess.run(["./configure", *options], cwd=source, check=True)
        jobs = min(8, os.cpu_count() or 1)
        subprocess.run(["make", f"-j{jobs}", "ffmpeg", "ffprobe"], cwd=source, check=True)

        output.mkdir(parents=True, exist_ok=True)
        for tool in ("ffmpeg", "ffprobe"):
            executable = source / tool
            subprocess.run([executable, "-version"], check=True)
            shutil.copy2(executable, output / tool)
        shutil.copyfile(source / "COPYING.LGPLv2.1", output / "COPYING.LGPLv2.1")
        shutil.copyfile(archive, output / ARCHIVE)
        (output / "BUILD.txt").write_text(
            f"FFmpeg {VERSION}\nSource {SOURCE_URL}\nSHA-256 {SOURCE_SHA256}\n\n"
            f"./configure {' '.join(options)}\nmake ffmpeg ffprobe\n",
            encoding="utf-8",
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=pathlib.Path, required=True)
    parser.add_argument("--source-archive", type=pathlib.Path, help="Use a local copy with the same pinned digest.")
    arguments = parser.parse_args()
    build(arguments.output, arguments.source_archive)
