# Chrome meeting companion

The Manifest V3 side panel keeps private notes, preparation, live transcript, recap and questions beside the meeting. It works with Google Meet, Teams web and Zoom Web App. Connect to the local desktop app once per Chrome profile. A deliberate Start chooses the tab and capture mode. The classic capture window remains available for earlier compatible versions.

For installation and recording steps, see the [Chrome companion guide](https://sonafolio.acourtiol.com/docs/chrome-capture/).

## Tab audio transport

The companion shows whether tab audio is arriving, quiet or stalled. Sustained quiet prompts you to check playback or reconnect if people are speaking. Silence never switches the audio source.

The app switches its remote recorder to the browser source before it accepts tab audio. Chrome suppresses normal playback during capture, so the extension routes the sound to the selected output and sends mono 16 kHz PCM16 packets to Sonafolio. The app records the microphone separately. Audio-only is the default in the side panel and does not request video or sample slides.

Current versions negotiate 50 ms PCM packets. Older app and extension versions retain 200 ms compatibility. Stop discards unsent packets and the incomplete encoder tail after consent ends. The encoder tail is under 50 ms with the current protocol and 200 ms for older clients. IPC and device buffers can add separate delay.

Pausing, leaving or navigating away from the call, native disconnection, or transport backpressure stops tab audio. The offscreen document keeps capture active when the Chrome side panel closes. The app waits for you to pair again and never switches to system audio if the browser disconnects. Stopping tab capture restores regular Chrome playback. Switching to system audio or another app requires an explicit action in the desktop app.

Desktop builds configured with a published Chrome Web Store ID open that listing and trust its extension ID. [Store listing materials](STORE.md)

## Capture boundaries

- The action grants access only to the selected meeting tab. The extension requests no persistent host permissions and has no static content scripts.
- `tabCapture` binds the stream to that exact tab. Slide-only mode preserves existing audio routing. Optional tab audio replaces the remote recorder only after explicit enablement. Only the confirmed crop is sent, at most 1280 × 960 pixels and 512 KiB per image.
- Manual pinning captures immediately. Automatic capture compares low-resolution crop signatures, requires two stable samples one second apart, and skips near-identical slides. Dynamic content can require manual pins.
- Pairing binds a random token to the current session and exact meeting URL. Pausing invalidates pairing. Navigation, reload or closing the meeting tab stops capture. Resume in the panel requests a fresh binding to the same tab and mode.
- The app supplies its recording clock and image paths. The browser sends the first stable frame's age, bounded to five seconds, so confirmation sampling does not shift a slide's first appearance. Browser content has no filesystem path input. Same-user named-pipe transport and bounded reads keep browser failure independent of the audio pipeline.
- Optional hints reflect visible control labels and can be inaccurate when meeting UI changes. No chat or transcript scraping occurs. FR/EN control labels are recognized.

## Verification

Run `node --test browser/chrome/capture.test.js browser/chrome/capture-page.test.js` and `cargo test --locked -p sonafolio-browser-bridge`. Complete real Meet, Teams web and Zoom Web App smoke tests with capture, selected crop, slide change, pin, pause/resume, tab navigation, app exit and an ongoing audio recording. Browser UI behavior needs that manual validation.

Also test tab audio while another tab plays sound, headset output selection and removal, pausing during enablement, two companion windows, and stop/resume. Check that the retained recording contains only meeting-tab audio, playback stays audible on the selected headset, and reconnect requires approval. Automated tests cover PCM resampling, packet order, timestamps, stale tokens, queued-message invalidation and the rule against automatic system-audio fallback.

### Isolated browser qualification

Run `xvfb-run -a node browser/chrome/tests/smoke.mjs --companion-silent` on Linux with Chrome and agent-browser. This fixture uses silent tab media and a temporary browser profile to check the side panel, private note acknowledgement, transcript links, capture while closed, pause, resume and stop.

The browser smoke generates synthetic tones. A null output alone does not ensure they remain inaudible. Run `node browser/chrome/tests/smoke.mjs --allow-audio` only after verifying that the audio server and route are private. The harness creates a temporary Chromium profile and fixture pages, blocks external DNS, and registers a native messaging fixture inside that profile. `--private-pulse` selects a PulseAudio socket but does not check whether that server or sandbox is isolated. The smoke exercises permissions, tab capture, crops, slide changes, manual pins, PCM transport, playback state, navigation, pause, reconnect and stop. It compares a 440 Hz meeting tone with an unrelated tab's 880 Hz tone.

Run `node browser/chrome/tests/smoke.mjs --slides-silent` on macOS, or under Xvfb on Linux, to verify tab video, crop confirmation, changed slides and manual pins. Windows CI uses a disposable registry entry and the frozen fixture. The browser smoke uses a Python native host fixture. Pass `--keep` to retain synthetic images, PCM and event logs. See the [qualification notes](tests/QUALIFICATION.md) for results and open checks.
