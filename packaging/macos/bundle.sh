#!/bin/sh
set -eu
if [ "$(uname -s)" != Darwin ]; then
    printf '%s\n' 'Build the preview bundle on macOS.' >&2
    exit 1
fi
if [ "$#" -lt 2 ] || [ "$#" -gt 3 ]; then
    printf '%s\n' 'Usage: bundle.sh PATH_TO_DESKTOP_BINARY PATH_TO_NEW_APP_BUNDLE [PATH_TO_BROWSER_HOST]' >&2
    exit 2
fi
script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
binary=$1
bundle=$2
if [ -e "$bundle" ] || [ -L "$bundle" ]; then
    printf '%s\n' 'Choose a new app bundle path.' >&2
    exit 1
fi
manifest="$script_dir/../../crates/desktop/Cargo.toml"
release_version=${LOCALSCRIBE_RELEASE_VERSION:-$(sed -n 's/^version = "\([^"]*\)"$/\1/p' "$manifest" | head -n 1)}
if ! printf '%s\n' "$release_version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$'; then
    printf '%s\n' "Release version must be three numeric components (for example 0.1.0): $release_version" >&2
    exit 1
fi
staging=$(mktemp -d "$(dirname -- "$bundle")/.localscribe-bundle.XXXXXX")
trap 'rm -rf -- "$staging"' EXIT
app="$staging/Sonafolio.app"
helpers="$app/Contents/Helpers"
frameworks="$app/Contents/Frameworks"
resources="$app/Contents/Resources"
mkdir -p "$app/Contents/MacOS" "$helpers" "$frameworks" "$resources"
cp -- "$script_dir/Info.plist" "$app/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $release_version" "$app/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $release_version" "$app/Contents/Info.plist"
bundle_id=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$app/Contents/Info.plist")
if [ "$bundle_id" != 'ai.localscribe.desktop.preview' ]; then
    printf '%s\n' "Unexpected preview bundle identifier: $bundle_id" >&2
    exit 1
fi
cp -- "$script_dir/../../LICENSE" "$app/Contents/Resources/LICENSE"
install -m 755 "$binary" "$app/Contents/MacOS/localscribe-desktop"
helper_source=$(dirname -- "$binary")/localscribe-speaker-helper
if [ ! -x "$helper_source" ]; then
    printf '%s\n' "Missing speaker runtime helper: $helper_source" >&2
    exit 1
fi
install -m 755 "$helper_source" "$app/Contents/MacOS/localscribe-speaker-helper"
codesign --force --sign - "$app/Contents/MacOS/localscribe-speaker-helper"
mcp_source=$(dirname -- "$binary")/localscribe-mcp
if [ ! -x "$mcp_source" ]; then
    printf '%s\n' "Missing LocalScribe MCP executable: $mcp_source" >&2
    exit 1
fi
install -m 755 "$mcp_source" "$app/Contents/MacOS/localscribe-mcp"
codesign --force --sign - "$app/Contents/MacOS/localscribe-mcp"
runtime_source=$(dirname -- "$binary")/runtimes/whisper/metal
runtime_binary="$runtime_source/whisper-cli"
if [ ! -x "$runtime_binary" ]; then
    printf '%s\n' "Missing executable Metal runtime: $runtime_binary" >&2
    printf '%s\n' 'Build it with packaging/build-whisper.py --backend metal before bundling.' >&2
    exit 1
fi
install -m 755 "$runtime_binary" "$helpers/whisper-cli"
codesign --force --sign - "$helpers/whisper-cli"
mkdir -p "$resources/whisper"
cp -- "$runtime_source/whisper.cpp-LICENSE" "$resources/whisper/"
speakers_source=$(dirname -- "$binary")/runtimes/speakers
if [ ! -f "$speakers_source/lib/libsherpa-onnx-c-api.dylib" ] ||
   [ ! -f "$speakers_source/lib/libonnxruntime.dylib" ] ||
   [ ! -f "$speakers_source/models/sherpa-onnx-pyannote-segmentation-3-0/model.onnx" ] ||
   [ ! -f "$speakers_source/models/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx" ]; then
    printf '%s\n' 'Build pinned speaker assets with packaging/build-speakers.py before bundling.' >&2
    exit 1
fi
speaker_resources="$resources/runtimes/speakers"
mkdir -p "$speaker_resources"
cp -pR -- "$speakers_source/models" "$speakers_source/licenses" "$speaker_resources/"
cp -- "$speakers_source/manifest.json" "$speakers_source/THIRD_PARTY_NOTICES.txt" "$speaker_resources/"
for library in libonnxruntime.dylib libsherpa-onnx-c-api.dylib; do
    cp -- "$speakers_source/lib/$library" "$frameworks/"
    codesign --force --sign - "$frameworks/$library"
done
"$app/Contents/MacOS/localscribe-speaker-helper" --probe "$speaker_resources"
media_source=$(dirname -- "$binary")/runtimes/media
if [ ! -x "$media_source/ffmpeg" ] || [ ! -x "$media_source/ffprobe" ]; then
    printf '%s\n' 'Build the media tools with packaging/build-media.py before bundling.' >&2
    exit 1
fi
mkdir -p "$resources/ffmpeg"
for tool in ffmpeg ffprobe; do
    install -m 755 "$media_source/$tool" "$helpers/$tool"
    codesign --force --sign - "$helpers/$tool"
done
cp -- "$media_source/BUILD.txt" "$media_source/COPYING.LGPLv2.1" \
    "$media_source"/ffmpeg-*.tar.xz "$resources/ffmpeg/"
if [ "$#" -eq 3 ]; then
    host="$app/Contents/MacOS/localscribe-browser-host"
    install -m 755 "$3" "$host"
    codesign --force --sign - "$host"
    mkdir -p "$app/Contents/Resources/browser"
    cp -R "$script_dir/../../browser/chrome" "$app/Contents/Resources/browser/"
fi
plutil -lint "$app/Contents/Info.plist"
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"
mv -n -- "$app" "$bundle"
if [ -e "$app" ]; then
    printf '%s\n' 'The bundle destination became occupied.' >&2
    exit 1
fi
printf '%s\n' "$bundle"
