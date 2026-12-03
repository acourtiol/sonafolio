"""Build the small Windows Whisper executable that loads the on-demand ROCm runtime."""
import argparse
import importlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile

from pinned_archive import verified_archive

ROOT = Path(__file__).resolve().parents[1]
HEADERS_COMMIT = 'debcc4d99206ddf15a21d9be636c39f2b0c2e5a7'
HEADERS = {
    'file': 'ggml-debcc4d99206.tgz',
    'bytes': 40261261,
    'sha256': 'afacf138b1e22feb896bf251d8b935e2dbd88cad4f5e59bdd70919c93703cbff',
    'url': 'https://codeload.github.com/ggml-org/llama.cpp/tar.gz/' + HEADERS_COMMIT,
}


def copy_headers(archive, include):
    prefix = f'llama.cpp-{HEADERS_COMMIT}/ggml/include/'
    include.mkdir()
    with tarfile.open(archive, 'r:gz') as source:
        for member in source:
            if not member.isfile() or not member.name.startswith(prefix):
                continue
            name = member.name[len(prefix):]
            if not re.fullmatch(r'[a-zA-Z0-9_-]+\.(h|hpp)', name):
                continue
            with source.extractfile(member) as input_file, (include / name).open('xb') as output:
                shutil.copyfileobj(input_file, output)
    if not (include / 'ggml-backend.h').is_file():
        raise ValueError('The pinned GGML archive is missing its public headers.')


def import_library(dll, work, cross):
    name = dll.stem
    if cross:
        info = subprocess.check_output([cross / 'llvm-readobj', '--coff-exports', dll], text=True)
        symbols = re.findall(r'^  Name: (\w+)$', info, re.M)
    else:
        info = subprocess.check_output(['dumpbin', '/nologo', '/exports', dll], text=True)
        symbols = re.findall(r'^\s*\d+\s+[A-Fa-f0-9]+\s+[A-Fa-f0-9]+\s+(\w+)\b', info, re.M)
    if not any(symbol.startswith('ggml_') for symbol in symbols):
        raise ValueError(f'No GGML exports in {dll.name}.')
    definition = work / (name + '.def')
    definition.write_text(f'LIBRARY {dll.name}\nEXPORTS\n' + '\n'.join(symbols) + '\n', encoding='ascii')
    if cross:
        output = work / ('lib' + name + '.dll.a')
        subprocess.run([cross / 'llvm-dlltool', '-m', 'i386:x86-64', '-d', definition, '-l', output], check=True)
    else:
        output = work / (name + '.lib')
        subprocess.run(['lib', '/nologo', '/machine:x64', f'/def:{definition}', f'/out:{output}'], check=True)
    return output.as_posix()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--cache', type=Path, default=ROOT / 'target/rocm-downloads')
    parser.add_argument('--mingw-bin', type=Path, help='LLVM-MinGW bin directory for a Linux cross build')
    args = parser.parse_args()
    if sys.platform != 'win32' and not args.mingw_bin:
        parser.error('Use a Visual Studio x64 developer environment or specify --mingw-bin.')
    cross = args.mingw_bin.resolve() if args.mingw_bin else None
    cache = args.cache.resolve()
    cache.mkdir(exist_ok=True, parents=True)
    catalog = json.loads((ROOT / 'build/RocmRuntime.json').read_text())
    backend = catalog['backend']
    runtime = verified_archive(dict(backend, file=backend['url'].rsplit('/', 1)[1]), cache)
    headers = verified_archive(HEADERS, cache)
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        source = importlib.import_module('build-whisper').download_source(work)
        include = work / 'include'
        copy_headers(headers, include)
        libs = []
        with zipfile.ZipFile(runtime) as archive:
            for name in ['ggml.dll', 'ggml-base.dll']:
                dll = work / name
                with archive.open(name) as contents, dll.open('xb') as output:
                    shutil.copyfileobj(contents, output)
                libs.append(import_library(dll, work, cross))
        (work / 'ggmlConfig.cmake').write_text(
            'set(ggml_FOUND TRUE)\nadd_library(ggml::ggml INTERFACE IMPORTED)\n'
            'set_target_properties(ggml::ggml PROPERTIES\n'
            f' INTERFACE_INCLUDE_DIRECTORIES "{include.as_posix()}"\n'
            f' INTERFACE_LINK_LIBRARIES "{";".join(libs)}"\n INTERFACE_COMPILE_DEFINITIONS GGML_SHARED)\n',
            encoding='utf-8')
        build = work / 'build'
        options = ['-DBUILD_SHARED_LIBS=OFF', '-DWHISPER_USE_SYSTEM_GGML=ON', f'-Dggml_DIR={work}',
                   '-DWHISPER_BUILD_TESTS=OFF', '-DWHISPER_BUILD_EXAMPLES=ON',
                   '-DWHISPER_BUILD_SERVER=OFF', '-DCMAKE_BUILD_TYPE=Release', '-DWHISPER_ALL_WARNINGS=OFF']
        if cross:
            options.extend(['-G', 'Unix Makefiles', '-DCMAKE_SYSTEM_NAME=Windows',
                            f'-DCMAKE_C_COMPILER={cross}/x86_64-w64-mingw32-clang',
                            f'-DCMAKE_CXX_COMPILER={cross}/x86_64-w64-mingw32-clang++',
                            f'-DCMAKE_RC_COMPILER={cross}/x86_64-w64-mingw32-windres',
                            '-DCMAKE_EXE_LINKER_FLAGS=-static', '-DCMAKE_CXX_FLAGS=-include algorithm'])
        else:
            options.extend(['-G', 'Ninja', '-DCMAKE_CXX_FLAGS=/FIalgorithm'])
        subprocess.run(['cmake', '-S', source, '-B', build, *options], check=True)
        subprocess.run(['cmake', '--build', build, '--config', 'Release', '--target', 'whisper-cli', '--parallel', '6'], check=True)
        args.output.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(build / 'bin/whisper-cli.exe', args.output / 'whisper-cli.exe')
        shutil.copyfile(source / 'LICENSE', args.output / 'whisper.cpp-LICENSE')


if __name__ == '__main__':
    main()
