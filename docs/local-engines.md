# Local engines and models

Choose the recommended setup on first launch. Sonafolio checks your hardware and drivers, then shows the size of the transcription and assistant downloads before you start. Optional engines and models download separately from the desktop app. Local features work offline once their downloads are complete. [First launch](install.md#first-use)

For transcription and assistant inference, Automatic prefers a compatible NPU route, then a fitting GPU, then CPU. Calibration chooses between eligible engines within a device tier. Explicit engine and model settings guide the selection. Most local assistant packages currently support GPU and CPU.

Open **Settings → Models & hardware** to change engines or manage downloads. Use **Model tests and tools…** to see how transcription runs on your computer. After a driver update, restart Sonafolio and run the test again.

## Transcription

| Computer | Engines Sonafolio can set up |
| --- | --- |
| Windows 11 x64 | Whisper.cpp on CPU, Vulkan, NVIDIA CUDA, or ROCm. OpenVINO for compatible Intel GPUs and NPUs. FastFlowLM for supported AMD XDNA2 NPUs. |
| Apple silicon, macOS 15 or later | Whisper.cpp with Metal, Core ML, or CPU. Core ML uses a matching downloaded encoder and runs the decoder on the CPU. |
| Ubuntu, Fedora, and compatible x86-64 Linux | Whisper.cpp on CPU, Vulkan, NVIDIA CUDA, or ROCm. OpenVINO for compatible Intel GPUs and NPUs. FastFlowLM for supported AMD XDNA2 NPUs. |

Automatic setup considers CUDA on GPUs with at least 4 GiB of memory and a driver that supports CUDA 12.4 on Windows or CUDA 12.8 on Linux. Sonafolio downloads the matching runtime with Whisper. Automatic setup starts with Vulkan on compatible Radeon GPUs. You can also install ROCm for a supported Radeon GPU and let Automatic compare the installed GPU engines. The app checks which devices your system drivers expose, including when you run Linux in a virtual machine or WSL. [NVIDIA driver compatibility](https://docs.nvidia.com/deploy/cuda-compatibility/) · [Unsloth releases](https://github.com/unslothai/whisper.cpp/releases)

For OpenVINO, Sonafolio downloads a private Python runtime, compatible OpenVINO packages, and converted Whisper models. FastFlowLM downloads its own Whisper Turbo model and checks your AMD XDNA2 device, driver, and firmware before using the NPU. [OpenVINO](https://github.com/openvinotoolkit/openvino) · [FastFlowLM requirements](https://github.com/ROCm/FastFlowLM)

Parakeet v3 is a CPU transcription option that uses Sherpa-ONNX. On Apple silicon, you can also use MLX Whisper with your own Python environment containing `mlx_whisper` and a compatible local model directory. [Whisper.cpp](https://github.com/ggml-org/whisper.cpp) · [Sherpa-ONNX](https://github.com/k2-fsa/sherpa-onnx) · [MLX Whisper](https://github.com/ml-explore/mlx-examples/tree/main/whisper)

## Speaker detection and names

Choose **Install speaker detection** when prompted in a notebook. Sonafolio downloads the speaker helper, Sherpa-ONNX and separate models for speaker segmentation and voice matching. It tests Core ML on Apple silicon and can use Sherpa’s CUDA SDK on Linux with compatible NVIDIA drivers and CUDA libraries. It qualifies live voice matching and full speaker analysis separately and uses CPU when an accelerated route fails. Then choose **Detect speakers** to split the transcript by voice. You can review suggested names in **People** and save a voice for future meetings. Automatic naming requires a labelled evaluation for your current saved voices and embedding model. [Qualify automatic speaker names](voice-qualification.md)

## Local assistant and library search

The local assistant uses llama.cpp to prepare briefs, draft summaries, and answer questions. On Windows and x86-64 Linux it can use CPU, Vulkan, CUDA, or ROCm. On Apple silicon it can use Metal or CPU. Library search runs a separate embedding model and uses GPU offload when the engine can produce compatible vectors. Manage the assistant and its models in **Models & hardware**. [llama.cpp](https://github.com/ggml-org/llama.cpp)

## Media import and slide text

Sonafolio uses FFmpeg and ffprobe to import media such as MP3, M4A, and video files. The app can download both tools when an import needs them. On Linux it can also use an existing system installation. [FFmpeg](https://ffmpeg.org/)

Slide recognition can use Windows OCR or Apple Vision. You can also use an installed Tesseract 5 and download English and French language data in Sonafolio. [Tesseract](https://github.com/tesseract-ocr/tesseract)

## Runtime and model updates

In **Settings → Downloads**, under **Local runtime updates**, choose **Install while idle**, **Notify me**, or **Check manually**. Sonafolio verifies and tests a replacement before switching to it. If the test fails, the working version stays active. Most managed runtimes come from their publishers. Sonafolio publishes separate packs for the speaker helper on all desktop platforms and for Whisper on macOS. [Runtime sources and packaging](https://github.com/acourtiol/sonafolio/blob/main/packaging/README.md#runtime-updates)

**Install while idle** also checks downloaded single-file Whisper models for updates. You can check one yourself in **Model library**. Sonafolio verifies and tests the publisher's new revision with the CPU engine before selecting it. Assistant models, voice embeddings, and models made up of several files use specific revisions for compatibility.
