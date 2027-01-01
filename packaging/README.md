# Runtime packaging and releases

Use these commands to build native helpers and qualify a desktop release. For the packaged app, follow [Install Sonafolio](../docs/install.md).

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

Sonafolio stages a downloaded runtime after checking the publisher's digest. Before activating a new CUDA, ROCm or Vulkan speech runtime on Windows or Linux, it checks that the staged build transcribes a sample on the requested device. Failed checks leave the current engine active. [Publisher version audit](../.github/workflows/dependency-audit.yml)

The speaker workflow checks Sherpa-ONNX releases against the C declarations used by Sonafolio. It builds and tests a matching helper per platform, then publishes the helper and libraries in a `runtime-speakers-v1-*` release. Sonafolio downloads the pinned speaker models separately so saved voices keep the same embedding format. [Speaker runtime workflow](https://github.com/acourtiol/sonafolio-runtimes/actions/workflows/speaker-runtime-packs.yml)

The macOS workflow publishes compatible publisher runtimes through `runtime-macos-v1-*` releases. GitHub Actions signs the checksums. Sonafolio verifies the release digests and the local Mach-O signatures. Ad hoc app builds use ad hoc packs. A Developer ID app requires packs signed by the same team. [macOS runtime workflow](https://github.com/acourtiol/sonafolio-runtimes/actions/workflows/macos-runtime-packs.yml)

For device and model qualification, see [Automatic runtime routing](../docs/runtime-routing-decisions.md). For desktop update settings, see [Local engines and models](../docs/local-engines.md#runtime-and-model-updates).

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
4. Restrict the `production` environment to version tags. Only the publish job records a deployment. For builds, create a separate `google-oauth-release` environment permitting only `main` and protected version tags. Set its `SONAFOLIO_GOOGLE_CLIENT_ID` and `SONAFOLIO_GOOGLE_CLIENT_SECRET` secrets. Set the environment variable `SONAFOLIO_GOOGLE_EXPECTED_CLIENT_ID` to the approved production Desktop client ID. Keep the client JSON outside the repo. Use a Testing project and `python packaging/with-google-client.py /path/to/desktop-client.json cargo build --locked --release -p sonafolio-desktop` for local checks.
5. After approval, dispatch **Build and release Sonafolio** from `main` with `rehearse_release` enabled. The packaged `--verify-google-oauth` check validates local client configuration. Install the rehearsal artifacts on each supported OS and link a fresh Google account to check for normal consent, events and invitations, restart, refusal, revocation, and reconnect. Verify the Drive folder and ZIP round trips. Then set the environment variable `SONAFOLIO_GOOGLE_OAUTH_APPROVED` to `true` in `google-oauth-release` before tagging. Monitor Calendar API errors and reconnect with the same grant after day seven. [Google refresh-token behavior](https://developers.google.com/identity/protocols/oauth2#expiration)

## Public release qualification

Build and test on matching operating systems and processors. Qualify the Apple silicon DMG, both Windows Setup executables and both Linux AppImages. Linux targets Ubuntu 24.04 or compatible systems. AppImages exercise MCP and Chrome native messaging without a FUSE mount. Windows and macOS use the `SonafolioDesktop` package ID. Changing the installation identity requires a full install.

1. Dispatch **Build and release Sonafolio** from `main` with `rehearse_release` enabled. The rehearsal runs the release gates and creates a Sigstore-verified `signed-installers` artifact.
2. Install the rehearsal artifacts with fresh profiles. Record a synthetic meeting, review its transcript and minutes, restore a backup and test the update path. Check that an external MCP client cannot read an excluded collection. Use the [Chrome qualification checklist](../browser/chrome/tests/QUALIFICATION.md) for tab capture.
3. On Windows, test slide recognition in both English and French from an installed app. If Automatic cannot use Windows OCR, check Tesseract 5. Windows App SDK `TextRecognizer` uses a different path. Check package identity, model readiness and fallback on the target device before enabling it. [Windows OCR support](https://learn.microsoft.com/en-us/uwp/api/windows.media.ocr) · [Windows AI OCR](https://learn.microsoft.com/en-us/windows/ai/apis/text-recognition)
4. Use the [runtime qualification commands](qualification/README.md) for changes to speech or speakers. Keep meeting content on the test device. CI verifies the packaged build. Accelerator routing requires measurement on target hardware.

### Publish a tagged desktop release

1. Set the version in `crates/desktop/Cargo.toml` and update `Cargo.lock`. Confirm that the release checks ran against the intended commit. Protect version tags with repository rules.
2. Confirm that the required runtime packs are available. If this is the first Apple silicon runtime release, publish the packs from the runtime repository before tagging. With approved Calendar access and rehearsal results, set `SONAFOLIO_GOOGLE_OAUTH_APPROVED` in the protected release environment. Push a matching `vMAJOR.MINOR.PATCH` tag on the qualified desktop commit.
3. The workflow signs `SHA256SUMS` with GitHub OIDC and Sigstore. The publish job verifies the signature and local digests, uploads to a GitHub draft, then verifies the uploaded digests before publishing. Retry failed draft uploads. Keep the published bytes and earlier installer feeds available for update verification.
4. Verify the download links after Pages deploys. The site waits for the full installer set. If automatic deployment fails, dispatch **Public site** on `main`. [Installer verification](../docs/install.md#verify-a-download)

The DMG contains an ad hoc-signed app. The Windows Setup files are unsigned. The signed release checksums cover five installers, three full Velopack packages, four feeds and four feed signatures. The Ed25519 signatures bind the feed filename and bytes. Linux verifies the current AppImage against its original signed installer feed before replacing it. Windows and macOS use their matching Velopack feed. Ship a transition release before changing the pinned public key.

Sigstore records the signing workflow identity, repository and tag and a checksum commitment in a public log, even for private repositories. GitHub limits access to the release assets according to repository visibility. [Sigstore signing](https://docs.sigstore.dev/cosign/signing/overview/)

### Publish the Chrome companion

Use a `chrome-vX.Y.Z` tag that matches the extension manifest. Configure the Chrome Web Store publishing identity and run the read-only access check from `main` before tagging. Verify the listing and the native messaging connection from a desktop install after Google approves the submission. [Chrome Store release steps](../browser/chrome/STORE.md)

## Publishing the runtime catalog

The runtime repository publishes helper archives and marks only the signed catalog as Latest. Its workflows build source commits pinned in the workflow files. Version 1.0 clients need a one-time installer upgrade to use this channel. [Sonafolio runtimes](https://github.com/acourtiol/sonafolio-runtimes)

Use a dedicated Ed25519 signing key in the runtime repository. Keep the private PEM in the GitHub Actions secret `SONAFOLIO_RUNTIME_SIGNING_KEY` and the matching raw public key as 64 hex characters in the repository variable `SONAFOLIO_RUNTIME_PUBLIC_KEY`. Copy only its public value to the app repository variable `SONAFOLIO_STABLE_RUNTIME_PUBLIC_KEY`. The app pins that public key at compile time. The app repository's original key pair remains dedicated to desktop updates. Local builds without it use the existing upstream providers. Production release verification requires a valid signed catalog.

1. Publish the macOS speech and speaker packs from the default branch. Each workflow tests the helper or executable before publishing the platform archives.
2. Run **Runtime catalog**. It also runs daily and after successful pack workflows. Each platform uses the desktop resolver. The publish job preserves older signed entries during upstream outages and rejects incomplete baseline coverage. It mirrors eligible ggml-org CPU, Metal and Vulkan archives and keeps the original URLs for provenance. Other upstream archives are pinned by size and SHA-256. Model downloads continue to use the model catalog.
3. Check the signed catalog with `python3 packaging/release/runtime_catalog.py verify` on a runner with OpenSSL 3, GitHub CLI access and the public key. Run a desktop release rehearsal before tagging. For a local metadata check use `cargo run --locked -p sonafolio-app-updates --example resolve-catalog -- macos-arm64`.
4. Run `cargo test --locked -p sonafolio-desktop online_speaker_upgrade -- --ignored` to test the published speaker pack in temporary storage. The test probes both voice and diarization. Verify physical devices and drivers separately before claiming an accelerator is qualified.

New catalog clients require four assets in each catalog release: `runtime-catalog-v1.json`, its `.sig`, `runtime-catalog-v1.expiry.json`, and its `.sig`. The expiry sidecar is Ed25519-signed under its own filename domain and binds the catalog SHA-256 and release revision. It includes issue and expiry times with a maximum 30-day lifetime. Missing, invalid, expired, digest-mismatched, or revision-mismatched metadata rejects catalog use. The original v1 JSON and signature bytes remain unchanged, so older desktop clients can continue reading a release that also contains the sidecar. Catalog expiry gates new runtime lookups only. It does not uninstall or disable runtimes already installed on a user's machine.

Deploy the runtime publisher before distributing a desktop build that requires expiry. Run **Runtime catalog** with publication enabled and verify all four assets with that build. Scheduled runs and runs triggered by successful pack builds publish when records change or the current sidecar expires within seven days.
