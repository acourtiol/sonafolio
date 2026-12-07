"""Package the Chrome companion for distribution or an unpacked desktop installation."""
import argparse
import base64
import hashlib
import json
import shutil
import tempfile
import zipfile
from pathlib import Path

SOURCE = Path(__file__).resolve().parents[1] / "browser" / "chrome"
FILES = (
    "manifest.json", "background.js", "capture.html", "capture.css", "capture.js",
    "capture-utils.js", "pcm-worklet.js", "pcm-encoder.js",
    "companion.html", "companion.js", "companion.css", "companion-ui.json", "live-transcript.js", "offscreen.html", "offscreen.js", "native-channel.js",
    "fonts/InstrumentSans.woff2", "fonts/InstrumentSerif-Regular.woff2", "fonts/OFL.txt",
)
EXTENSION_ID = "dpcehelioamjefefinbbbmmglebpobae"


def package(output, unpacked, store=False):
    manifest = json.loads((SOURCE / "manifest.json").read_bytes())
    digest = hashlib.sha256(base64.b64decode(manifest["key"], validate=True)).hexdigest()[:32]
    if "".join(chr(ord("a") + int(char, 16)) for char in digest) != EXTENSION_ID:
        raise ValueError("The Chrome signing identity does not match the native host")
    icons = [f"icons/microphone-{size}.png" for size in (16, 32, 48, 128)]
    if set(manifest["icons"].values()) != set(icons):
        raise ValueError("The manifest must declare the packaged icons")
    files = [*FILES, *icons]
    if unpacked:
        output.mkdir(parents=True, exist_ok=False)
        for name in files:
            dest = output / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(SOURCE / name, dest)
    else:
        output.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=output.parent) as temp:
            path = Path(temp) / "companion.zip"
            with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED) as bundle:
                for name in files:
                    if store and name == "manifest.json":
                        # The Web Store signs its own item. Keep the unpacked pilot identity separate.
                        store_manifest = {key: value for key, value in manifest.items() if key != "key"}
                        bundle.writestr(name, json.dumps(store_manifest, indent=2) + "\n")
                    else:
                        bundle.write(SOURCE / name, name)
            path.replace(output)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--unpacked", action="store_true", help="Create a new extension directory")
    mode.add_argument("--store", action="store_true", help="Create an upload ZIP for a new Chrome Web Store item")
    args = parser.parse_args()
    package(args.output, args.unpacked, args.store)
