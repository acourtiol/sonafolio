"""Build the native Sonafolio desktop MCP extension from the packaged host executable."""
import argparse
import json
import re
import shutil
import stat
import tempfile
import zipfile
from pathlib import Path


def build(binary, platform, version, destination):
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("Expected a numeric release version")
    executable = "server/localscribe-mcp" + (".exe" if platform == "win32" else "")
    manifest = {
        "manifest_version": "0.3",
        "name": "sonafolio",
        "display_name": "Sonafolio",
        "version": version,
        "description": "Read the local meetings and approved minutes you enable in Sonafolio.",
        "author": {"name": "Sonafolio contributors"},
        "license": "MIT",
        "compatibility": {"platforms": [platform]},
        "server": {
            "type": "binary",
            "entry_point": executable,
            "mcp_config": {
                "command": "${__dirname}/" + executable,
                "args": ["--client", "claude-desktop"],
            },
        },
    }
    destination.parent.mkdir(exist_ok=True, parents=True)
    with tempfile.TemporaryDirectory(dir=destination.parent) as staging:
        package = Path(staging) / "extension.mcpb"
        with zipfile.ZipFile(package, "w", compression=zipfile.ZIP_DEFLATED) as bundle:
            bundle.writestr("manifest.json", json.dumps(manifest, indent=2) + "\n")
            info = zipfile.ZipInfo(executable)
            info.create_system = 3
            info.external_attr = (stat.S_IFREG | 0o755) << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            with binary.open("rb") as source, bundle.open(info, "w") as target:
                shutil.copyfileobj(source, target)
            root = Path(__file__).resolve().parents[1]
            bundle.write(root / "LICENSE", "LICENSE")
            bundle.write(root / "assets/fonts/LICENSE-DejaVu.txt", "LICENSE-DejaVu.txt")
        package.replace(destination)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--platform", choices=("darwin", "win32"), required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    build(args.binary, args.platform, args.version, args.output)
