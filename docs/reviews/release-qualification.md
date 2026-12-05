# Desktop release checks

Install the signed package on each supported platform. Use a synthetic meeting to test recording, transcription, speaker correction, local preparation, export, backup, and restore. Check keyboard navigation and a screen reader through recording, review, and consent.

- On Windows, confirm the expected GPU backend on compatible NVIDIA, AMD, and Intel hardware. Use the transcript’s backend diagnostic to distinguish actual acceleration from CPU fallback.
- On macOS, check first launch and permission prompts on Apple silicon. Quit through the menu, Dock, and tray during recording and while editing. Verify that pending work is saved or recoverable.
- On Linux, install both native packages and check the available playback monitor, Chrome capture, and Calendar with an unlocked credential vault.

## Verified runtime setup

- Windows 11 on a Radeon RX 9070 XT passed file and stream transcription with publisher CPU, Vulkan, and ROCm packages. Backend diagnostics confirmed each route. Sherpa passed its native model probe, FFmpeg decoded the sample, and OpenVINO transcribed on CPU while reporting no eligible Intel accelerator. The packaged desktop detected the Radeon architecture and rejected CUDA. FastFlowLM's hardware probe rejected the host without an XDNA2 NPU.
- The Windows preview ZIP and Velopack payload contained the first-party helpers and no optional runtimes or models. The extracted preview opened a fresh desktop profile with an empty runtime cache.
- The DEB and RPM passed clean installation and desktop launch on Ubuntu 24.04 and Fedora 44. The DEB also passed an isolated launch on Ubuntu 26.04 WSL, where downloaded Whisper CPU and Sherpa components passed inference checks. Failed replacement checks on Windows and Linux preserved the active runtime. Cached CPU inference passed in an Ubuntu container disconnected from the network.

Physical NVIDIA CUDA, Intel GPU and NPU, Ryzen XDNA2, and Apple Silicon runtime qualification remain open. On macOS, rehearse the [runtime pack workflow](https://github.com/acourtiol/sonafolio/actions/workflows/macos-runtime-packs.yml), then validate first-run downloads and inference for Metal, CPU, Core ML, and Sherpa.

Use a fresh Google account to check the release client after Google approves the brand and scope. Check denial, disconnect, revocation, and reconnect. Round-trip a synthetic notebook through a synced folder on Windows or macOS, and transfer a backup ZIP through the Drive website on Linux.

[Installer and OAuth checks](https://github.com/acourtiol/sonafolio/blob/main/packaging/README.md#public-release-qualification)
