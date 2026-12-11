# Local runtime benchmarks

Use the same public audio and model revision for each device comparison. Record the OS, processor, accelerator, driver version and runtime release with the results. Run the tests sequentially. Compare cold startup, steady-state inference and output quality before choosing an engine for a workload.

On WSL, record whether the model is on the Linux filesystem or on a Windows mount. Cold-load measurements can depend on the storage path.

[Automatic routing and qualification criteria](runtime-routing-decisions.md).

The in-app transcription benchmark is available from **Models & hardware** using **Test transcription on this computer**. It compares installed engines using a short, spoken sample. The bundled sample checks cue retention after the final decode and through the recorder's live windowing and caption joining. For a wider multilingual comparison, include real language switches and score both languages. For speaker labeling, use an annotated meeting clip with interruptions and overlapping speech.

## Command-line measurements

Convert the bundled synthetic bilingual sample into the benchmark's input format.

```sh
ffmpeg -i assets/sample/pilot.flac -ar 16000 -ac 1 -c:a pcm_s16le pilot.wav
```

The example calls the same calibration and transcription functions as the desktop app. It reports the requested and observed backends, model startup, final-pass time, live-window processing time, repeated inference time and the transcript. The live-window measurement uses up to 8 seconds of already captured audio. The file benchmark uses up to 30 seconds.

```sh
cargo run --locked --release -p sonafolio-speech --example benchmark_local -- \
  vulkan /path/to/whisper-server /path/to/ggml-base-q8_0.bin pilot.wav auto 3 --pilot-reference
```

Use `--pilot-reference` only with the bundled sample. It reports cue retention on the full sample and a direct eight-second slice. The direct slice measures compute cost and can expose a language omission inside one decoder window. For other recordings, omit the flag and score against their own references. Parakeet also accepts the Sherpa runtime root as the last positional argument and expects the model directory as its model path.

| Hardware | Modes to compare |
| --- | --- |
| Apple Silicon | `coreml`, `mlx`, `metal`, `cpu` |
| Intel Core Ultra 5 238V | `openvino-npu`, `openvino-gpu`, `vulkan`, `cpu` |
| Ryzen AI 300 with XDNA2 | `fastflowlm-npu`, `rocm`, `vulkan`, `cpu` |

For OpenVINO, use a compatible Whisper Base or Small model and the corresponding converted graphs. For FastFlowLM and MLX, use the models in the runtime's native format. Compare output quality alongside speed when an engine needs different weights.

The assistant example checks one managed model per run. It uses synthetic English, French and mixed-language prompts for generation, and bilingual retrieval queries for search embeddings.

```sh
cargo run --locked --release -p sonafolio-assistant --example benchmark_local_assistant -- \
  vulkan /path/to/llama-server assistant qwen4b /path/to/Qwen3-4B-Instruct-2507-Q4_K_M.gguf
cargo run --locked --release -p sonafolio-assistant --example benchmark_local_assistant -- \
  vulkan /path/to/llama-server embedding qwen3 /path/to/Qwen3-Embedding-0.6B-Q8_0.gguf
```

Record whether the model actually ran on the expected device. Core ML execution identifies the framework. For an Apple Neural Engine claim, collect separate device evidence. A failed runtime or an incorrect transcript is a failed qualification even when inference is fast.

## Longer tests

Run offline transcription and reopen the saved transcript through the recorder on a temporary copy. Pass a notebook folder to exercise both retained tracks, or pass a FLAC file for a single-track replay.

```sh
cargo run --locked --release -p sonafolio-recorder --example qualify_retranscription -- \
  metal /path/to/whisper-cli /path/to/ggml-large-v3.bin /path/to/notebook
```

The runner checks the actual backend and timestamp ordering. It reports elapsed time, caption counts, and each track's final caption timestamp. Check those timestamps against the last annotated speech on each track. Use the same command with `cpu`, `coreml`, `vulkan`, `rocm`, or `cuda` for the corresponding helper.

Use a public annotated bilingual sample for transcription accuracy and an annotated meeting with overlapping speech for diarization. Report cold and warm runs separately and include transcription startup.

For a quick offline regression on a provisioned Whisper.cpp route, convert the bundled `assets/sample/pilot.flac` to 16 kHz mono PCM WAV and run the test below. It puts the French cue first and checks that the English cue, its timestamp, and the reported backend survive both a silent pause and a shorter pause with quiet background noise.

```sh
SONAFOLIO_TEST_WHISPER=/path/to/whisper-cli \
  SONAFOLIO_TEST_MODEL=/path/to/weights.bin \
  SONAFOLIO_TEST_WAV=/path/to/pilot-16k.wav \
  SONAFOLIO_TEST_EXPECT_BACKEND=metal \
  cargo test --locked -p sonafolio-speech --lib real_whisper_redetects_language_across_pauses -- --ignored
```

On macOS, run the 62-minute mock with the Daniel and Amélie system voices, FFmpeg and a provisioned Whisper runtime. Start with an empty scratch directory.

```sh
run_dir=$(mktemp -d)
python3 packaging/qualification/mac-capture-fixture.py "$run_dir"
caffeinate -i env SONAFOLIO_ENDURANCE_DIR="$run_dir" \
  SONAFOLIO_TEST_WHISPER=/path/to/whisper-cli \
  SONAFOLIO_TEST_MODEL=/path/to/ggml-large-v3.bin \
  cargo test --locked -p sonafolio-recorder --lib mock_live_capture_endurance -- --ignored --nocapture
python3 packaging/qualification/score-mac-capture.py "$run_dir" /path/to/saved/notebook --check-minutes 62
```

The mock injects two tracks at the recorder's capture-packet boundary. It checks live caption continuity, window drops and silent intervals, then seals both FLAC tracks and reopens the notebook. The scorer reports word error rate and missing cues by track and language for the saved transcript. Use a separate input-device or browser run to qualify the capture adapters.

The qualification check requires the full requested duration, at least 99% cue recall and at most 10% word error per track and language, with no transcript rows outside known speech. Omit `--check-minutes` to print scores for an exploratory run.

To exercise offline re-transcription of the same synthetic recording, use the completed notebook as the replay source with the same runtime and model. This test makes a separate FLAC copy and publishes a new transcript version in the copy.

```sh
caffeinate -i env SONAFOLIO_ENDURANCE_DIR="$run_dir" \
  SONAFOLIO_ENDURANCE_REPLAY_SOURCE=/path/to/saved/notebook \
  SONAFOLIO_TEST_WHISPER=/path/to/whisper-cli \
  SONAFOLIO_TEST_MODEL=/path/to/ggml-large-v3.bin \
  SONAFOLIO_TEST_EXPECT_BACKEND=metal \
  cargo test --locked -p sonafolio-recorder --lib mock_capture_flac_retranscription -- --ignored --nocapture
python3 packaging/qualification/score-mac-capture.py "$run_dir" "$run_dir/flac-replay" --check-minutes 62
```
