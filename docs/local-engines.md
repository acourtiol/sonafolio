# Local engines and models

Choose the recommended setup on first launch. Sonafolio checks your hardware and drivers, then shows the size of the transcription and assistant downloads before you start. Optional engines and models download separately from the desktop app. Local features work offline once their downloads are complete. [First launch](install.md#first-use)

Automatic prefers a qualified NPU, then a qualified GPU, then the CPU. The model, language, available memory and workload deadline determine which routes qualify. An accelerator can be selected even when the CPU finishes sooner. This leaves CPU time for the webcam, audio, browser and other apps during live and offline work. Explicit engine and model choices still apply. The local assistant and search use GPU and CPU routes in the current packages.

Open **Settings → Models & hardware** to change engines or manage downloads. Use **Model tests and tools…** to see how transcription runs on your computer. After a driver update, restart Sonafolio and run the test again. Sonafolio shows a warning when known system memory falls below the estimated requirement for its smallest multilingual transcription model or when the tested local routes fall behind the live-caption budget. You can still record in **Audio only** mode.

See the [automatic routing and qualification guide](runtime-routing-decisions.md) for device preference, workload requirements and diagnostic details.

New installations check selected components automatically while idle. Review the installed versions and download sizes in **Settings → Downloads**. Expand installed versions to roll back an update or move a managed runtime and its stored versions to Trash. The app preserves separate model downloads. Existing update preferences remain in effect.

## Recommended models

| Workload | Managed choices and automatic defaults |
| --- | --- |
| Live transcription | Whisper Base or Small for modest hardware. Balanced with language detection starts with stock Whisper Turbo when the GPU budget is at least 8 GiB. Parakeet can supply live CPU captions when it passes the local cue and timing checks. |
| Final transcription | Whisper Turbo for everyday use and Whisper Large for detail when it fits. Parakeet v3 is a CPU option for its supported languages with language detection. |
| Speaker diarization and voice matching | Pyannote segmentation and CAM++ embeddings through Sherpa-ONNX. Sonafolio tests live matching and full diarization separately before using acceleration. |
| Assistant | Qwen3 4B is the compact CPU option. Balanced on Apple silicon with up to 16 GiB gives preference to Gemma 4 E4B or Qwen3 4B to leave memory for other apps. Qwen3.5 9B and Gemma 4 12B remain available for more memory and detail. Live answers and full summaries use separate timing checks. |
| Library search embeddings | EmbeddingGemma for the smallest download or when Speed is selected, Qwen3 Embedding for the balanced setup on computers with at least 8 GiB available, and BGE-M3 as a larger option. Accelerator use requires a vector compatibility check. |

Set the transcription language when everyone speaks the same language. Choose **Detect language** for multilingual meetings. Automatic can offer English-only Whisper or Distil-Whisper variants when transcription is set to **English**. For other fixed languages, it filters to models that support the requested language. The assistant follows its separate output-language setting.

With **Detect language**, Whisper.cpp re-detects the language in bounded windows during long offline transcriptions. Automatic refinement preserves the live transcript if the new version is missing substantial previously transcribed speech.

## Transcription

| Computer | Engines Sonafolio can set up |
| --- | --- |
| Windows 11 x64 | Whisper.cpp on CPU, Vulkan, NVIDIA CUDA, or ROCm. OpenVINO for compatible Intel GPUs and NPUs. FastFlowLM for supported AMD XDNA2 NPUs. |
| Windows 11 ARM64 | Native CPU engines and Adreno OpenCL packages for speech and the assistant. Experimental Hexagon support requires a separately installed runtime. |
| Apple silicon, macOS 15 or later | Whisper.cpp with Metal, Core ML, or CPU. The Core ML helper uses a matching downloaded encoder and enables Metal for decoding. |
| Ubuntu, Fedora, and compatible x86-64 Linux | Whisper.cpp on CPU, Vulkan, NVIDIA CUDA, or ROCm. OpenVINO for compatible Intel GPUs and NPUs. FastFlowLM for supported AMD XDNA2 NPUs. |
| Ubuntu, Fedora, and compatible ARM64 Linux | Native CPU engines for speech and the assistant. |

### Snapdragon on Windows

Sonafolio for Windows ARM64 can download the Adreno engines from the signed catalog. Sonafolio checks the GPU driver and runs a local sample before activating each package. Physical Snapdragon performance and compatibility remain unverified.

For experimental Hexagon inference, install a trusted Windows ARM64 runtime with signed HTP libraries and a compatible driver. See the [llama.cpp Windows prerequisites](https://github.com/ggml-org/llama.cpp/blob/master/docs/backend/snapdragon/windows.md). Keep Windows signature enforcement enabled. Set either environment variable before launching Sonafolio, using the absolute path to the executable you trust.

- SONAFOLIO_HEXAGON_SERVER selects a compatible llama-server.exe with an HTP0 device. Sonafolio verifies a local assistant model and tests inference with that device.
- SONAFOLIO_HEXAGON_WHISPER selects a compatible whisper-cli.exe that uses Hexagon by default. It must transcribe the bundled sample and report HTP0 or Hexagon as the initialized backend.

Install the relevant models first. In Automatic mode, successful checks make the NPU eligible ahead of the GPU and CPU. Failed checks leave the other engines available. Restart after changing drivers or libraries. Unset the variables to disable the local integrations. Sonafolio does not distribute Hexagon binaries.

### Other accelerators

Automatic setup considers CUDA on GPUs with at least 4 GiB of memory and a driver that supports CUDA 12.4 on Windows or CUDA 12.8 on Linux. Sonafolio downloads the matching runtime with Whisper. Automatic setup starts with Vulkan on compatible Radeon GPUs. Managed ROCm Whisper packages require a matching kernel architecture. The current pins cover `gfx1200`, `gfx1201`, `gfx1150`, `gfx1151` and `gfx1103`. GPU routes in virtual machines and WSL need a working guest driver and a successful workload test. [NVIDIA driver compatibility](https://docs.nvidia.com/deploy/cuda-compatibility/) · [Unsloth releases](https://github.com/unslothai/whisper.cpp/releases)

For OpenVINO, Sonafolio downloads a private Python runtime, compatible OpenVINO packages, and converted Whisper models. The adapter caches compiled GPU and NPU graphs in the user's local cache when it can write there. FastFlowLM runs and calibrates its own Whisper Turbo weights after checking the AMD XDNA2 device, driver, and firmware. Installing the compatible Whisper.cpp Turbo weights enables a separate GPU or CPU fallback. [OpenVINO](https://github.com/openvinotoolkit/openvino) · [FastFlowLM requirements](https://github.com/ROCm/FastFlowLM)

Parakeet v3 is a CPU transcription option that uses Sherpa-ONNX. On Apple silicon, you can also use MLX Whisper with your own Python environment containing `mlx_whisper` and a compatible local model directory. [Whisper.cpp](https://github.com/ggml-org/whisper.cpp) · [Sherpa-ONNX](https://github.com/k2-fsa/sherpa-onnx) · [MLX Whisper](https://github.com/ml-explore/mlx-examples/tree/main/whisper)

## Speaker detection and names

Choose **Install speaker detection** when prompted in a notebook. Sonafolio downloads the speaker helper, Sherpa-ONNX and separate models for speaker segmentation and voice matching. It tests Core ML on Apple silicon and can use Sherpa’s CUDA SDK on Linux with compatible NVIDIA drivers and CUDA libraries. Qualification compares provider execution, timing and output with CPU for live voice matching and full speaker analysis separately. Then choose **Detect speakers** to split the transcript by voice. You can review suggested names in **People** and save a voice for future meetings. Automatic naming requires a labelled evaluation for your current saved voices and embedding model. [Qualify automatic speaker names](voice-qualification.md)

## Local assistant and library search

The local assistant uses llama.cpp to prepare briefs, draft summaries, and answer questions. On x86-64 Windows and Linux it can use CPU, Vulkan, CUDA, or ROCm. On Apple silicon it can use Metal or CPU. Library search runs a separate embedding model and uses GPU offload when the engine can produce compatible vectors. Manage the assistant and its models in **Models & hardware**. [llama.cpp](https://github.com/ggml-org/llama.cpp)

## Media import and slide text

Sonafolio uses FFmpeg and ffprobe to import media such as MP3, M4A, and video files. Automatic setup downloads both tools from the publisher when a decoder is missing. On Linux it can also use an existing system installation. [FFmpeg](https://ffmpeg.org/)

Slide recognition can use Windows OCR or Apple Vision. Microsoft documents package identity as a requirement for desktop apps using the Windows OCR API. If slide recognition is unavailable on your Windows installation, select Tesseract 5 in Sonafolio and install the English and French language data you need. [Windows OCR support](https://learn.microsoft.com/en-us/uwp/api/windows.media.ocr) · [Tesseract](https://github.com/tesseract-ocr/tesseract)

## Runtime and model updates

In **Settings → Downloads**, under **Local runtime updates**, choose **Install while idle**, **Notify me**, or **Check manually**. Sonafolio verifies and tests a replacement before switching to it. If the test fails, the working version stays active. Most managed runtimes come from their publishers. Sonafolio publishes separate packs for the speaker helper on all desktop platforms and for Whisper on macOS. [Runtime sources and packaging](https://github.com/acourtiol/sonafolio/blob/main/packaging/README.md#runtime-updates)

**Install while idle** also checks downloaded single-file Whisper models for updates. You can check one yourself in **Model library**. Sonafolio verifies and tests the publisher's new revision with the CPU engine before selecting it. Assistant models, voice embeddings, and models made up of several files use specific revisions for compatibility.
