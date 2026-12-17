#!/bin/sh
# Build the disk image users open in Finder. Release jobs supply a Developer ID identity.
set -eu
[ "$#" -eq 2 ] || { echo 'Usage: package-dmg.sh Sonafolio.app output.dmg' >&2; exit 2; }
[ "$(uname -s)" = Darwin ] || { echo 'Build the disk image on macOS.' >&2; exit 1; }
app=$1
output=$2
case "$output" in *.dmg) ;; *) echo 'Choose a .dmg destination.' >&2; exit 2 ;; esac
[ -d "$app/Contents" ] || exit 1
codesign --verify --deep --strict "$app"
script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
mkdir -p "$(dirname -- "$output")"
work=$(mktemp -d "$(dirname -- "$output")/.sonafolio-dmg.XXXXXX")
cleanup() {
    if [ -f "$work/attached" ]; then hdiutil detach "$work/mount" || return 1; fi
    rm -rf -- "$work"
}
trap cleanup EXIT
mkdir "$work/files" "$work/mount"
ditto "$app" "$work/files/Sonafolio.app"
ln -s /Applications "$work/files/Applications"
cp "$script_dir/finder-layout" "$work/files/.DS_Store"
image="$work/Sonafolio.dmg"
hdiutil create -quiet -fs HFS+ -volname Sonafolio -srcfolder "$work/files" -format UDZO "$image"
if [ -n "${SONAFOLIO_MAC_SIGN_IDENTITY:-}${SONAFOLIO_MAC_NOTARY_PROFILE:-}" ]; then
    : "${SONAFOLIO_MAC_SIGN_IDENTITY:?Developer ID Application identity required}"
    : "${SONAFOLIO_MAC_NOTARY_PROFILE:?notarytool keychain profile required}"
    codesign --force --timestamp --identifier ai.sonafolio.desktop.preview.dmg --sign "$SONAFOLIO_MAC_SIGN_IDENTITY" "$image"
    xcrun notarytool submit "$image" --keychain-profile "$SONAFOLIO_MAC_NOTARY_PROFILE" --wait
    xcrun stapler staple "$image"
    xcrun stapler validate "$image"
    codesign --verify --strict "$image"
    spctl --assess --type open --context context:primary-signature "$image"
fi
hdiutil verify "$image"
hdiutil attach -quiet -readonly -nobrowse -mountpoint "$work/mount" "$image"
touch "$work/attached"
test "$(readlink "$work/mount/Applications")" = /Applications
test -x "$work/mount/Sonafolio.app/Contents/MacOS/sonafolio-desktop"
codesign --verify --deep --strict "$work/mount/Sonafolio.app"
for key in NSScreenCaptureUsageDescription NSMicrophoneUsageDescription NSAudioCaptureUsageDescription; do
    plutil -extract "$key" raw "$work/mount/Sonafolio.app/Contents/Info.plist" >/dev/null
done
for optional in MacOS/sonafolio-speaker-helper MacOS/sonafolio-browser-host MacOS/sonafolio-mcp Resources/browser Resources/sonafolio-claude.mcpb Resources/runtimes Resources/models; do
    test ! -e "$work/mount/Sonafolio.app/Contents/$optional"
done
python3 "$script_dir/../release/chrome_store.py" check-host "$work/mount/Sonafolio.app/Contents/MacOS/sonafolio-desktop"
if [ "${SONAFOLIO_VERIFY_GOOGLE_OAUTH:-false}" = true ]; then
    "$work/mount/Sonafolio.app/Contents/MacOS/sonafolio-desktop" --verify-google-oauth
fi
if [ -n "${SONAFOLIO_MAC_SIGN_IDENTITY:-}" ]; then
    spctl --assess --type execute "$work/mount/Sonafolio.app"
fi
hdiutil detach "$work/mount"
rm "$work/attached"
mv -f "$image" "$output"
