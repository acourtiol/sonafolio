# ASR and speaker benchmarks

These results help maintainers compare releases on public audio. They do not replace listening to a real meeting or qualifying the packaged app on each platform.

## Cohere Transcribe 2 engine comparison

We compared transcribe.cpp 0.6.0 with FluidAudio 0.18.8 on an Apple M5 Air with 24 GiB. The public French sample has 72 clips from 18 speakers, 3,035 reference words and one second of silence after each clip. We selected French, verbatim output and word timestamps. Lower word error rate (WER) is better.

| Model and runtime | WER | Word edits | Two full passes | Invalid word intervals |
| --- | ---: | ---: | ---: | ---: |
| Standard Q8_0, transcribe.cpp Metal | 4.12% | 125 | 54 s | 0 |
| Standard FP16, FluidAudio CPU + Neural Engine enabled | 4.22% | 128 | 207 s | 2 |
| Standard FP16, FluidAudio CPU + GPU enabled | 4.51% | 137 | 139 s | 1 |
| Nano Q8_0, transcribe.cpp Metal | 5.77% | 175 | 23 s | 0 |
| Nano INT8, FluidAudio CPU + Neural Engine enabled | 5.54% | 168 | 65 s | 1 |
| Nano INT8, FluidAudio CPU + GPU enabled | 5.40% | 164 | 45 s | 1 |

The FluidAudio Core ML configurations allow the named accelerator alongside the CPU. The run did not isolate which operations executed on that accelerator. All four outputs had a 10–60 ms overlap between consecutive word intervals. The reference has no hand-timed word boundaries. Both engines use different model conversions, so the small WER differences do not establish an engine-only effect.

The packaged macOS app ran Standard Q8 on Metal over the same sample in 23.75 seconds. It saved 2,772 timed words in 226 lines and passed all six notebook integrity checks.

### Reproduce the comparison

Follow the [French ASR qualification procedure](https://github.com/acourtiol/sonafolio/tree/main/packaging/qualification#compare-french-word-errors). It pins the public dataset and defines the normalization and timestamp checks. Keep transcripts and audio outside the checkout. The corpus is read speech. Use a labeled French meeting for a listening and speaker-boundary check before changing defaults.

### Live pause-cut trial

The current live caption window closes after 600 ms of quiet, with a maximum length of eight seconds and 500 ms of overlap. We tested a candidate cut after 200 ms of quiet once a window reached six seconds, using the production window builder and Nano.

| Public sample | Current boundary | Candidate boundary |
| --- | ---: | ---: |
| First four clips per speaker | 6.99% WER | 6.59% WER |
| Next four clips per speaker | 5.81% WER | 5.95% WER |

The mixed result does not support changing the live boundary. The replay scores window output before final caption joining and concurrent capture.

## Quiet reply checks

On 29 short synthetic clips, the adaptive file gain restored all four French replies at 1% amplitude on M4 Metal and Windows RX 9070 XT Vulkan. Both models produced words in zero of nine noise controls. At 0.3% amplitude, Standard recognized two of four replies and Nano recognized three. Added noise caused Nano to miss all four replies. These brief clips do not estimate accuracy on a meeting.

## Speaker detection

The [speaker qualification report](voice-qualification.md) has the full method and voice matching checks. The current Pyannote + CAM++ pipeline measured 13.18% diarization error on six French simulated calls and 17.18% on six English AMI meeting clips. Speakrs 0.8.1 Core ML measured 16.91% and 14.86%. Keep the current pipeline for French calls. The samples are small and do not replace checks on labeled Teams meetings.
