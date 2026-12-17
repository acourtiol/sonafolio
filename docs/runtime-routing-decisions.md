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

## Historical measurements and predictions

The following observations describe earlier builds. Use the qualification rules above for current builds.

## Windows and WSL decisions

| Workload | Windows RX 9070 XT | Ubuntu WSL on this host |
| --- | --- | --- |
| Live transcription | Start the next Turbo Q5 trial with Vulkan. On the pilot the live window took 1.63 s on Vulkan, 1.67 s on ROCm and 17.71 s on CPU. All three auto-language runs dropped the French sentence, so this export is unqualified for automatic bilingual switching. Retest the standard multilingual weights before promoting a default. | Use Whisper Base Q8 on CPU as the measured baseline. The JFK fixture took 0.66 s and matched its reference. Vulkan and matching gfx1201 ROCm both failed to activate their devices in this guest. Keep Parakeet TDT v3 INT8 as a CPU option. |
| Final transcription | Keep Turbo Q5 as the fast baseline. Offer full Whisper large-v3 as a quality option. On the 30 s AMI excerpt, large-v3 on Vulkan scored 35.0% WER in 5.59 s, versus 43.3% in 3.72 s on ROCm. Expand the offline Nemotron Labs Unified Q8 trial on Vulkan. It scored 11.4% on the three French FLEURS clips, versus 17.1% for Turbo. | Keep Whisper and Parakeet CPU routes available. Parakeet's warm live processing was fast, but its final AMI transcript missed late speech. Keep its model files on the guest filesystem for the measured startup improvement. |
| Live speaker matching | Keep Sherpa CAM++ as the available route for provisional speaker labels. The CPU helper took 16.9 ms to embed a three-second window. Measure attribution accuracy independently of embedding speed. | Keep Sherpa CAM++ on CPU. |
| Final diarization | Keep Sherpa pyannote + CAM++ as the quality baseline. Offer Nemotron 3 Diarization on Vulkan as a separate fast candidate when integrated and qualified for that option. It took 0.51 s versus Sherpa's 10.48 s, with 25.7% versus 18.5% error on the annotated AMI excerpt. The GPU route missed more speech. | Keep Sherpa pyannote + CAM++ on CPU. It took 10.27 s on the same excerpt with 18.5% error. |
| Assistant generation | Compare llama.cpp ROCm and Vulkan on full requests for the tested Gemma 4 12B Q4 model. Summary generation after load took 1.02 s on ROCm, 2.81 s on Vulkan and 6.96 s on CPU. Fresh setup offers Vulkan first on this Radeon. The assistant starts a model server per request, so the generation phase alone cannot select the user-visible winner. | Start with CPU after checking model fit and confirming inference on this guest. The Windows assistant timings apply to the Windows host. |
| Search embeddings | Keep Qwen3 0.6B Q8 and reuse its loaded session. ROCm and Vulkan were effectively tied at 60 and 62 ms after load, versus 113 ms on CPU. Use an eligible installed GPU without downloading a second backend solely for that difference. | Use a compatible CPU embedding route and verify its vectors before reusing an existing index. |
| Slide OCR | Keep Windows OCR for the tested bilingual slide. It recognized both expected phrases. Record it as an OS engine with device attribution open. | Use Tesseract for the measured CPU route. It recognized both phrases on the same slide. |

Keep the tested parakeet.cpp v0.6.1 Nemotron ASR builds out of the default live route. Nemotron 3.5 produced no streaming text on the three explicitly French clips. Nemotron Labs Unified returned an integer-divide-by-zero error in the streaming API. Its offline result still earns a separate trial.

## Apple M4 MacBook Air with 16 GB

| Workload | Recommendation and evidence |
| --- | --- |
| Live transcription | Start uncalibrated Apple silicon setups with Metal. Qualify Core ML for each encoder and machine. Base completed the sustained bilingual capture through Core ML. The Turbo encoder retained both languages in the first tests and later crashed during model load. The separately published TheWhisper Turbo Q5 omitted French on Metal here and on the Radeon. Keep CPU as fallback. |
| Final transcription | Standard Turbo Q5 through Metal retained the CPU baseline's 15.7% word error and passed the repeated AMI run. Core ML was faster in the first run. On the follow-up, all four Core ML Turbo attempts failed during encoder startup. Keep that route available for model-specific qualification. |
| Live speaker matching | Use the Sherpa Core ML provider after its voice probe passes. It was faster on the three measured voice windows, with near-identical vectors. Fall back to the same CAM++ weights on CPU. Keep separate held-out accuracy checks for automatic names. |
| Final diarization | Prefer qualified Sherpa Core ML for CPU headroom. It produced the same spans as CPU, met the short fixture's latency budget, and won the longer AMI comparison. Nemotron Metal in model-latency mode was faster on AMI and missed more speech, so treat it as a separate fast candidate. |
| Offline experimental ASR | Continue the Nemotron Labs Unified Q8 Metal trial. It scored 4.4% word error on the three Mac French clips. The streaming C API returned empty output on the tested English clip and one French clip and aborted on the other two French clips. Nemotron 3.5 emitted text for each Mac French clip. Its Windows result still requires a backend-specific qualification. |
| Assistant generation | Start with Metal llama.cpp for the tested Gemma 4 12B Q4 when the model fits. On Apple silicon with 16 GB of RAM or less, Automatic limits live meeting companion requests to installed Qwen3 4B and Gemma 4 E4B models to reserve headroom for capture. The first measured Metal question load took 14.99 s, so validate full requests at cold startup as well. |
| Search embeddings | Use the installed Qwen3 0.6B Q8 session with the existing vector compatibility check. Loaded CPU and Metal query medians both reached 55 ms. Reuse the loaded session for repeat queries. |
| Slide OCR | Start with Apple Vision. Tesseract matched the expected English and French phrases and remains available if Vision times out. |

The benchmark helper loaded the Core ML encoder and initialized Metal for GPU work, including decoding. Apple's compute plans preferred the Neural Engine for the non-constant operations of both tested encoders. Physical residency remains unverified. Keep an eligible Metal route and a CPU fallback.

## Predicted routes for other hardware

Read each row from left to right after checking the runtime's device and model requirements. The order is a recommendation for pilot validation. Recheck the device and memory budget on each host, especially in a VM or on a machine with multiple GPUs.

| Hardware | NPU candidate | GPU candidate | CPU fallback |
| --- | --- | --- | --- |
| Other Apple Silicon models and memory tiers | Core ML Whisper encoder and Sherpa Core ML require separate device and workload evidence. Evaluate the upstream ANEForge encoder on its required per-machine bundle. Apple SpeechTranscriber and the on-device SystemLanguageModel are candidates for compatible OS versions and locales. | Metal and MLX for speech. Metal llama.cpp for models that fit with concurrent capture. | Smaller Whisper, Sherpa and llama.cpp models. Apple Vision remains an OS OCR route with device attribution open. |
| Intel Core Ultra and Arc | OpenVINO NPU for the compatible speech graphs. Evaluate generation and embedding exports separately. | OpenVINO GPU or Vulkan for speech. Compare shipped Vulkan llama.cpp with upstream SYCL and OpenVINO on the exact Arc GPU. | Whisper, Sherpa, llama.cpp and Tesseract. |
| Supported Ryzen AI 300, 400 and Max with XDNA2 | FastFlowLM Whisper Turbo on verified XDNA2. Compare the upstream Whisper.cpp VitisAI encoder where its XRT and FlexML runtimes and matching encoder cache are available. Evaluate generation and embedding models separately. | ROCm and Vulkan for speech, generation and embeddings. Evaluate Vulkan Nemotron for the fast diarization option. | Whisper, Sherpa, llama.cpp and Tesseract. |
| NVIDIA desktop GPU | Use a separate compatible NPU if the system has one and the workload qualifies. | CUDA Whisper and llama.cpp. Qualify the Sherpa CUDA package on Linux and evaluate GPU routes separately for Windows speaker inference and OCR. | Whisper, Sherpa, llama.cpp and Tesseract. |
| Discrete AMD Radeon on native x64 Windows or Linux | Use a separate compatible NPU where available. | Start with Vulkan Whisper. Compare compatible ROCm for final transcription and generation when the exact driver and runtime package fit. Qualify search embeddings against CPU vectors before reusing an index. | Whisper or Parakeet, Sherpa, llama.cpp and the available local OCR engine. |
| Other integrated graphics or CPU-only desktop | Check for a supported NPU and matching model. | Try Vulkan where the installed driver exposes a compatible device with enough memory. On Apple silicon use Metal with a model that fits unified memory. | Use the smaller multilingual Whisper and assistant models when memory is limited. Keep CPU speaker matching and diarization, CPU embeddings, and native OS OCR or Tesseract available. |
| Snapdragon X and Windows on Arm | QNN HTP with compatible ONNX graphs is a vendor-supported qualification candidate. Sonafolio currently publishes Windows x64 builds. | Evaluate native Arm64 Adreno helpers after establishing a native app and helper release path. | Compare native Arm64 CPU inference when that release path exists. |
| Linux in a VM or WSL | Qualify the NPU from inside the guest if its driver exposes it. | Qualify CUDA for the supported NVIDIA WSL stack and ROCm for the compatible AMD GPU, driver, runtime and guest combination separately. | Start with CPU and keep model files on the guest filesystem when the mount materially increases load time. |

Speaker NPU routes, Windows Sherpa GPU support and assistant and search NPU integrations are future work. Windows App SDK NPU text recognition on compatible Copilot+ PCs is a separate candidate from the current Windows OCR path. Qualify the SDK, OS build, locale coverage and packaging before enabling it. Keep independently downloadable CPU baselines on each supported platform. [Windows ML providers](https://learn.microsoft.com/en-us/windows/ai/new-windows-ml/supported-execution-providers) · [Windows NPU OCR](https://learn.microsoft.com/windows/ai/apis/text-recognition) · [Qualcomm QNN](https://onnxruntime.ai/docs/execution-providers/QNN-ExecutionProvider.html) · [OpenVINO GenAI NPU](https://docs.openvino.ai/2026/openvino-workflow-generative/inference-with-genai/inference-with-genai-on-npu.html) · [AMD XDNA2 runtimes](https://ryzenai.docs.amd.com/en/latest/llm/overview.html) · [NVIDIA CUDA on WSL](https://docs.nvidia.com/cuda/wsl-user-guide/) · [AMD ROCm on WSL](https://rocm.docs.amd.com/projects/radeon-ryzen/en/latest/docs/install/installrad/wsl/howto_wsl.html)

Whisper.cpp documents separate ANEForge and VitisAI encoder integrations. Their encoder bundles and runtime requirements differ from Sonafolio's currently managed Core ML and FastFlowLM packages. Test installation, locale coverage, decoder behavior and full request latency before promoting either candidate. [Whisper.cpp ANEForge](https://github.com/ggml-org/whisper.cpp/blob/v1.9.6/README.md#aneforge-support) · [Whisper.cpp VitisAI](https://github.com/ggml-org/whisper.cpp/blob/v1.9.6/README.md#amd-ryzen-ai-npu-support)

For pilot qualification, report cold load and warm p95 latency separately. Run both capture tracks, the webcam, live captions and live speaker matching with the usual browser tabs open. Request an assistant answer or slide OCR during recording, then run diarization on a saved notebook while a call continues outside Sonafolio. Compare webcam frame drops, audio gaps, foreground input latency, time to first caption, and peak CPU, GPU and memory use. Repeat on battery and AC and record energy and thermal behavior. Keep publicly shareable test media and store the measured route columns separately from vendor-supported candidates.

## Report an Automatic routing problem

Include the Sonafolio version, OS build, processor and accelerator, available memory, workload, model and runtime versions, and the engine you expected. Record the backend Sonafolio reports, whether fallback ran, and what went wrong. Use the in-app transcription benchmark or a short public or synthetic fixture to reproduce the issue. For latency, include the time to first caption or result and say whether the model was already loaded. Share only redacted diagnostics and public test material. [Open a Sonafolio issue](https://github.com/acourtiol/sonafolio/issues/new)

[Repeat the benchmarks on pilot hardware](local-runtime-benchmarks.md).
