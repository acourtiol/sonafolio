# Local runtime benchmarks

Use the same public audio and model revision for each device comparison. Record the OS, processor, accelerator, driver version and runtime release with the results. Run the tests sequentially. Compare cold startup, steady-state inference and output quality before choosing an engine for a workload.

[Automatic routing and qualification criteria](runtime-routing-decisions.md).

The in-app transcription benchmark is available from **Models & hardware** using **Test transcription on this computer**. It compares installed engines using a short, spoken sample. For a multilingual comparison, include a real language switch and check that both parts appear in the transcript. For speaker labeling, use an annotated meeting clip with interruptions and overlapping speech.

## Command-line measurements

Convert the bundled synthetic bilingual sample into the benchmark's input format.

```sh
ffmpeg -i assets/sample/pilot.flac -ar 16000 -ac 1 -c:a pcm_s16le pilot.wav
```

The example calls the same calibration and transcription functions as the desktop app. It reports the requested and observed backends, model startup, final-pass time, live-window processing time, repeated inference time and the transcript. The live-window measurement uses up to 8 seconds of already captured audio. The file benchmark uses up to 30 seconds.

```sh
cargo run --locked --release -p sonafolio-speech --example benchmark_local -- \
  vulkan /path/to/whisper-server /path/to/ggml-base-q8_0.bin pilot.wav auto 3
```

Choose the mode for the installed engine. Parakeet also accepts the Sherpa runtime root as the last argument and expects the model directory as its model path.

| Hardware | Modes to compare |
| --- | --- |
| Apple Silicon | `coreml`, `mlx`, `metal`, `cpu` |
| Intel Core Ultra 5 238V | `openvino-npu`, `openvino-gpu`, `vulkan`, `cpu` |
| Ryzen AI 300 with XDNA2 | `fastflowlm-npu`, `rocm`, `vulkan`, `cpu` |

For OpenVINO, use a compatible Whisper Base or Small model and the corresponding converted graphs. For FastFlowLM and MLX, use the models in the runtime's native format. Compare output quality alongside speed when an engine needs different weights.

The assistant example uses fixed synthetic meeting prompts and an embedding query against the same local model for each run.

```sh
cargo run --locked --release -p sonafolio-assistant --example benchmark_local_assistant -- \
  vulkan /path/to/llama-server /path/to/assistant.gguf /path/to/Qwen3-Embedding-0.6B-Q8_0.gguf
```

Record whether the model actually ran on the expected device. Core ML execution identifies the framework. For an Apple Neural Engine claim, collect separate device evidence. A failed runtime or an incorrect transcript is a failed qualification even when inference is fast.

## Longer tests

Use a public annotated bilingual sample for transcription accuracy and an annotated meeting with overlapping speech for diarization. Report cold and warm runs separately and include transcription startup. Use synthetic tab audio for capture endurance checks and confirm both retained audio tracks and the reopened notebook. The short bundled sample checks startup and inference. For release evidence, also measure frame drops and audio gaps during a sustained recording.
