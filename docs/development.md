# Development

Sonafolio's desktop app runs on Windows 11 and Linux (x64 and ARM64), and on Macs with Apple silicon running macOS 15 or later. The repository pins Rust 1.101.0 in `rust-toolchain.toml` for local development and CI. The workspace manifest declares the minimum Rust version supported by its dependencies.

## Run and test

From the repository root, run the desktop app and workspace checks. Include `--workspace` so Cargo tests the desktop crate.

```sh
cargo run --locked -p sonafolio-desktop -- /path/to/session
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

Omit `-- /path/to/session` to open the default workspace.

## Google files

Use the existing desktop OAuth client in the Google Cloud project. Enable the Drive API and add the [per-file permission](https://developers.google.com/workspace/drive/api/guides/api-specific-auth) `drive.file` to the consent screen. Creating a Doc uses Drive’s text import. It needs no separate Docs scope.

For interactive selection, enable the [Google Picker API](https://developers.google.com/workspace/drive/picker/guides/overview) in the same project. Set `SONAFOLIO_GOOGLE_PICKER_KEY` in the build environment and the desktop release repository’s Actions secrets. Restrict the browser key to the Picker API. The compiled app exposes this key to the local browser page. Keep service account credentials out of the build. Without the key, users can paste a file link. Google still needs to grant the app access before it can read that file.

Use a test account to pick a presentation from a shared drive. Check the citation in a brief, restart, reload the text and unlink the file. Create a Google Doc from the minutes preview and compare its content with the preview. Check that sharing permissions on the original presentation stayed unchanged.

## Windows

Build on Windows with the Windows SDK shader compiler on the build path.

```powershell
cargo build --locked --release -p sonafolio-desktop
& .\target\release\sonafolio-desktop.exe
```

Optional ROCm inference uses the matched Unsloth release for the detected GPU. Sonafolio installs and checks the runtime packages.

## macOS

Build the application bundle and launch it so macOS can display the microphone and system-audio permission prompts. The development bundle uses an ad-hoc signature.

```sh
cargo build --locked --release -p sonafolio-desktop
sh packaging/macos/bundle.sh target/release/sonafolio-desktop "target/Sonafolio.app"
open "target/Sonafolio.app"
```

Native capture and Metal inference need a run on Apple silicon hardware.

## Linux

Install the Linux build dependencies on Ubuntu or Debian before building.

```sh
sudo apt-get install cmake pkg-config libasound2-dev libfontconfig1-dev libfreetype-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libx11-xcb-dev \
  libxcb-xkb-dev libxrandr-dev libxi-dev libxfixes-dev
```

## Build the website

Use Node 26 and a Python 3.15 virtual environment to match the Pages workflow. From the repository root, build the site first and then the docs.

```sh
npm ci --prefix website
node --test website/scripts/*.test.mjs
npm run build --prefix website
python -m pip install -r requirements-docs.txt
zensical build --strict --clean
python -m http.server 8000 --bind 127.0.0.1 --directory website/dist
```

Open the preview at `http://127.0.0.1:8000/`. Astro builds the landing and legal pages from `website/src/`. Zensical builds the Markdown under `docs/` into the `/docs/` section of the same site.

## Verify Chrome integration

Choose **Repair Chrome connection** in the desktop app to refresh its native messaging registration. Production builds accept only the selected Chrome Web Store origin. Run `python3 packaging/release/chrome_store.py check-host PATH_TO_DESKTOP_EXECUTABLE` to test the manifest, framed input and output, and rejection of the unpacked origin.

Use the isolated smoke fixtures for unpacked extensions. Their temporary native peer operates separately from your regular Chrome profile.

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

For a local MCP client, use the configuration from **Settings → Connections → MCP server**. Developers can also run the standalone server against a specific folder with `sonafolio-mcp --storage-root FOLDER`. See the app's client and collection controls in the user guide. [External tools](user-guide.md#external-tools)

## Prepare a release

Build installers and run a rehearsal on the target operating systems. Follow the packaging guide for release checks, signing and publication. [Packaging and release](https://github.com/acourtiol/sonafolio/blob/main/packaging/README.md)

## Runtime compatibility

Use the [publisher audit](https://github.com/acourtiol/sonafolio/actions/workflows/dependency-audit.yml) to check runtime versions. The app verifies archive sizes and hashes before installation. If recent llama.cpp builds omit Linux ROCm, the resolver checks the pinned release. When updating Sherpa ONNX, verify the helper’s C declarations against the new headers on all five targets.

## Desktop interface dependencies

Follow the [design guide](https://github.com/acourtiol/sonafolio/blob/main/DESIGN.md) for typography, spacing and responsive layout. GPUI Base 1.1 uses `gpui-pre` with GPUI 0.3. Keep one GPUI core in the dependency graph. The platform crate pins `unicode-properties` to 0.1.3. Test dismissal while a popup is still opening because window creation is asynchronous.

GPUI Base supplies desktop controls and popovers. GPUI handles application menus on macOS, where AppKit hosts the status menu built with muda through tray-icon. Calendar descriptions use [linkify](https://github.com/robinst/linkify) by Robin Stocker (MIT or Apache-2.0) to identify URL candidates. The browser bridge validates the provider and meeting identity locally.
