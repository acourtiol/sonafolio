#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
rustc="$(rustup which --toolchain stable rustc)"
toolchain="$(cd "$(dirname "$rustc")/.." && pwd)"
cargo_home="${CARGO_HOME:-$HOME/.cargo}"
mkdir -p "$cargo_home/registry"

# Build bundled binaries against the Ubuntu 24.04 glibc and C++ runtime.
docker_args=(
    --rm --interactive
    --volume "$repo_root:$repo_root" --workdir "$repo_root"
    --volume "$cargo_home/registry:/cargo/registry"
    --volume "$toolchain:/toolchain:ro"
    --env "BUILD_UID=$(id -u)" --env "BUILD_GID=$(id -g)"
    --env CARGO_INCREMENTAL --env SONAFOLIO_GOOGLE_CLIENT_ID --env SONAFOLIO_GOOGLE_CLIENT_SECRET
    --env SONAFOLIO_CHROME_STORE_ID
)
docker run "${docker_args[@]}" ubuntu:24.04 bash -es <<'CONTAINER'
dependencies=(
    build-essential ca-certificates cmake curl pkg-config python3 xz-utils
    libasound2-dev libfontconfig1-dev libfreetype-dev libxkbcommon-dev libxkbcommon-x11-dev
    libwayland-dev libx11-xcb-dev libxcb-xkb-dev libxrandr-dev libxi-dev libxfixes-dev
)
apt-get update
DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "${dependencies[@]}"
install -d -o "$BUILD_UID" -g "$BUILD_GID" -m 755 /cargo /tmp/build-home
builder=(
    setpriv --reuid="$BUILD_UID" --regid="$BUILD_GID" --clear-groups
    env HOME=/tmp/build-home CARGO_HOME=/cargo PATH="/toolchain/bin:$PATH"
)
"${builder[@]}" bash -es <<'BUILD'
cargo build --locked --release -p sonafolio-desktop -p sonafolio-browser-bridge -p sonafolio-speakers -p sonafolio-mcp

if [[ -n "${SONAFOLIO_CHROME_STORE_ID:-}" ]]; then
    python3 - <<'PYTHON'
import json
import os
from pathlib import Path
import subprocess
import tempfile

origin = "chrome-extension://" + os.environ["SONAFOLIO_CHROME_STORE_ID"] + "/"
with tempfile.TemporaryDirectory() as directory:
    manifest = Path(directory) / "native.json"
    subprocess.run(
        ["target/release/sonafolio-browser-host", "--write-manifest", str(manifest)],
        check=True,
    )
    if origin not in json.loads(manifest.read_text())["allowed_origins"]:
        raise SystemExit("Packaged Chrome native host did not include the configured store origin")
PYTHON
fi

BUILD
CONTAINER
