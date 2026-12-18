# Native runtime builds

This reference covers runtime packaging, optional inference backends and
desktop release qualification. For installing Sonafolio, start with the
[installation guide](../docs/install.md). For end-user help, see the
[main README](../README.md).

## Transcription

`build-whisper.py` builds only the upstream `whisper-cli` target from the
immutable whisper.cpp v1.9.6 source commit. It verifies the source archive
SHA-256 before extraction and places the executable in the directory passed to
`--output`. Use this layout for development builds and the Windows package:

```text
<desktop binary parent>/runtimes/whisper/<metal|coreml|vulkan|rocm|npu|cpu>/whisper-cli[.exe]
```

On Apple Silicon, Sonafolio downloads the Whisper executables for Metal, CPU,
and Core ML into the user's runtime directory. Core ML also downloads the
matching encoder on demand and enables Metal for decoding. The Sonafolio app bundle
contains the desktop application and its first-party adapters.

Build the Apple Silicon Metal runtime on an Apple Silicon Mac:

```sh
python3 packaging/build-whisper.py --backend metal --output target/release/runtimes/whisper/metal
```

Build the Core ML encoder runtime and CPU fallback on Apple Silicon macOS:

```sh
python3 packaging/build-whisper.py --backend coreml --output target/release/runtimes/whisper/coreml
python3 packaging/build-whisper.py --backend cpu --output target/release/runtimes/whisper/cpu
```

Windows and x86-64 Linux setup download the Whisper CPU build from ggml.org.
Unsloth publishes matched Whisper server and GGML builds for Vulkan and ROCm on
both platforms and for CUDA on Linux. Windows uses ggml.org's CUDA CLI build.
Each Windows package includes the matching Visual C++ runtime beside the
desktop executable. Separate publisher tools may still need the system
[Visual C++ Redistributable](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist).

## Runtime updates

Sonafolio reads release metadata from each publisher and verifies the download against its recorded digest before extraction. It sends no meeting content to runtime or model publishers. Before activating a CUDA, ROCm or Vulkan speech update on Windows or Linux, the app checks that the staged build can transcribe a sample on the requested backend. If the check fails, the current engine stays active. The [runtime publisher workflow](../.github/workflows/dependency-audit.yml) audits versions and exercises Linux downloads on a standard runner.

Desktop installers leave speaker inference out of the application bundle. The
[speaker runtime workflow](https://github.com/acourtiol/sonafolio-runtimes/actions/workflows/speaker-runtime-packs.yml)
checks the latest stable Sherpa-ONNX release daily. It compares the C API
declarations used by Sonafolio, builds a matched helper for each platform and
runs the speaker fixture before publishing a `runtime-speakers-v1-*` release.
Sonafolio downloads the matching helper and native libraries from that channel
and downloads the speaker models directly from their publisher. Models keep
their existing pins so saved voice profiles keep the same embedding identity.

On Apple Silicon, installation tests Core ML for each speaker workload. On
Linux x86-64 with an NVIDIA driver, Sonafolio can fetch the matching CUDA 12
SDK directly from Sherpa-ONNX. It uses the NVIDIA driver and CUDA libraries
on the system. Qualification must observe the requested ONNX provider running
the required graphs on a public speech fixture. The accelerated route must also
match CPU output across several speech windows and meet the workload's latency
budget. The voice probe allows 300 ms for its three embedding windows. The
diarization probe allows up to twice the CPU runtime on the same short clip.
Core ML controls which compute units run its operations. The two workloads
qualify separately and fall back to CPU when no accelerated route passes.

The [macOS runtime workflow](https://github.com/acourtiol/sonafolio-runtimes/actions/workflows/macos-runtime-packs.yml)
builds the missing compatible runtime packages from publisher sources and
publishes them under the independent `runtime-macos-v1-*` stable channel.
It signs the checksums in GitHub Actions. Sonafolio verifies the release
artifact digests and the local Mach-O signatures. A Developer ID distribution
requires runtime packs signed by the same team. The default ad-hoc app uses
ad-hoc packs and retains its existing signing policy.

The model library can check a downloaded single-file Whisper model for a new
publisher revision. Sonafolio verifies the immutable artifact and runs local
transcription before selecting it. The original weights remain available for
paired accelerator models. Assistant, voice embeddings and multi-file
accelerator models retain their qualified pins.

**Settings → Models & hardware → Local runtime updates** controls runtime checks separately from desktop app updates. Automatic mode stages verified replacements while the app is idle, runs a local health check and switches versions after the check passes. Notification mode waits for the user's install command. Manual mode waits for an explicit check. Runtimes are stored in the user's local application data directory. Installing a component requires a network connection. Previously installed components work offline. Automatic mode can compare installed transcription engines with the built-in spoken sample and assistant engines with short test prompts. Measurements stay on the device and are keyed to the driver, executable and model.

## Optional transcription runtimes

| Target | Speech paths | Qualification |
| --- | --- | --- |
| Compatible Radeon GPU | Publisher Vulkan and CPU, optional publisher ROCm | Native Windows transcription on all three |
| Windows 11 x64 with NVIDIA graphics | CUDA transcription on a driver exposing CUDA 12.4+ with 4 GiB available VRAM, CUDA assistant when the model fits, Vulkan and CPU fallback | Both publisher CUDA packages were downloaded and verified. Driver rejection was exercised on Radeon hardware. Physical NVIDIA inference and throughput remain open |
| Intel Core Ultra 200V | OpenVINO NPU or Intel GPU, Vulkan and CPU fallback | Native Windows adapter and model execution on CPU. Physical Intel NPU and GPU tests remain open |
| Supported AMD XDNA2 laptops | FastFlowLM Whisper Turbo on the XDNA2 NPU, Radeon GPU and CPU | Pinned runtime and model verified. Positive device attribution requires a physical 400-series laptop |
| Apple Silicon | Core ML encoder with Metal enabled for decoding, Metal GPU, standalone CPU | Short workloads were measured on Apple M4. Physical Neural Engine residency and sustained capture qualification remain open |
| Ubuntu 24.04, Fedora 44 and compatible x86-64 Linux | CPU, Vulkan, CUDA and ROCm for transcription and assistant inference. OpenVINO and FastFlowLM for supported devices | CPU packaging and desktop startup qualified. Verified runtime downloads and software probes on WSL. Physical accelerator tests remain open |

On compatible Intel devices, setup downloads a private CPython interpreter and OpenVINO wheels from PyPI. Windows uses Python.org and Linux uses Astral's Python Standalone Builds. Sonafolio checks device support through the installed drivers, verifies the downloaded Whisper graphs and requests the chosen device during recognition. Selecting ROCm downloads Unsloth’s Whisper server and a matched GGML kernel package for the detected GPU. [Intel OpenVINO NPU support](https://docs.openvino.ai/nightly/openvino-workflow-generative/inference-with-genai/inference-with-genai-on-npu.html) · [AMD GPU support](https://rocm.docs.amd.com/projects/install-on-linux/en/latest/reference/system-requirements.html)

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
whisper.cpp confirms that the encoder bundle loaded. The normal packaged route
enables Metal for decoding. Encoder device placement depends on the Core ML
compute plan and the actual run. The separate Metal helper supports models
without a matching Core ML encoder.

## Ryzen AI NPU setup

Compatible AMD XDNA2 devices use FastFlowLM. Setup downloads the portable runtime and Whisper Turbo. A transcript receives an NPU label only when the runtime reports active NPU use by its own process. [FastFlowLM requirements](https://github.com/ROCm/FastFlowLM)

## Media imports and local assistant

Automatic device setup downloads FFmpeg and ffprobe when a media decoder is missing. Keep these binaries outside installers. Sonafolio uses builds from Martin Riedl
on Apple silicon, BtbN on Windows and FFmpeg-Builds on Linux. Linux can also use
the system's FFmpeg installation. Assistant settings download llama.cpp for Metal
on Apple silicon or CPU, Vulkan, CUDA or ROCm on Windows and x86-64 Linux.

## Google Calendar and Drive

1. Set **Settings → Pages → Source** to **GitHub Actions** and keep `sonafolio.acourtiol.com` as the Pages custom domain. The public-site workflow builds the Astro homepage and Zensical documentation into `website/dist`, then uploads one Pages artifact. Check the [homepage](https://sonafolio.acourtiol.com/), [privacy policy](https://sonafolio.acourtiol.com/privacy/), [terms](https://sonafolio.acourtiol.com/terms/), and [documentation](https://sonafolio.acourtiol.com/docs/) over HTTPS. Confirm that the project mailbox receives mail.
2. Use a separate production Cloud project and enable the Google Calendar API. In Google Auth Platform, set the audience to **External**, enter the site URLs and project support address, and use the Sonafolio name and square mark. Use the Search Console Domain property for `acourtiol.com`, verified by TXT record in Cloudflare DNS. Keep the TXT record in place. In Google Auth Platform, add `acourtiol.com` as the authorized domain and require published brand approval before launching Calendar. [Domain verification](https://support.google.com/cloud/answer/13804266)
3. Create one **Desktop app** client for production. Register only `https://www.googleapis.com/auth/calendar.events.owned.readonly`. Set the publishing status to **In production** and publish the verified branding before submitting the scope through **Verification Center**. [Google's sensitive scope verification guide](https://developers.google.com/identity/protocols/oauth2/production-readiness/sensitive-scope-verification)
4. Create a GitHub Actions environment named `google-oauth-release` permitting only `main` and protected version tags. Set its `SONAFOLIO_GOOGLE_CLIENT_ID` and `SONAFOLIO_GOOGLE_CLIENT_SECRET` secrets. Set the environment variable `SONAFOLIO_GOOGLE_EXPECTED_CLIENT_ID` to the approved production Desktop client ID. Keep the client JSON outside the repo. Use a Testing project and `python packaging/with-google-client.py /path/to/desktop-client.json cargo build --locked --release -p sonafolio-desktop` for local checks.
5. After approval, dispatch **Build and release Sonafolio** from `main` with `rehearse_release` enabled. The packaged `--verify-google-oauth` check validates local client configuration. Install the rehearsal artifacts on each supported OS and link a fresh Google account to check for normal consent, events and invitations, restart, refusal, revocation, and reconnect. Verify the Drive folder and ZIP round trips. Then set the environment variable `SONAFOLIO_GOOGLE_OAUTH_APPROVED` to `true` in `google-oauth-release` before tagging. Monitor Calendar API errors and reconnect with the same grant after day seven. [Google refresh-token behavior](https://developers.google.com/identity/protocols/oauth2#expiration)

Sonafolio uses Google Drive for desktop through a selected folder. On Linux, use a local backup ZIP and the Drive website. [Drive setup](https://sonafolio.acourtiol.com/#drive)

## Public release qualification

Build each package on a runner with the matching operating system and processor. The desktop workflow covers Windows and Linux on x64 and ARM64, plus macOS on Apple silicon. Branch builds upload preview artifacts. Dispatch **Build and release Sonafolio** on `main` with **rehearse_release** enabled. Rehearsals and tags run the same release checks and produce the Sigstore-verified `signed-installers` artifact. The certificate identifies the workflow ref. Verify a successful rehearsal before tagging. A matching version tag publishes the verified installer set. Windows and macOS use the `SonafolioDesktop` package ID. A change of installation identity requires running the full installer.

Starting with 1.2, the public installers are an Apple silicon DMG, a Windows MSIX bundle with x64 and ARM64 packages, and one AppImage per Linux architecture. The Windows builds also produce Velopack files for existing installations. CI runs MakeAppx on the two native payloads and unpacks the result to compare hashes. Linux builds target Ubuntu 24.04 or later. Each native AppImage runs the MCP handshake and Chrome host checks without a FUSE mount.

### Windows signing

Apply at [SignPath Foundation](https://signpath.org/apply). Configure a GitHub connector and a signing policy for the release workflow. The artifact configuration must sign the outer `Sonafolio-Windows.msixbundle` with Authenticode and a timestamp. Use the exact certificate subject as the repository variable `MSIX_PUBLISHER`. Set `SIGNPATH_ORGANIZATION_ID`, `SIGNPATH_PROJECT` and `SIGNPATH_POLICY` to the organization ID and project and policy slugs. Store the submitter token in the Actions secret `SIGNPATH_API_TOKEN`. Restrict signing to the trusted workflow, main rehearsals and protected release tags in SignPath.

Branch bundles are unsigned. Without a publisher, a rehearsal verifies the unsigned bundle inside the Sigstore checksum set. Release tags require SignPath and Windows SignTool verification. Before tagging, run a signed rehearsal, install it with App Installer on each architecture and check the existing recording library. A 1.1.2 client expects seven files, so the first upgrade to this layout requires a manual installation. On Linux, make the matching AppImage executable and launch it from a permanent path. Refresh Chrome and MCP registrations after moving it.

The signed `releases.installers.json` feed binds each MSIX bundle and AppImage to its exact filename, byte count and SHA-256 digest. The app downloads the matching package while idle. Windows opens App Installer after the user confirms. Linux verifies the current AppImage against its original signed feed before replacing it on request. The user then opens the updated file. Keep the release assets for earlier versions available.


On a clean install of each supported platform, record a synthetic meeting, review its transcript, restore a local backup, and test the update path. Confirm that an external MCP client cannot read an excluded collection. [Browser companion checks](../browser/chrome/tests/QUALIFICATION.md)

On Windows, run slide recognition with English and French images from the installed app. The Setup EXE uses Velopack, and Microsoft's documented desktop support for `Windows.Media.Ocr` requires package identity. Check Tesseract 5 if Automatic cannot use Windows OCR. Windows App SDK `TextRecognizer` is a candidate for compatible Copilot+ PCs. Qualify its package identity, model readiness and fallback on physical hardware before enabling it. [Windows OCR support](https://learn.microsoft.com/en-us/uwp/api/windows.media.ocr) · [Windows AI OCR](https://learn.microsoft.com/en-us/windows/ai/apis/text-recognition)

### Publish the desktop and Chrome releases

1. Prepare the version in the desktop Cargo manifest and lockfile. Keep the Chrome manifest version independent so the companion and desktop can receive updates separately.
2. After Google approves Calendar access, run a signed rehearsal from `main` and qualify the installers with the production OAuth client. Enable `SONAFOLIO_GOOGLE_OAUTH_APPROVED` in the protected release environment after those checks pass.
3. Tag the qualified commit `v1.0.0` for the first desktop release. Use the matching version tag for later releases. The workflow publishes the Windows bundle, macOS DMG and both AppImages with the signed checksums, then dispatches Pages. The Pages job waits for the complete installer set before refreshing the download links.
4. Configure the Chrome Web Store publishing identity and run the read-only access check from `main`. Use a matching `chrome-v1.0.0` tag for the first official companion update. Google reviews the submission before publishing it. Verify the Store listing and the native host connection from an installed desktop build. [Chrome Store release steps](../browser/chrome/STORE.md)

### Qualify local inference backends

Qualify new candidates on representative hardware with the same recordings. Rank them on workload quality, end-to-end latency and memory use with recording active. Use NPU, GPU and CPU preference for comparable results. Record the model and provider versions, confirm where inference executed, and exercise fallback on a machine without the accelerator. Keep inference and recording data on the device. CI package checks establish installability. Device measurements require the relevant hardware.

Sherpa qualifies live voice matching and diarization independently. Core ML on Apple silicon and CUDA on supported Linux NVIDIA hosts can be selected when the helper establishes output parity and acceptable latency. Nemotron is an experimental candidate.

### Publish a tagged release

1. Set the desktop package version in `crates/desktop/Cargo.toml`, review the changes and merge them to the intended release commit. Protect version tags in repository rules so only trusted maintainers can create them.
2. Publish the Apple Silicon runtime packs first if the repository has none. Run **macOS runtime packs** on `main` with **publish** enabled after qualifying its build. Push a matching `vMAJOR.MINOR.PATCH` tag on the desktop release commit on `main`. Pull requests, branch pushes and manual runs build installable artifacts. Tag pushes and release rehearsals run the signing job after all platforms succeed.
3. The signing job uses GitHub OIDC and Sigstore’s public service to sign the four SHA-256 checksums. It verifies the tag-specific certificate identity, issuer, signature and every installer. The tag-only publish job downloads the signed artifact, rechecks its signature and digests, uploads the files to a draft, verifies their digests on GitHub, then publishes. A failed draft upload can be retried. Published files keep their original bytes.
4. The publish workflow dispatches **Public site** on `main`. Verify the platform download links after deployment. If dispatch or deployment fails, run **Public site** on `main` manually before sharing the installation guide. Sigstore's public transparency log records the workflow identity, repository and tag and a checksum commitment, including for a private repository. Release assets themselves follow the repository's visibility. A release needs the existing GitHub repository and its Actions token. Sigstore issues a short-lived certificate for each run. [Install and verify a release](../docs/install.md) · [Keyless signing](https://docs.sigstore.dev/cosign/signing/overview/)

The workflow uses standard GitHub-hosted runners. GitHub provides them free for public repositories. [GitHub-hosted runners](https://docs.github.com/en/actions/reference/runners/github-hosted-runners)

The default DMG carries a locally verifiable ad-hoc signature on its app. The public Windows bundle requires a trusted publisher signature. Linux users can verify the signed release checksums. The release job signs the Windows x64, Windows ARM64 and macOS ARM64 Velopack feeds with the repository's Ed25519 key. Each signature binds the channel filename and exact feed bytes. The release checksum bundle covers the four installers, three full Velopack packages, four feeds and four signatures. For a key rotation, ship a transition release before changing the pinned public key.

Dependabot checks Cargo and GitHub Actions weekly. The **Runtime publisher versions** workflow compares native build pins with publisher indexes every Monday and writes the results to the run summary. Desktop releases check the signed catalog according to the user's runtime update settings. Build-time pins stay reproducible until an updated archive and its compatibility have been verified.

## Publishing the runtime catalog

Desktop releases use vX.Y.Z in this repository. Chrome tags use chrome-vX.Y.Z and the Web Store handles distribution. [Sonafolio runtimes](https://github.com/acourtiol/sonafolio-runtimes) publishes stable helper releases and makes only the signed catalog Latest. Its workflows build reviewed source commits pinned in the workflow files. Version 1.0 clients need a one-time installer upgrade for this channel.

Use a dedicated Ed25519 signing key in the runtime repository. Keep the private PEM in the GitHub Actions secret `SONAFOLIO_RUNTIME_SIGNING_KEY` and the matching raw public key as 64 hex characters in the repository variable `SONAFOLIO_RUNTIME_PUBLIC_KEY`. Copy only its public value to the app repository variable `SONAFOLIO_STABLE_RUNTIME_PUBLIC_KEY`. The app pins that public key at compile time. The app repository's original key pair remains dedicated to desktop updates. Local builds without it use the existing upstream providers. Production release verification requires a valid signed catalog.

1. Publish the macOS speech and speaker packs from the default branch. Each workflow tests the helper or executable before publishing the platform archives.
2. Run **Runtime catalog**. It also runs daily and after successful pack workflows. Each platform uses the desktop resolver. The publish job preserves older signed entries during upstream outages and rejects incomplete baseline coverage. It mirrors eligible ggml-org CPU, Metal and Vulkan archives and keeps the original URLs for provenance. Other upstream archives are pinned by size and SHA-256. Model downloads continue to use the model catalog.
3. Check the signed catalog with `python3 packaging/release/runtime_catalog.py verify` on a runner with OpenSSL 3, GitHub CLI access and the public key. Run a desktop release rehearsal before tagging. For a local metadata check use `cargo run --locked -p sonafolio-app-updates --example resolve-catalog -- macos-arm64`.
4. Run `cargo test --locked -p sonafolio-desktop online_speaker_upgrade -- --ignored` to test the published speaker pack in temporary storage. The test probes both voice and diarization. Verify physical devices and drivers separately before claiming an accelerator is qualified.

The copied command launches the built-in stdio server with `--mcp`. Update client configurations that reference an old packaged server path.
