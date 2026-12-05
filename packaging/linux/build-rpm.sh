#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
version="${1:-$(python3 -c 'import tomllib; print(tomllib.load(open("crates/desktop/Cargo.toml","rb"))["package"]["version"])')}"
out="${2:-target/sonafolio-pilot}"
cd "$repo_root"
cache_root="${SONAFOLIO_CACHE_ROOT:-$HOME/.cache/sonafolio-linux-build}"
mkdir -p "$cache_root"
cache="$(mktemp -d "$cache_root/rpm.XXXXXX")"
rpm_tmp=
cleanup() {
    rm -r -- "$cache"
    if [[ -n "$rpm_tmp" && -e "$rpm_tmp" ]]; then
        rm -- "$rpm_tmp"
    fi
}
trap cleanup EXIT
mkdir -p "$out"
SONAFOLIO_BUILD_DIR="$cache" packaging/linux/package.sh "$version" "$out"
docker run --rm --volume "$cache/rpmbuild:/rpmbuild" \
  --env "BUILD_UID=$(id -u)" --env "BUILD_GID=$(id -g)" fedora:44 sh -euxc '
  dnf install -y rpm-build tar gzip util-linux
  install -d -o "$BUILD_UID" -g "$BUILD_GID" -m 755 /tmp/rpm-home
  setpriv --reuid="$BUILD_UID" --regid="$BUILD_GID" --clear-groups env HOME=/tmp/rpm-home \
    rpmbuild -bb --define "_topdir /rpmbuild" --define "debug_package %{nil}" /rpmbuild/SPECS/sonafolio.spec
'
rpm_source="$(find "$cache/rpmbuild/RPMS" -type f -name "sonafolio-${version}-1*.rpm" -print -quit)"
test -n "$rpm_source"
rpmfile="$out/$(basename "$rpm_source")"
rpm_tmp="$(mktemp "$out/.$(basename "$rpm_source").tmp.XXXXXX")"
cp "$rpm_source" "$rpm_tmp"
chmod 644 "$rpm_tmp"
mv -f "$rpm_tmp" "$rpmfile"
test -n "$rpmfile"
echo "Built $rpmfile"
