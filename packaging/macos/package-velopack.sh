#!/bin/sh
set -eu
if [ "$(uname -s)" != Darwin ]; then
    printf '%s\n' 'Build Velopack macOS packages on macOS.' >&2
    exit 1
fi
if [ "$#" -lt 2 ] || [ "$#" -gt 4 ]; then
    printf '%s\n' 'Usage: package-velopack.sh PATH_TO_APP_BUNDLE OUTPUT_DIRECTORY [RELEASE_VERSION] [CHANNEL_NAME]' >&2
    exit 2
fi
script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
app=$1
output_dir=$2
if [ ! -d "$app/Contents" ] || [ ! -f "$app/Contents/Info.plist" ]; then
    printf '%s\n' "Not a macOS application bundle: $app" >&2
    exit 1
fi
app=$(CDPATH='' cd -- "$app" && pwd)
plist="$app/Contents/Info.plist"
bundle_id=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$plist")
if [ "$bundle_id" != 'ai.localscribe.desktop.preview' ]; then
    printf '%s\n' "Unexpected preview bundle identifier: $bundle_id" >&2
    exit 1
fi
plist_version=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$plist")
release_version=${3:-$plist_version}
if ! printf '%s\n' "$release_version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$'; then
    printf '%s\n' "Release version must be three numeric components (for example 0.1.0): $release_version" >&2
    exit 1
fi
if [ "$release_version" != "$plist_version" ]; then
    printf '%s\n' "Bundle version $plist_version does not match package version $release_version" >&2
    exit 1
fi
runtime=osx-arm64
channel_name=${4:-}
if [ -n "$channel_name" ]; then
    LC_ALL=C
    case "$channel_name" in
        [!A-Za-z0-9]*|*[!A-Za-z0-9.-]*)
            printf '%s\n' "Invalid Velopack channel name: $channel_name" >&2
            exit 1
            ;;
    esac
    if [ "${#channel_name}" -gt 60 ]; then
        printf '%s\n' "Invalid Velopack channel name: $channel_name" >&2
        exit 1
    fi
    channel="$channel_name-$runtime"
else
    channel=$runtime
fi
mkdir -p "$output_dir"
output_dir=$(CDPATH='' cd -- "$output_dir" && pwd)
repo_root=$(CDPATH='' cd -- "$script_dir/../.." && pwd)
cd "$repo_root"
set --
if [ -n "${SONAFOLIO_MAC_SIGN_IDENTITY:-}${SONAFOLIO_MAC_INSTALLER_IDENTITY:-}${SONAFOLIO_MAC_NOTARY_PROFILE:-}" ]; then
    : "${SONAFOLIO_MAC_SIGN_IDENTITY:?Set the Developer ID Application identity}"
    : "${SONAFOLIO_MAC_INSTALLER_IDENTITY:?Set the Developer ID Installer identity}"
    : "${SONAFOLIO_MAC_NOTARY_PROFILE:?Set the notarytool keychain profile}"
    set -- --signAppIdentity "$SONAFOLIO_MAC_SIGN_IDENTITY" --signInstallIdentity "$SONAFOLIO_MAC_INSTALLER_IDENTITY" --notaryProfile "$SONAFOLIO_MAC_NOTARY_PROFILE"
fi
dotnet tool run vpk --allow-roll-forward pack \
    --packId LocalScribeRust \
    --packTitle 'Sonafolio' \
    --packAuthors LocalScribe \
    --packVersion "$release_version" \
    --packDir "$app" \
    --mainExe localscribe-desktop \
    --runtime "$runtime" \
    --channel "$channel" \
    --bundleId "$bundle_id" \
    --outputDir "$output_dir" "$@"
if [ -n "${SONAFOLIO_UPDATE_SIGNING_KEY:-}" ]; then
    python3 "$script_dir/../sign-update-feed.py" --key "$SONAFOLIO_UPDATE_SIGNING_KEY" \
        --desktop "$app/Contents/MacOS/localscribe-desktop" --feed "$output_dir/releases.$channel.json"
fi
printf '%s\n' "$output_dir"
