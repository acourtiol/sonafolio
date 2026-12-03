# AMD XDNA2 Whisper runtime (experimental)

Sonafolio can use AMD FastFlowLM's Whisper NPU model on supported XDNA2 systems. This is an experimental path; the existing CPU/GPU Whisper routes remain available as fallback.

## Requirements and downloads

- Windows 11 x64 with a present AMD `ComputeAccelerator` device and a FastFlowLM-ready XDNA2 (`aie2p`) stack. Eligibility is based on the device and runtime probes, not a processor product-name pattern.
- AMD NPU driver 32.0.203.311 or newer, as required by FastFlowLM.
- About 695 MB for the portable runtime and Whisper model on first setup. Inference is offline after setup.

Sonafolio downloads the portable FastFlowLM 1.0.14 Windows ZIP from the [official release](https://github.com/ROCm/FastFlowLM/releases/tag/v1.0.14) and verifies its SHA-256 before extraction. It separately downloads the `Whisper-V3-Turbo-NPU2` model from the immutable Hugging Face revision `611f2e150c4d61fc52780c17cd2f1d2c1675fd74`, checking every file against pinned size and SHA-256 values. The model README is retained with the installed model.

The runtime and model are stored in Sonafolio's per-user runtime folder. Setup does not install FastFlowLM's MSI or a global service. The original runtime's `LICENSE_BINARY.txt`, `LICENSE_RUNTIME.txt`, and `THIRD_PARTY_NOTICES.txt` are kept next to its binaries.

## Process isolation and reporting

For transcription, Sonafolio starts its own `flm.exe serve -a whisper-v3:turbo` child on a selected loopback port and stops that child when the transcription worker exits. The HTTP client connects directly to `127.0.0.1`; it does not use proxies or the default FastFlowLM port. Before sending request bytes, Sonafolio checks the exact established TCP connection tuple against Windows' process-owned TCP table and requires the spawned child's PID to own the accepting endpoint. A different listener is rejected without sending audio.

Sonafolio reports the backend as `npu` only when FastFlowLM reports positive *own-process NPU utilization* while its accelerator is busy during the request. Missing or ambiguous telemetry is reported as an accelerator failure and uses an available GPU/CPU fallback.

## Support boundary

Setup discovers present Windows ComputeAccelerator devices and recommends the FastFlowLM pack only for AMD devices. Before the large model download, `flm validate --json` must report an AMD device, a working NPU driver, `ready: true`, Windows, and the XDNA2 platform (`aie2p`). The staged package then runs a local synthetic audio health request through Whisper before activation. This lets compatible future processors qualify without adding model numbers while avoiding downloads on PCs with no AMD NPU. Driver/runtime changes are rechecked on engine refresh; a negative or ambiguous result falls back to GPU/CPU.

The development PC has an RX 9070 XT and Ryzen 7 9800X3D but no AMD ComputeAccelerator device. Its native FastFlowLM validation returns `amd_device_found: false` and `ready: false`, so the negative path is confirmed. A successful transcription on physical XDNA2 silicon remains a pilot validation gate.

Primary references: [FastFlowLM hardware and driver support](https://github.com/ROCm/FastFlowLM), [FastFlowLM server/loopback and device telemetry documentation](https://github.com/ROCm/FastFlowLM/blob/main/docs/docs/instructions/server/index.md), [FastFlowLM CLI/model download documentation](https://github.com/ROCm/FastFlowLM/blob/main/docs/docs/instructions/cli.md).
