#!/bin/sh
set -eu

if [ "$(uname -s)" != Darwin ]; then
    echo 'Run this installer on macOS.' >&2
    exit 1
fi
if [ "$(sysctl -n hw.optional.arm64 2>/dev/null || echo 0)" != 1 ]; then
    echo 'Sonafolio currently provides this installer for Apple silicon Macs.' >&2
    exit 1
fi
macos_major=$(sw_vers -productVersion | cut -d. -f1)
case "$macos_major" in
    ''|*[!0-9]*) echo 'Could not identify the macOS version.' >&2; exit 1 ;;
esac
if [ "$macos_major" -lt 15 ]; then
    echo 'Sonafolio requires macOS 15 or later.' >&2
    exit 1
fi

latest_url=$(curl --disable --proto-redir '=https' --fail --silent --show-error --location --max-redirs 10 \
    --connect-timeout 20 --output /dev/null --write-out '%{url_effective}' \
    'https://github.com/acourtiol/sonafolio/releases/latest')
case "$latest_url" in
    https://github.com/acourtiol/sonafolio/releases/tag/v*) tag=${latest_url##*/} ;;
    *) echo 'Could not identify the latest stable Sonafolio release.' >&2; exit 1 ;;
esac
printf '%s\n' "$tag" | grep -Eq '^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$' || {
    echo 'GitHub returned an invalid release tag.' >&2
    exit 1
}
version=${tag#v}
name="Sonafolio-$version-macos-arm64.dmg"
release_url="https://github.com/acourtiol/sonafolio/releases/download/$tag"
work=$(mktemp -d "${TMPDIR:-/tmp}/sonafolio-install.XXXXXX")
mount="$work/mount"
apps="$HOME/Applications"
current="$apps/Sonafolio.app"
mkdir -p "$apps"
transaction=$(mktemp -d "$apps/.sonafolio-install.XXXXXX")
staged="$transaction/staged.app"
previous="$transaction/previous.app"
mounted=0
replaced=0
cleanup() {
    if [ "$mounted" -eq 1 ]; then hdiutil detach -quiet "$mount" || true; fi
    if [ "$replaced" -eq 1 ] && [ -d "$previous" ]; then
        if [ ! -e "$current" ] && [ ! -L "$current" ]; then
            mv "$previous" "$current" || true
        fi
        if [ -e "$previous" ]; then
            echo "Your previous app is safe in $previous" >&2
        fi
    fi
    rm -rf "$staged"
    rmdir "$transaction" 2>/dev/null || true
    if [ "$mounted" -eq 0 ]; then rm -rf "$work"; fi
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

curl --disable --proto-redir '=https' --fail --silent --show-error --location --connect-timeout 20 --proto '=https' --tlsv1.2 \
    "$release_url/SHA256SUMS" -o "$work/SHA256SUMS"
curl --disable --proto-redir '=https' --fail --silent --show-error --location --connect-timeout 20 --proto '=https' --tlsv1.2 \
    "$release_url/$name" -o "$work/$name"
expected=$(awk -v wanted="$name" '$2 == wanted { if (count++) exit 2; print $1 } END { if (count != 1) exit 1 }' "$work/SHA256SUMS") || {
    echo "SHA256SUMS must contain one entry for $name." >&2
    exit 1
}
printf '%s\n' "$expected" | grep -Eq '^[0-9a-fA-F]{64}$' || {
    echo 'The release checksum is malformed.' >&2
    exit 1
}
actual=$(shasum -a 256 "$work/$name" | awk '{ print tolower($1) }')
if [ "$(printf '%s' "$actual" | tr '[:upper:]' '[:lower:]')" != "$(printf '%s' "$expected" | tr '[:upper:]' '[:lower:]')" ]; then
    echo 'The downloaded disk image failed SHA-256 verification; it was not installed.' >&2
    exit 1
fi

mkdir -p "$mount" "$apps"
hdiutil attach -quiet -readonly -nobrowse -mountpoint "$mount" "$work/$name"
mounted=1
app="$mount/Sonafolio.app"
if [ ! -x "$app/Contents/MacOS/sonafolio-desktop" ]; then
    echo 'The verified disk image does not contain the expected Sonafolio app.' >&2
    exit 1
fi
ditto "$app" "$staged"
if [ -L "$current" ] || { [ -e "$current" ] && [ ! -x "$current/Contents/MacOS/sonafolio-desktop" ]; }; then
    echo "Unexpected item at $current. Nothing was replaced." >&2
    exit 1
fi
if [ -e "$current" ]; then
    mv "$current" "$previous"
    replaced=1
fi
if ! mv "$staged" "$current"; then
    exit 1
fi
if [ "$mounted" -eq 1 ]; then hdiutil detach -quiet "$mount"; mounted=0; fi
if [ "$replaced" -eq 1 ]; then replaced=0; rm -rf "$previous"; fi
echo "Verified and installed Sonafolio $version in $current."
echo 'Apple has not notarized this app; the installer does not change Gatekeeper settings.'
open "$current"
