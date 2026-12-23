# Local engines and models

Choose the recommended setup on first launch. Sonafolio checks your hardware and drivers, then shows the size of the transcription and assistant downloads before you start. Optional engines and models download separately from the desktop app. Local features work offline once their downloads are complete. [First launch](install.md#first-use)

With **Automatic**, Sonafolio checks which engines can run your model and keep up with the meeting. It favors the NPU or GPU when possible to leave the CPU free for your call. You can also choose an engine and model yourself.

Open **Settings → Models & hardware** to change engines or manage downloads. Use **Model tests and tools…** to see how transcription runs on your computer. After a driver update, restart Sonafolio and run the test again. Sonafolio shows a warning when known system memory falls below the estimated requirement for its smallest multilingual transcription model or when the tested local routes fall behind the live-caption budget. You can still record in **Audio only** mode.

See the [automatic routing and qualification guide](runtime-routing-decisions.md) for device preference, workload requirements and diagnostic details.

Sonafolio checks for runtime updates daily while idle and again after an app upgrade. Review the installed versions and download sizes in **Settings → Downloads**. Open **Installed versions** to move a managed runtime and its stored versions to Trash. The app preserves separate model downloads. Existing update preferences remain in effect.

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
| Windows 11 ARM64 | Native CPU engines and Adreno OpenCL packages for speech and the assistant. Hexagon NPU support is experimental. |
| Apple silicon, macOS 15 or later | Whisper.cpp with Metal, Core ML, or CPU. The Core ML helper uses a matching downloaded encoder and enables Metal for decoding. |
| Ubuntu, Fedora, and compatible x86-64 Linux | Whisper.cpp on CPU, Vulkan, NVIDIA CUDA, or ROCm. OpenVINO for compatible Intel GPUs and NPUs. FastFlowLM for supported AMD XDNA2 NPUs. |
| Ubuntu, Fedora, and compatible ARM64 Linux | Native CPU engines for speech and the assistant. |

### Snapdragon on Windows

Sonafolio for Windows ARM64 can download the Adreno engines from the signed catalog. Sonafolio checks the GPU driver and runs a local sample before activating each package. Physical Snapdragon performance and compatibility remain unverified.

The current runtime catalog has no Hexagon packages. The next desktop build can download them when signed HTP libraries become available. Sonafolio tests speech and assistant inference separately on the device. If a check fails, the other engines remain available. [Windows requirements for Hexagon](https://github.com/ggml-org/llama.cpp/blob/master/docs/backend/snapdragon/windows.md)

### Other accelerators

Automatic setup considers CUDA on GPUs with at least 4 GiB of memory and a driver that supports CUDA 12.4 on Windows or CUDA 12.8 on Linux. Sonafolio downloads the matching runtime with Whisper. Automatic setup starts with Vulkan on compatible Radeon GPUs. Managed ROCm Whisper packages require a matching kernel architecture. The current pins cover `gfx1200`, `gfx1201`, `gfx1150`, `gfx1151` and `gfx1103`. GPU routes in virtual machines and WSL need a working guest driver and a successful workload test. [NVIDIA driver compatibility](https://docs.nvidia.com/deploy/cuda-compatibility/) · [Unsloth releases](https://github.com/unslothai/whisper.cpp/releases)

For OpenVINO, Sonafolio downloads a private Python runtime, compatible OpenVINO packages, and converted Whisper models. The adapter caches compiled GPU and NPU graphs in the user's local cache when it can write there. FastFlowLM runs and calibrates its own Whisper Turbo weights after checking the AMD XDNA2 device, driver, and firmware. Installing the compatible Whisper.cpp Turbo weights enables a separate GPU or CPU fallback. [OpenVINO](https://github.com/openvinotoolkit/openvino) · [FastFlowLM requirements](https://github.com/ROCm/FastFlowLM)

Parakeet v3 is a CPU transcription option that uses Sherpa-ONNX. On Apple silicon, you can also use MLX Whisper with your own Python environment containing `mlx_whisper` and a compatible local model directory. [Whisper.cpp](https://github.com/ggml-org/whisper.cpp) · [Sherpa-ONNX](https://github.com/k2-fsa/sherpa-onnx) · [MLX Whisper](https://github.com/ml-explore/mlx-examples/tree/main/whisper)

## Speaker detection and names

Choose **Install speaker detection** when prompted in a notebook. Sonafolio downloads the speaker helper, Sherpa-ONNX and separate models for speaker segmentation and voice matching. It tests Core ML on Apple silicon and can use Sherpa’s CUDA SDK on Linux with compatible NVIDIA drivers and CUDA libraries. Qualification compares provider execution, timing and output with CPU for live voice matching and full speaker analysis separately. Then choose **Detect speakers** to split the transcript by voice. You can review suggested names in **People** and save a voice for future meetings. Automatic naming requires a labelled evaluation for your current saved voices and embedding model. [Qualify automatic speaker names](voice-qualification.md)

## Local assistant and library search

The local assistant uses llama.cpp to prepare briefs, draft summaries, and answer questions. On x86-64 Windows and Linux it can use CPU, Vulkan, CUDA, or ROCm. On Apple silicon it can use Metal or CPU. Library search runs a separate embedding model and uses GPU offload when the engine can produce compatible vectors. Manage the assistant and its models in **Models & hardware**. [llama.cpp](https://github.com/ggml-org/llama.cpp)

### Turn shorthand into notes

During a recording, select a phrase in **Notes** or place the cursor on a line. Choose **Expand selection or line**. Check the draft against the linked timestamps, especially names and assignments. **Add to notes** appends the draft and keeps your original text.

### Try an experimental assistant

Install your regular assistant first. Open **Settings → Models & hardware → Model and hardware choices**. Set the engine and model to **Automatic**, then choose **Balanced** or **Speed**. Review the download size before you start. The first setup can take several minutes.

| Hardware | Available options |
| --- | --- |
| Apple silicon, macOS 27 or later | Gemma 4 E2B on the Neural Engine for live help |
| Snapdragon X, Windows ARM64 | E2B on Hexagon for live help |
| AMD Ryzen AI XDNA2, Windows or Linux x64 | E2B or E4B for live help, 12B for live help and final drafts |
| Intel Lunar Lake or Panther Lake, Windows x64 | E2B for live help, 12B for live help and final drafts |
| NVIDIA RTX, Windows or Linux x64 | Balanced prefers 12B on CUDA when it fits. The optional TensorRT RTX model uses 26B. |

Sonafolio tests live questions and summaries separately using a fictional meeting. Your regular assistant handles tasks the experimental model cannot run. On AMD, it also handles live questions while FastFlowLM transcribes the call. We tested the Apple option on an M4. The other experimental options still need testing on their target hardware.

If setup fails, check free space and update your drivers. Turn off the experimental model to use your regular assistant. Choose **Move to Trash** to reclaim the space or switch experimental models.

## Media import and slide text

Sonafolio uses FFmpeg and ffprobe to import media such as MP3, M4A, and video files. Automatic setup downloads both tools from the publisher when a decoder is missing. On Linux it can also use an existing system installation. [FFmpeg](https://ffmpeg.org/)

Slide recognition can use Windows OCR or Apple Vision. Microsoft documents package identity as a requirement for desktop apps using the Windows OCR API. If slide recognition is unavailable on your Windows installation, select Tesseract 5 in Sonafolio and install the English and French language data you need. [Windows OCR support](https://learn.microsoft.com/en-us/uwp/api/windows.media.ocr) · [Tesseract](https://github.com/tesseract-ocr/tesseract)

## Runtime and model updates

In **Settings → Downloads**, under **Local runtime updates**, choose **Install while idle**, **Notify me**, or **Check manually**. Sonafolio verifies and tests a replacement before switching to it. If the test fails, the working version stays active. Most managed runtimes come from their publishers. Sonafolio publishes separate packs for the speaker helper on all desktop platforms and for Whisper on macOS. [Runtime sources and packaging](https://github.com/acourtiol/sonafolio/blob/main/packaging/README.md#runtime-updates)

**Install while idle** also checks downloaded single-file Whisper models for updates. You can check one yourself in **Model library**. Sonafolio verifies and tests the publisher's new revision with the CPU engine before selecting it. Assistant models, voice embeddings, and models made up of several files use specific revisions for compatibility.
