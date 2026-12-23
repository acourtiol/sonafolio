"""Install verified text inference components into a private interpreter."""
from pathlib import Path
import sysconfig
import zipfile
import zlib

packages = Path(sysconfig.get_path("purelib"))
for artifact in Path.cwd().glob("*.whl"):
    with zipfile.ZipFile(artifact) as wheel:
        wheel.extractall(packages)
for artifact in Path.cwd().glob("*.deflate"):
    (packages / artifact.stem).write_bytes(zlib.decompress(artifact.read_bytes(), -15))
