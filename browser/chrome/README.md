# Sonafolio Chrome meeting capture

This Manifest V3 companion captures a user-selected region of one Google Meet or Teams web tab. It sends bounded JPEG frames over Chrome native messaging into the active Sonafolio notebook. Manual pinning and optional stable-slide change detection are supported. Visible control labels can provide optional microphone/presentation hints. Explicitly enabling tab audio supplies the recorder's single remote audio stream.

## Install the pilot

1. In the packaged desktop app, choose **Add to Chrome…** during setup, when choosing **Chrome meeting tab**, or under **Settings → Connections**. This registers the native host, copies the extension folder path, and opens Chrome’s extensions page when Chrome is available. If it does not open, visit `chrome://extensions` in Google Chrome.
2. Turn on **Developer mode** and choose **Load unpacked**. In the folder picker, open its location field with **Ctrl+L** on Linux, **Alt+D** on Windows, or **⌘⇧G** on macOS; paste the copied path and press Enter. Confirm **Open** or **Select Folder**. Chrome requires these gestures for an unpacked pilot. You can copy the path again in Sonafolio.
3. Start a recording in Sonafolio, join your Meet or Teams web call, and click the Sonafolio extension on that tab. Choose presentation, tab audio, or both, and approve that exact request in Sonafolio. The companion displays connection status. Older versions can use the pairing-code option instead.
4. For slides, preview the tab, select the presentation region, and confirm it. Save a frame or enable automatic changes. Keep the companion window open while capturing; stopping it leaves the microphone recording in Sonafolio.

The companion remembers only the last mode that connected successfully in this Chrome profile. Every new connection still needs approval. Headset and fallback settings are optional and are not remembered.

## Optional isolated tab audio

Select **Chrome meeting tab** as the console's remote audio target before starting a recording to exclude system audio from its beginning. In the extension, choose **Tab audio only — no images** or **Slides + tab audio** before starting. Choose the same playback headset as your meeting. Chrome speaker-selection support and previously granted output access determine which devices can be offered. The extension supports explicit Windows-default output selection and a separately enabled fallback when the chosen headset disconnects.

The companion shows whether this tab’s sound is arriving, is quiet or has stopped delivering packets. Sustained quiet gives conditional playback/reconnect guidance; it can also mean nobody is speaking and never triggers a source switch.

The app switches its remote recorder to the browser source before tab audio is accepted. Chrome suppresses the tab's normal playback during capture, so the extension routes that audio to the chosen output while a WebAudio worklet sends mono 16 kHz PCM16 packets to Sonafolio. The microphone stays in the app. Slides-only capture remains the default. Audio-only never requests video or samples slide frames.

Current apps negotiate 50 ms PCM packets; old apps/extensions retain 200 ms compatibility. Stop discards unsent packets and the incomplete tail rather than flushing after consent is revoked. This bounds the encoder tail below 50 ms (legacy: 200 ms); in-flight IPC and device buffers add a separate ending uncertainty.

Pausing, navigation, closing the companion, native disconnection or transport backpressure stops tab audio. The app keeps the browser-only remote scope and waits for explicit pairing again. It never switches to system audio on browser loss. Stopping tab capture restores Chrome's regular playback path. Switching to system mix or another app remains an explicit console action.

If you move the desktop app, choose **Add to Chrome…** again so the native host registration points to the new location.

Chrome supports the bundled pilot through **Developer mode → Load unpacked**. Desktop builds configured with a published Chrome Web Store ID open the public listing and trust that specific ID alongside the existing pilot. Instructions and listing materials for the publisher are in [STORE.md](STORE.md). [Chrome installation guide](https://developer.chrome.com/docs/extensions/get-started/tutorial/hello-world#load-unpacked)

## Capture boundaries

- The action grants access only to the selected meeting tab. The extension requests no persistent host permissions and has no static content scripts.
- `tabCapture` binds the stream to that exact tab. Slide-only mode preserves existing audio routing. Optional tab audio replaces the remote recorder only after explicit enablement. Only the confirmed crop is sent, at most 1280 × 960 pixels and 512 KiB per image.
- Manual pinning captures immediately. Automatic capture compares low-resolution crop signatures, requires two stable samples one second apart, and skips near-identical slides. Dynamic content can require manual pins.
- Pairing binds a random token to the current session and exact meeting URL. Pausing invalidates pairing. Navigation/reload or closing the meeting/companion window stops capture. Resuming and a new recording require pairing again.
- The app supplies its recording clock and image paths. The browser sends the first stable frame's age, bounded to five seconds, so confirmation sampling does not shift a slide's first appearance. Browser content has no filesystem path input. Same-user named-pipe transport and bounded reads keep browser failure independent of the audio pipeline.
- Optional hints reflect visible control labels and can be inaccurate when meeting UI changes. No chat or transcript scraping occurs. FR/EN control labels are recognized.

## Verification

Run `node --test browser/chrome/capture.test.js browser/chrome/capture-page.test.js` and `cargo test --locked -p localscribe-browser-bridge`. Complete a real Meet and Teams web smoke test with capture, selected crop, slide change, pin, pause/resume, tab navigation, app exit and an ongoing audio recording. Browser UI behavior needs that manual validation.

Also test tab audio against a second unrelated playing tab, headset output selection/unplug, a pause while enabling, two companion windows, and stop/resume. Assert the retained remote file contains only meeting-tab sound, playback remains audible on the selected headset, and reconnect requires consent. The deterministic suites cover PCM resampling, ordering, timestamps, stale tokens, queued invalidation and the controller's prohibition on automatic system-audio fallback.

### Isolated browser qualification

The browser smoke generates synthetic tones that may be audible even when a null output is requested. Run it only with explicit playback authorization: `node browser/chrome/tests/smoke.mjs --allow-audio` on Linux/WSL with Node 22+, Python 3 and agent-browser installed. It creates a temporary Chromium testing profile, maps synthetic Meet and Teams calls through local CDP responses, blocks external DNS, and registers a native protocol fixture only inside that profile. The default harness requests ALSA's null output, which is not an acoustic isolation guarantee. `--private-pulse` omits that ALSA override and requires `PULSE_SERVER` to name a Unix socket; use it only inside a separately verified sandbox with a private null-only PulseAudio server. The flag does not establish that server's privacy. The smoke exercises the real extension action, permissions, tabCapture stream, crop, equal-brightness slide color changes, manual pinning, PCM transport, playback state, navigation, leaving, pause, fresh pairing and stop. It compares a 440 Hz meeting tone against an unrelated tab's 880 Hz tone and reports duration/alignment measurements.

The browser smoke uses a Python native host fixture. Pass `--keep` to retain synthetic images, PCM, and event logs for inspection. See the [qualification notes](tests/QUALIFICATION.md) for historical results and limitations.
