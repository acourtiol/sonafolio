# Automatic runtime routing

Automatic speech, assistant and search routing prefers a qualified NPU, then a GPU, then the CPU. An accelerator can take longer and still leave CPU time for the browser, audio and webcam. The runtime, model, language and memory budget determine whether a route can run. Explicit engine and model choices stay in effect.

| Workload | Qualification |
| --- | --- |
| Live transcription | The measured live window must meet a real-time factor of 0.35 or less. |
| Final transcription | Check the measured runtime and memory fit. Use the model preference to compare routes on the same device tier. |
| Assistant generation | Check model fit and measured memory. Live companion requests have a 22-second attempt budget. A startup failure can use an independent CPU fallback. |
| Search embeddings | Check the runtime and memory fit. Verify vector compatibility before reusing a CPU-built index. |
| Speaker matching and diarization | Qualify provider execution and CPU parity separately for each workload. The voice probe allows 300 ms for three windows. Diarization allows up to twice the CPU probe time. |
| Slide OCR | Use a compatible native engine for the selected languages or use Tesseract. |

An uncalibrated installation uses the compatible trial order. Partial measurements qualify only the routes they cover. A Core ML label identifies the framework. Record separate device evidence before attributing a run to the Neural Engine or GPU.

The recording setup warns about insufficient memory or tested settings that cannot keep up with live captions. You can choose a smaller model or record audio and transcribe it later.

## Compare routes

Measure with the same model revision, audio and language for each route. Include process startup when the workload pays that cost. For live speech, use a fixture that switches languages. For diarization, check missed and overlapping speech. For embeddings, check vector compatibility with saved voices or the active index.

Test sustained capture with both audio tracks, the webcam and a browser call active. Compare frame drops, audio gaps, foreground input latency, time to first caption and resource use. Requalify after changing the runtime, model, driver or operating system. [Benchmark commands](local-runtime-benchmarks.md)

## Report a routing problem

Include the Sonafolio version, operating system, processor, accelerator, available memory, model and runtime. Record the expected and reported backends and whether fallback ran. Share redacted diagnostics and public or synthetic test media. [Open a Sonafolio issue](https://github.com/acourtiol/sonafolio/issues/new)
