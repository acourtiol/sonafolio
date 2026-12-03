"""Assemble the private Windows x64 OpenVINO speech runtime from pinned redistributables."""
import argparse
import json
import re
from pathlib import Path, PurePosixPath
import shutil
import stat
import tempfile
import zipfile

from pinned_archive import verified_archive

ROOT = Path(__file__).resolve().parents[1]


def extract(archive, destination):
    with zipfile.ZipFile(archive) as source:
        for entry in source.infolist():
            name = PurePosixPath(entry.filename)
            if name.is_absolute() or '..' in name.parts or ':' in entry.filename or '\\' in entry.filename or stat.S_ISLNK(entry.external_attr >> 16):
                raise ValueError(f'Unsafe archive entry {entry.filename}')
            target = destination.joinpath(*name.parts)
            if entry.is_dir():
                target.mkdir(exist_ok=True, parents=True)
                continue
            target.parent.mkdir(exist_ok=True, parents=True)
            with source.open(entry) as src, target.open('xb') as dst:
                shutil.copyfileobj(src, dst)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--cache', type=Path, default=ROOT / 'target/openvino-downloads')
    args = parser.parse_args()
    args.output.parent.mkdir(exist_ok=True, parents=True)
    if args.output.exists():
        parser.error('Choose a new runtime output directory.')
    args.cache.mkdir(exist_ok=True, parents=True)
    manifest = json.loads((ROOT / 'build/OpenVinoRuntime.json').read_text())
    with tempfile.TemporaryDirectory(dir=args.output.parent) as temp:
        runtime = Path(temp) / 'openvino'
        runtime.mkdir()
        for asset in manifest['packages']:
            location = runtime if asset['destination'] == 'interpreter' else runtime / 'packages'
            extract(verified_archive(asset, args.cache), location)
        path_files = sorted(runtime.glob('python*._pth'))
        if len(path_files) != 1 or not re.fullmatch(r'python[0-9]+', path_files[0].stem):
            raise ValueError('The embedded interpreter must contain exactly one python*_pth file')
        path_file = path_files[0]
        (runtime / path_file.name).write_text(
            f'{path_file.stem}.zip\n.\npackages\n', encoding='ascii'
        )
        shutil.copyfile(ROOT / 'packaging/openvino/sonafolio_openvino.py', runtime / 'sonafolio_openvino.py')
        shutil.copyfile(ROOT / 'build/OpenVinoRuntime.json', runtime / 'runtime-manifest.json')
        runtime.rename(args.output)


if __name__ == '__main__':
    main()
