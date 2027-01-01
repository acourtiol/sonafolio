# Speaker detection and voice matching

Speaker detection groups the voices in a recording. Voice matching suggests a name from samples you saved earlier. Review the labels in the meeting before using them in minutes or an export.

## Evaluate speaker detection

Compare candidates on the same recordings with human-labelled turns. Include interruptions, simultaneous speech and silence. The [speaker scorer](https://github.com/acourtiol/sonafolio/tree/main/packaging/qualification#score-speaker-turns) uses 10 ms frames and includes overlap without forgiving boundary errors. Diarization error rate (DER) divides missed speech, false alarms and speaker confusion by reference speaker time.

### Results on French telephone calls and English meetings

On a MacBook Air M5, we tested six two-minute clips per dataset. The French clips are the first 120 seconds of the first six conversations of at least two minutes in SimSamu at revision `47362e220ff0b978dc0cdd4a385248ac97fcbc54`. We resampled the original 8 kHz tracks to 16 kHz. The English clips are seconds 60–180 of the first six single distant microphone test recordings in AMI at revision `8cdaae2eaf968f3b000b6eb1204ab9b8db006ed0`. [SimSamu dataset](https://huggingface.co/datasets/diarizers-community/simsamu) · [AMI dataset](https://huggingface.co/datasets/diarizers-community/ami)

| Pipeline | French DER | English DER |
| --- | ---: | ---: |
| Sonafolio Pyannote segmentation 3 and CAM++ | 13.18% | 17.18% |
| Speakrs 0.8.1 CPU | 16.90% | 14.34% |
| Speakrs 0.8.1 Core ML | 16.91% | 14.86% |
| Speakrs 0.8.1 Core ML Fast | 19.17% | 14.89% |
| Reverb v1 and CAM++ | 15.99% | 40.34% |
| Reverb v1 INT8 and CAM++ | 17.95% | 41.04% |
| Nemotron 3 INT8, 27.2-second chunks | 17.72% | 27.69% |
| Nemotron 3 INT8, 720 ms chunks | 17.92% | 30.81% |

Speakrs uses Pyannote segmentation, WeSpeaker embeddings and VBx clustering. With cached models, its 1-second Core ML mode processed the 24-minute batch in 9.2 seconds. The 2-second Core ML Fast mode took 7.1 seconds and CPU took 74.5 seconds. The command reported the requested Core ML mode. We did not independently verify which Apple hardware ran each operation. The release resolves weights at model revision `67f963b6a1d94fcd4678948237b3cc8bd69bf1d8`. [Speakrs 0.8.1](https://github.com/avencera/speakrs/releases/tag/v0.8.1) · [Pinned model bundle](https://huggingface.co/avencera/speakrs-models/tree/67f963b6a1d94fcd4678948237b3cc8bd69bf1d8)

Speakrs had lower error on AMI. Sonafolio had lower error on the French sample and found the expected count in all six clips. Reverb v2 INT8 exceeded the 120-second limit on Core ML and the CPU retry. Nemotron 3 INT8 ran on CPU after its Core ML setup failed. These samples support keeping the current pipeline for French calls. Add annotated French meetings with multiple remote voices before choosing a replacement. [Reverb v2](https://huggingface.co/Revai/reverb-diarization-v2) · [Nemotron 3](https://huggingface.co/nvidia/Nemotron-3-Diarization)

Running the existing helper again reproduced both DER scores. Using Sherpa's cluster labels directly skipped the helper's second embedding pass. It gave 35.1% DER on the first two AMI clips at a clustering distance threshold of 0.55. The existing helper scored 23.1% on those clips, so we kept its current clustering.

A separate check divides the clips into 2-, 6- and 12-second blocks and treats each block as a transcript line. The assignment now counts the time each speaker occupies across all their turns in the line. It counts shared portions of a speaker's overlapping spans once. After mapping anonymous speaker IDs to the reference, the rule assigned the correct dominant speaker in 942 of 1,010 speech blocks, up from 925. Fixed blocks are a proxy for transcript lines. This test does not measure speaker attribution for individual words.

## Voice matching on French speech

We compared CAM++, WeSpeaker ResNet34-LM and ERes2Net with Sherpa-ONNX 2.0.4 on M5 CPU with one thread. In the French MLS test split, we used two recordings from one chapter for each of six enrolled speakers. The other chapters supplied 112 known trials. Twelve speakers outside the enrollment supplied 96 unknown trials. We measured three seconds from the middle of each clip, then repeated the comparison with two seconds and white noise at 10 dB signal-to-noise ratio. The input file was the [first French test Parquet shard](https://huggingface.co/api/datasets/facebook/multilingual_librispeech/parquet/french/test/0.parquet) with SHA-256 `118dad8c119d13564464cc2c5d2d4ffaea4f5752f4cb50a589f502e905ede736`. [MLS dataset](https://huggingface.co/datasets/facebook/multilingual_librispeech) · [Alternatives and ONNX files](https://github.com/k2-fsa/sherpa-onnx/releases/tag/speaker-recongition-models)

| Embedding model | Clean correct | Clean false accepts | Noisy correct | Noisy false accepts |
| --- | ---: | ---: | ---: | ---: |
| CAM++ | 72/112 | 0/96 | 27/112 | 2/96 |
| WeSpeaker ResNet34-LM | 70/112 | 0/96 | 12/112 | 0/96 |
| ERes2Net | 70/112 | 0/96 | 24/112 | 0/96 |

The comparison used the same cosine similarity threshold of 0.55 and runner-up margin of 0.05 for every model. No accepted known trial received the wrong name. CAM++ returned clean trial embeddings in 4.5 seconds, compared with 10.1 seconds for WeSpeaker and 11.1 seconds for ERes2Net. Scores from different models can need different thresholds. This trial uses read speech and has no simultaneous speakers. Keep the current CAM++ suggestions and use recordings with real overlap and room noise before qualifying automatic names.

CAM++ correctly identified 64% of known clean clips, below the 80% recall requirement. It also accepted two unknown voices in 96 noisy trials. Neither alternative had a false accept in that sample, but 96 trials cannot establish a rate under 1%. Since the noisy clips were also shorter, the comparison cannot separate these effects. Keep human confirmation for names.

The current CAM++ helper returned virtually identical vectors on CPU and Core ML across 440 test windows. The lowest cosine similarity was 0.9999998. On clean three-second windows, the 95th-percentile latency was 71.5 ms on CPU and 39.4 ms with Core ML. A provider probe confirmed Core ML execution. This identifies the provider and leaves its hardware choices to Core ML.

## Qualify automatic names

Automatic naming requires a passing holdout evaluation for the exact embedding model and saved voice library. Repeat the evaluation whenever you add, remove or change an enrolled voice or sample. Keep the dataset and report on your device. Both hold biometric data or identifiers associated with voice samples.

### Prepare the dataset

- Use the schema in `crates/speakers/src/qualification.rs`. Set `schemaVersion` to `1`. Provide `corpusName`, `labelsConfirmedByUser`, `method`, `embeddingModelSha256`, `threshold`, `runnerUpMargin`, `enrollment` and `trials`. Put the local `people.json` registry under `enrollment`.
- Generate vectors for enrollment and trials with the same model and preprocessing. Label the held-out recordings by hand. Keep entire meeting sessions separate. Never use recordings from the same session for both enrollment and testing.
- Give each trial an `id`, `sessionId`, `expectedPersonId`, `embedding`, `startMs`, `endMs`, `containsOverlap`, `overlapDetected` and `audioSource`. Set `expectedPersonId` to `null` for unenrolled speakers and overlapping voices. Mark detected overlap separately from the human label.
- Use at least two seconds per trial. Ranges on the same recording and audio source must not overlap. Include at least three enrolled people, two test sessions per person and 30 correct trials per person. The evaluation needs at least 300 correctly accepted known trials, 300 unknown trials and 30 simultaneous-speech trials. At least ten simultaneous-speech trials must go unflagged by the detector.
- Use separate development clips to choose the similarity threshold and runner-up margin. Keep them fixed for the held-out test.

### Run the evaluation

Use `voice-match-qualification.json` next to Sonafolio’s `settings.json` if you want the app to apply the result. To inspect the report first, write it elsewhere.

On macOS, invoke the executable inside the app bundle.

```sh
/Applications/Sonafolio.app/Contents/MacOS/sonafolio-desktop \
  --evaluate-voices ./voice-holdouts.json ./voice-match-qualification.json
```

On Windows, run from the folder containing the desktop executable. PowerShell can wait for the executable and read its exit code.

```powershell
$dataset = (Resolve-Path .\voice-holdouts.json).Path
$report = Join-Path (Get-Location) 'voice-match-qualification.json'
$process = Start-Process -FilePath '.\sonafolio-desktop.exe' -Wait -PassThru `
  -ArgumentList @('--evaluate-voices', ('"{0}"' -f $dataset), ('"{0}"' -f $report))
$process.ExitCode
```

Exit code **0** means the evaluation passed. **2** means it completed below the acceptance criteria. **1** means the app could not evaluate the dataset or save the report.

The one-sided 95% Wilson lower bounds must meet 99% precision and 80% recall. The unknown false-accept upper bound must be at most 1%. Every overlap trial must be rejected. The report includes the counts, holdout support and fingerprints for the model, enrollment and dataset.

In **Split speakers**, enable **Use qualified known voices for this review**. Run speaker detection, check the names and select **Confirm** to save. Keeping a sample for future meetings is a separate choice. Qualification applies to fresh, unpinned labels with enough speech and no competing-speaker overlap, existing name or named participant candidate. Older clusters without overlap evidence stay in manual review.
