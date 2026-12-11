# Automatic runtime routing

Automatic speech, assistant and search routing prefers a qualified NPU, then a GPU, then the CPU. An accelerator can take longer and still leave CPU time for the browser, audio and webcam. The runtime, model, language and memory budget determine whether a route can run. Explicit engine and model choices stay in effect.

| Workload | Qualification |
| --- | --- |
| Live transcription | The measured live window must meet a real-time factor of 0.35 or less. |
| Final transcription | Check the measured runtime and memory fit. Use the model preference to compare routes on the same device tier. |
| Assistant generation | Check model fit and measured memory. Live companion requests have a 22-second attempt budget. Startup failures advance through eligible accelerators before trying CPU, within the job deadline. |
| Search embeddings | Check the runtime and memory fit. Verify vector compatibility before reusing a CPU-built index. |
| Speaker matching and diarization | Qualify provider execution and CPU parity separately for each workload. The voice probe allows 300 ms for three windows. Diarization allows up to twice the CPU probe time. |
| Slide OCR | Use a compatible native engine for the selected languages or use Tesseract. |

An uncalibrated installation uses the compatible trial order. A measurement can rank routes within a device tier. In Detect language mode, the bundled English and French pilot checks that both speech cues survive. Automatic selection and fallback skip routes with a matching failed cue check, a memory shortfall or a measured live rate over budget. Qualify held-out audio before using that result to recommend a model for other meetings or languages. A Core ML label identifies the framework. Record separate device evidence before attributing a run to the Neural Engine or GPU.

The recording setup warns about insufficient memory or tested settings that cannot keep up with live captions. You can choose a smaller model or record audio and transcribe it later.

## Compare routes

Measure with the same model revision, audio and language for each route. Include process startup when the workload pays that cost. For live speech, use a fixture that switches languages. For diarization, check missed and overlapping speech. For embeddings, check vector compatibility with saved voices or the active index.

Test sustained capture with both audio tracks, the webcam and a browser call active. Compare frame drops, audio gaps, foreground input latency, time to first caption and resource use. Requalify after changing the runtime, model, driver or operating system. [Benchmark commands](local-runtime-benchmarks.md)

## Hardware outside the test fleet

Use the publisher's supported model format, operating system, driver and firmware to establish compatibility. Use reports with the same device, runtime and workload to choose trial order and test cases. Record the observed device and run the local workload checks before treating an accelerator as qualified.

| Platform | Evidence to check before enabling a route |
| --- | --- |
| Apple Silicon | Check Core ML and Metal separately, including the Whisper encoder and decoder. Verify Neural Engine activity separately. Sherpa Core ML can report operator placement through its compute-plan configuration. [Whisper.cpp Apple backends](https://github.com/ggml-org/whisper.cpp/blob/master/README.md#core-ml-support) · [Sherpa Core ML provider](https://k2-fsa.github.io/sherpa/onnx/faqs/coreml-provider-config.html) |
| Intel Core Ultra | Match the OpenVINO runtime and driver to the exact device and workload. For assistant and search candidates, upstream llama.cpp validates several Q4 generation models and Q8 embeddings on Panther Lake. Check inference, cold compilation time, context limits and vector compatibility on each supported device before adding a managed route. [Upstream validation matrix](https://github.com/ggml-org/llama.cpp/blob/master/docs/backend/OPENVINO.md#validated-models) · [Windows NPU driver report](https://github.com/ggml-org/llama.cpp/issues/31238) · [Lunar Lake Whisper report](https://github.com/openvinotoolkit/openvino.genai/issues/4222) |
| AMD Ryzen AI | Match the FastFlowLM model, XDNA generation, driver and firmware. Check simultaneous NPU inference and GPU activity before qualifying a route for live capture. [FastFlowLM requirements](https://github.com/ROCm/FastFlowLM) · [Strix Halo contention report](https://github.com/ROCm/FastFlowLM/issues/670) |
| NVIDIA CUDA | Confirm the loaded CUDA runtime and actual GPU offload. Recheck under the memory pressure of a live browser call. [CUDA runtime and VRAM report](https://github.com/ggml-org/llama.cpp/issues/26024) |
| Snapdragon on Windows ARM64 | Hexagon generation is a candidate for a future ARM64 build. Verify the signed HTP operations library, the driver, and actual offload for the selected quantization and context length. [llama.cpp Snapdragon documentation](https://github.com/ggml-org/llama.cpp/blob/master/docs/backend/snapdragon/windows.md) · [Windows Hexagon session report](https://github.com/ggml-org/llama.cpp/issues/28288) |
| WSLg | Check device execution inside the guest. Match the ROCm package, guest distribution and Windows driver against AMD's WSL requirements. Host GPU detection can still leave the guest with CPU inference. [AMD Radeon WSL setup](https://rocmdocs.amd.com/projects/radeon-ryzen/en/latest/docs/install/installrad/wsl/howto_wsl.html) · [Radeon RX 9070 XT WSL report](https://github.com/microsoft/WSL/issues/42301) · [WSL CUDA field benchmark](https://github.com/ggml-org/llama.cpp/discussions/15013) |

## Report a routing problem

Include the Sonafolio version, operating system, processor, accelerator, available memory, model and runtime. Record the expected and reported backends and whether fallback ran. Share redacted diagnostics and public or synthetic test media. [Open a Sonafolio issue](https://github.com/acourtiol/sonafolio/issues/new)
