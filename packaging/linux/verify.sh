#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
architecture="$(dpkg --print-architecture)"
case "$architecture" in
  amd64) rpm_arch=x86_64 ;;
  arm64) rpm_arch=aarch64 ;;
  *) echo "Unsupported architecture for native package verification: $architecture" >&2; exit 1 ;;
esac
deb="$(realpath "${1:-target/sonafolio-pilot/sonafolio_$(python3 -c 'import tomllib; print(tomllib.load(open("crates/desktop/Cargo.toml","rb"))["package"]["version"])')_$architecture.deb}")"
rpm="$(realpath "${2:-$(find target/sonafolio-pilot -maxdepth 1 -name "sonafolio-*.$rpm_arch.rpm" -print -quit)}")"
test -f "$deb" && test -f "$rpm"
test "$(dpkg-deb --field "$deb" Architecture)" = "$architecture"
checker="$repo_root/packaging/release/chrome_store.py"
verify_env=(--env SONAFOLIO_CHROME_STORE_ID --env SONAFOLIO_VERIFY_GOOGLE_OAUTH --env SONAFOLIO_GOOGLE_EXPECTED_CLIENT_ID)
docker run --rm "${verify_env[@]}" --volume "$checker:/tmp/verify-chrome-host.py:ro" --volume "$deb:/tmp/sonafolio.deb:ro" ubuntu:24.04 sh -euxc '
  apt-get update
  DEBIAN_FRONTEND=noninteractive apt-get install -y /tmp/sonafolio.deb x11-utils xvfb xauth mesa-vulkan-drivers python3
  test -x /usr/bin/sonafolio
  if [ "${SONAFOLIO_VERIFY_GOOGLE_OAUTH:-false}" = true ]; then
    /usr/bin/sonafolio --verify-google-oauth
  fi
  command -v curl
  test -s /etc/ssl/certs/ca-certificates.crt
  test ! -e /opt/sonafolio/bin/sonafolio-mcp
  python3 /tmp/verify-chrome-host.py check-host /opt/sonafolio/bin/sonafolio-desktop
  test ! -e /opt/sonafolio/bin/browser
  test ! -e /opt/sonafolio/bin/sonafolio-browser-host
  test ! -e /opt/sonafolio/bin/sonafolio-speaker-helper
  dpkg -L sonafolio | grep -q /usr/share/applications/sonafolio.desktop
  dpkg -L sonafolio | grep -q /opt/sonafolio/share/licenses/LICENSE-DejaVu.txt
  dpkg -L sonafolio | grep -q /opt/sonafolio/share/licenses/OFL-InstrumentSans.txt
  dpkg -L sonafolio | grep -q /opt/sonafolio/share/licenses/OFL-InstrumentSerif.txt
  set +e
  timeout 20s xvfb-run -a /usr/bin/sonafolio >/tmp/sonafolio-launch.log 2>&1
  status=$?
  set -e
  if [ "$status" -ne 124 ]; then cat /tmp/sonafolio-launch.log; exit 1; fi
'
docker run --rm "${verify_env[@]}" --volume "$checker:/tmp/verify-chrome-host.py:ro" --volume "$rpm:/tmp/sonafolio.rpm:ro" fedora:44 sh -euxc '
  dnf install -y /tmp/sonafolio.rpm xorg-x11-server-Xvfb xorg-x11-xauth mesa-dri-drivers python3
  test "$(rpm -q --qf "%{ARCH}" sonafolio)" = "$(uname -m)"
  test -x /usr/bin/sonafolio
  if [ "${SONAFOLIO_VERIFY_GOOGLE_OAUTH:-false}" = true ]; then
    /usr/bin/sonafolio --verify-google-oauth
  fi
  command -v curl
  test -s /etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem
  test ! -e /opt/sonafolio/bin/sonafolio-mcp
  python3 /tmp/verify-chrome-host.py check-host /opt/sonafolio/bin/sonafolio-desktop
  test ! -e /opt/sonafolio/bin/browser
  test ! -e /opt/sonafolio/bin/sonafolio-browser-host
  test ! -e /opt/sonafolio/bin/sonafolio-speaker-helper
  rpm -ql sonafolio | grep -q /usr/share/applications/sonafolio.desktop
  rpm -ql sonafolio | grep -q /opt/sonafolio/share/licenses/LICENSE-DejaVu.txt
  rpm -ql sonafolio | grep -q /opt/sonafolio/share/licenses/OFL-InstrumentSans.txt
  rpm -ql sonafolio | grep -q /opt/sonafolio/share/licenses/OFL-InstrumentSerif.txt
  set +e
  timeout 20s xvfb-run -a /usr/bin/sonafolio >/tmp/sonafolio-launch.log 2>&1
  status=$?
  set -e
  if [ "$status" -ne 124 ]; then cat /tmp/sonafolio-launch.log; exit 1; fi
'
echo "Both clean-package installs and UI launch checks passed."
