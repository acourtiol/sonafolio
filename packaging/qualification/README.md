# Qualify transcription, speakers and desktop menus

The Cohere harness loads the publisher library in a child process on Apple silicon, Intel Macs, Windows x64 and Linux x64 or ARM64. Use a developer Python environment for the harness.

Use Python 3.13 in a private, local scratch directory with
`transcribe-cpp==0.6.0` and `numpy==2.6.0`. Use an absolute script path and
keep `cohere-pins.json` beside `cohere.py`. The Rust installer tests compare
shipping sizes, hashes, targets and revisions with this qualification manifest.
The harness checks the size and SHA-256 of both files before extraction or
inference. Use the original archive, including its dependencies and licenses.

| Artifact | Source |
| --- | --- |
| Mac Metal | [v0.6.0 macOS ARM64](https://github.com/handy-computer/transcribe.cpp/releases/download/v0.6.0/transcribe-native-0.6.0-macos-arm64-metal.tar.gz) |
| Windows Vulkan | [v0.6.0 Windows x64](https://github.com/handy-computer/transcribe.cpp/releases/download/v0.6.0/transcribe-native-0.6.0-windows-x86_64-cpu-vulkan.tar.gz) |
| Intel Mac CPU | [v0.6.0 archive](https://github.com/handy-computer/transcribe.cpp/releases/download/v0.6.0/transcribe-native-0.6.0-macos-x86_64-cpu.tar.gz) |
| Linux x64 Vulkan | [v0.6.0 archive](https://github.com/handy-computer/transcribe.cpp/releases/download/v0.6.0/transcribe-native-0.6.0-linux-x86_64-cpu-vulkan.tar.gz) |
| Linux ARM64 Vulkan | [v0.6.0 archive](https://github.com/handy-computer/transcribe.cpp/releases/download/v0.6.0/transcribe-native-0.6.0-linux-aarch64-cpu-vulkan.tar.gz) |
| Standard Q8 | [Pinned GGUF](https://huggingface.co/handy-computer/cohere-transcribe-2.0-gguf/resolve/c5ee570b152bafdede71a08da15a10526d889209/cohere-transcribe-2.0-Q8_0.gguf) |
| Nano Q8 | [Pinned GGUF](https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf/resolve/e964315c3683c5c767418452ccce0819f455ac11/cohere-transcribe-2.0-nano-Q8_0.gguf) |

## Measure Cohere

Convert copies of retained tracks with FFmpeg using `-ar 16000 -ac 1 -c:a pcm_s16le`.
Preserve the originals. Pass each meeting's tracks as separate WAV files
and use a new output directory per run. Use `--device vulkan` on Windows or Linux with a compatible driver. Use `--device cpu` on Intel Macs and to check CPU fallback on other systems.

```sh
python "$script" "$archive" "$standard" final remote.wav local.wav remote.wav --device metal --language fr
python "$script" "$archive" "$standard" baseline remote.wav local.wav --device cpu --threads 4 --language fr
python "$script" "$archive" "$nano" captions remote.wav local.wav --variant nano --device metal --language fr --live
```

The model stays loaded across files. The first run includes lazy initialization.
Record memory pressure and swap externally during isolated timings. Compare
normalized text and aligned word times on the same PCM. Inspect every failure,
including native output truncation. Never use partial results after an error.

`metrics.jsonl` contains device and timing data. Each `track-N.json` contains
private meeting content in the form `[duration_ms, text, [[start_ms, end_ms, word], ...]]`.
Keep these files local. Determine success from the process exit status.

Live replay measures decode latency in successive eight-second windows. Both modes skip inputs with fewer than 16 changes between adjacent samples. This excludes digital silence, constant offsets and isolated clicks. Test those controls in the packaged app. Before enabling automatic selection, also test capture, queueing, overlapping windows and caption joining during a call under load. Compare French output by ear, including short replies,
word boundaries, names, figures and speaker changes. Use a single meeting language.
The alternating-language fixture is a separate stress test.

Run the lightweight regression tests from the repository root with
`python3 -B -m unittest discover -s packaging/qualification`.

## Compare French word errors

Use a fresh scratch directory outside the checkout. The [French MLS test set](https://huggingface.co/datasets/facebook/multilingual_librispeech) contains read speech. It gives each engine the same words and pauses. A Teams call still needs a separate listening check.

Set `tools` to the absolute path of this directory and use the engine and model paths above. In the qualification environment, install `pyarrow`, `soundfile` and `jiwer` alongside NumPy. These packages are only needed for benchmarking.

```sh
curl -fL 'https://huggingface.co/datasets/facebook/multilingual_librispeech/resolve/2e83e61823b4c47dcbcb1980bb88601274127609/french/test-00000-of-00001.parquet' -o french.parquet
python "$tools/french_asr.py" prepare french.parquet sample
python "$tools/cohere.py" "$archive" "$standard" run sample/mls.wav sample/mls.wav --language fr --device metal
python "$tools/french_asr.py" score sample/reference.json run/track-0.json
python "$tools/french_asr.py" score sample/reference.json run/track-1.json
```

Preparation verifies the file hash before decoding. It takes the first four recordings per speaker in file order, cycles through all 18 speakers four times and adds one second of silence after each clip. The result lasts 19 minutes 48 seconds. For a second sample, run `python "$tools/french_asr.py" prepare french.parquet holdout --holdout`. This takes clips five through eight from each speaker. To compare Nano, use its weights, add `--variant nano` and choose a new output directory.

For FluidAudio 0.18.8, use its matching local Core ML model directory. Run Standard with `2.0` and `v5`, or Nano with `2.0-nano` and `v5-int8`. Repeat with `gpu` in place of `ane`. Capture stdout separately from logs.

```sh
fluidaudiocli cohere-transcribe sample/mls.wav --model 2.0 --model-dir "$coreml" --language fr --transcript-mode verbatim --compute-units ane --decoder-variant v5 --timestamps --repeat 2 > fluid.txt
python "$tools/french_asr.py" score sample/reference.json fluid.txt --fluid
```

Digits and spelled-out numbers count as different words. The scorer keeps accents, folds case and splits words at punctuation, including apostrophes and hyphens. It checks that timed words match the text and reports substitutions, deletions and insertions against the chosen reference (3,035 words for the first sample). A nonzero exit means the data is incomplete or invalid. Overlapping, empty or out-of-range intervals fail even if the text scores well. FluidAudio prints a single transcript for the repeated run.

## Replay through the packaged worker

Use a private notebook copy with retained audio. The recorder example copies it again before writing a version. The worker verifies the shared library, sidecars and weights. The replay rejects a substitute backend, reopens the notebook and checks word times and integrity. Its report contains counts and timings only.

```sh
cargo build --locked --release -p sonafolio-desktop
sh packaging/macos/bundle.sh target/release/sonafolio-desktop "$SCRATCH/Sonafolio.app"
export SONAFOLIO_TEST_COHERE_LIBRARY="$MODELS/engines/transcribe.cpp/0.6.0/libtranscribe.dylib"
cargo run --locked -p sonafolio-recorder --example qualify_retranscription -- \
  cohere-metal "$SCRATCH/Sonafolio.app/Contents/MacOS/sonafolio-desktop" \
  "$MODELS/cohere-transcribe-2.0-Q8_0.gguf" "$NOTEBOOK"
```

For native Windows x64 use the packaged desktop executable, the verified `transcribe.dll` and `cohere-vulkan`. Select `cohere-cpu` for the CPU comparison. This example forces French. Measure both startup and warm calls, and record the actual device. Repeat with a clean model directory and a fresh user profile before enabling an automatic route.

## Score speaker turns

Keep reference labels and predictions in a local JSON array with one object per
clip. Use seconds relative to the start of the clip. Each turn contains a start,
end and anonymous speaker ID. Include simultaneous speakers as separate turns.
Clip annotations to the evaluated interval before scoring. The example uses a one-second overlap.

```json
[
  {
    "duration": 3,
    "reference": [[0, 2, "A"], [1, 3, "B"]],
    "predicted": [[0, 2, 1], [1, 3, 0]]
  }
]
```

With NumPy and SciPy installed in a qualification environment, run
`python3 packaging/qualification/score_speakers.py clips.json`.
Run the qualification tests in that same environment to exercise the scorer.
It uses 10 ms frames, includes overlap, ignores no boundary region and finds
the best one-to-one mapping for each clip. Counts are speaker frames. Divide
the sum of missed speech, false alarms and speaker confusion by reference
speaker frames across the dataset. Silence contributes false alarms. An
entirely silent dataset has no defined error rate.

Run the same clips through each candidate. Record the model hash, provider probe
result, runtime and timeout separately. A failed or partial run cannot qualify.
Confirm voice matching separately before replacing a segmentation model.

## Desktop menus

On an interactive Windows desktop, run the following in Windows PowerShell with a test build.
It starts a temporary English profile, opens the native menu by button and F10,
and checks navigation to Agenda and Settings through Windows UI Automation.
It closes only the test process and deletes its temporary profile.

```powershell
.\packaging\qualification\windows-menu.ps1 -Executable .\target\release\sonafolio-desktop.exe
```

Also check that Windows has no permanent menu strip. From a focused text field,
press F10 and choose Edit, then Select All. Verify that the field's text is selected.
On macOS, check the system menu while switching between Today and Settings.
On Linux, open File above the sidebar and repeat at a narrow window width.
