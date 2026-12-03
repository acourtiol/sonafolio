#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
version="${1:-$(python3 -c 'import tomllib; print(tomllib.load(open("crates/desktop/Cargo.toml","rb"))["package"]["version"])')}"
out="${2:-target/sonafolio-pilot}"
release="${SONAFOLIO_RELEASE_DIR:-target/release}"
cache_root="${SONAFOLIO_CACHE_ROOT:-$HOME/.cache/sonafolio-linux-build}"
mkdir -p "$cache_root"
build_root="${SONAFOLIO_BUILD_DIR:-$(mktemp -d "$cache_root/package.XXXXXX")}"
stage="$build_root/stage"
control="$build_root/control"
rpmdir="$build_root/rpmbuild"
mkdir -p "$build_root"
rm -rf "$stage" "$control" "$rpmdir"
mkdir -p "$stage/opt/sonafolio/bin/runtimes/whisper/cpu" \
  "$stage/opt/sonafolio/bin/runtimes/speakers" "$stage/usr/bin" \
  "$stage/usr/share/applications" "$stage/usr/share/icons/hicolor/128x128/apps" "$out"

for executable in localscribe-desktop localscribe-mcp localscribe-browser-host localscribe-speaker-helper; do
  test -x "$release/$executable" || { echo "Missing built executable: $release/$executable" >&2; exit 1; }
  install -m755 "$release/$executable" "$stage/opt/sonafolio/bin/$executable"
done
python3 packaging/build-chrome.py --unpacked --output "$stage/opt/sonafolio/bin/browser/chrome"
cp -a "$release/runtimes/whisper/cpu/." "$stage/opt/sonafolio/bin/runtimes/whisper/cpu/"
cp -a "$release/runtimes/speakers/." "$stage/opt/sonafolio/bin/runtimes/speakers/"
install -Dm755 packaging/linux/sonafolio "$stage/usr/bin/sonafolio"
install -Dm644 packaging/linux/sonafolio.desktop "$stage/usr/share/applications/sonafolio.desktop"
install -Dm644 assets/brand/mark-128.png "$stage/usr/share/icons/hicolor/128x128/apps/sonafolio.png"
install -Dm644 LICENSE "$stage/opt/sonafolio/LICENSE"
mkdir -p "$stage/opt/sonafolio/share/licenses"
install -Dm644 assets/fonts/LICENSE-DejaVu.txt "$stage/opt/sonafolio/share/licenses/LICENSE-DejaVu.txt"
install -Dm644 assets/brand/OFL-InstrumentSans.txt "$stage/opt/sonafolio/share/licenses/OFL-InstrumentSans.txt"
install -Dm644 assets/brand/OFL-InstrumentSerif.txt "$stage/opt/sonafolio/share/licenses/OFL-InstrumentSerif.txt"
cp -a "$stage/opt/sonafolio/bin/runtimes/whisper/cpu/whisper.cpp-LICENSE" "$stage/opt/sonafolio/share/licenses/whisper.cpp-LICENSE"
cp -a "$stage/opt/sonafolio/bin/runtimes/speakers"/*LICENSE* "$stage/opt/sonafolio/share/licenses/" 2>/dev/null || true
find "$stage/opt/sonafolio" -type d -exec chmod 755 {} +
find "$stage/opt/sonafolio" -type f -perm /111 -exec chmod 755 {} +
find "$stage/opt/sonafolio" -type f ! -perm /111 -exec chmod 644 {} +

arch="$(dpkg --print-architecture)"
test "$arch" = amd64 || { echo "Linux release packages currently require x86_64/amd64" >&2; exit 1; }
deb="$out/sonafolio_${version}_amd64.deb"
mkdir -p "$control/DEBIAN"
cat > "$control/DEBIAN/control" <<EOF
Package: sonafolio
Version: $version
Section: sound
Priority: optional
Architecture: amd64
Maintainer: Sonafolio contributors
Depends: libc6 (>= 2.39), libstdc++6, libgcc-s1, libgomp1, curl, ca-certificates, libasound2t64, libfontconfig1, libfreetype6, libx11-6, libxcb1, libxkbcommon0, libxkbcommon-x11-0, libvulkan1, libwayland-client0, libwayland-cursor0, libwayland-egl1, libxrandr2, libxi6, libxext6, libxrender1, libxfixes3
Suggests: ffmpeg
Description: Private, local-first meeting notes and transcription
 Sonafolio keeps meeting recordings and transcripts on this device.
EOF
rm -rf "$control/root"
cp -a "$stage/." "$control/root/"
mkdir -p "$control/root/DEBIAN"
cp "$control/DEBIAN/control" "$control/root/DEBIAN/control"
deb_tmp="$(mktemp "$out/.sonafolio_${version}_amd64.deb.tmp.XXXXXX")"
dpkg-deb --build --root-owner-group "$control/root" "$deb_tmp" >/dev/null
chmod 644 "$deb_tmp"
mv -f "$deb_tmp" "$deb"

mkdir -p "$rpmdir/SOURCES" "$rpmdir/SPECS" "$rpmdir/RPMS"
tarball="$rpmdir/SOURCES/sonafolio-$version.tar.gz"
tar -C "$stage" -czf "$tarball" .
cat > "$rpmdir/SPECS/sonafolio.spec" <<EOF
Name: sonafolio
Version: $version
Release: 1%{?dist}
Summary: Private, local-first meeting notes and transcription
License: MIT
Source0: sonafolio-$version.tar.gz
Requires: glibc >= 2.39
Requires: curl, ca-certificates
Requires: alsa-lib, fontconfig, freetype, libX11, libxcb, libxkbcommon
Requires: libxkbcommon-x11, vulkan-loader, libstdc++, libgomp
Provides: libonnxruntime.so(VERS_1.28.2)(64bit)
Suggests: ffmpeg
%description
Sonafolio keeps meeting recordings and transcripts on this device.
%prep
%setup -q -c -T
%build
%install
mkdir -p %{buildroot}
tar -xzf %{SOURCE0} -C %{buildroot}
%files
/opt/sonafolio
/usr/bin/sonafolio
/usr/share/applications/sonafolio.desktop
/usr/share/icons/hicolor/128x128/apps/sonafolio.png
%changelog
* Thu Dec 03 2026 Sonafolio contributors - $version-1
- Initial Linux package
EOF
echo "Built $deb"
echo "RPM build inputs: $rpmdir (use packaging/linux/build-rpm.sh $version $out)"
