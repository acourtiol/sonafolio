# Qualify automatic speaker names

Saved voices remain suggestions until a manually labelled evaluation passes. A qualification applies to its exact embedding model, method and saved-person pool. Adding, removing or changing enrollments requires evaluation again.

For the models Sonafolio downloads for speaker detection and voice matching, see [Speaker detection and names](local-engines.md#speaker-detection-and-names).

Run the app's local evaluation command with a JSON dataset and an output path.

```powershell
sonafolio-desktop.exe --evaluate-voices .\voice-holdouts.json 'C:\your-storage-root\voice-match-qualification.json'
```

The repository also includes `tools/evaluate-voices.ps1`. Its `AppPath`, `DatasetPath` and `ReportPath` parameters run the GUI executable as a headless child, wait for completion and return its exit code in PowerShell.

Exit code 0 means the policy qualified, 2 means the evaluation completed below the acceptance thresholds, and 1 means the input could not be evaluated. In **Split speakers**, enable **Use qualified known voices for this review** and run diarisation. Review proposed names and select **Confirm** to save. Saving a voice sample for future meetings is a separate choice.

## Dataset

Use the camelCase fields of `VoiceMatchEvaluationSet`. Supply `schemaVersion` 1, a `corpusName`, `labelsConfirmedByUser` true, the exact embedding `method`, the ONNX file's `embeddingModelSha256`, fixed `threshold` and `runnerUpMargin`, an `enrollment` object in the existing people.json format, and a `trials` array.

Each trial contains `id`, `sessionId`, `expectedPersonId`, `embedding`, `startMs`, `endMs`, `containsOverlap`, `overlapDetected` and `audioSource`. Use the same embedding model and preprocessing for enrollment and holdouts. Human annotators provide identity and overlap labels. `expectedPersonId` is null for unknown voices and overlapping speech. `overlapDetected` records the detector's observation, independently of the human overlap label.

Enrollment and test sessions must be disjoint. Test audio ranges must be at least two seconds and cannot overlap within the same session/source. Include at least three known identities, two test sessions per identity, 300 correctly accepted known trials, 300 unknown trials and 30 overlap trials. At least ten overlap trials must be unflagged by the detector, so the matcher must reject them on its own evidence. Each known identity needs at least 30 correct trials.

Qualification requires precision of at least 99%, recall of at least 80%, and one-sided 95% Wilson lower bounds meeting those same thresholds. The unknown false-accept upper bound must be at most 1%. Every overlap trial must be rejected. Freeze thresholds before evaluating the holdout set. Use separate development data for tuning.

The report records counts, support, session separation, dataset digest, enrollment fingerprint and model fingerprint. Repeated segments from one recording and synthetic vectors provide limited evidence about real meetings. The automated test suite uses synthetic vectors to check the evaluator's arithmetic and rejection rules. It supplies no production qualification report.

Automatic names apply only to fresh, unpinned clusters with sufficient speech, no detected competing-speaker overlap and no existing name or named participant candidate. Hydrated legacy clusters lack overlap evidence and continue through manual review.
