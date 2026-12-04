# Native runtime builds

## Transcription

`build-whisper.py` builds only the upstream `whisper-cli` target from the
immutable whisper.cpp v1.9.6 source commit. It verifies the source archive
SHA-256 before extraction and places the executable in the directory passed to
`--output`. Use this layout for development builds and the Windows package:

```text
<desktop binary parent>/runtimes/whisper/<metal|coreml|vulkan|rocm|npu|cpu>/whisper-cli[.exe]
```

The Apple Silicon app bundle installs three transcription helpers in
`Contents/Helpers`: Metal for GPU inference, Core ML for ANE-eligible encoder
inference with CPU decoding, and a CPU-only helper for fallback. The matching
Core ML encoder bundle is downloaded on demand from a commit-pinned,
SHA-256-verified asset and stored beside its weights. It is not embedded in the
app. The speaker libraries live in `Contents/Frameworks` and other models,
license files, and manifests live in `Contents/Resources`.

Build the Apple Silicon Metal runtime on an Apple Silicon Mac:

```sh
python3 packaging/build-whisper.py --backend metal --output target/release/runtimes/whisper/metal
```

Build the Core ML encoder runtime and CPU fallback on Apple Silicon macOS:

```sh
python3 packaging/build-whisper.py --backend coreml --output target/release/runtimes/whisper/coreml
python3 packaging/build-whisper.py --backend cpu --output target/release/runtimes/whisper/cpu
```

Build a Windows Vulkan runtime from a Visual Studio developer shell with CMake
and the Vulkan SDK installed and discoverable by CMake:

```powershell
py packaging\build-whisper.py --backend vulkan --output target\release\runtimes\whisper\vulkan
```

Build the Windows CPU runtime without an accelerator SDK:

```powershell
py packaging\build-whisper.py --backend cpu --output target\release\runtimes\whisper\cpu
```

The CPU CLI is built with the static MSVC runtime, so it does not need the
separately installed Visual C++ Redistributable. The portable Windows preview
includes it alongside Vulkan as the baseline for systems without a Vulkan
loader.

## Independent runtime updates

The pilot reads official publisher metadata directly. llama.cpp supplies assistant binaries, whisper.cpp supplies Windows CUDA transcription builds, PyPI supplies Intel GenAI and its compatible dependencies, FastFlowLM supplies eligible AMD NPU updates, and BtbN supplies the Windows LGPL FFmpeg and ffprobe pair. Recording and inference use local files. The updater sends package requests and receives no meeting content. Before activating a replacement CUDA transcription build, Sonafolio runs the bundled sample through a verified local model and requires a CUDA device in the backend diagnostic. A failed check keeps the previous engine available.

Recommended setup downloads the Sherpa speaker models on both platforms. Windows also downloads the matching native libraries. The pilot pins the Sherpa C ABI and voice embedding model so previously enrolled speakers remain comparable. macOS ships the small signed native libraries with its hardened helper. The installer retains the custom Whisper engines and Apple media helpers whose build settings the app depends on.

**Settings → Models & hardware → Local runtime updates** controls background checks independently of desktop app releases. Automatic mode stages verified replacements while idle, runs the local health check, and switches the active version after the check passes. Notification mode waits for the user's install command. Manual mode waits for an explicit check. Each installed runtime lives in the user's local application data directory. A first installation needs a network connection. Previously installed components work offline. After recommended setup, Automatic can compare installed transcription engines on the built-in spoken sample, and assistant engines on short test prompts. Measurements stay on the device and are keyed to the driver, executable and model.

## Pilot transcription runtimes

| Target | Speech paths | Qualification |
| --- | --- | --- |
| Ryzen 7 9800X3D and Radeon RX 9070 XT | Bundled Vulkan, optional local ROCm and CPU | Native Windows transcription on all three, including Base and Turbo on ROCm |
| Windows 11 x64 with NVIDIA graphics | CUDA transcription on a driver exposing CUDA 12.4+ with 4 GiB available VRAM, CUDA assistant when the model fits, Vulkan and CPU fallback | Both publisher CUDA packages were downloaded and verified. Driver rejection was exercised on Radeon hardware. Physical NVIDIA inference and throughput remain open |
| Intel Core Ultra 200V | OpenVINO NPU or Intel GPU, Vulkan and CPU fallback | Native Windows adapter and model execution on CPU. Physical Intel NPU and GPU tests remain open |
| Supported Ryzen AI 300 laptops | Ryzen AI NPU encoder, Radeon GPU and CPU | Publisher runtime launched on Windows. Physical NPU and APU qualification remains open |
| Ryzen AI 400 laptops | FastFlowLM Whisper Turbo on the XDNA2 NPU, Radeon GPU and CPU | Pinned runtime and model verified. Positive device attribution requires a physical 400-series laptop |
| Apple Silicon M2–M5 | Core ML encoder with CPU decoder, Metal GPU, standalone CPU | All three ARM64 helpers packaged. Physical Mac transcription, scheduling and thermal qualification remain open |
| Ubuntu 24.04 and Fedora 44 on x86-64 | CPU transcription and CPU assistant | Native Linux package installation and desktop startup qualified |

On compatible Intel devices, recommended setup downloads a private CPython interpreter from Python.org and compatible OpenVINO wheels from PyPI. It discovers devices through installed drivers and requests one plugin explicitly during recognition. Intel Whisper graphs are downloaded with SHA-256 verification. A device missing from the probe or a failed inference leaves Sonafolio free to select the next verified backend. The ROCm adapter uses the GGML headers from the same commit as the published backend DLL. Settings select the AMD kernel package for the detected GPU. [Intel OpenVINO NPU support](https://docs.openvino.ai/nightly/openvino-workflow-generative/inference-with-genai/inference-with-genai-on-npu.html) · [AMD Windows hardware support](https://rocm.docs.amd.com/projects/radeon-ryzen/en/latest/docs/shared/hipsdk/reference/system-requirements.html)

Build the two Windows components from a Visual Studio x64 developer prompt before packaging.

```powershell
python packaging/build-openvino.py --output target/release/runtimes/openvino
python packaging/build-rocm-adapter.py --output target/release/runtimes/whisper/rocm-seed
```

For a developer build using an existing HIP SDK, run the standard backend builder and pass the target architecture.

```powershell
py packaging/build-whisper.py --backend rocm --amdgpu-targets gfx1201 --output target/release/runtimes/whisper/rocm
```

The Metal build
embeds its shaders in `whisper-cli`. Core ML diagnostics report `coreml` when
whisper.cpp confirms that the encoder bundle loaded; this confirms Core ML use
but does not independently prove Neural Engine residency. Core ML uses the CPU
decoder; the separate Metal helper retains GPU inference for users who prefer it
or whose model has no matching Core ML encoder.

## Ryzen AI NPU setup

Ryzen AI 400 laptops use an independent FastFlowLM path. Setup downloads about 695 MB for the runtime and Whisper Turbo. Sonafolio checks the files and starts a private local process for transcription. A transcript receives an NPU label only when the runtime reports active NPU use by its own process. [400-series driver requirements and qualification](../docs/accelerators/ryzen-ai-400-fastflowlm.md)

The Ryzen AI 300 encoder supports Strix Point and Strix Halo with AMD NPU driver
version `.280` or newer. The client downloads the publisher's
pinned Windows NPU helper v1.8.4 directly after the user chooses **Install**.
The archive is SHA-256 verified before extraction, and only its CLI and runtime
DLLs are installed into the user's local runtime folder. No vendor runtime is
bundled in Sonafolio. Version 1.8.4 is the last available pinned NPU archive;
its compatible-but-older whisper.cpp engine is shown as such in settings.

The user also downloads a matching `.rai` encoder beside the weights from AMD's
commit-pinned Hugging Face repositories, verifying its SHA-256. Base, Small
and Large v3 Turbo have pinned Ryzen AI encoder artifacts. Driver/runtime
availability and inference are checked at execution; failed acceleration falls
back to Vulkan or CPU. A transcript reports `npu` only when the Vitis AI
encoder-load log is observed. The helper is from [Lemonade's published Windows
NPU build](https://github.com/lemonade-sdk/whisper.cpp-builds/releases/tag/v1.8.4)
(MIT source at [whisper.cpp-amd](https://github.com/lemonade-sdk/whisper.cpp-amd));
users should review AMD's [Ryzen AI license terms](https://ryzenai.docs.amd.com/en/latest/licenses.html).
No Ryzen AI hardware is available in this build environment, so this route
remains unqualified on physical NPU hardware.

## Media imports and local assistant

The Apple Silicon bundle uses FFmpeg and ffprobe built from the pinned FFmpeg
source. Build both before running `macos/bundle.sh`.

```sh
python3 packaging/build-media.py --output target/release/runtimes/media
```

The bundle includes the source archive, build flags, and LGPL license in
`Contents/Resources/ffmpeg`. The Windows app offers the pinned LGPL shared build
when a media file needs it. Assistant Settings installs a pinned llama.cpp
package for Metal on Apple Silicon or CPU, Vulkan, CUDA, or ROCm on Windows x64.

## Google Calendar and Drive

1. In a dedicated Google Cloud project, enable the Google Calendar API and Google Drive API. In Google Auth Platform, set the Sonafolio branding, audience and support email. Add pilot accounts as test users when the audience is External and the publishing status is Testing. [Configure the consent screen](https://developers.google.com/workspace/guides/configure-oauth-consent)
2. Register the scopes `https://www.googleapis.com/auth/calendar.events.readonly` and `https://www.googleapis.com/auth/drive.appdata`. Sonafolio requests these permissions separately when the user connects each feature. Onboarding can also request `openid profile` to suggest a display name. Create a **Desktop app** OAuth client and download the client JSON. The app opens the system browser and receives the PKCE authorization response on a random loopback port. [Desktop client setup](https://developers.google.com/identity/protocols/oauth2/native-app)
3. For a local pilot build, run `python packaging/with-google-client.py /path/to/desktop-client.json cargo build --locked --release -p sonafolio-desktop`. The wrapper passes the native client configuration to Cargo. Keep the downloaded file outside source control. For CI, configure repository secrets `SONAFOLIO_GOOGLE_CLIENT_ID` and `SONAFOLIO_GOOGLE_CLIENT_SECRET` for the desktop preview workflow. Developers can also select their own desktop client JSON from the app. A distributed native OAuth client is public. Refresh tokens and secret calendar URLs are per-user credentials stored in Windows Credential Manager, macOS Keychain or the Linux Secret Service default collection.
4. For a public External release, complete Google's verification for the requested Calendar access and move the consent screen to Production. External Testing grants with these scopes generally expire after seven days. [OAuth grant expiration](https://developers.google.com/identity/protocols/oauth2#expiration)

The read-only iCal subscription works without a Google Cloud project. The user obtains their private link from their calendar’s **Integrate calendar** settings. Workspace administrators control whether this option is available. The app keeps upcoming invitations and preparation briefs on the device. Disconnecting Calendar removes that cache. Disconnecting Drive leaves uploaded backups in the account. [Google Calendar subscription instructions](https://support.google.com/calendar/answer/37648) · [Drive application data folder](https://developers.google.com/workspace/drive/api/guides/appdata)

The Windows pilot was tested from the installer with a public Google calendar. The native app connected, refreshed, and removed its test credential on disconnect. The local assistant generated a French brief from a synthetic invitation and a selected notebook on the RX 9070 XT. Google returned its sign-in page for both pilot scopes. A consenting pilot account is still needed to verify the complete OAuth flow and a real Drive backup and restore.

## Public release qualification

Build the Windows x64 package on Windows and the Apple Silicon package on macOS. The desktop workflow builds Windows, Apple Silicon and Linux installers. Branch builds upload preview artifacts. A matching version tag signs and publishes the four installers. The product IDs retain the preview names so existing installations and notebook libraries can be discovered.

CI runs on GitHub’s latest hosted images. The Linux release binaries build in Ubuntu 24.04 for the package’s minimum glibc version, with clean installs tested on Ubuntu 24.04 and Fedora. The Apple Silicon build targets macOS 15.

| Pilot target | Evidence on 3 December 2026 | Remaining physical check |
| --- | --- | --- |
| Ryzen 7 9800X3D, RX 9070 XT, 48 GB, Windows 11 | The Radeon transcribed the public 11-second whisper.cpp speech fixture in 1.7 seconds with the Q5 turbo model. Both the CPU and Vulkan engines from the final installer passed file and streamed audio tests. Gemma 4 12B generated a French summary with the corrected delivery date on the Radeon. The packaged speaker helper separated two synthetic voices and matched each one to a later excerpt. | Clean installation, actual microphone and meeting playback, an English and French meeting, recovery and update on a pilot profile |
| M2–M5, 8–24 GB, macOS 15+ | Apple Silicon Metal, Core ML and CPU helpers were built from pinned whisper.cpp 1.9.6 source and inspected as ARM64 Mach-O. The Core ML binary links Apple CoreML and includes whisper.cpp Core ML encoder code; it is ANE-eligible, while decoder work stays on CPU. This is build evidence only. | Run the signed bundle on physical Macs, including 8 GB, M4 16 GB and M5 24 GB systems. Verify Core ML model loading, observed transcription backend, permission prompts, live latency and memory pressure. Logs cannot prove ANE residency. |
| Ryzen AI and Intel Core Ultra 200V laptops, 16–32 GB, Windows 11 | CPU and Vulkan runtimes are packaged. An optional Ryzen AI encoder requires its matching runtime and model cache. | Run microphone and loopback capture on both laptop families. Record which backend actually runs. Intel NPU and Apple Core ML execution have no physical-device qualification in this pilot; Core ML helper build/link evidence is available, but does not prove ANE residency. |

On an isolated Windows desktop, the release executable extracted from the installer opened a fresh library. Windows UI Automation operated its accessible controls to open the bilingual sample, select one action for sharing and approve the copy with private notes excluded. The packaged MCP extension allowed its authorized Claude Desktop profile to read a synthetic meeting and denied the Gemini CLI profile without permission.

For a pilot, start with the bilingual sample, then use a consented English and French meeting with two people. Compare the live and final transcripts, named speakers, a recurring proper noun, an action and its cited line. Close and reopen the app, export reviewed minutes, restore an offline backup, and verify an excluded collection stays out of an MCP client’s replies. The browser companion has a separate [capture qualification record](../browser/chrome/tests/QUALIFICATION.md).

### Publish a tagged release

1. Set the desktop package version in `crates/desktop/Cargo.toml`, review the changes and merge them to the intended release commit. Protect version tags in repository rules so only trusted maintainers can create them.
2. Push a matching `vMAJOR.MINOR.PATCH` tag on that commit. Pull requests, branch pushes and manual runs build installable artifacts. Only a tag push runs the signing job. All platforms must succeed first.
3. The signing job uses GitHub OIDC and Sigstore’s public service to sign the four SHA-256 checksums. It verifies the tag-specific certificate identity, issuer, signature and every installer. It uploads the four installers, checksum file and verification bundle to a draft, verifies their digests on GitHub, then publishes. A failed draft upload can be retried. Published files keep their original bytes.
4. Share the installation guide with the release. Sigstore's public transparency log records the workflow identity, repository and tag and a checksum commitment, including for a private repository. Release assets themselves follow the repository's visibility. A release needs the existing GitHub repository and its Actions token. Sigstore issues a short-lived certificate for each run. [Install and verify a release](../docs/install.md) · [Keyless signing](https://docs.sigstore.dev/cosign/signing/overview/)

The workflow uses standard GitHub-hosted runners. GitHub provides them free for public repositories. A private pilot repository uses its existing Actions minutes allowance. [GitHub-hosted runners](https://docs.github.com/en/actions/reference/runners/github-hosted-runners)

The default DMG carries a locally verifiable ad-hoc signature on its app. Windows Setup and the Linux packages use the signed release checksums for origin verification. Account-backed Developer ID and Authenticode identities are optional for downstream distributors with their own credentials. The preview packagers also support Ed25519 signatures for privately configured Velopack update feeds. The release checksum bundle covers the four downloadable installers.

Dependabot checks Cargo and GitHub Actions weekly. The **Runtime publisher versions** workflow compares native build pins with 13 publisher indexes every Monday and writes the results to the run summary. Runtime providers also check publishers directly from the desktop according to the user's runtime update settings. Build-time pins stay reproducible until an updated archive and its compatibility have been verified.
