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
python3 packaging/build-whisper.py --backend cpu --output target/release/runtimes/whisper/cpu
target/release/runtimes/whisper/cpu/whisper-cli --help
python3 packaging/build-speakers.py --platform linux-x64 --output target/release/runtimes/speakers
target/release/sonafolio-speaker-helper --probe "$(realpath target/release/runtimes/speakers)"
BUILD
CONTAINER
