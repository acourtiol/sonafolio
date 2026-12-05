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
release_version=${SONAFOLIO_RELEASE_VERSION:-$(sed -n 's/^version = "\([^"]*\)"$/\1/p' "$manifest" | head -n 1)}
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
staging=$(mktemp -d "$(dirname -- "$bundle")/.sonafolio-bundle.XXXXXX")
trap 'rm -rf -- "$staging"' EXIT
app="$staging/Sonafolio.app"
helpers="$app/Contents/Helpers"
resources="$app/Contents/Resources"
mkdir -p "$app/Contents/MacOS" "$helpers" "$resources"
cp -- "$script_dir/Info.plist" "$app/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $release_version" "$app/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $release_version" "$app/Contents/Info.plist"
bundle_id=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$app/Contents/Info.plist")
if [ "$bundle_id" != 'ai.sonafolio.desktop.preview' ]; then
    printf '%s\n' "Unexpected preview bundle identifier: $bundle_id" >&2
    exit 1
fi
cp -- "$script_dir/../../LICENSE" "$app/Contents/Resources/LICENSE"
cp -- "$script_dir/../../assets/Sonafolio.icns" "$resources/"
cp -- "$script_dir/../../assets/fonts/LICENSE-DejaVu.txt" "$resources/"
cp -- "$script_dir"/../../assets/brand/OFL-*.txt "$resources/"
install -m 755 "$binary" "$app/Contents/MacOS/sonafolio-desktop"
helper_source=$(dirname -- "$binary")/sonafolio-speaker-helper
if [ ! -x "$helper_source" ]; then
    printf '%s\n' "Missing speaker runtime helper: $helper_source" >&2
    exit 1
fi
install -m 755 "$helper_source" "$app/Contents/MacOS/sonafolio-speaker-helper"
sign_code "$app/Contents/MacOS/sonafolio-speaker-helper"
mcp_source=$(dirname -- "$binary")/sonafolio-mcp
if [ ! -x "$mcp_source" ]; then
    printf '%s\n' "Missing Sonafolio MCP executable: $mcp_source" >&2
    exit 1
fi
install -m 755 "$mcp_source" "$app/Contents/MacOS/sonafolio-mcp"
sign_code "$app/Contents/MacOS/sonafolio-mcp"
python3 "$script_dir/../build-mcpb.py" --binary "$app/Contents/MacOS/sonafolio-mcp" \
    --platform darwin --version "$release_version" --output "$resources/sonafolio-claude.mcpb"
if [ "$#" -eq 3 ]; then
    host="$app/Contents/MacOS/sonafolio-browser-host"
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
