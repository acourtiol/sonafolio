# Development

Sonafolio's desktop app runs on Windows 11 x64, Apple silicon macOS 15 or later, and x86-64 Linux. CI builds with stable Rust. The workspace manifest declares the minimum Rust version.

## Run and test

From the repository root, run the desktop app and workspace tests with Cargo.

```sh
cargo run -p sonafolio-desktop -- /path/to/session
cargo test --locked --workspace
```

The optional session path opens an existing notebook folder. A development app can also start without one.

## Windows

Build on Windows with the Windows SDK shader compiler available to Cargo.

```powershell
cargo build --locked --release -p sonafolio-desktop -p sonafolio-browser-bridge -p sonafolio-speakers -p sonafolio-mcp
& .\target\release\sonafolio-desktop.exe
```

Optional ROCm inference uses the matched Unsloth release for the detected GPU. Runtime packages are installed and checked by the app.

## macOS

Build the application bundle and launch it so macOS can display the microphone and system-audio permission prompts. The development bundle uses an ad-hoc signature. Build the bundled speech engines with CMake and the Apple SDK.

```sh
cargo build --locked --release -p sonafolio-desktop -p sonafolio-browser-bridge -p sonafolio-speakers -p sonafolio-mcp
python3 packaging/build-whisper.py --backend metal --output target/release/runtimes/whisper/metal
python3 packaging/build-whisper.py --backend coreml --output target/release/runtimes/whisper/coreml
python3 packaging/build-whisper.py --backend cpu --output target/release/runtimes/whisper/cpu
python3 packaging/build-speakers.py --output target/release/runtimes/speakers
sh packaging/macos/bundle.sh target/release/sonafolio-desktop "target/Sonafolio.app" target/release/sonafolio-browser-host
open "target/Sonafolio.app"
```

Native capture and MLX inference need a run on Apple silicon hardware.

## Linux

Install the Linux build dependencies on Ubuntu or Debian before building.

```sh
sudo apt-get install cmake pkg-config libasound2-dev libfontconfig1-dev libfreetype-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libx11-xcb-dev \
  libxcb-xkb-dev libxrandr-dev libxi-dev libxfixes-dev
```

## Build the website

The Pages workflow uses Node 26 and Python 3.15. From the repository root, activate a Python virtual environment and run the same build locally.

```sh
npm ci --prefix website
npm run build --prefix website
python -m pip install -r requirements-docs.txt
zensical build --strict --clean
python -m http.server 8000 --bind 127.0.0.1 --directory website/dist
```

Open the preview at `http://127.0.0.1:8000/`. Astro builds the landing and legal pages from `website/src/`. Zensical builds the Markdown under `docs/` into the `/docs/` section of the same site.

## Register the Chrome development host

On macOS, move the app bundle into its final location before generating the user-level manifest. Update the app path in the command if you moved it outside `target/`.

```sh
"target/Sonafolio.app/Contents/MacOS/sonafolio-browser-host" --write-manifest \
  "$HOME/Library/Application Support/Google/Chrome/NativeMessagingHosts/ai.sonafolio.meeting.json"
```

On Windows, run from the repository root after a native release build.

```powershell
$manifest = Join-Path $env:LOCALAPPDATA 'SonafolioPreview\browser\ai.sonafolio.meeting.json'
& .\target\release\sonafolio-browser-host.exe --write-manifest $manifest
if ($LASTEXITCODE -eq 0) {
    reg.exe ADD 'HKCU\Software\Google\Chrome\NativeMessagingHosts\ai.sonafolio.meeting' /ve /t REG_SZ /d $manifest /f
}
```

[Chrome companion setup](chrome-capture.md) · [Extension internals and tests](https://github.com/acourtiol/sonafolio/tree/main/browser/chrome#verification)

## Shared notebook and MCP commands

Build the sync tool with `cargo build --bin sonafolio-sync`. Use a stable UUID for each shared item and keep the last opened revision as the parent when publishing a change.

```text
sonafolio-sync <shared-folder> init
sonafolio-sync <shared-folder> discover
sonafolio-sync <shared-folder> <library-uuid> <item-uuid> publish-session <session-folder> [parent-revision-uuid]
sonafolio-sync <shared-folder> <library-uuid> <item-uuid> heads
sonafolio-sync <shared-folder> <library-uuid> <item-uuid> apply <revision-uuid> <new-local-folder>
sonafolio-sync <shared-folder> <library-uuid> <item-uuid> resolve <chosen-revision-uuid> <reviewed-tip-uuid> <other-reviewed-tip-uuid> [...]
```

To run the standalone MCP server against an explicit data location, use `sonafolio-mcp --storage-root FOLDER`. See the app's client and collection controls in the user guide. [External tools](user-guide.md#external-tools)

## Build and release notes

The packaging guide covers installer builds, runtimes, signing, release rehearsals, and publication. [Packaging and release](https://github.com/acourtiol/sonafolio/blob/main/packaging/README.md)
