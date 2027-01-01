# Chrome meeting companion

Use the Chrome side panel to take private notes and see the transcript during a Google Meet, Teams web or Zoom Web App call. Pair each Chrome profile with the desktop app. Choose the meeting tab and capture mode when you start. Older compatible desktop builds may use the classic capture window.

For installation and recording steps, see the [Chrome companion guide](https://sonafolio.acourtiol.com/docs/chrome-capture/).

## Tab audio transport

The companion distinguishes silence from a stalled audio stream. If the panel reports silence while people are speaking, check tab playback and reconnect.

The desktop app changes the meeting audio source to the selected tab before it accepts audio packets. Chrome suppresses normal playback during capture, so the extension routes the sound to the selected output and sends mono 16 kHz PCM16 packets to Sonafolio. The app records the microphone separately. Audio-only is the default in the side panel and does not request video or sample slides.

Current versions negotiate 50 ms PCM packets. Older app and extension versions retain 200 ms compatibility. Stop discards unsent packets and the incomplete encoder tail after consent ends. The encoder tail is under 50 ms with the current protocol and 200 ms for older clients. IPC and device buffers can add separate delay.

Tab capture stops when you pause, leave the call or navigate away. A lost connection or a stalled transport also stops capture. The offscreen document keeps the stream running when you close the side panel. When capture stops, Chrome restores ordinary playback. Reconnect the tab or choose a different source in the desktop app.

Desktop builds configured with a published Chrome Web Store ID open that listing and trust its extension ID. [Store listing materials](STORE.md)

## Capture boundaries

- The action grants access only to the selected meeting tab. The extension requests no persistent host permissions and has no static content scripts.
- `tabCapture` binds the stream to that exact tab. Slide-only mode preserves existing audio routing. Optional tab audio replaces the remote recorder only after explicit enablement. Only the confirmed crop is sent, at most 1280 × 960 pixels and 512 KiB per image.
- Manual pinning captures immediately. Automatic capture compares low-resolution crop signatures, requires two stable samples one second apart, and skips near-identical slides. Dynamic content can require manual pins.
- Pairing binds a random token to the current session and exact meeting URL. Pausing invalidates pairing. Navigation, reload or closing the meeting tab stops capture. Resume in the panel requests a fresh binding to the same tab and mode.
- The app supplies its recording clock and image paths. The browser sends the first stable frame's age, bounded to five seconds, so confirmation sampling does not shift a slide's first appearance. Browser content has no filesystem path input. Same-user named-pipe transport and bounded reads keep browser failure independent of the audio pipeline.
- Optional hints reflect visible control labels and can be inaccurate when meeting UI changes. Sonafolio reads supported English and French control labels. It does not read chat or caption text.

## Verification

Run `npm test --prefix browser/chrome` and `cargo test --locked -p sonafolio-browser-bridge`. Before release, test real Meet, Teams web and Zoom Web App calls too. Cover selected-area capture, slide changes, manual pins, pausing and resuming, tab navigation and desktop app exit during a recording.

Also test tab audio while another tab plays sound, headset output selection and removal, pausing during enablement, two companion windows, and stop/resume. Check that the retained recording contains only meeting-tab audio, playback stays audible on the selected headset, and reconnect requires approval. Automated tests cover PCM resampling, packet order, timestamps, stale tokens, queued-message invalidation and the rule against automatic system-audio fallback.

### Isolated browser qualification

Run `xvfb-run -a node browser/chrome/tests/smoke.mjs --companion-silent` on Linux with Chrome and agent-browser. This fixture uses silent tab media and a temporary browser profile to check the side panel, private note acknowledgement, transcript links, capture while closed, pause, resume and stop.

The browser smoke generates synthetic tones. Verify that audio has no physical or shared output, even when using a null sink. Run `node browser/chrome/tests/smoke.mjs --allow-audio` only after verifying that the audio server and route are private. The harness creates a temporary Chromium profile and fixture pages, blocks external DNS, and registers a native messaging fixture inside that profile. `--private-pulse` selects a PulseAudio socket but does not check whether that server or sandbox is isolated. The smoke exercises permissions, tab capture, crops, slide changes, manual pins, PCM transport, playback state, navigation, pause, reconnect and stop. It compares a 440 Hz meeting tone with an unrelated tab's 880 Hz tone.

Run `node browser/chrome/tests/smoke.mjs --slides-silent` on macOS, or under Xvfb on Linux, to verify tab video, crop confirmation, changed slides and manual pins. Windows CI uses a disposable registry entry and the frozen fixture. The browser smoke uses a Python native host fixture. Pass `--keep` to retain synthetic images, PCM and event logs. See the [qualification notes](tests/QUALIFICATION.md) for results and open checks.
