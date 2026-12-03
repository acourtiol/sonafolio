# Synthetic capture qualification

Verified on 1 December 2026 using isolated test windows and profiles. The browser run used Chrome for Testing 150.0.7871.46 on Linux/WSL and an ALSA null output. The Windows process checks used .NET 11 and the actual production native host. Regular Chrome profiles, real meetings and Windows native-host registry entries were untouched.

The December 3 pilot added desktop approval and optional speaker-tile fixtures. Its test matrix covers the production native host and actual desktop recorder, Chromium DOM behavior, room and shared-account review, native Windows UI Automation, and the boundaries of those checks. [Meeting speaker evidence and qualification](../../../docs/reviews/meeting-speaker-evidence.md)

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

The browser peer is a profile-scoped Python fixture implementing the bounded protocol. This run exercises actual Chrome extension permissions, tabCapture, WebAudio, native messaging and UI interactions. Production Windows pipe and recorder behavior have separate checks below.

## Production Windows native messaging

Publish `src/LocalScribe.BrowserHost` as a self-contained single-file Windows executable, then run `dotnet run --project tools/BrowserBridgeSmoke -c Release -- <published-host-exe>`.

The smoke links the production bridge and PCM source, starts a temporary session and launches the actual C# native executable. It refuses to run when another bridge already owns the user's pipe. Nine process-level cases passed.

- Incorrect pairing code rejection, successful pairing and bound status over framed stdio and the same-user named pipe.
- JPEG transfer and persistence only under the temporary session, with a 4200 ms app clock and 125 ms frame age producing a 4075 ms evidence timestamp.
- Cross-URL request rejection.
- Explicit audio enablement, PCM delivery into `BrowserAudioCaptureSource` at 4000 ms and duplicate-packet rejection.
- Pause invalidating the token and resume requiring pairing again.
- New session rejecting an older process token and PCM.
- The actual executable refusing an unlisted extension origin without a protocol response.
- Bridge shutdown returning `app-unavailable` while the host remains responsive.

The deterministic application/core tests additionally cover PCM ordering and sample offsets, stale timestamps, old-source cleanup, invalidation while audio enablement awaits, and the controller's prohibition on automatic system-mix fallback for browser audio. The process smoke supplies a source directly and does not create a real meeting recording through the controller.

## Native Teams window capture

Run `dotnet run --project tools/ScreenCaptureSmoke -c Release` on Windows. The harness captures only a synthetic window it creates and verifies that the shipping Teams-only CLI rejects that process.

Real Windows.Graphics.Capture and hardware D3D11 passed crop confidentiality, equal-brightness hue changes, resize, minimize and closure scenarios. A 628-pixel preview produced a 251 × 189 crop with zero private magenta pixels. First cropped frame age was 105 ms and a rendered hue change arrived in 67 ms. Thirty static polls performed zero additional JPEG encodes. Only cropped JPEG bytes are persisted after confirmation.

Windows capture can stop producing frames for a static window. The app allows short no-frame pulses, clears pending automatic changes after 2500 ms of frame age and waits for fresh content before saving. It does not treat an arbitrarily old cached image as fresh evidence.

After warm-up, eight capture sessions retained approximately 16.1 MB and 30 handles. Another 24 retained approximately 6.7 MB and one additional handle. These are measured process/cache deltas. The shipping capture helper runs in a separate process and is terminated on capture stop, releasing that process's graphics resources.

## Remaining qualification

Physical headset selection/unplug/default fallback, current stable desktop Chrome, actual Meet/Teams call UI changes, Windows browser-to-controller retained-audio endings and a one-hour live meeting remain release qualification tasks. This synthetic suite provides short-run evidence for the boundaries above. It does not establish one-hour live-call performance.

The packaged extension uses Chrome's supported Developer mode Load unpacked flow with a fixed public manifest key. Registering the native host prepares its app connection. A Chrome Web Store release requires publication and identity alignment with its assigned extension key and native allow-list. [Chrome's unpacked installation guide](https://developer.chrome.com/docs/extensions/get-started/tutorial/hello-world#load-unpacked).

## Audio-only enhancement — 1 December 2026

The extension now offers **Slides only / Diapositives uniquement** (unchanged default), **Tab audio only — no images / Audio de l’onglet uniquement — sans images**, and **Slides + tab audio / Diapositives + audio de l’onglet**. Audio-only requests `video: false`, skips preview/crop confirmation and image sampling, and retains exact-tab binding, visible call controls and explicit stop checks.

Twelve silent Node tests passed. These include executing the actual capture-page controller against hardware-free Chrome/WebAudio fakes, injecting deterministic nonzero PCM, asserting an audio-only request with no video or image output, checking continued playback routing setup, and rejecting packets injected after Stop. Encoder tests cover exact 50 ms packet conversion, legacy 200 ms compatibility and a 49.9375 ms unflushed tail. These checks do not substitute for a real Chrome audio-only stream.

The attempted real Chrome rerun passed slides-only crop/navigation and the first Teams and Meet slides+audio cases using negotiated 800-sample packets. Selected-tone amplitudes were 0.196 and 0.188, unrelated-tab components 0.0000372 and 0.0000168, capture ages 0–18 ms, and arrival-clock drift 4.0 and 0.54 ms. The subsequent fresh-pair slides+audio case failed: its second retained segment contained ordered packets but all samples were zero (RMS 0). Audio-only browser cases were **not reached**. The trace establishes silence at capture input/output; it does not identify whether Chrome source/playback state, the fixture or OS routing caused it. No reconnect fix or complete audio-only E2E pass is claimed.

The user reported audible sound during this run despite the requested ALSA null device. The run had exited, its isolated profile/browser was closed, and process inspection confirmed no associated browser, fixture or smoke process remained. No further tone runner was launched. A requested null sink is **not** an acoustic isolation guarantee. The browser runner now refuses to launch unless explicitly given `--allow-audio`; silent tests remain the default. Any future audio qualification requires separately authorized playback or a demonstrably private audio server with no physical/WSLg route.

`audio-ready` now advertises additive `audioPacketSamples: 800` for 50 ms packets. Absent or unknown capability retains the previous 3200-sample/200 ms path; new apps still accept old extensions. Stop/page-close discard unsent PCM and incomplete encoder tails instead of flushing after consent is revoked. Every received packet still requires the live binding, session, sequence and sample offset. The encoder tail is less than 50 ms (legacy: 200 ms); a downsampling fraction adds less than one 16 kHz sample. In-flight IPC, browser/device buffers and stop-message propagation remain separate ending uncertainty. This does not claim zero-loss endings or immediate recall of a packet already sent before Stop. App pause/token revocation continues to reject subsequent delivery.

Remaining checks: actual Meet/Teams call UI changes, real Windows retained-audio endings, physical headset selection/unplug, and a one-hour live meeting. Existing slides+audio and legacy packet paths remain available; there is no fallback to system audio on browser loss.


The capture page now shows input activity separately from its capture/binding status: waiting for this tab’s sound, receiving sound, sustained quiet, missing packets, and stopped. Ten seconds of quiet provides conditional reconnect guidance (“if people are speaking”) rather than classifying silence as a fault. A two-second packet gap reports a transport wait. These indicators use only transient PCM peak checks and timestamps, retain no samples and never change source. Existing one-second exact-tab/native status checks and bounded native-response timeouts still stop capture on navigation, pause, binding loss or disconnect. Silent deterministic tests cover waiting → receiving → quiet → stalled transitions and stopped-state rejection. This visual feedback exposes the observed risk; it does not prove or repair the unresolved Chrome reconnect source silence.

## Reconnect investigation update — 3 December 2026

No cause for the all-zero retained reconnect segment is established, so no reconnect behavior change is claimed. The silent capture-page suite now exercises two fresh companion controller instances in sequence: the first sends PCM and stops; the second gets a new fake tab track, pairs again, starts audio again and forwards deterministic PCM. This validates controller reinitialization only; it does not reproduce Chrome tabCapture or prove that a new Chrome stream contains sound.

The opt-in Chrome smoke preserves partial measurements when an assertion fails, including per-packet PCM peak/RMS, the capture page’s audio-activity text, and captured-track `readyState`/`muted`/`enabled` state. The native fixture records only scalar packet levels in its event log; the temporary PCM file remains the existing test-only signal measurement input.

## Isolated browser audio update — 3 December 2026

The complete synthetic Chrome smoke passed with Chrome for Testing 150.0.7871.46 inside bubblewrap user, mount, network, IPC, UTS and PID namespaces. The sandbox used a tmpfs root, private `/tmp`, `/run`, `/home` and `/mnt`, synthetic `/dev`, private Xvfb display `:77`, no WSLg/X11/audio device paths, and no host profile. Its only audio server was an extracted, uninstalled PulseAudio 17 process on a private Unix socket, configured with exactly one `module-null-sink` at 48 kHz stereo plus the native Unix protocol. `pactl` inside the sandbox listed only that sink, its monitor source and those two modules; it listed no hardware cards. Network inspection showed only loopback and no routes, and all capabilities were dropped before Chrome started. Chrome ran with `PULSE_SERVER` pointing at the read-only bind of that private socket. Sink-input monitoring confirmed Chrome streams attached to the private server.

The run passed slides-only crop/navigation, Teams slides+audio, a Meet pause followed by a fresh pair and retained second segment, Meet and Teams audio-only, and legacy 200 ms audio packets. The reconnect segment contained 143 packets / 7,150 ms, zero all-zero packets, 440 Hz amplitude 0.19850 and unrelated 880 Hz amplitude 0.0000120. Other 50 ms audio paths contained 3,550–7,150 ms with selected-tone amplitudes 0.19662–0.19857 and unrelated-tone amplitudes below 0.000029. Capture age stayed 0–11 ms and measured arrival drift stayed within 14 ms. Audio-only produced no slide images. Its first startup packet was zero in two new-format cases; neither stream stalled or ended and both subsequent audio measurements passed.

The earlier all-zero retained segment was not reproduced under this clocked, privately routed run. The ALSA null device used in the earlier attempt emitted unpaced bursts before reporting a slow transport, so test timing/routing is a plausible contributor, but this does not establish the earlier cause or prove every Chrome/OS route. No controller reconnect change is claimed. This is short synthetic evidence only: real calls, desktop audio devices, headset changes, Windows retained endings and hour-long operation remain unqualified. The smoke's `--private-pulse` option only selects the Pulse route; the sandbox and null-only server must be independently verified before using `--allow-audio`.

A fresh check of the committed `--private-pulse` route passed all containment and PulseAudio gates but Chrome exited before opening CDP, so that attempt produced no audio measurements. The matching Chrome 150 source identifies the fatal check at `ReceiveFixedMessage(..., kZygoteBootMessage, ...)` in `zygote_host_impl_linux.cc:207`; no valid expected namespace startup message was accepted on the zygote socket. Chrome also logged CPU topology reads missing under `/sys`. The prior measured pass used the same cached Chrome path and `/workspace/browser/chrome` working directory. Its temporary harness edit omitted the ALSA override, which is exactly what `--private-pulse` now does after its Unix-socket guard. Thus that measured pass validates the same Chrome output route and browser arguments, while the committed flag’s fresh startup itself remains unverified in this nested bubblewrap environment.
