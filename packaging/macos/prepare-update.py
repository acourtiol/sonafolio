"""Use the same signed, updater-equipped bundle for the DMG and the full package."""
from pathlib import Path
import hashlib
import json
import os
import subprocess
import sys
import zipfile


def prepare(output, work):
    work.mkdir(parents=True, exist_ok=False)
    app = work / "Sonafolio.app"
    subprocess.run(["ditto", "-x", "-k", output / "SonafolioDesktop-osx-arm64-Portable.zip", work], check=True)
    helper = app / "Contents/MacOS/UpdateMac"
    if not helper.is_file() or not (app / "Contents/Resources/sq.version").is_file():
        raise ValueError("Missing Velopack helper or manifest")
    if not os.getenv("SONAFOLIO_MAC_SIGN_IDENTITY"):
        # The ad-hoc signature on the input app predates Velopack's helper.
        for path in (helper, app):
            subprocess.run(["codesign", "--force", "--sign", "-", path], check=True)
    subprocess.run(["codesign", "--verify", "--deep", "--strict", app], check=True)
    feed = output / "releases.osx-arm64.json"
    data = json.loads(feed.read_bytes())
    asset, = data["Assets"]
    package, = output.glob("*-full.nupkg")
    if package.name != asset["FileName"]:
        raise ValueError("Unexpected macOS package")
    # Keep Velopack's archive attributes and symlink encoding unchanged.
    rebuilt = work / package.name
    with zipfile.ZipFile(package) as source, zipfile.ZipFile(rebuilt, "w") as dest:
        for item in source.infolist():
            content = source.read(item)
            if item.filename.startswith("lib/app/Contents/") and not item.is_dir():
                relative = item.filename.removeprefix("lib/app/")
                if ".." in Path(relative).parts:
                    raise ValueError("Unexpected bundle path")
                if not relative.endswith(".__symlink"):
                    content = (app / relative).read_bytes()
            dest.writestr(item, content)
    rebuilt.replace(package)
    content = package.read_bytes()
    asset.update(Size=len(content), SHA256=hashlib.sha256(content).hexdigest().upper(),
                 SHA1=hashlib.sha1(content).hexdigest().upper())
    feed.write_text(json.dumps(data, separators=(",", ":")))


if __name__ == "__main__":
    prepare(*map(Path, sys.argv[1:]))
