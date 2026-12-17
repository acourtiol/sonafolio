#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
version="${1:-$(python3 -c 'import tomllib; print(tomllib.load(open("crates/desktop/Cargo.toml","rb"))["package"]["version"])')}"
out="${2:-target/sonafolio-pilot}"
release="${SONAFOLIO_RELEASE_DIR:-target/release}"
arch="$(dpkg --print-architecture)"
case "$arch" in
    amd64) elf_machine='Advanced Micro Devices X86-64' ;;
    arm64) elf_machine='AArch64' ;;
    *) echo "Unsupported Debian architecture: $arch" >&2; exit 1 ;;
esac
cache_root="${SONAFOLIO_CACHE_ROOT:-$HOME/.cache/sonafolio-linux-build}"
mkdir -p "$cache_root"
build_root="${SONAFOLIO_BUILD_DIR:-$(mktemp -d "$cache_root/package.XXXXXX")}"
stage="$build_root/stage"
control="$build_root/control"
rpmdir="$build_root/rpmbuild"
mkdir -p "$build_root"
rm -rf "$stage" "$control" "$rpmdir"
mkdir -p "$stage/opt/sonafolio/bin" "$stage/usr/bin" \
  "$stage/usr/share/applications" "$stage/usr/share/icons/hicolor/128x128/apps" "$out"

for executable in sonafolio-desktop sonafolio-mcp sonafolio-browser-host; do
  test -x "$release/$executable" || { echo "Missing built executable: $release/$executable" >&2; exit 1; }
  if ! LC_ALL=C readelf -h "$release/$executable" | awk -F ': *' -v expected="$elf_machine" '
      /^[[:space:]]*Machine:/ && $2 == expected { found = 1 }
      END { exit !found }
  '; then
    echo "Expected a native $arch executable: $release/$executable" >&2
    exit 1
  fi
  install -m755 "$release/$executable" "$stage/opt/sonafolio/bin/$executable"
done
python3 packaging/build-chrome.py --unpacked --output "$stage/opt/sonafolio/bin/browser/chrome"
install -Dm755 packaging/linux/sonafolio "$stage/usr/bin/sonafolio"
install -Dm644 packaging/linux/sonafolio.desktop "$stage/usr/share/applications/sonafolio.desktop"
install -Dm644 assets/brand/mark-128.png "$stage/usr/share/icons/hicolor/128x128/apps/sonafolio.png"
install -Dm644 LICENSE "$stage/opt/sonafolio/LICENSE"
mkdir -p "$stage/opt/sonafolio/share/licenses"
install -Dm644 assets/fonts/LICENSE-DejaVu.txt "$stage/opt/sonafolio/share/licenses/LICENSE-DejaVu.txt"
install -Dm644 assets/brand/OFL-InstrumentSans.txt "$stage/opt/sonafolio/share/licenses/OFL-InstrumentSans.txt"
install -Dm644 assets/brand/OFL-InstrumentSerif.txt "$stage/opt/sonafolio/share/licenses/OFL-InstrumentSerif.txt"
find "$stage/opt/sonafolio" -type d -exec chmod 755 {} +
find "$stage/opt/sonafolio" -type f -perm /111 -exec chmod 755 {} +
find "$stage/opt/sonafolio" -type f ! -perm /111 -exec chmod 644 {} +

deb="$out/sonafolio_${version}_$arch.deb"
mkdir -p "$control/DEBIAN"
cat > "$control/DEBIAN/control" <<EOF
Package: sonafolio
Version: $version
Section: sound
Priority: optional
Architecture: $arch
Maintainer: Sonafolio contributors
Depends: libc6 (>= 2.39), libstdc++6, libgcc-s1, libgomp1, curl, ca-certificates, libasound2t64, libfontconfig1, libfreetype6, libx11-6, libxcb1, libxkbcommon0, libxkbcommon-x11-0, libvulkan1, libwayland-client0, libwayland-cursor0, libwayland-egl1, libxrandr2, libxi6, libxext6, libxrender1, libxfixes3
Suggests: ffmpeg, python3-gi, gir1.2-gstreamer-1.0, gstreamer1.0-pipewire, gstreamer1.0-plugins-base, xdg-desktop-portal
Description: Private, local-first meeting notes and transcription
 Sonafolio keeps meeting recordings and transcripts on this device.
EOF
rm -rf "${control:?}/root"
cp -a "$stage/." "$control/root/"
mkdir -p "$control/root/DEBIAN"
cp "$control/DEBIAN/control" "$control/root/DEBIAN/control"
deb_tmp="$(mktemp "$out/.sonafolio_${version}_$arch.deb.tmp.XXXXXX")"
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
Suggests: ffmpeg, python3-gobject, gstreamer1-plugins-base, pipewire-gstreamer, xdg-desktop-portal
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
