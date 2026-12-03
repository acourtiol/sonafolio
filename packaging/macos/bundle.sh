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
sign_code() {
    if [ -n "${SONAFOLIO_MAC_SIGN_IDENTITY:-}" ]; then
        codesign --force --options runtime --timestamp --sign "$SONAFOLIO_MAC_SIGN_IDENTITY" "$1"
    else
        codesign --force --sign - "$1"
    fi
}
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
cp -- "$script_dir/../../assets/Sonafolio.icns" "$resources/"
cp -- "$script_dir/../../assets/fonts/LICENSE-DejaVu.txt" "$resources/"
cp -- "$script_dir"/../../assets/brand/OFL-*.txt "$resources/"
install -m 755 "$binary" "$app/Contents/MacOS/localscribe-desktop"
helper_source=$(dirname -- "$binary")/localscribe-speaker-helper
if [ ! -x "$helper_source" ]; then
    printf '%s\n' "Missing speaker runtime helper: $helper_source" >&2
    exit 1
fi
install -m 755 "$helper_source" "$app/Contents/MacOS/localscribe-speaker-helper"
sign_code "$app/Contents/MacOS/localscribe-speaker-helper"
mcp_source=$(dirname -- "$binary")/localscribe-mcp
if [ ! -x "$mcp_source" ]; then
    printf '%s\n' "Missing LocalScribe MCP executable: $mcp_source" >&2
    exit 1
fi
install -m 755 "$mcp_source" "$app/Contents/MacOS/localscribe-mcp"
sign_code "$app/Contents/MacOS/localscribe-mcp"
python3 "$script_dir/../build-mcpb.py" --binary "$app/Contents/MacOS/localscribe-mcp" \
    --platform darwin --version "$release_version" --output "$resources/sonafolio-claude.mcpb"
runtime_source=$(dirname -- "$binary")/runtimes/whisper/metal
runtime_binary="$runtime_source/whisper-cli"
if [ ! -x "$runtime_binary" ]; then
    printf '%s\n' "Missing executable Metal runtime: $runtime_binary" >&2
    printf '%s\n' 'Build it with packaging/build-whisper.py --backend metal before bundling.' >&2
    exit 1
fi
install -m 755 "$runtime_binary" "$helpers/whisper-cli"
sign_code "$helpers/whisper-cli"
coreml_runtime_source=$(dirname -- "$binary")/runtimes/whisper/coreml
coreml_runtime_binary="$coreml_runtime_source/whisper-cli"
if [ ! -x "$coreml_runtime_binary" ]; then
    printf '%s\n' "Missing executable Core ML runtime: $coreml_runtime_binary" >&2
    printf '%s\n' 'Build it with packaging/build-whisper.py --backend coreml before bundling.' >&2
    exit 1
fi
install -m 755 "$coreml_runtime_binary" "$helpers/whisper-cli-coreml"
sign_code "$helpers/whisper-cli-coreml"
cpu_runtime_source=$(dirname -- "$binary")/runtimes/whisper/cpu
cpu_runtime_binary="$cpu_runtime_source/whisper-cli"
if [ ! -x "$cpu_runtime_binary" ]; then
    printf '%s\n' "Missing executable CPU whisper runtime: $cpu_runtime_binary" >&2
    printf '%s\n' 'Build it with packaging/build-whisper.py --backend cpu before bundling.' >&2
    exit 1
fi
install -m 755 "$cpu_runtime_binary" "$helpers/whisper-cli-cpu"
sign_code "$helpers/whisper-cli-cpu"
mkdir -p "$resources/whisper"
cp -- "$runtime_source/whisper.cpp-LICENSE" "$resources/whisper/"
cp -- "$coreml_runtime_source/whisper.cpp-LICENSE" "$resources/whisper/"
speakers_source=$(dirname -- "$binary")/runtimes/speakers
# Hardened macOS helpers load libraries signed with the app's team identity.
# The large speaker models are provisioned directly from their publisher on first setup.
mkdir -p "$resources/sherpa-onnx"
cp -- "$speakers_source/licenses/Apache-2.0.txt" "$resources/sherpa-onnx/"
for library in libonnxruntime.dylib libsherpa-onnx-c-api.dylib; do
    cp -- "$speakers_source/lib/$library" "$frameworks/"
    sign_code "$frameworks/$library"
done
media_source=$(dirname -- "$binary")/runtimes/media
if [ ! -x "$media_source/ffmpeg" ] || [ ! -x "$media_source/ffprobe" ]; then
    printf '%s\n' 'Build the media tools with packaging/build-media.py before bundling.' >&2
    exit 1
fi
mkdir -p "$resources/ffmpeg"
for tool in ffmpeg ffprobe; do
    install -m 755 "$media_source/$tool" "$helpers/$tool"
    sign_code "$helpers/$tool"
done
cp -- "$media_source/BUILD.txt" "$media_source/COPYING.LGPLv2.1" \
    "$media_source"/ffmpeg-*.tar.xz "$resources/ffmpeg/"
if [ "$#" -eq 3 ]; then
    host="$app/Contents/MacOS/localscribe-browser-host"
    install -m 755 "$3" "$host"
    sign_code "$host"
    mkdir -p "$app/Contents/Resources/browser"
    python3 "$script_dir/../build-chrome.py" --unpacked --output "$resources/browser/chrome"
fi
plutil -lint "$app/Contents/Info.plist"
sign_code "$app"
codesign --verify --deep --strict "$app"
mv -n -- "$app" "$bundle"
if [ -e "$app" ]; then
    printf '%s\n' 'The bundle destination became occupied.' >&2
    exit 1
fi
printf '%s\n' "$bundle"
