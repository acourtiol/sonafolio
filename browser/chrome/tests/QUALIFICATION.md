# Synthetic capture qualification

Verified on 1 December 2026 using isolated test windows and profiles. The browser run used Chrome for Testing 150.0.7871.46 on Linux/WSL and an ALSA null output. Regular Chrome profiles, real meetings and Windows native-host registry entries were untouched.

## Browser extension

This runner generates tones and now requires explicit playback authorization: `node browser/chrome/tests/smoke.mjs --allow-audio`. Add `--keep` to inspect its temporary synthetic JPEG, PCM and protocol logs.

| Scenario | Observed result |
| --- | --- |
| Meet meeting URL, slide-only capture | Real extension action and active-tab grant, native pairing, preview, pointer crop, two automatic slides, one manual pin, navigation stops capture |
| Teams web `/v2/`, optional tab audio | Same slide flow, 36 ordered PCM packets covering 7.2 seconds, leave-call control removal stops capture |
| Meet audio pause | 35 ordered packets covering 7.0 seconds, paused response stops capture and rejects further packets |
| Fresh pairing after pause, same session ID | 36 packets covering 7.2 seconds, explicit Stop ends capture |

The saved crop was 500 × 504 pixels in all four cases. Pixel inspection found zero magenta pixels from the synthetic private area outside the selected presentation. The fixture selects visible preview coordinates, accounting for Chrome's tab-capture letterboxing. No image was transmitted before crop confirmation.

Automatic slide age was 997–1002 ms, representing the first of two stable samples. The browser sends that age for subtraction from the app's recording clock. The rendered change used two substantially different hues with nearly equal grayscale brightness. This exposed and fixed grayscale-only change detection in the browser and native Teams paths.

Audio packets arrived with capture ages of 0–23 ms. Over each 7.0–7.2 second segment, arrival-clock drift was between −20.4 and −11.5 ms. Captured 440 Hz meeting tone amplitude was 0.185–0.196. The unrelated tab's 880 Hz component was 0.0000029–0.0000362. Playback remained active and advancing on the selected default/null test sink.

PCM duration differed from the live playback clock by 40–210 ms. PCM is transported in 200 ms chunks. These measurements include a pending chunk and do not establish final partial-packet flushing when the recorder stops.

The browser peer is a profile-scoped Python fixture implementing the bounded protocol. This run exercises actual Chrome extension permissions, tabCapture, WebAudio, native messaging and UI interactions.

## Remaining qualification

Physical headset selection/unplug/default fallback, current stable desktop Chrome, actual Meet/Teams call UI changes, Windows browser-to-controller retained-audio endings and a one-hour live meeting remain release qualification tasks. This synthetic suite provides short-run evidence for the boundaries above. It does not establish one-hour live-call performance.

The packaged extension uses Chrome's supported Developer mode Load unpacked flow with a fixed public manifest key. Registering the native host prepares its app connection. A Chrome Web Store release requires publication and identity alignment with its assigned extension key and native allow-list. [Chrome's unpacked installation guide](https://developer.chrome.com/docs/extensions/get-started/tutorial/hello-world#load-unpacked).

## Audio-only enhancement — 1 December 2026

The extension now offers **Slides only / Diapositives uniquement** (unchanged default), **Tab audio only — no images / Audio de l’onglet uniquement — sans images**, and **Slides + tab audio / Diapositives + audio de l’onglet**. Audio-only requests `video: false`, skips preview/crop confirmation and image sampling, and retains exact-tab binding, visible call controls and explicit stop checks.

Twelve silent Node tests passed. These include executing the actual capture-page controller against hardware-free Chrome/WebAudio fakes, injecting deterministic nonzero PCM, asserting an audio-only request with no video or image output, checking continued playback routing setup, and rejecting packets injected after Stop. Encoder tests cover exact 50 ms packet conversion, legacy 200 ms compatibility and a 49.9375 ms unflushed tail. These checks do not substitute for a real Chrome audio-only stream.

The attempted real Chrome rerun passed slides-only crop/navigation and the first Teams and Meet slides+audio cases using negotiated 800-sample packets. Selected-tone amplitudes were 0.196 and 0.188, unrelated-tab components 0.0000372 and 0.0000168, capture ages 0–18 ms, and arrival-clock drift 4.0 and 0.54 ms. The subsequent fresh-pair slides+audio case failed: its second retained segment contained ordered packets but all samples were zero (RMS 0). Audio-only browser cases were **not reached**. The trace establishes silence at capture input/output; it does not identify whether Chrome source/playback state, the fixture or OS routing caused it. No reconnect fix or complete audio-only E2E pass is claimed.

The user reported audible sound during this run despite the requested ALSA null device. The run had exited, its isolated profile/browser was closed, and process inspection confirmed no associated browser, fixture or smoke process remained. No further tone runner was launched. A requested null sink is **not** an acoustic isolation guarantee. The browser runner now refuses to launch unless explicitly given `--allow-audio`; silent tests remain the default. Any future audio qualification requires separately authorized playback or a demonstrably private audio server with no physical/WSLg route.

`audio-ready` now advertises additive `audioPacketSamples: 800` for 50 ms packets. Absent or unknown capability retains the previous 3200-sample/200 ms path; new apps still accept old extensions. Stop/page-close discard unsent PCM and incomplete encoder tails instead of flushing after consent is revoked. Every received packet still requires the live binding, session, sequence and sample offset. The encoder tail is less than 50 ms (legacy: 200 ms); a downsampling fraction adds less than one 16 kHz sample. In-flight IPC, browser/device buffers and stop-message propagation remain separate ending uncertainty. This does not claim zero-loss endings or immediate recall of a packet already sent before Stop. App pause/token revocation continues to reject subsequent delivery.

Remaining checks: actual Chrome Meet/Teams audio-only E2E, the silent reconnect finding, real Windows retained-audio endings and physical headset routing. Existing slides+audio and legacy packet paths remain available; there is no fallback to system audio on browser loss.


The capture page now shows input activity separately from its capture/binding status: waiting for this tab’s sound, receiving sound, sustained quiet, missing packets, and stopped. Ten seconds of quiet provides conditional reconnect guidance (“if people are speaking”) rather than classifying silence as a fault. A two-second packet gap reports a transport wait. These indicators use only transient PCM peak checks and timestamps, retain no samples and never change source. Existing one-second exact-tab/native status checks and bounded native-response timeouts still stop capture on navigation, pause, binding loss or disconnect. Silent deterministic tests cover waiting → receiving → quiet → stalled transitions and stopped-state rejection. This visual feedback exposes the observed risk; it does not prove or repair the unresolved Chrome reconnect source silence.
