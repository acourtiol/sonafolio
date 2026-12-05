#!/bin/sh
set -eu
if [ "$(uname -s)" != Darwin ] || [ "$(uname -m)" != arm64 ]; then
    printf '%s\n' 'macOS runtime packs must be built on Apple Silicon.' >&2
    exit 1
fi
root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
output=${1:?Usage: runtime-packs.sh OUTPUT_DIRECTORY}
mkdir -p "$output"
sign_code() {
    if [ -n "${SONAFOLIO_MAC_SIGN_IDENTITY:-}" ]; then
        codesign --force --options runtime --timestamp --sign "$SONAFOLIO_MAC_SIGN_IDENTITY" "$1"
    else
        codesign --force --sign - "$1"
    fi
    codesign --verify --strict "$1"
}
export COPYFILE_DISABLE=1
export MACOSX_DEPLOYMENT_TARGET=15.0
python3 - "$root" "$output/INPUTS.sha256" <<'PY'
import hashlib
import json
from pathlib import Path
import sys

root = Path(sys.argv[1])
pins = json.loads((root / "build/SpeakerRuntime.json").read_text())
files = {
    "whisper_source_commit": __import__("os").environ["SONAFOLIO_WHISPER_COMMIT"],
    "whisper_source_version": __import__("os").environ["SONAFOLIO_WHISPER_VERSION"],
    "whisper_source_sha256": __import__("os").environ["SONAFOLIO_WHISPER_SOURCE_SHA256"],
    "speaker_runtime_version": pins["version"],
    "speaker_runtime_sha256": pins["runtimes"]["macos-arm64"]["sha256"],
    "speaker_model_campplus_sha256": pins["models"]["campplus"]["sha256"],
    "speaker_model_segmentation_sha256": pins["models"]["segmentation_archive"]["sha256"],
}
for path in (
    "packaging/build-whisper.py", "packaging/build-speakers.py",
    "packaging/macos/runtime-packs.sh", "build/SpeakerRuntime.json",
):
    files[path] = hashlib.sha256((root / path).read_bytes()).hexdigest()
Path(sys.argv[2]).write_text("".join(f"{files[name]}  {name}\n" for name in sorted(files)))
PY
if [ "${2:-}" = "--fingerprint" ]; then
    exit 0
fi
source_cache=$(mktemp -d)
stage=$(mktemp -d)
trap 'rm -rf "$source_cache" "$stage"' EXIT
if [ -n "${SONAFOLIO_WHISPER_SOURCE_ARCHIVE:-}" ]; then
    cp "$SONAFOLIO_WHISPER_SOURCE_ARCHIVE" "$source_cache/whisper.cpp.tar.gz"
fi
for backend in metal coreml cpu; do
    id="speech-$backend"
    runtime="$stage/$id"
    mkdir -p "$runtime/bin"
    python3 "$root/packaging/build-whisper.py" --backend "$backend" \
        --output "$runtime/build" --source-archive "$source_cache/whisper.cpp.tar.gz"
    install -m 755 "$runtime/build/whisper-cli" "$runtime/bin/whisper-cli"
    install -m 644 "$runtime/build/whisper.cpp-LICENSE" "$runtime/LICENSE"
    sign_code "$runtime/bin/whisper-cli"
    "$runtime/bin/whisper-cli" --help >/dev/null 2>&1
    otool -L "$runtime/bin/whisper-cli" > "$runtime/dependencies.txt"
    tar -C "$runtime" -czf "$output/sonafolio-$id-macos-arm64.tar.gz" bin LICENSE dependencies.txt
done

python3 "$root/packaging/build-speakers.py" --platform macos-arm64 --output "$stage/speakers"
speaker="$stage/speakers"
mkdir -p "$speaker/lib"
for library in libonnxruntime.dylib libsherpa-onnx-c-api.dylib; do
    if ! otool -l "$speaker/lib/$library" | grep -A2 LC_RPATH | grep -Fq '@loader_path'; then
        install_name_tool -add_rpath @loader_path "$speaker/lib/$library"
    fi
    sign_code "$speaker/lib/$library"
    otool -L "$speaker/lib/$library" >> "$speaker/dependencies.txt"
done
cp "$speaker/licenses/Apache-2.0.txt" "$speaker/LICENSE"
tar -C "$speaker" -czf "$output/sonafolio-speakers-macos-arm64.tar.gz" \
    lib/libonnxruntime.dylib lib/libsherpa-onnx-c-api.dylib LICENSE THIRD_PARTY_NOTICES.txt
(cd "$output" && shasum -a 256 sonafolio-*-macos-arm64.tar.gz > SHA256SUMS)
