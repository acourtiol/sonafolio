# Chrome meeting capture

The Manifest V3 extension captures a selected area from one Google Meet or Microsoft Teams web tab and sends bounded JPEG frames to the active Sonafolio notebook. You can pin frames or save stable slide changes automatically. If enabled, visible meeting controls provide optional microphone and presentation hints. Tab audio is an additional recording source that must be selected and approved.

## Install the unpacked extension

1. In the packaged desktop app, choose **Add to Chrome…** during setup, when choosing **Chrome meeting tab**, or under **Settings → Connections**. This registers the native host, copies the extension folder path, and opens Chrome’s extensions page when Chrome is available. If it does not open, visit `chrome://extensions` in Google Chrome.
2. Turn on **Developer mode** and choose **Load unpacked**. In the folder picker, open its location field with **Ctrl+L** on Linux, **Alt+D** on Windows, or **⌘⇧G** on macOS. Paste the copied path and confirm **Open** or **Select Folder**. Chrome requires these steps for an unpacked extension. You can copy the path again in Sonafolio.
3. Start a recording in Sonafolio, join your Meet or Teams web call, and click the Sonafolio extension on that tab. Choose presentation, tab audio, or both, and approve that exact request in Sonafolio. The companion displays connection status. Older versions can use the pairing-code option instead.
4. For slides, preview the tab, select the presentation region, and confirm it. Save a frame or enable automatic changes. Keep the companion window open while capturing; stopping it leaves the microphone recording in Sonafolio.

The extension remembers the last capture mode that connected successfully in this Chrome profile. Each new meeting still needs approval. Headset and fallback choices are optional and are not saved.

## Optional isolated tab audio

Select **Chrome meeting tab** as the remote audio source before recording starts to exclude system audio from the beginning. In the extension, choose **Tab audio only — no images** or **Slides + tab audio**. Choose the headset you use for the meeting. Available output choices depend on Chrome's speaker-selection support and previously granted access. Windows can use its default output, with an optional fallback if the selected headset disconnects.

The companion shows whether tab audio is arriving, quiet or stalled. Sustained quiet prompts you to check playback or reconnect if people are speaking. Silence never switches the audio source.

The app switches its remote recorder to the browser source before it accepts tab audio. Chrome suppresses normal playback during capture, so the extension routes the sound to the selected output and sends mono 16 kHz PCM16 packets to Sonafolio. The app records the microphone separately. Slides-only remains the default. Audio-only does not request video or sample slides.

Current versions negotiate 50 ms PCM packets. Older app and extension versions retain 200 ms compatibility. Stop discards unsent packets and the incomplete encoder tail after consent ends. The encoder tail is under 50 ms with the current protocol and 200 ms for older clients. IPC and device buffers can add separate delay.

Pausing, navigation, closing the companion, native disconnection or transport backpressure stops tab audio. The app waits for you to pair again and never switches to system audio if the browser disconnects. Stopping tab capture restores regular Chrome playback. Switching to system audio or another app requires an explicit action in the desktop app.

If you move the desktop app, choose **Add to Chrome…** again so the native host registration points to the new location.

Chrome supports the bundled extension through **Developer mode → Load unpacked**. Desktop builds configured with a published Chrome Web Store ID open that listing and trust its extension ID. See [store listing materials](STORE.md). [Chrome installation guide](https://developer.chrome.com/docs/extensions/get-started/tutorial/hello-world#load-unpacked)

## Capture boundaries

- The action grants access only to the selected meeting tab. The extension requests no persistent host permissions and has no static content scripts.
- `tabCapture` binds the stream to that exact tab. Slide-only mode preserves existing audio routing. Optional tab audio replaces the remote recorder only after explicit enablement. Only the confirmed crop is sent, at most 1280 × 960 pixels and 512 KiB per image.
- Manual pinning captures immediately. Automatic capture compares low-resolution crop signatures, requires two stable samples one second apart, and skips near-identical slides. Dynamic content can require manual pins.
- Pairing binds a random token to the current session and exact meeting URL. Pausing invalidates pairing. Navigation/reload or closing the meeting/companion window stops capture. Resuming and a new recording require pairing again.
- The app supplies its recording clock and image paths. The browser sends the first stable frame's age, bounded to five seconds, so confirmation sampling does not shift a slide's first appearance. Browser content has no filesystem path input. Same-user named-pipe transport and bounded reads keep browser failure independent of the audio pipeline.
- Optional hints reflect visible control labels and can be inaccurate when meeting UI changes. No chat or transcript scraping occurs. FR/EN control labels are recognized.

## Verification

Run `node --test browser/chrome/capture.test.js browser/chrome/capture-page.test.js` and `cargo test --locked -p sonafolio-browser-bridge`. Complete a real Meet and Teams web smoke test with capture, selected crop, slide change, pin, pause/resume, tab navigation, app exit and an ongoing audio recording. Browser UI behavior needs that manual validation.

Also test tab audio while another tab plays sound, headset output selection and removal, pausing during enablement, two companion windows, and stop/resume. Check that the retained recording contains only meeting-tab audio, playback stays audible on the selected headset, and reconnect requires approval. Automated tests cover PCM resampling, packet order, timestamps, stale tokens, queued-message invalidation and the rule against automatic system-audio fallback.

### Isolated browser qualification

The browser smoke generates synthetic tones. A null output alone does not ensure they remain inaudible. Run `node browser/chrome/tests/smoke.mjs --allow-audio` only after verifying that the audio server and route are private. The harness creates a temporary Chromium profile and fixture pages, blocks external DNS, and registers a native messaging fixture inside that profile. `--private-pulse` selects a PulseAudio socket but does not check whether that server or sandbox is isolated. The smoke exercises permissions, tab capture, crops, slide changes, manual pins, PCM transport, playback state, navigation, pause, reconnect and stop. It compares a 440 Hz meeting tone with an unrelated tab's 880 Hz tone.

The browser smoke uses a Python native host fixture. Pass `--keep` to retain synthetic images, PCM and event logs. See the [qualification notes](tests/QUALIFICATION.md) for results and open checks.
