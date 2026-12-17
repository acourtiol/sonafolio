"""Validate the release version and collect the seven native installers."""
import argparse
import hashlib
from pathlib import Path
import re
import shutil
import tomllib

ROOT = Path(__file__).resolve().parents[2]


def version(tag=None):
    value = tomllib.loads((ROOT / "crates/desktop/Cargo.toml").read_text())["package"]["version"]
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", value):
        raise ValueError(f"Invalid desktop version {value}")
    if tag is not None and tag != f"v{value}":
        raise ValueError(f"Tag {tag!r} must match desktop version v{value}")
    return value


UPDATE_CHANNELS = ("win-x64", "win-arm64", "osx-arm64")


def installer_inputs(value):
    return {
        "Sonafolio-Windows-Setup.exe": f"Sonafolio-{value}-windows-x64.exe",
        "Sonafolio-Windows-ARM64-Setup.exe": f"Sonafolio-{value}-windows-arm64.exe",
        f"sonafolio_{value}_arm64.deb": f"sonafolio_{value}_arm64.deb",
        f"sonafolio-{value}-1*.aarch64.rpm": f"sonafolio-{value}-1.aarch64.rpm",
        "Sonafolio-macOS-Apple-Silicon.dmg": f"Sonafolio-{value}-macos-arm64.dmg",
        f"sonafolio_{value}_amd64.deb": f"sonafolio_{value}_amd64.deb",
        f"sonafolio-{value}-1*.x86_64.rpm": f"sonafolio-{value}-1.x86_64.rpm",
    }


def collect(source, dest, value):
    matches = {}
    for pattern, name in installer_inputs(value).items():
        candidates = sorted(source.rglob(pattern))
        if len(candidates) != 1 or not candidates[0].is_file() or candidates[0].stat().st_size == 0:
            raise ValueError(f"Expected one nonempty {pattern} in {source}, found {len(candidates)}")
        matches[name] = candidates[0]
    dest.mkdir(parents=True, exist_ok=False)
    sums = []
    for name in sorted(matches):
        path = dest / name
        shutil.copyfile(matches[name], path)
        with path.open("rb") as stream:
            sums.append(f"{hashlib.file_digest(stream, 'sha256').hexdigest()}  {name}\n")
    (dest / "SHA256SUMS").write_bytes("".join(sums).encode("ascii"))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag")
    parser.add_argument("--collect", nargs=2, type=Path, metavar=("INPUT", "OUTPUT"))
    opts = parser.parse_args()
    validated_version = version(opts.tag)
    if opts.collect:
        collect(*opts.collect, validated_version)
    print(validated_version)
