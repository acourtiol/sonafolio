# Development

Sonafolio's desktop app runs on Windows 11 and Linux (x64 and ARM64), and on Macs with Apple silicon running macOS 15 or later. CI builds with stable Rust. The workspace manifest declares the minimum Rust version.

## Run and test

From the repository root, run the desktop app and workspace tests with Cargo.

```sh
cargo run -p sonafolio-desktop -- /path/to/session
cargo test --locked --workspace
```

Omit the session path to start without opening a notebook.

## Google files

Use the existing desktop OAuth client in the Google Cloud project. Enable the Drive API and add the [per-file permission](https://developers.google.com/workspace/drive/api/guides/api-specific-auth) `drive.file` to the consent screen. Creating a Doc uses Drive’s text import. It needs no separate Docs scope.

For interactive selection, enable the [Google Picker API](https://developers.google.com/workspace/drive/picker/guides/overview) in the same project. Set `SONAFOLIO_GOOGLE_PICKER_KEY` in the build environment and the desktop release repository’s Actions secrets. Restrict the browser key to the Picker API. The compiled app exposes this key to the local browser page. Keep service account credentials out of the build. Without the key, users can paste a file link. Google still needs to grant the app access before it can read that file.

Use a test account to pick a presentation from a shared drive. Check the citation in a brief, restart, reload the text and unlink the file. Create a Google Doc from the minutes preview and compare its content with the preview. Check that sharing permissions on the original presentation stayed unchanged.

## Windows

Build on Windows with the Windows SDK shader compiler available to Cargo.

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

## Build and release notes

The packaging guide covers installer builds, runtimes, signing, release rehearsals, and publication. [Packaging and release](https://github.com/acourtiol/sonafolio/blob/main/packaging/README.md)

## Desktop interface and runtime review, 16 December 2026

The [design guide](https://github.com/acourtiol/sonafolio/blob/main/DESIGN.md) documents the palette, typography and responsive layout. The recording editor previously followed audio configuration and used a fixed fraction of the window. It now fills the available space above the recording controls. Saved notes and generated drafts used to share one vertical list. They now have separate reading positions and a compact view switch. The website screenshots use a synthetic bilingual meeting and an illustrative recap.

The desktop uses GPUI Base 1.0.0 with GPUI and gpui_platform 0.3.0. Base still names its backend feature `gpui-pre`. The workspace resolves one GPUI core. Its platform dependency graph requires unicode-properties 0.1.3. Keep the explicit Chrono serde feature for reminders and diagnostics. Window creation is asynchronous, so changes to popup handling must account for dismissal while opening.

| Component | Selected version | Compatibility note |
| --- | --- | --- |
| llama.cpp | b13368 | Binaries corresponding to [v1.2.0](https://github.com/ggml-org/llama.cpp/releases/tag/v1.2.0). The publisher audit also reports newer nightly builds. |
| FFmpeg Windows | 9.1-54-gc04ebf51dc | LGPL shared build. Older installs keep their previous asset revisions. |
| FastFlowLM | 1.0.16 | Retain verified 1.0.14 installs and the existing model revision. |
| OpenVINO GenAI | 2026.5.1.0 | CPython 3.15.3 with standard cp315 wheels on Windows and Linux x64. |
| Sherpa ONNX | 2.0.4 | The offline model includes w2v-BERT and Kaldi fields. Verify the C layout before changing this pin. |
| Whisper | 1.9.6 source and b5907 Windows | Current qualified builds at review time. |

On Apple silicon, the desktop build, workspace tests, Clippy, Chrome tests and site builds were checked locally. Archive checks covered macOS llama.cpp, Windows FFmpeg and Windows and Linux FastFlowLM. The Windows OpenVINO package was assembled locally. These checks do not exercise accelerator hardware, microphone or system capture, or signing. Before release, run the Linux companion harness, test real calls on each platform and check a previously installed runtime with networking disabled.

## Qualify capture permissions on macOS 27.3

Use a fresh macOS account and the packaged app in Applications. Record the OS build, signing identity, app version and results. Use a test meeting with synthetic slides. Repeat on the previous macOS version to cover the older Accessibility controls.

1. Open Recording & presentations. Check that viewing the page does not trigger a system prompt. Leave native screen access disabled. From the Chrome Web Store companion, capture a tab and pin a slide. Confirm the selected tab is the only image saved.
2. Open the native window picker and deny access. Verify the app offers recovery and keeps the audio session usable. Follow the screen recording link, reveal Sonafolio in Finder and add it if missing. Save the session before any required relaunch. Reopen the picker and check that the new status appears.
3. In separate Zoom and Teams meetings, confirm a cropped preview. Change slides twice and pin one unchanged frame. Verify timestamps, recognized text and transcript navigation. Check that the crop excludes the gallery and that a new meeting requires confirmation again.
4. Leave Full Disk Access off. With speaker cues and mute reminders disabled, verify that slide capture never needs app control. Enable Teams cues, then follow [Apple’s scoped access guidance](https://support.apple.com/en-us/149699) to choose Teams only. Check both denial and temporary approval using Ask First. Repeat for mute reminders with one meeting app running.
5. Revoke Teams access or let it expire. Verify that cues stop without stale names or a false mute warning, that no global permission is shown as granted, and that slide capture remains independent. Reapprove access and retry. Repeat microphone denial and recovery separately.

### Partial qualification on macOS 27.3 (26C62)

Tested the ad-hoc signed Sonafolio 1.0.0 build from commit `1dfc624` on Apple silicon using an existing account.

- The screen recording shortcut opened the correct pane. With system audio access alone, Sonafolio reported that screen access was missing. After granting screen access and relaunching, the app detected the grant and listed the synthetic window on the active Space.
- Chrome 151 captured three frames each for simulated Meet, Teams and Zoom tabs with a profile-scoped native host fixture. The installed desktop executable passed the native messaging check separately.
- A separate offline test fed rendered slides through the crop, change detection, pinning and JPEG code. It retained three distinct slides and one pinned duplicate at the expected timestamps. Apple Vision recognized all three slide numbers and excluded the text outside the crop.
- The Privacy & Security shortcut sometimes left System Settings on the Microphone page. Sonafolio reported microphone access as pending while the system toggle was on. macOS prompted again when recording started.
- Permission prompts interrupted automation before it could mute the microphone. For unattended tests, use synthetic frames with no audio input. For live tests, have an operator present to stop recording immediately if automation loses control.

Live native preview through saved slides, transcript navigation, and per-app approval, expiry and revocation in Zoom and Teams remain unverified.

## Desktop interface dependencies

GPUI Base supplies desktop controls and popovers. GPUI handles application menus on macOS, where AppKit hosts the status menu built with muda through tray-icon. Calendar descriptions use [linkify](https://github.com/robinst/linkify) by Robin Stocker (MIT or Apache-2.0) to identify URL candidates. The browser bridge validates the provider and meeting identity locally.
