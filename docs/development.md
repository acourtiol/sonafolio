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

## Desktop interface and runtime review, 16 December 2026

The [design guide](https://github.com/acourtiol/sonafolio/blob/main/DESIGN.md) documents the palette, typography and responsive layout. The recording editor previously followed audio configuration and used a fixed fraction of the window. It now fills the available space above the recording controls. Saved notes and generated drafts used to share one vertical list. They now have separate reading positions and a compact view switch. The website screenshots use a synthetic bilingual meeting and an illustrative recap.

The desktop uses GPUI Base 1.0.0 with GPUI and gpui_platform 0.3.0. Base still names its backend feature `gpui-pre`. The workspace resolves one GPUI core. Its platform dependency graph requires unicode-properties 0.1.3. Keep the explicit Chrono serde feature for reminders and diagnostics. Window creation is asynchronous, so changes to popup handling must account for dismissal while opening.

| Component | Selected version | Compatibility note |
| --- | --- | --- |
| llama.cpp | b13368 | Binaries corresponding to [v1.2.0](https://github.com/ggml-org/llama.cpp/releases/tag/v1.2.0). The publisher audit also reports newer nightly builds. |
| FFmpeg Windows | 9.1-53-gc00b149001 | LGPL shared build. Older installs keep their previous asset revisions. |
| FastFlowLM | 1.0.16 | Retain verified 1.0.14 installs and the existing model revision. |
| OpenVINO GenAI | 2026.5.1.0 | CPython 3.15.3 with standard cp315 wheels on Windows and Linux x64. |
| Sherpa ONNX | 2.0.3 | The helper's C declaration comparison rejected 2.0.4. Requalify the native bindings before changing this pin. |
| Whisper | 1.9.6 source and b5907 Windows | Current qualified builds at review time. |

On Apple silicon, the desktop build, workspace tests, Clippy, Chrome tests and site builds were checked locally. Archive checks covered macOS llama.cpp, Windows FFmpeg and Windows and Linux FastFlowLM. The Windows OpenVINO package was assembled locally. These checks do not exercise accelerator hardware, microphone or system capture, or signing. Before release, run the Linux companion harness, test real calls on each platform and check a previously installed runtime with networking disabled.
