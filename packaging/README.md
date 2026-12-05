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

Windows setup downloads the CPU and CUDA Whisper CLI builds from ggml.org.
Linux setup downloads ggml.org’s x86-64 CPU build.
Compatible Vulkan devices can use the paired Whisper server and GGML Vulkan
builds from Unsloth releases. The Windows installer provisions the Visual C++
runtime required by the publisher binaries. The portable ZIP needs that
runtime on the host.

## Independent runtime updates

The app reads publisher metadata directly. ggml.org supplies llama.cpp assistant binaries and Whisper CPU and CUDA builds. Unsloth supplies matched Windows Vulkan and ROCm Whisper packages. PyPI supplies Intel OpenVINO packages, FastFlowLM supplies eligible AMD NPU updates, and BtbN and Martin Riedl supply the FFmpeg and ffprobe builds for Windows and macOS, respectively. Recording and inference use local files. The updater sends package requests and receives no meeting content. Before activating a Windows CUDA, ROCm or Vulkan build, Sonafolio runs the bundled sample through a verified local model and checks the requested GPU backend. A failed check keeps the previous engine available.

Windows release installers bundle the pinned Sherpa speaker models and native libraries. Recommended setup downloads missing speaker components on supported devices. Sonafolio pins the Sherpa C ABI and voice embedding model so previously enrolled speakers remain comparable. The macOS installer ships its configured Whisper engines and the small native Sherpa libraries signed for its hardened speaker helper.

**Settings → Models & hardware → Local runtime updates** controls background checks independently of desktop app releases. Automatic mode stages verified replacements while idle, runs the local health check, and switches the active version after the check passes. Notification mode waits for the user's install command. Manual mode waits for an explicit check. Each installed runtime lives in the user's local application data directory. A first installation needs a network connection. Previously installed components work offline. After recommended setup, Automatic can compare installed transcription engines on the built-in spoken sample, and assistant engines on short test prompts. Measurements stay on the device and are keyed to the driver, executable and model.

## Pilot transcription runtimes

| Target | Speech paths | Qualification |
| --- | --- | --- |
| Compatible Radeon GPU | Publisher Vulkan and CPU, optional publisher ROCm | Native Windows transcription on all three |
| Windows 11 x64 with NVIDIA graphics | CUDA transcription on a driver exposing CUDA 12.4+ with 4 GiB available VRAM, CUDA assistant when the model fits, Vulkan and CPU fallback | Both publisher CUDA packages were downloaded and verified. Driver rejection was exercised on Radeon hardware. Physical NVIDIA inference and throughput remain open |
| Intel Core Ultra 200V | OpenVINO NPU or Intel GPU, Vulkan and CPU fallback | Native Windows adapter and model execution on CPU. Physical Intel NPU and GPU tests remain open |
| Supported AMD XDNA2 laptops | FastFlowLM Whisper Turbo on the XDNA2 NPU, Radeon GPU and CPU | Pinned runtime and model verified. Positive device attribution requires a physical 400-series laptop |
| Apple Silicon M2–M5 | Core ML encoder with CPU decoder, Metal GPU, standalone CPU | All three ARM64 helpers packaged. Physical Mac transcription, scheduling and thermal qualification remain open |
| Ubuntu 24.04 and Fedora 44 on x86-64 | CPU transcription and CPU assistant | Native Linux package installation and desktop startup qualified |

On compatible Intel devices, recommended setup downloads a private CPython interpreter from Python.org and compatible OpenVINO wheels from PyPI. It discovers devices through installed drivers and requests one plugin explicitly during recognition. Intel Whisper graphs are downloaded with SHA-256 verification. A device missing from the probe or a failed inference leaves Sonafolio free to select the next verified backend. Selecting ROCm in Settings downloads Unsloth’s Whisper server and the matched GGML kernel package for the detected GPU. [Intel OpenVINO NPU support](https://docs.openvino.ai/nightly/openvino-workflow-generative/inference-with-genai/inference-with-genai-on-npu.html) · [AMD Windows hardware support](https://rocm.docs.amd.com/projects/radeon-ryzen/en/latest/docs/shared/hipsdk/reference/system-requirements.html)

Qualify the optional Windows OpenVINO runtime before packaging.

```powershell
python packaging/build-openvino.py --output target/release/runtimes/openvino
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

Compatible AMD XDNA2 devices use FastFlowLM. Setup downloads about 695 MB for the runtime and Whisper Turbo. Sonafolio checks the files and starts a private local process for transcription. A transcript receives an NPU label only when the runtime reports active NPU use by its own process. [400-series driver requirements and qualification](../docs/accelerators/ryzen-ai-400-fastflowlm.md)

## Media imports and local assistant

On Apple Silicon, recommended setup downloads a matched FFmpeg and ffprobe
release from Martin Riedl’s build server. Media import also offers the install
when the decoder is missing. Windows downloads the BtbN LGPL shared build.
Linux media import can use the tools provided by the system package manager.
Assistant Settings downloads llama.cpp for Metal on Apple Silicon or CPU,
Vulkan, CUDA, or ROCm on Windows x64.

## Google Calendar and Drive

1. Set **Settings → Pages → Source** to **GitHub Actions** in this repository. Deploy `website/` from `main`. Check the [homepage](https://acourtiol.github.io/sonafolio/), [privacy policy](https://acourtiol.github.io/sonafolio/privacy/), and [terms](https://acourtiol.github.io/sonafolio/terms/) over HTTPS. Confirm that the project mailbox receives mail.
2. Use a separate production Cloud project and enable the Google Calendar API. In Google Auth Platform, set the audience to **External**, enter the site URLs and project support address, and use the Sonafolio name and square mark. The Cloud project owner can prove control of the GitHub Pages path through a Search Console URL-prefix property. Google’s OAuth process calls for DNS-level ownership. Require published brand approval before launching Calendar. If Google requires a DNS-controlled hostname, point an approved domain to the same Pages site and update the app links and consent screen together. [Domain verification](https://support.google.com/cloud/answer/13804266)
3. Create one **Desktop app** client for production. Register only `https://www.googleapis.com/auth/calendar.events.owned.readonly`. Publish the app to production and submit the scope through **Verification Center**. Explain that Agenda uses event details for the 14-day view and locally generated briefs. Free/busy access only shows availability. Record an unlisted English YouTube demo showing the production client ID, consent, synthetic events in Agenda, local preparation, and disconnect. [Verification and demo requirements](https://developers.google.com/identity/protocols/oauth2/production-readiness/sensitive-scope-verification)
4. Create a GitHub Actions environment named `google-oauth-release` permitting only `main` and protected version tags. Set its `SONAFOLIO_GOOGLE_CLIENT_ID` and `SONAFOLIO_GOOGLE_CLIENT_SECRET` secrets. Keep the client JSON outside the repo. Use a Testing project and `python packaging/with-google-client.py /path/to/desktop-client.json cargo build --locked --release -p sonafolio-desktop` for local checks.
5. After approval, dispatch **Build and release Sonafolio** from `main` with `rehearse_release` enabled. The packaged `--verify-google-oauth` check validates local client configuration. Install the rehearsal artifacts on each supported OS and link a fresh Google account to check for normal consent, events and invitations, restart, refusal, revocation, and reconnect. Verify the Drive folder and ZIP round trips. Then set the environment variable `SONAFOLIO_GOOGLE_OAUTH_APPROVED` to `true` in `google-oauth-release` before tagging. Monitor Calendar API errors and reconnect with the same grant after day seven. [Google refresh-token behavior](https://developers.google.com/identity/protocols/oauth2#expiration)

Sonafolio uses Google Drive for desktop through a selected folder. On Linux, use a local backup ZIP and the Drive website. [Drive setup](https://acourtiol.github.io/sonafolio/#drive)

## Public release qualification

Build the Windows x64 package on Windows and the Apple Silicon package on macOS. The desktop workflow builds Windows, Apple Silicon and Linux installers. Branch builds upload preview artifacts. Dispatch **Build and release Sonafolio** with **rehearse_release** enabled to collect the four installers and download the Sigstore-verified `signed-installers` artifact. The certificate identifies the dispatch ref. A matching version tag publishes the verified installer set. Windows and macOS use the `SonafolioDesktop` package ID. A change of installation identity requires running the full installer.

CI runs on GitHub’s latest hosted images. The Linux release binaries build in Ubuntu 24.04 for the package’s minimum glibc version, with clean installs tested on Ubuntu 24.04 and Fedora. The Apple Silicon build targets macOS 15.

On a clean install of each supported platform, record a synthetic meeting, review its transcript, restore a local backup, and test the update path. Check supported inference backends on representative hardware. Confirm that an external MCP client cannot read an excluded collection. [Browser companion checks](../browser/chrome/tests/QUALIFICATION.md)

### Publish a tagged release

1. Set the desktop package version in `crates/desktop/Cargo.toml`, review the changes and merge them to the intended release commit. Protect version tags in repository rules so only trusted maintainers can create them.
2. Push a matching `vMAJOR.MINOR.PATCH` tag on that commit. Pull requests, branch pushes and manual runs build installable artifacts. Tag pushes and release rehearsals run the signing job after all platforms succeed.
3. The signing job uses GitHub OIDC and Sigstore’s public service to sign the four SHA-256 checksums. It verifies the tag-specific certificate identity, issuer, signature and every installer. The tag-only publish job downloads the signed artifact, rechecks its signature and digests, uploads the files to a draft, verifies their digests on GitHub, then publishes. A failed draft upload can be retried. Published files keep their original bytes.
4. Share the installation guide with the release. Sigstore's public transparency log records the workflow identity, repository and tag and a checksum commitment, including for a private repository. Release assets themselves follow the repository's visibility. A release needs the existing GitHub repository and its Actions token. Sigstore issues a short-lived certificate for each run. [Install and verify a release](../docs/install.md) · [Keyless signing](https://docs.sigstore.dev/cosign/signing/overview/)

The workflow uses standard GitHub-hosted runners. GitHub provides them free for public repositories. [GitHub-hosted runners](https://docs.github.com/en/actions/reference/runners/github-hosted-runners)

The default DMG carries a locally verifiable ad-hoc signature on its app. Windows Setup and the Linux packages use the signed release checksums for origin verification. Account-backed Developer ID and Authenticode identities are optional for downstream distributors with their own credentials. The preview packagers also support Ed25519 signatures for privately configured Velopack update feeds. The release checksum bundle covers the four downloadable installers.

Dependabot checks Cargo and GitHub Actions weekly. The **Runtime publisher versions** workflow compares native build pins with 13 publisher indexes every Monday and writes the results to the run summary. Runtime providers also check publishers directly from the desktop according to the user's runtime update settings. Build-time pins stay reproducible until an updated archive and its compatibility have been verified.
