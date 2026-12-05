# AMD XDNA2 transcription

Sonafolio can run AMD FastFlowLM's Whisper model on supported XDNA2 NPUs. CPU and GPU transcription are available as fallbacks. The upstream developer kit contains the NPU backend sources and build instructions. [FastFlowLM developer kit](https://github.com/ROCm/FastFlowLM/blob/main/flm-dev-kit/README.md)

For the engines Sonafolio can set up on other hardware, see [Local transcription engines](../local-engines.md#transcription).

## Requirements and downloads

- Windows 11 x64 with an AMD `ComputeAccelerator` device and a FastFlowLM-ready XDNA2 (`aie2p`) stack. Eligibility comes from device and runtime probes.
- AMD NPU driver 32.0.203.311 or newer, as required by FastFlowLM.
- About 695 MB for the portable runtime and Whisper model on first setup. Inference is offline after setup.

Initial setup downloads the portable FastFlowLM 1.0.14 Windows ZIP and verifies its SHA-256 before extraction. It separately downloads `Whisper-V3-Turbo-NPU2` from Hugging Face revision `611f2e150c4d61fc52780c17cd2f1d2c1675fd74`, checking each file against the pinned size and SHA-256. Sonafolio keeps the model README with the installed files. Runtime updates check FastFlowLM's releases for a compatible build. [FastFlowLM releases](https://github.com/ROCm/FastFlowLM/releases)

The runtime and model are stored in Sonafolio's per-user runtime folder. Setup does not install FastFlowLM's MSI or a global service. The original runtime's `LICENSE_BINARY.txt`, `LICENSE_RUNTIME.txt`, and `THIRD_PARTY_NOTICES.txt` are kept next to its binaries.

## Process isolation and reporting

For transcription, Sonafolio starts its own `flm.exe serve -a whisper-v3:turbo` child on a selected loopback port and stops that child when the transcription worker exits. The HTTP client connects directly to `127.0.0.1`; it does not use proxies or the default FastFlowLM port. Before sending request bytes, Sonafolio checks the exact established TCP connection tuple against Windows' process-owned TCP table and requires the spawned child's PID to own the accepting endpoint. A different listener is rejected without sending audio.

Sonafolio reports the backend as `npu` only when FastFlowLM reports positive *own-process NPU utilization* while its accelerator is busy during the request. Missing or ambiguous telemetry is reported as an accelerator failure and uses an available GPU/CPU fallback.

## Device checks

Setup discovers Windows ComputeAccelerator devices and recommends FastFlowLM on AMD devices. Before downloading the model, `flm validate --json` must report an AMD device, a working NPU driver, `ready: true`, Windows and the XDNA2 platform (`aie2p`). The staged package then runs a synthetic audio health request through Whisper before activation. Compatible future processors can qualify through the same probes. On engine refresh, Sonafolio checks for driver or runtime changes and falls back to CPU or GPU if results are negative or ambiguous.

Without an AMD ComputeAccelerator device, FastFlowLM reports `amd_device_found: false` and `ready: false`. End-to-end transcription with confirmed NPU use still needs verification on supported Windows XDNA2 hardware.

Primary references: [FastFlowLM hardware and driver support](https://github.com/ROCm/FastFlowLM), [FastFlowLM server/loopback and device telemetry documentation](https://github.com/ROCm/FastFlowLM/blob/main/docs/docs/instructions/server/index.md), [FastFlowLM CLI/model download documentation](https://github.com/ROCm/FastFlowLM/blob/main/docs/docs/instructions/cli.md).
