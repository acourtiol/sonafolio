#!/usr/bin/env bash
# Build and exercise a native type-2 AppImage without requiring FUSE on the runner.
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export ARCH="$(uname -m)"
case "$ARCH" in
  x86_64)
    arch=x64
    tool=e8c1169c4af66c3184d7ee110713d4be04befe671fa358e2c1591ee840553b03
    runtime=617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46 ;;
  aarch64)
    arch=arm64
    tool=d6a061996de690434996c2a523eafedd0a23780aaf02d69ce364537e71607e94
    runtime=9a72a744d221576c9347ec074243acc5c3c7568896b12714e0e82e9f0bf47900 ;;
  *) exit 1 ;;
esac
fetch() {
  curl --proto '=https' --fail --location --retry 3 "https://github.com/AppImage/$1/releases/download/continuous/$2" -o "$work/$2"
  echo "$3  $work/$2" | sha256sum --check
}
fetch appimagetool "appimagetool-$ARCH.AppImage" "$tool"
fetch type2-runtime "runtime-$ARCH" "$runtime"
chmod +x "$work/appimagetool-$ARCH.AppImage"
app="$work/Sonafolio.AppDir"
mkdir -p target/installers "$app/usr/bin" "$app/usr/share/licenses"
install -m755 target/release/sonafolio-desktop "$app/usr/bin/"
ln -s usr/bin/sonafolio-desktop "$app/AppRun"
id=com.acourtiol.sonafolio
icon="usr/share/icons/hicolor/128x128/apps/$id.png"
desktop="usr/share/applications/$id.desktop"
metadata="$app/usr/share/metainfo/$id.appdata.xml"
install -Dm644 assets/brand/mark-128.png "$app/$icon"
ln -s "$icon" "$app/$id.png"
mkdir -p "$app/usr/share/applications"
sed -e 's|^Exec=.*|Exec=sonafolio-desktop|' -e "s|^Icon=.*|Icon=$id|" \
  packaging/linux/sonafolio.desktop >"$app/$desktop"
ln -s "$desktop" "$app/$id.desktop"
install -m644 LICENSE assets/fonts/LICENSE-DejaVu.txt assets/brand/OFL-*.txt "$app/usr/share/licenses/"
desktop-file-validate "$app/$desktop"
install -Dm644 packaging/linux/sonafolio.appdata.xml "$metadata"
appstreamcli validate-tree --no-net "$app"
image="$PWD/target/installers/Sonafolio-linux-$arch.AppImage"
"$work/appimagetool-$ARCH.AppImage" --appimage-extract-and-run --runtime-file "$work/runtime-$ARCH" "$app" "$image"
chmod +x "$image"
export APPIMAGE_EXTRACT_AND_RUN=1
if [[ -n "${SONAFOLIO_UPDATE_PUBLIC_KEY:-}" ]]; then
  "$image" --verify-update-key "$SONAFOLIO_UPDATE_PUBLIC_KEY"
fi
python3 packaging/release/verify_mcp.py "$image"
python3 packaging/release/chrome_store.py check-host "$image"
if [[ "${SONAFOLIO_VERIFY_GOOGLE_OAUTH:-false}" == true ]]; then
  "$image" --verify-google-oauth
fi
