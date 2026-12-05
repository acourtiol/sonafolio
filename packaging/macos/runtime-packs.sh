#!/bin/sh
set -eu
if [ "$(uname -s)" != Darwin ] || [ "$(uname -m)" != arm64 ]; then
    printf '%s\n' 'macOS runtime packs must be built on Apple Silicon.' >&2
    exit 1
fi
root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
output=${1:?Usage: runtime-packs.sh OUTPUT_DIRECTORY}
mkdir -p "$output"
source_cache=$(mktemp -d)
stage=$(mktemp -d)
trap 'rm -rf "$source_cache" "$stage"' EXIT
for backend in metal coreml cpu; do
    id="speech-$backend"
    runtime="$stage/$id"
    mkdir -p "$runtime/bin"
    python3 "$root/packaging/build-whisper.py" --backend "$backend" \
        --output "$runtime/build" --source-archive "$source_cache/whisper.cpp.tar.gz"
    install -m 755 "$runtime/build/whisper-cli" "$runtime/bin/whisper-cli"
    install -m 644 "$runtime/build/whisper.cpp-LICENSE" "$runtime/LICENSE"
    codesign --force --options runtime --timestamp --sign "${SONAFOLIO_MAC_SIGN_IDENTITY:--}" \
        "$runtime/bin/whisper-cli"
    codesign --verify --strict "$runtime/bin/whisper-cli"
    otool -L "$runtime/bin/whisper-cli" > "$runtime/dependencies.txt"
    tar -C "$runtime" -czf "$output/sonafolio-$id-macos-arm64.tar.gz" bin LICENSE dependencies.txt
done

python3 "$root/packaging/build-speakers.py" --platform macos-arm64 --output "$stage/speakers"
speaker="$stage/speakers"
mkdir -p "$speaker/lib"
for library in libonnxruntime.dylib libsherpa-onnx-c-api.dylib; do
    codesign --force --options runtime --timestamp --sign "${SONAFOLIO_MAC_SIGN_IDENTITY:--}" \
        "$speaker/lib/$library"
    codesign --verify --strict "$speaker/lib/$library"
    otool -L "$speaker/lib/$library" >> "$speaker/dependencies.txt"
done
cp "$speaker/licenses/Apache-2.0.txt" "$speaker/LICENSE"
tar -C "$speaker" -czf "$output/sonafolio-speakers-macos-arm64.tar.gz" \
    lib LICENSE THIRD_PARTY_NOTICES.txt manifest.json models
(cd "$output" && shasum -a 256 sonafolio-*-macos-arm64.tar.gz > SHA256SUMS)
