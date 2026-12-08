# Local runtime benchmarks

Use the same public audio and model revision for each device comparison. Record the OS, processor, accelerator, driver version and runtime release with the results. Run the tests sequentially. Compare cold startup, steady-state inference and output quality before choosing an engine for a workload.

[Routing decisions from the Windows and WSL runs](runtime-routing-decisions.md).

The in-app transcription benchmark is available from **Models & hardware** using **Test transcription on this computer**. It compares installed engines using a short, spoken sample. For a multilingual comparison, include a real language switch and check that both parts appear in the transcript. For speaker labeling, use an annotated meeting clip with interruptions and overlapping speech.

## Command-line measurements

Convert the included public sample into the benchmark's input format.

```sh
ffmpeg -i assets/sample/pilot.flac -ar 16000 -ac 1 -c:a pcm_s16le pilot.wav
```

The example calls the same calibration and transcription functions as the desktop app. It reports the requested and observed backends, model startup, final-pass time, live-window processing time, repeated inference time and the transcript. The live-window measurement uses up to 8 seconds of already captured audio. The file benchmark uses up to 30 seconds.

```sh
cargo run --locked --release -p sonafolio-speech --example benchmark_local -- \
  vulkan /path/to/whisper-server /path/to/ggml-base-q8_0.bin pilot.wav auto 3
```

Choose the mode for the installed engine. Parakeet also accepts the Sherpa runtime root as the last argument and expects the model directory as its model path.

| Pilot hardware | Modes to compare |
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

## Apple M4 MacBook Air

The Mac run used an Apple M4 with 10 CPU cores, 10 GPU cores and 16 GB of unified memory on AC power. The host reported macOS 27.2.1 (build 26B131). The source baseline was `aecaad63` with the macOS text renderer and Whisper Metal backend detection fixes. Whisper.cpp was built from the pinned 1.9.6 source. Sherpa-ONNX 2.0.3 used the verified macOS speaker pack and pinned CAM++ and pyannote models.

The JFK and bundled 9.634-second pilot clips exercise short inputs. The Mac AMI excerpts use the ES2002a headset mix at 60–90 s for transcription and 0–180 s for diarization. AMI manual annotations v1.6.2 supply both references. The Mac French sample uses FLEURS `fr_fr/test` IDs 1829, 1679, and 1707, one recording per ID. These clips have 68 reference words under Unicode case-folding with punctuation removed. Use the existing Windows and WSL numbers with their original fixtures and scoring. [AMI audio and annotations](https://groups.inf.ed.ac.uk/ami/download/) · [FLEURS dataset](https://huggingface.co/datasets/google/fleurs)

### Transcription

The JFK Base Q8 pass returned the reference sentence on CPU, Metal, and through Core ML. The median full-window times were 0.81 s, 0.37 s, and 0.54 s respectively. The first CPU and Core ML process runs took 5.91 s and 7.33 s, including cold system and framework costs. The live-window medians were 0.76 s, 0.33 s, and 0.38 s. These live windows measure processing after audio is available.

| Route | Pilot live window | Pilot final | AMI 30 s final | AMI word error |
| --- | ---: | ---: | ---: | ---: |
| Standard Whisper Turbo Q5 CPU | 7.87 s | 7.85 s | 12.15 s | 15.7% |
| Standard Whisper Turbo Q5 Metal | 3.30 s | 3.32 s | 5.52 s | 15.7% |
| Standard Whisper Turbo Q5 Core ML encoder with Metal enabled | 1.67 s | 1.97 s | 2.24 s | 15.7% |
| MLX Whisper large-v3-turbo | 4.18 s | 4.17 s | 12.38 s | 15.7% |
| Parakeet TDT v3 INT8 CPU | 0.26 s | 1.27 s | 2.06 s | 44.9% |

The standard Turbo Q5 retained both languages on the pilot across the three Whisper routes. The separate TheWhisper Turbo Q5 export omitted both French sentences on CPU and Metal with automatic language selection. Standard Turbo Q5 scored 5.9% word error on the three French clips across all three routes. MLX used its own weights and scored 4.4% on those clips. Full large-v3 Q5 scored 22.5% on the Mac AMI excerpt, with median final times of 16.40 s on CPU and 6.99 s on Metal. Parakeet scored 4.4% on the French read-speech subset and missed substantial AMI speech. Its run also lost the last French sentence in the bilingual pilot. [MLX weights revision](https://huggingface.co/mlx-community/whisper-large-v3-turbo/tree/a4aaeec0636e6fef84abdcbe3544cb2bf7e9f6fb)

### Speaker analysis

| Runtime | Loaded CAM++ median per 3 s window | 180 s diarization median | Diarization error |
| --- | ---: | ---: | ---: |
| Sherpa CPU | 41.0 ms | 29.23 s | 33.7% |
| Sherpa Core ML provider | 28.6 ms | 16.49 s | 33.7% |
| Nemotron-3-Diarization Q8 Metal, model latency | — | 0.94 s | 43.9% |
| Nemotron-3-Diarization Q8 Metal, low latency | — | 16.21 s | 44.3% |

The Sherpa provider probe confirmed executed Core ML provider nodes for the required graphs. CPU and Core ML produced the same diarization spans and a cosine similarity above 0.99999 for the measured 192-element voice vector. This is a parity screen for one embedding input. The DER scorer uses 10 ms frames, zero collar, overlap included, and the best global mapping of hypothesis speakers to reference speakers. The reference contains 8.96 seconds of overlapping speech. Missed speech contributed 14.2 percentage points for Sherpa and 33.2 for Nemotron in model-latency mode.

Xcode 27.2 Instruments aborted before writing a trace for Core ML, Core AI, and the Time Profiler control. The logs identified `PFTDevicesVersionNumber` in the Instruments Devices plug-in. In a separate check, Apple's compute plans preferred the Neural Engine for 153 non-constant Base encoder operations and 2,443 non-constant Turbo encoder operations. The helper also initialized Metal in its normal invocation. This records planned encoder placement and an initialized Metal backend. Physical compute-unit attribution remains open. [Core ML compute plans](https://developer.apple.com/documentation/coreml/analyzing-a-core-ml-model-s-performance-in-xcode)

### Local assistant and search

The llama.cpp b12963 arm64 package ran Gemma 4 12B Q4 for the repository's fixed synthetic summary and question prompts and Qwen3 Embedding 0.6B Q8 for the search query. Three trials per task gave these medians.

| Workload | CPU load | CPU inference | Metal load | Metal inference |
| --- | ---: | ---: | ---: | ---: |
| Gemma 4 12B Q4 summary | 13.14 s | 7.64 s | 1.04 s | 3.27 s |
| Gemma 4 12B Q4 question | 14.28 s | 3.61 s | 1.04 s | 1.81 s |
| Qwen3 0.6B Q8 search | 641 ms | 55 ms | 275 ms | 55 ms |

The first Metal question load took 14.99 s. The warm load results reflect repeated model opens on the same host. Assistant requests still incur server startup, so compare full request time alongside the separated load and generation measurements. The assistant benchmark confirmed the reported route for each trial. The two query and two passage vectors from the app's Qwen3 parity fixture had 512 dimensions, with CPU and Metal cosine similarity between 0.99957 and 0.99976. Gemma passed both provisioned retrieval fixtures, including grounded citations for the spoken and projected evidence.

### Routing review follow-up on the same Mac

The rebuilt Whisper Base Q8 helpers reported CPU for the dedicated CPU executable, Metal for the Metal executable, and Core ML encoder loading plus Metal initialization for the Core ML executable. On the 9.634 s pilot, two full requests took 0.86 and 0.69 s on CPU, 1.28 and 1.07 s on Metal, and 6.52 and 0.37 s with Core ML and Metal. The first call and the repeat differed substantially on the Core ML route. These spot checks complement the longer and bilingual comparisons above. Metal reported an 11.84 GiB recommended working set on this Mac, before accounting for current system memory pressure.

On macOS 27.2.1 with the M4 MacBook Air on AC power, four direct Whisper CLI runs per route rotated the backend order. The table shows medians of the last three attempts. Process CPU time is user plus system time reported by `/usr/bin/time -p`. It can exceed wall time when several threads run and excludes work in system daemons.

| Model and sample | CPU wall / CPU time | Metal wall / CPU time | Core ML with Metal wall / CPU time |
| --- | ---: | ---: | ---: |
| Base Q8, 9.634 s pilot | 0.62 s / 2.21 CPU-s | 0.85 s / 0.42 CPU-s | 0.33 s / 0.20 CPU-s |
| Turbo Q5, 30 s AMI excerpt | 9.80 s / 31.15 CPU-s | 4.18 s / 0.51 CPU-s | 4/4 failed loading the encoder |

Core ML loaded the Base encoder in all four trials. The Turbo failures were process crashes inside Apple's model loader before inference. A second Core ML helper build also reproduced the Turbo failure in one attempt. On Base, Metal took 0.23 s longer than CPU and consumed about 81% less process CPU time. These runs measured helper resource use with fixed audio files. Webcam frame drops and call responsiveness require a concurrent capture test.

A separate two-request replay submitted the same Turbo sample through one Sonafolio transcriber. The Core ML helper ran once. Both requests returned eight segments with the Metal fallback, which stayed selected for the second request.

The Sherpa check ran three voice windows and repeated both workload probes on the short public clip. The batch of three embeddings took 121.26 ms on CPU and 79.71 ms on Core ML. All three cross-provider cosine values exceeded 0.99999. The same clip produced identical diarization spans, with medians of 138.79 ms on CPU and 211.78 ms with Core ML. Core ML provider execution was observed in both probes. The earlier speed-only gate favored CPU for this short diarization clip. Both Core ML results fit the current offload budgets. The clip measures completion time and parity. It does not measure webcam responsiveness.

In the repeated Metal assistant benchmark, all nine trials reported Metal. All six Gemma trials retained the required facts, and all three search trials passed the four-vector CPU comparison.

| Workload | Median startup | Median generation or query | Median paired total |
| --- | ---: | ---: | ---: |
| Gemma 4 12B Q4 question | 1.339 s | 1.807 s | 3.130 s |
| Gemma 4 12B Q4 summary | 1.141 s | 3.649 s | 5.014 s |
| Qwen3 0.6B Q8 search | 0.321 s | 0.053 s | 0.373 s |

The first question took 25.226 s overall, including 19.780 s of startup. The next requests took 3.055 and 3.130 s. Search totals exclude initial parity validation, which can now be reused across the idle-server shutdown within the same app process when the runtime, model and driver identity match.

### Slide OCR and experimental speech

Apple Vision and Tesseract both recovered “Prepare the prototype” and “La réunion commence à neuf heures” on the same generated bilingual slide. On the successful pass Vision took 0.95 s for its first recognition and 70 ms median for the next two. Tesseract took 0.45 s to check the engine and 0.18 s median per recognition. An earlier Vision call exceeded the app's timeout. Vision's device attribution remains open.

During the socket-fixed Chrome run on AC, both OCR engines again recovered the two phrases as the next synthetic speech burst played. Apple Vision took 0.273, 0.064, and 0.067 s. Tesseract took 0.183, 0.163, and 0.160 s. This overlap check used the companion's muted-microphone capture and an independent local OCR process.

The `parakeet.cpp` 0.6.1 macOS arm64 Metal build scored 10.3% word error with Nemotron 3.5 Q8 and 4.4% with Nemotron Labs Unified Q8 in offline mode on the three French clips. For streaming, the C API received 80 ms chunks at audio pace. Nemotron 3.5 emitted first text at 4.22 s on the AMI excerpt and at 0.72, 2.63, and 1.68 s on the three French clips. Timings start after model setup. Unified emitted no text on AMI or French clip 1679, and aborted on clips 1829 and 1707. [parakeet.cpp release](https://github.com/mudler/parakeet.cpp/releases/tag/v0.6.1)

### Installed build checks

The arm64 DMG and installed app passed signature checks. The local bundle includes the three pinned Whisper helpers because a published macOS Whisper pack was unavailable during the run. The separate speaker pack passed release signature and digest verification. The repaired build displayed the onboarding text after installation and accepted a single-instance notebook open request. The installed browser host produced the expected manifest, and the MCP server initialized and listed eight tools against a test library.

The workspace checks passed with 751 tests and 21 ignored, and the Chrome and release packaging suites passed with 25 and 12 tests. Additional checks passed with provisioned runtimes for speech and media import, CPU fallback from an unavailable GPU helper, and the live-caption writer's separate audio sources and timestamps. A synthetic one-hour FLAC imported in 14.1 s.

After macOS granted access to the main Orca app and audio permissions to Sonafolio, the installed app passed the microphone test, sample notebook, pause, resume, and stop-and-save checks. The native capture saved two mono 16 kHz FLAC tracks with matching 103.45 s durations. Both contained signal, with peak levels of −22.4 dBFS for the microphone and −19.7 dBFS for system audio. The run logged one interruption and recovery on the system-audio path. A separate controls check also displayed a system-audio restart warning. The saved transcription metadata reported Whisper Turbo through Core ML.

The installed app exported a Word document with the selected sample decision and saved a full notebook backup. Restoring to a separate test library preserved the original meeting ID, and the restored audio and transcript matched the originals byte for byte.

Chrome 158 used the packaged extension and installed native host with a synthetic Meet tab in an isolated profile. A new profile was held at the trust prompt until approved. The selected tab delivered synthetic speech, pause released tab capture, and resume reacquired it. The app saved the recording and its test note and reopened the notebook on request. The desktop and browser builds also passed the pictogram state checks. A saved browser connection initially blocked attachment to a later desktop-started recording with “Sonafolio is connected to another meeting.” After relaunch, the same browser profile could receive approval and attach.

The first sustained Chrome run used Whisper Base through Core ML. The microphone was muted before attachment, and the fixture played through a silent browser output. Chrome disconnected 12 min 16 s after attachment. Sonafolio stayed open and saved an 817.67 s partial notebook with both tracks and 54 final transcript segments. The recorder logged the disconnect and had no system-audio fallback.

A second run disconnected the playback speaker branch from Chrome's audio graph while leaving the PCM capture branch connected. Chrome released the tab 6 min 50 s after attachment. Sonafolio saved a 448.63 s partial notebook with both tracks and 34 final transcript segments. The one-hour live capture check failed in both runs. The test identified a disconnect and did not establish its cause.

After the routing and bridge review, the reinstalled build on Chrome 158 saved a 424.05 s partial notebook with both tracks and 27 final transcript segments. The native recorder logged 4 min 51 s between tab connection and disconnection. The Chrome panel detected loss around five minutes into the exercise. The live sample retained English and French when the tab was connected. On the same app process, the Chrome profile attached to a second recording after explicit approval. The browser pause and resume pictograms and accessible names changed correctly, and the synthetic signal reached the recorder again after Chrome reacquired the tab.

That diagnostic retry reached 10 min 21 s before the native host reported a send failure. It saved a 728.34 s partial notebook with both tracks and 50 final segments. A separate local socket test reproduced the failure on this Mac. The connection inherited the listener's nonblocking flag, the recorder attempted to read before the client wrote its frame, and the client's write failed with `BrokenPipe`. The Unix listener now configures accepted sockets for blocking reads and writes with a one-second timeout. The regression test sends the frame header and payload separately to exercise that timing window.

After the socket fix, the installed app completed 60 min 11 s of the Chrome endurance exercise with no unexpected capture release or reported native transport failure. Sonafolio saved and reopened the 3,672.17 s notebook. It contained both retained FLAC tracks and 245 final transcript segments. The remote transcript contained 122 lines, covering all 61 English and all 61 French fixture passages. The exercise used a short synthetic speech burst each minute, a muted microphone during tab capture, and AC power. Final transcription reported Whisper large-v3-turbo on Metal.

After integrating upstream `93a3e90`, the merged packaged Chrome extension also passed a short end-to-end run against the same installed recorder. It received tab audio, saved a note, released capture on Pause, captured speech again after Resume, and opened the saved notebook. The separately signed merged desktop bundle opened the hour-long notebook and displayed its playback action. The socket-fixed recorder retained its existing microphone approval throughout the capture checks.
