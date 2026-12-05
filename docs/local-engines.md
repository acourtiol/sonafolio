# Local engines and models

Choose the recommended setup on first launch. Sonafolio checks your hardware and drivers, then shows the size of the transcription and assistant downloads before you start. Optional engines and models download separately from the desktop app. Local features work offline once their downloads are complete. [First launch](install.md#first-use)

For transcription and assistant inference, Automatic prefers a compatible NPU route, then a fitting GPU, then CPU. Calibration chooses between eligible engines within a device tier. Explicit engine and model settings guide the selection. Most local assistant packages currently support GPU and CPU.

Open **Settings → Models & hardware** to change engines or manage downloads. Use **Model tests and tools…** to see how transcription runs on your computer. After a driver update, restart Sonafolio and run the test again.

## Transcription

| Computer | Engines Sonafolio can set up |
| --- | --- |
| Windows 11 x64 | Whisper.cpp on CPU, Vulkan, NVIDIA CUDA, or ROCm. OpenVINO for compatible Intel GPUs and NPUs. FastFlowLM for supported AMD XDNA2 NPUs. |
| Apple silicon, macOS 15 or later | Whisper.cpp with Metal, Core ML, or CPU. Core ML uses a matching downloaded encoder and runs the decoder on the CPU. |
| Ubuntu, Fedora, and compatible x86-64 Linux | Whisper.cpp on the CPU. |

On Windows, automatic setup considers CUDA when the NVIDIA driver exposes CUDA 12.4 or later and the GPU has at least 4 GiB of memory. Sonafolio downloads the matching CUDA runtime with Whisper. Select ROCm manually for a supported Radeon GPU. Both Vulkan and ROCm use matched Whisper and GGML packages from Unsloth. [NVIDIA driver compatibility](https://docs.nvidia.com/deploy/cuda-compatibility/) · [Unsloth releases](https://github.com/unslothai/whisper.cpp/releases)

For OpenVINO, Sonafolio downloads a private Python runtime, compatible OpenVINO packages, and converted Whisper model files. FastFlowLM uses its own Whisper Turbo model. [OpenVINO](https://github.com/openvinotoolkit/openvino) · [AMD XDNA2 requirements and device checks](accelerators/ryzen-ai-400-fastflowlm.md)

Parakeet v3 is a CPU transcription option that uses Sherpa-ONNX. On Apple silicon, you can also use MLX Whisper with your own Python environment containing `mlx_whisper` and a compatible local model directory. [Whisper.cpp](https://github.com/ggml-org/whisper.cpp) · [Sherpa-ONNX](https://github.com/k2-fsa/sherpa-onnx) · [MLX Whisper](https://github.com/ml-explore/mlx-examples/tree/main/whisper)

## Speaker detection and names

Choose **Install speaker detection** when prompted in a notebook. Sonafolio downloads Sherpa-ONNX and separate models for speaker segmentation and voice matching. Then choose **Detect speakers** to split the transcript by voice. You can review suggested names in **People** and save a voice for future meetings. Automatic naming requires a labelled evaluation for your current saved voices and embedding model. [Qualify automatic speaker names](voice-qualification.md)

## Local assistant and library search

The local assistant uses llama.cpp to prepare briefs, draft summaries, and answer questions. It can use CPU, Vulkan, CUDA, or ROCm on Windows, Metal with a CPU fallback on Apple silicon, and CPU on Linux. Library search runs a separate embedding model on the CPU to find passages by meaning. Manage the assistant and its models in **Models & hardware**. [llama.cpp](https://github.com/ggml-org/llama.cpp)

## Media import and slide text

Sonafolio uses FFmpeg and ffprobe to import media such as MP3, M4A, and video files. On Windows and macOS, the app offers to download the tools when needed. On Linux, install FFmpeg through your distribution's software manager. [FFmpeg](https://ffmpeg.org/)

Slide recognition can use Windows OCR or Apple Vision. You can also use an installed Tesseract 5 and download English and French language data in Sonafolio. [Tesseract](https://github.com/tesseract-ocr/tesseract)

## Runtime and model updates

In **Local runtime updates**, choose **Install while idle**, **Notify me**, or **Check manually**. Sonafolio tests a replacement before switching to it and keeps the working version if the test fails. Most managed runtimes come from their publishers. On macOS, Sonafolio distributes compatible builds of some engines as separate runtime packs that can update independently of the app. [Runtime sources and packaging](https://github.com/acourtiol/sonafolio/blob/main/packaging/README.md#runtime-updates)

For a single-file Whisper model that Sonafolio downloaded, look for **Check for update** in **Model library**. Sonafolio verifies and tests the publisher's new revision with the CPU engine before selecting it. Assistant models, voice embeddings, and models made up of several files use specific revisions for compatibility.
