# Chrome capture qualification

The runs recorded here use synthetic calls. See the [companion README](../README.md#verification) for the test procedure.

## In-call companion

Chrome 151 on macOS passed the silent side-panel fixture and the slide fixture. Each synthetic Meet, Teams Web and Zoom Web call produced two changed slides and a manual pin. The native peer was a fixture. The compiled macOS app was separately tested for origin filtering and message framing.

Chrome 158 on Linux passed the silent side-panel fixture. It opened from the toolbar, used the first-time trust action, started selected-tab PCM, acknowledged a private note, and navigated from a recap citation to the transcript. Closing and reopening the panel preserved the stream and note. Pause and Stop released the offscreen document. Resume reconnected the original tab. A separate Zoom Web App route fixture checked navigation revocation.

Under Xvfb, the production native host launched the desktop app from a cold start and received a request to approve the browser profile. A separate local assistant test used llama.cpp and Qwen3 4B on CPU to recap and answer questions about synthetic meeting text.

## Browser extension

The December 2026 browser run covered slide capture, crop confirmation, manual pinning, navigation, pause and reconnect, Teams and Meet tab audio, audio-only mode, and older 200 ms packet compatibility. A selected 440 Hz tone reached the recording. The unrelated tab’s 880 Hz component stayed below 0.000029 in the successful runs. The reconnect run contained 143 ordered packets over 7.15 seconds. Audio-only produced no slide images. Measured capture age stayed under 12 ms and arrival-clock drift stayed within 14 ms in that run.

The earlier reconnect attempt recorded a silent segment. A later null-only audio server run passed, but the result does not establish a cause for the earlier silence or cover every browser and operating-system route. A fresh attempt using the committed private Pulse option stopped before Chrome opened. That option selects a Pulse socket. The caller must independently verify that the server, sandbox and route have no physical or shared audio output.

Stop and page close discard unsent PCM and incomplete encoder tails after consent ends. Current 50 ms packet negotiation and the older 200 ms path are covered. Browser, IPC, playback and device buffers have separate timing. These measurements do not establish zero-loss endings.

## Speaker cues

The browser fixture and DOM tests cover English and French cues, shared accounts, simultaneous speakers, room tiles, hidden controls, pins, spotlights and decoy text. A synthetic end-to-end cue run accepted a speaker until a second speaker appeared, then stopped the attribution interval. This tests the fixture and app behavior. Meeting clients do not publish a versioned contract for their accessibility labels or DOM attributes. Client layout or language changes can remove a cue.

## Open checks

Validate the extension with current stable Chrome and real Meet, Teams and Zoom calls. Check physical headset selection and removal, Windows audio endings, macOS accessibility, real Teams window discovery, and a long recording. The synthetic runs establish short-duration behavior. Use a full-length call to check for slowdowns and dropped audio over time.

For Web Store releases, verify that the published extension ID matches the desktop host’s allow-list. [Store listing materials](../STORE.md)

### Commands

Run the deterministic suites without producing audio:

```sh
node --test browser/chrome/capture.test.js browser/chrome/capture-page.test.js
node --test browser/chrome/speaker-tiles.test.js
npm test --prefix browser/chrome
cargo test --locked -p sonafolio-browser-bridge -p sonafolio-recorder
```

The opt-in audio smoke requires a separately verified, private audio route. The `--private-pulse` option does not establish that containment on its own:

```sh
node browser/chrome/tests/smoke.mjs --private-pulse --allow-audio
```
