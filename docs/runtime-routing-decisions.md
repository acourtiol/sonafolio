# Automatic runtime routing

Automatic selects an eligible NPU, then GPU, then CPU for local inference. Explicit model and engine choices remain in effect. A device must pass its local probe, meet the memory budget and finish the workload within its deadline. A machine outside the test fleet can use a supported accelerator when its local checks pass. Record the device that actually ran the work.

## Transcription

Automatic uses Cohere Transcribe 2 Nano Q8 for live captions and Standard Q8 for the final pass when the language is supported and the native package is available. The decision uses total RAM, with 4 GiB reserved for the system and capture plus 1.5 times the model size for inference. This estimate applies to each pass separately. Device names and the amount of free RAM at launch do not determine eligibility. A calibrated, usable NPU route takes priority.

Nano is limited to live windows because full-track decoding can truncate. Keep Whisper Turbo installed for fallback. Whisper Base, Small and Turbo cover other languages and hardware. Windows ARM64 uses the native Whisper routes because transcribe.cpp 0.6.0 has no Windows ARM64 package.

Cohere supports Arabic, Chinese, Dutch, English, French, German, Greek, Italian, Japanese, Korean, Polish, Portuguese, Spanish and Vietnamese. Automatic language detection needs consistent language evidence from each retained source. If detection is uncertain, use Whisper. A failed or cancelled pass leaves the existing transcript available.

## Other local inference

| Workload | Route and qualification |
| --- | --- |
| Speaker detection and voice matching | Pyannote segmentation and CAM++ through Sherpa-ONNX. Qualify diarization and saved voice matching separately. Keep name confirmation enabled. |
| Assistant and meeting minutes | Qwen3 4B for compact systems, including Apple silicon with up to 16 GiB. Gemma 4 12B when it fits. Check cold startup and full request time. |
| Library search | Qwen3 Embedding 0.6B produces 512-dimensional vectors. Check vector compatibility before reusing an index. |
| Slide text | Use the compatible local or operating-system OCR route for the platform and selected languages. |

## Supported platforms

| Platform | Automatic accelerator order |
| --- | --- |
| Apple Silicon | Eligible Core ML NPU, then Metal, then CPU. Core ML provider success alone does not establish Neural Engine use. |
| Intel Core Ultra and Intel graphics | Eligible OpenVINO NPU, OpenVINO GPU or Vulkan, then CPU. |
| AMD Ryzen AI | Eligible FastFlowLM NPU, then Vulkan, then CPU. |
| NVIDIA graphics | Eligible CUDA or Vulkan, then CPU. Check GPU use while the meeting workload is active. |
| Windows on Snapdragon | Hexagon when a trusted runtime pack is published and its probe passes, then Adreno OpenCL, then ARM64 CPU. |
| Linux, WSL or a virtual machine | Check the accelerator from inside the guest. Keep a working CPU route when the guest driver does not expose the device. |

These routes are supported through model, driver and local device checks. Physical coverage varies. An untested device must pass its own probe before Automatic selects its accelerator.

## Qualify a change

Use the [packaged qualification tools](https://github.com/acourtiol/sonafolio/tree/main/packaging/qualification) after changing an engine, runtime, driver or operating system.

- Use the same audio, language and model revision across devices.
- Separate model-load time from warm inference. Measure both tracks, peak memory and swap.
- Exercise live windows alongside browser, meeting audio and camera capture.
- Compare output against labeled audio and listen to meaningful differences. Language detection and read-speech checks do not qualify a Teams meeting by themselves.
- On Apple silicon, distinguish Core ML or Metal execution from evidence of actual Neural Engine use.
- Keep meeting recordings, transcripts and benchmark outputs on the test device. Publish only aggregate results.

See the [current ASR and speaker results](local-runtime-benchmarks.md) and [speaker qualification method](voice-qualification.md).
