# Local engines and models

With **Automatic**, Sonafolio tries a qualified neural processing unit (NPU), then a graphics processor (GPU), then the CPU. The model, driver and available memory affect which routes qualify. After setup downloads the files, local transcription and the assistant work offline. [First launch](install.md#first-use)

To see what works on your computer, open **Models & hardware** in **Settings** and choose **Model tests and tools…**. Test again after a driver update. If Sonafolio warns about memory or says live captions may fall behind, try a smaller model or choose **Audio only** and transcribe the saved audio later.

## Recommended models

| Workload | Managed choices and automatic defaults |
| --- | --- |
| Live transcription | With a supported language selected, qualified Apple M4 and M5 setups use Cohere Transcribe 2 Nano. Whisper covers other inputs and hardware. The Balanced CPU-only profile with 8 GiB uses Whisper Base for live captions. |
| Final transcription | Qualified Apple M4 and M5 setups use Cohere Transcribe 2 Standard for supported languages. Whisper Turbo is the Cohere fallback. The Balanced CPU-only profile with 8 GiB uses Whisper Small. |
| Speaker diarization and voice matching | Pyannote segmentation and CAM++ embeddings through Sherpa-ONNX. Sonafolio tests live matching and full diarization separately before using acceleration. |
| Assistant | Automatic chooses Qwen3 4B for compact setups, including Apple silicon with up to 16 GiB, or Gemma 4 12B for more detail when it fits. Live answers and minutes have separate timing checks. |
| Library search embeddings | Qwen3 Embedding 0.6B produces 512-dimensional vectors. Accelerator use requires a vector compatibility check. |

When Automatic selects Whisper, it uses multilingual Base, Small or Turbo Q8. See [automatic routing](runtime-routing-decisions.md#transcription) for Cohere language and memory requirements.

Sonafolio can raise the level of isolated quiet replies for captions and Cohere final transcription. Saved audio and speaker matching keep the original levels. Very faint replies can still be missed. In automatic language detection mode, Whisper checks the language again as it processes a long recording.

## Transcription

| Computer | Engines Sonafolio can set up |
| --- | --- |
| Windows 11 x64 | Cohere via transcribe.cpp on Vulkan or CPU under Advanced. Whisper.cpp on CPU, Vulkan, NVIDIA CUDA, or ROCm. OpenVINO for compatible Intel GPUs and NPUs. FastFlowLM for supported AMD XDNA2 NPUs. |
| Windows 11 ARM64 | Native CPU engines and Adreno OpenCL packages for speech and the assistant. Hexagon NPU support is experimental. |
| Apple silicon, macOS 15 or later | Cohere via transcribe.cpp on Metal or CPU. Whisper.cpp with Metal, Core ML, or CPU. The Core ML helper uses a matching downloaded encoder and enables Metal for decoding. |
| Ubuntu, Fedora, and compatible x86-64 Linux | Whisper.cpp on CPU, Vulkan, NVIDIA CUDA, or ROCm. OpenVINO for compatible Intel GPUs and NPUs. FastFlowLM for supported AMD XDNA2 NPUs. |
| Ubuntu, Fedora, and compatible ARM64 Linux | Native CPU engines for speech and the assistant. |

### Snapdragon on Windows

Sonafolio for Windows ARM64 checks the Adreno driver and runs a sample before activating an Adreno package. Snapdragon performance still needs a physical test. For Hexagon, the app needs a compatible published HTP package and a successful test for the workload. CPU and compatible Adreno engines can serve as fallbacks. [Windows requirements for Hexagon](https://github.com/ggml-org/llama.cpp/blob/master/docs/backend/snapdragon/windows.md)

### Other accelerators

Automatic setup considers CUDA on GPUs with at least 4 GiB of memory and a driver that supports CUDA 12.4 on Windows or CUDA 12.8 on Linux. Sonafolio downloads the matching runtime with Whisper. Automatic setup starts with Vulkan on compatible Radeon GPUs. Managed ROCm Whisper packages require a matching kernel architecture. The current pins cover `gfx1200`, `gfx1201`, `gfx1150`, `gfx1151` and `gfx1103`. GPU routes in virtual machines and WSL need a working guest driver and a successful workload test. [NVIDIA driver compatibility](https://docs.nvidia.com/deploy/cuda-compatibility/) · [Unsloth releases](https://github.com/unslothai/whisper.cpp/releases)

For OpenVINO, Sonafolio downloads a private Python runtime, compatible OpenVINO packages, and converted Whisper models. The adapter caches compiled GPU and NPU graphs in the user's local cache when it can write there. FastFlowLM runs and calibrates its own Whisper Turbo weights after checking the AMD XDNA2 device, driver, and firmware. Installing the compatible Whisper.cpp Turbo weights enables a separate GPU or CPU fallback. [OpenVINO](https://github.com/openvinotoolkit/openvino) · [FastFlowLM requirements](https://github.com/ROCm/FastFlowLM)

[Whisper.cpp](https://github.com/ggml-org/whisper.cpp) · [Sherpa-ONNX](https://github.com/k2-fsa/sherpa-onnx)

## Speaker detection and names

Choose **Install speaker detection** when prompted, then choose **Detect speakers** in the notebook. Sonafolio checks Core ML on Apple silicon and can use Sherpa’s CUDA SDK on Linux with compatible NVIDIA drivers and CUDA libraries. It qualifies live voice matching separately from diarization, which finds speaker turns after a call. See [Review speaker names](user-guide.md#review-speaker-names) to confirm suggested names.

## Local assistant and library search

The local assistant uses llama.cpp to prepare briefs, draft summaries, and answer questions. On x86-64 Windows and Linux it can use CPU, Vulkan, CUDA, or ROCm. On Apple silicon it can use Metal or CPU. Library search runs a separate embedding model and uses GPU offload when the engine can produce compatible vectors. Manage the assistant and its models in **Models & hardware**. [llama.cpp](https://github.com/ggml-org/llama.cpp)

### Try an experimental assistant

Install your regular assistant first. Open **Settings → Models & hardware → Model and hardware choices**. Set the engine and model to **Automatic**, then choose **Balanced** or **Speed**. Review the download size before you start. The first setup can take several minutes.

| Hardware | Available options |
| --- | --- |
| Apple silicon, macOS 27 or later | Gemma 4 E2B on the Neural Engine for live help |
| Snapdragon X, Windows ARM64 | E2B on Hexagon for live help |
| AMD Ryzen AI XDNA2, Windows or Linux x64 | E2B for live help or 12B for live help and final drafts. |
| Intel Lunar Lake or Panther Lake, Windows x64 | E2B for live help, 12B for live help and final drafts |
| NVIDIA RTX, Windows or Linux x64 | Balanced prefers 12B on CUDA when it fits. The optional TensorRT RTX model uses 26B. |

Sonafolio tests live questions and summaries separately using a fictional meeting. Your regular assistant handles tasks the experimental model cannot run. On AMD, it also handles live questions while FastFlowLM transcribes the call. We tested the Apple option on an M4. The other experimental options still need testing on their target hardware.

If setup fails, check free space and update your drivers. Turn off the experimental model to use your regular assistant. Choose **Move to Trash** to reclaim the space or switch experimental models.

## Media import and slide text

Sonafolio uses FFmpeg and ffprobe to import media such as MP3, M4A, and video files. Automatic setup downloads both tools from the publisher when a decoder is missing. On Linux it can also use an existing system installation. [FFmpeg](https://ffmpeg.org/)

Slide recognition can use Windows OCR or Apple Vision. Microsoft documents package identity as a requirement for desktop apps using the Windows OCR API. If slide recognition is unavailable on your Windows installation, select Tesseract 5 in Sonafolio and install the English and French language data you need. [Windows OCR support](https://learn.microsoft.com/en-us/uwp/api/windows.media.ocr) · [Tesseract](https://github.com/tesseract-ocr/tesseract)

## Runtime and model updates

Open **Downloads** in **Settings**. Under **Local runtime updates**, choose **Install while idle**, **Notify me**, or **Check manually**. Sonafolio verifies and tests a replacement before switching to it. A failed test leaves the working version active. Check installed versions and download sizes on the same page. **Installed versions** lets you move a runtime to Trash without removing its models. [Runtime sources and packaging](https://github.com/acourtiol/sonafolio/blob/main/packaging/README.md#runtime-updates)

**Install while idle** also checks downloaded single-file Whisper models for updates. You can check one yourself in **Model library**. Sonafolio verifies and tests the publisher's new revision with the CPU engine before selecting it. Assistant models, voice embeddings, and models made up of several files use specific revisions for compatibility.
