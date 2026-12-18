"""Validate the full Velopack packages and sign each platform-specific feed."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

from assets import UPDATE_CHANNELS, installer_inputs, version


def collect(source, dest, release):
    key = os.environ.pop("CATALOG_SIGNING_KEY")
    signer = Path(__file__).resolve().parents[1] / "sign-update-feed.py"
    with tempfile.TemporaryDirectory() as work:
        pem = Path(work) / "key.pem"
        pem.write_text(key)
        # MSIX and AppImage users receive the native package, not a Velopack archive.
        pins = {}
        for name in installer_inputs(release).values():
            if name.endswith((".msixbundle", ".AppImage")):
                path = dest / name
                with path.open("rb") as stream:
                    pins[name] = {"bytes": path.stat().st_size,
                                  "sha256": hashlib.file_digest(stream, "sha256").hexdigest()}
        native = dest / "releases.installers.json"
        native.write_bytes(json.dumps(pins, sort_keys=True).encode())
        subprocess.run([sys.executable, signer, "--key", pem, "--feed", native], check=True)
        for path in (native, native.with_suffix(".json.sig")):
            with (dest / "SHA256SUMS").open("a") as sums:
                sums.write(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n")
        for channel in UPDATE_CHANNELS:
            feed, = source.rglob(f"releases.{channel}.json")
            name = f"SonafolioDesktop-{release}-{channel}-full.nupkg"
            package = feed.with_name(name)
            item, = json.loads(feed.read_bytes())["Assets"]
            with package.open("rb") as stream:
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
            if (item["PackageId"], item["Version"], item["Type"], item["FileName"],
                item["Size"], item["SHA256"].lower()) != (
                    "SonafolioDesktop", release, "Full", name, package.stat().st_size, digest):
                raise ValueError(f"Incorrect update metadata for {channel}")
            public = subprocess.check_output([sys.executable, signer, "--key", pem, "--feed", feed,
                                              "--show-public-key"], text=True).strip()
            if not public or public != os.environ["SONAFOLIO_UPDATE_PUBLIC_KEY"].lower():
                raise ValueError("The signing key does not match the desktop public key")
            for path in (feed, feed.with_suffix(".json.sig"), package):
                shutil.copyfile(path, dest / path.name)
                with (dest / "SHA256SUMS").open("a") as sums:
                    sums.write(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n")


if __name__ == "__main__":
    collect(Path(sys.argv[1]), Path(sys.argv[2]), version())
