# Local runtime routing decisions

These decisions use Sonafolio's December 7, 2026 benchmarks on a Windows 11 Ryzen 7 9800X3D with a Radeon RX 9070 XT and on its Ubuntu 26.04.1 WSL guest. The hardware proposals below are the next combinations to qualify. They describe the target behavior for Automatic selection.

## Selection policy

For every local inference workload, prefer a qualified **NPU**, then a qualified **GPU**, then a qualified **CPU**. Apply the order independently to live transcription, final transcription, live speaker matching, final diarization, assistant generation, search embeddings and OCR. Apply it to speech detection and alignment when those stages have their own inference models.

A route includes the model, runtime, device, operating system and workload. Qualify it with actual inference on the requested device, successful output on the workload's fixtures, and acceptable quality, memory use and latency for that workload. For live speech, require text in the supported languages and across both sides of a language switch. For final diarization, check missed speech and overlap as well as speaker count. For embeddings, check vector compatibility with saved voices or the active search index. When a framework reports only its own name, record that observation and leave device attribution open.

Within an eligible device tier, select the route with the best measured fit. Prioritize timely, stable partial text for live captions and quality for final transcription and diarization. Include model startup when it affects the user-visible wait. A qualified GPU takes precedence even when a short fixture runs faster on CPU. An accelerated route that misses speech, falls back internally or fails its workload budget is ineligible for that workload. Keep independently downloaded runtime and model revisions tied to their qualification results.

## Windows and WSL decisions

| Workload | Windows RX 9070 XT | Ubuntu WSL on this host |
| --- | --- | --- |
| Live transcription | Prefer Whisper Turbo Q5 on Vulkan for the current route. ROCm stays available in the GPU tier. On the pilot the live window took 1.63 s on Vulkan, 1.67 s on ROCm and 17.71 s on CPU. Keep the bilingual qualification open because all three auto-language runs dropped the French sentence. | Use Whisper Base Q8 on CPU as the measured baseline. The JFK fixture took 0.66 s and matched its reference. Vulkan and matching gfx1201 ROCm both failed to activate their devices in the guest. Keep Parakeet TDT v3 INT8 as a CPU option. |
| Final transcription | Keep Turbo Q5 as the fast baseline. Offer full Whisper large-v3 as a quality option. On the 30 s AMI excerpt, large-v3 on Vulkan scored 35.0% WER in 5.59 s, versus 43.3% in 3.72 s on ROCm. Expand the offline Nemotron Labs Unified Q8 trial on Vulkan. It scored 11.4% on the three French FLEURS clips, versus 17.1% for Turbo. | Keep Whisper and Parakeet CPU routes available. Parakeet's warm live processing was fast, but its final AMI transcript missed late speech. Keep its model files on the guest filesystem for the measured startup improvement. |
| Live speaker matching | Keep Sherpa CAM++ as the available route for provisional speaker labels. The CPU helper took 16.9 ms to embed a three-second window. Measure attribution accuracy independently of embedding speed. | Keep Sherpa CAM++ on CPU. |
| Final diarization | Keep Sherpa pyannote + CAM++ as the quality baseline. Offer Nemotron 3 Diarization on Vulkan as a separate fast candidate when integrated and qualified for that option. It took 0.51 s versus Sherpa's 10.48 s, with 25.7% versus 18.5% error on the annotated AMI excerpt. The GPU route missed more speech. | Keep Sherpa pyannote + CAM++ on CPU. It took 10.27 s on the same excerpt with 18.5% error. |
| Assistant generation | Prefer llama.cpp ROCm for the tested Gemma 4 12B Q4 model. Summary generation after load took 1.02 s on ROCm, 2.81 s on Vulkan and 6.96 s on CPU. Vulkan is the alternate GPU route. | Use CPU only after checking model fit and confirming inference on this guest. The Windows assistant timings apply to the Windows host. |
| Search embeddings | Keep Qwen3 0.6B Q8 and reuse its loaded session. ROCm and Vulkan were effectively tied at 60 and 62 ms after load, versus 113 ms on CPU. Use an eligible installed GPU without downloading a second backend solely for that difference. | Use a compatible CPU embedding route and verify its vectors before reusing an existing index. |
| Slide OCR | Keep Windows OCR for the tested bilingual slide. It recognized both expected phrases. Record it as an OS engine with device attribution open. | Use Tesseract for the measured CPU route. It recognized both phrases on the same slide. |

Keep the tested parakeet.cpp v0.6.1 Nemotron ASR builds out of the default live route. Nemotron 3.5 produced no streaming text on the three explicitly French clips. Nemotron Labs Unified returned an integer-divide-by-zero error in the streaming API. Its offline result still earns a separate trial.

## Hardware combinations to qualify

| Hardware | NPU candidate | GPU candidate | CPU fallback |
| --- | --- | --- | --- |
| Apple Silicon | Check actual Neural Engine execution for Core ML Whisper and native voice models. Evaluate compatible generation, embedding and OCR graphs separately. | Metal and MLX for speech. Metal llama.cpp for generation and embeddings. Try a GPU speaker build for compatible graphs. | Whisper, Sherpa and llama.cpp. Apple Vision remains an OS OCR route until device attribution is available. |
| Intel Core Ultra with Arc | OpenVINO NPU for matching speech graphs. Evaluate eligible generation, embedding, OCR and speaker graphs with OpenVINO separately. | OpenVINO GPU or Vulkan for speech. Vulkan llama.cpp for generation and embeddings. Evaluate speaker and OCR graphs on Arc. | Whisper, Sherpa, llama.cpp and Tesseract. |
| AMD Ryzen AI 300 with XDNA2 | FastFlowLM Whisper Turbo. Evaluate FastFlowLM generation models and separate XDNA2 candidates for embeddings, speaker models and OCR. | ROCm and Vulkan for speech, generation and embeddings. Evaluate Vulkan Nemotron for the fast diarization option. | Whisper, Sherpa, llama.cpp and Tesseract. |
| NVIDIA desktop GPU | Use a separate compatible NPU if the system has one and the workload qualifies. | CUDA Whisper and llama.cpp. Qualify the Sherpa CUDA package on Linux and evaluate GPU routes separately for Windows speaker inference and OCR. | Whisper, Sherpa, llama.cpp and Tesseract. |

Speaker NPU routes and Windows Sherpa GPU support still need implementation. Assistant and search also need NPU integrations before Automatic can select them. OCR needs device evidence or a qualified explicit accelerator path. Keep independently downloadable CPU baselines on each supported platform.

[Repeat the benchmarks on pilot hardware](local-runtime-benchmarks.md).
