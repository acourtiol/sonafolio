# LocalScribe Chrome meeting capture

This Manifest V3 companion captures a user-selected region of one Google Meet or Teams web tab. It sends bounded JPEG frames over Chrome native messaging into the active LocalScribe notebook. Manual pinning and optional stable-slide change detection are supported. Visible control labels can provide optional microphone/presentation hints. Explicitly enabling tab audio supplies the recorder's single remote audio stream.

## Install for development

1. Publish `src/LocalScribe.BrowserHost` on Windows with `dotnet publish src/LocalScribe.BrowserHost -c Release -r win-x64 --self-contained true -p:PublishSingleFile=true`. Keep the published host in a stable directory.
2. Open `chrome://extensions`, enable Developer mode, select **Load unpacked** and choose `browser/chrome`. The bundled public manifest key fixes its ID to `dpcehelioamjefefinbbbmmglebpobae`.
3. Run `pwsh tools/install-browser-bridge.ps1 -HostDirectory <publish-directory>`. This registers a per-user Chrome native host and writes its exact extension-origin allow-list alongside the executable. Packaged apps can invoke `BrowserBridgeRegistration.Register()` from their setup button. It returns the bundled extension folder for Chrome's picker.
4. Start a LocalScribe recording and copy the notebook's pairing code. Open the Meet meeting or Teams web call and click the extension action. Enter the code and choose Slides only, Tab audio only — no images, or Slides + tab audio. For slides, preview the tab, select the presentation region and confirm it. Audio-only starts without any video track, preview or crop.
5. Select **Save slide now** or enable automatic changes. Keep the companion window open. The browser's capture indicator and an in-tab LocalScribe indicator show capture. Stop ends this tab’s selected capture modes. Microphone recording continues in LocalScribe.

## Optional isolated tab audio

Select **Chrome meeting tab** as the console's remote audio target before starting a recording to exclude system audio from its beginning. In the extension, choose **Tab audio only — no images** or **Slides + tab audio** before starting. Choose the same playback headset as your meeting. Chrome speaker-selection support and previously granted output access determine which devices can be offered. The extension supports explicit Windows-default output selection and a separately enabled fallback when the chosen headset disconnects.

The companion shows whether this tab’s sound is arriving, is quiet or has stopped delivering packets. Sustained quiet gives conditional playback/reconnect guidance; it can also mean nobody is speaking and never triggers a source switch.

The app switches its remote recorder to the browser source before tab audio is accepted. Chrome suppresses the tab's normal playback during capture, so the extension routes that audio to the chosen output while a WebAudio worklet sends mono 16 kHz PCM16 packets to LocalScribe. The microphone stays in the app. Slides-only capture remains the default. Audio-only never requests video or samples slide frames.

Current apps negotiate 50 ms PCM packets; old apps/extensions retain 200 ms compatibility. Stop discards unsent packets and the incomplete tail rather than flushing after consent is revoked. This bounds the encoder tail below 50 ms (legacy: 200 ms); in-flight IPC and device buffers add a separate ending uncertainty.

Pausing, navigation, closing the companion, native disconnection or transport backpressure stops tab audio. The app keeps the browser-only remote scope and waits for explicit pairing again. It never switches to system audio on browser loss. Stopping tab capture restores Chrome's regular playback path. Switching to system mix or another app remains an explicit console action.

The host must be republished for app runtime upgrades. Register the manifest again when its directory changes. To unregister use the same install command with `-Uninstall`.

Chrome supports this unpacked extension through its Developer mode **Load unpacked** flow. Native-host registration prepares the app connection. The user must also load the extension directory. A Chrome Web Store release requires publication and alignment of its assigned extension identity with the bundled manifest key and native allow-list. [Chrome installation guide](https://developer.chrome.com/docs/extensions/get-started/tutorial/hello-world#load-unpacked).

## Capture boundaries

- The action grants access only to the selected meeting tab. The extension requests no persistent host permissions and has no static content scripts.
- `tabCapture` binds the stream to that exact tab. Slide-only mode preserves existing audio routing. Optional tab audio replaces the remote recorder only after explicit enablement. Only the confirmed crop is sent, at most 1280 × 960 pixels and 512 KiB per image.
- Manual pinning captures immediately. Automatic capture compares low-resolution crop signatures, requires two stable samples one second apart, and skips near-identical slides. Dynamic content can require manual pins.
- Pairing binds a random token to the current session and exact meeting URL. Pausing invalidates pairing. Navigation/reload or closing the meeting/companion window stops capture. Resuming and a new recording require pairing again.
- The app supplies its recording clock and image paths. The browser sends the first stable frame's age, bounded to five seconds, so confirmation sampling does not shift a slide's first appearance. Browser content has no filesystem path input. Same-user named-pipe transport and bounded reads keep browser failure independent of the audio pipeline.
- Optional hints reflect visible control labels and can be inaccurate when meeting UI changes. No chat or transcript scraping occurs. FR/EN control labels are recognized.

## Verification

Run `node --test browser/chrome/capture.test.js browser/chrome/capture-page.test.js` and the app's `BrowserMeetingBridgeTests` on Windows. Complete a real Meet and Teams web smoke test with capture, selected crop, slide change, pin, pause/resume, tab navigation, app exit and an ongoing audio recording. Browser UI behavior needs that manual validation.

Also test tab audio against a second unrelated playing tab, headset output selection/unplug, a pause while enabling, two companion windows, and stop/resume. Assert the retained remote file contains only meeting-tab sound, playback remains audible on the selected headset, and reconnect requires consent. The deterministic suites cover PCM resampling, ordering, timestamps, stale tokens, queued invalidation and the controller's prohibition on automatic system-audio fallback.

### Isolated browser qualification

The browser smoke generates synthetic tones that may be audible even when a null output is requested. Run it only with explicit playback authorization: `node browser/chrome/tests/smoke.mjs --allow-audio` on Linux/WSL with Node 22+, Python 3 and agent-browser installed. It creates a temporary Chromium testing profile, maps synthetic Meet and Teams calls through local CDP responses, blocks external DNS, and registers a native protocol fixture only inside that profile. The harness requests a null output, which is not an acoustic isolation guarantee. It exercises the real extension action, permissions, tabCapture stream, crop, equal-brightness slide color changes, manual pinning, PCM transport, playback state, navigation, leaving, pause, fresh pairing and stop. It compares a 440 Hz meeting tone against an unrelated tab's 880 Hz tone and reports duration/alignment measurements.

The protocol peer in this browser smoke is a Python test fixture. Production C# native-host origin validation, named-pipe transport and recorder routing have separate Windows tests. Physical headset switching and a real one-hour meeting require Windows qualification. Pass `--keep` to retain synthetic images, PCM and event logs for inspection. Regular browser profiles and Windows native-host registry entries are untouched.

Run `dotnet run --project tools/BrowserBridgeSmoke -c Release -- <published-host-exe>` on Windows for actual C# host-to-bridge named-pipe checks against a temporary session. Run `dotnet run --project tools/ScreenCaptureSmoke -c Release` for a synthetic Windows.Graphics.Capture window check. Measured results and qualification limits are recorded in [the qualification notes](tests/QUALIFICATION.md).
