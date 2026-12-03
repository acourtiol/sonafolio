# Sonafolio

Local transcription and meeting notes.

The GPUI preview targets Windows 11 x64 and Apple Silicon macOS 15 or later.
It can create and open completed sessions in the same folder format as the
Windows .NET app.

```sh
cargo run -p localscribe-desktop -- /path/to/session
cargo test --locked --workspace
```

For a development Windows executable, build on Windows with the Windows SDK
shader compiler available to Cargo. The preview workflow packages the app with
its CPU and Vulkan engines.

```powershell
cargo build --locked --release -p localscribe-desktop -p localscribe-browser-bridge -p localscribe-speakers -p localscribe-mcp
python packaging/build-speakers.py --output target/release/runtimes/speakers
& .\target\release\localscribe-desktop.exe
```

Build and launch the app bundle on macOS so the system can present the microphone
and system audio permission dialogs. The bundle script applies an ad-hoc signature
for development. Build the bundled Metal engine with CMake and the Apple SDK.

```sh
cargo build --locked --release -p localscribe-desktop -p localscribe-browser-bridge -p localscribe-speakers -p localscribe-mcp
python3 packaging/build-whisper.py --backend metal --output target/release/runtimes/whisper/metal
python3 packaging/build-media.py --output target/release/runtimes/media
python3 packaging/build-speakers.py --output target/release/runtimes/speakers
sh packaging/macos/bundle.sh target/release/localscribe-desktop "target/Sonafolio.app" target/release/localscribe-browser-host
open "target/Sonafolio.app"
```

For Linux development, install the ALSA, fontconfig, XCB, and xkbcommon
development packages.

Runtime paths, transcription language, and model preferences are remembered in
per-user preview settings on each computer.

On first launch, choose the languages you record and whether to prioritize speed
or detail. Automatic uses those preferences and your hardware to recommend a
transcription model. You can revise them in Settings. **Try a bilingual sample
notebook** opens an example with audio, a slide, and an action. **Test
microphone** in Settings or recording setup checks input levels without saving
audio.

Open **Settings** to choose English or French for the interface and Light or Dark
for its appearance. Each setting follows your system by default. Transcription
and summary languages have their own controls.

## Record, import, and review

- **New recording** follows the system microphone or uses a microphone selected
  in the recording setup or Settings. The recording screen shows separate input
  levels. On Windows and macOS, **Automatic meeting audio** checks playback
  when you start and isolates Zoom or Webex when it can. It uses system audio
  otherwise, which can include other apps. Setup previews the source, and the
  recording screen shows what was selected. On Windows, system audio covers
  all playback devices and excludes LocalScribe’s own output. Choose
  **Microphone only**, **System audio**, or **Chrome meeting tab** directly.
  **Find apps playing audio** lets you isolate an individual app and identifies
  shared playback that needs system audio or a paired tab. Use **Change meeting
  audio** during a recording to switch sources. LocalScribe asks before switching
  to system audio and keeps the current source if a replacement fails to open.
  A change selected while paused takes effect when you resume. Starting tab
  audio from a paired Chrome companion switches to that tab. The notebook marks
  each source change in the transcript. Set your default under **Settings →
  Recording**.
- **Settings → Your identity** adds your optional name and role to each new
  recording or import. Use **Session details** to name or remove speakers,
  add unnamed slots, or copy people from an attached collection. LocalScribe
  asks before saving changes to existing speaker attribution.
- **Import media** lets you edit the meeting title and recorded date. The date
  starts from the media’s creation tag when available, or the earliest file
  timestamp. Enter a local date and time or an ISO timestamp with an explicit
  offset. New recordings and imports keep their original offset for wall-clock
  transcript times.
- The Windows notification area and macOS menu bar show recording state and
  offer recording setup, pause, resume, and stop. **Quit** saves an active
  recording before exiting. **Settings → Launch at sign-in** controls whether
  LocalScribe opens when you sign in.
- **Collapse console** keeps the latest live caption and microphone, pause, and
  stop controls in a movable window. **Expand console** returns to the main
  window. The full window also returns when the recording ends. Enable **Start
  in compact mode** under **Settings → Floating recording controls** to open
  each new recording this way.
- While a recording runs or saves, use **Back to notebook** or **Browse
  notebooks** to keep working and **Recording controls** to return to capture.
  If you stay in your workspace, **Open saved recording** takes you to the
  completed recording.
- `localscribe://record/start?name=Meeting` opens recording setup with a
  suggested title. `localscribe://record/stop` asks before stopping a recording.
  Both actions also accept the `localscribe-preview://` scheme.
  The Apple Silicon app registers these links through macOS. On Windows,
  select **Use Preview for localscribe:// links** in **Settings → Recording
  shortcuts** to associate them with the preview. That section also lets you
  allow start links to begin recording automatically.
- Recording checks free space before starting and warns below 1 GiB. If a
  native input stops delivering audio, LocalScribe attempts to reopen the
  same input, keeps the other track, and marks capture gaps. Separate warnings
  identify a microphone or meeting source that begins with near-zero audio.
  They clear when the source has signal. LocalScribe checkpoints before system
  sleep and attempts to resume on wake. Sign-out or shutdown requests an
  immediate save.
- **Settings → Meeting detection** lets Windows and macOS offer a recording
  setup when Teams, Zoom, or Webex starts using the microphone. Edit the app
  list or turn detection off. If the meeting app releases the microphone
  during an associated recording, LocalScribe offers to stop and save it.
  Detection uses audio-session state and records only when you choose to start.
- **Settings → Meeting microphone reminder** shows when your microphone appears
  muted in only one app during recording. Use the reminder or the regular
  microphone control to change what LocalScribe records. Windows uses the
  meeting app’s English or French taskbar mute signal. On macOS, allow
  Accessibility access in Settings for LocalScribe to read supported meeting
  controls.
- If the operating system reports that the selected microphone device is muted,
  the recording and floating controls show its state. Notebook markers record
  confirmed mute changes while that input is open.
- **Settings → Audio retention** sets how new recordings and imports are saved.
  FLAC is the default lossless format. Choose WAV for uncompressed audio or
  **Transcript only** to keep speech as text with no saved playback track.
  Transcript-only recording requires a local transcription model and runs it
  during capture. Imported files are always kept verbatim.
- **Import media** retains the original file and prepares audio for playback and
  transcription. For FLAC, MP3, M4A, AAC, WMA, OGG, and supported video containers,
  the Mac bundle includes the decoder and Windows offers a verified download the
  first time you need it. You can also choose your own FFmpeg executable. A
  two-channel source can become two tracks.
- **Automatic** selects an installed transcription model for your language,
  speed or detail preference, and available memory. **Choose model** shows a
  curated list with descriptions. LocalScribe chooses the weight format.
  Downloads use pinned catalog files and verify their size and SHA-256 before
  installation. **Audio only** skips transcription.
- **Settings → Test transcription on this computer** tests installed models and
  engines on a WAV with at least five seconds of speech. It uses up to 30 seconds
  for the full test and a shorter window for live captions. Automatic uses
  measurements that match the language, model, engine, and current memory.
  The test keeps the clip on this computer and saves only the measurements.
- **Settings → Model library** shows transcription families, assistant models,
  search models, the speaker runtime, and slide language data. Use **Installed
  only** to see what’s on the computer, or sort the catalog by recommendation,
  detail, speed, or download size. Local timings help sort by speed. You can
  download an available model or remove its app-managed downloads after reviewing
  the space they use. Models from a custom folder or bundled with the app are
  protected.
- **Parakeet v3** handles French, English, and mixed-language speech on the CPU.
  It automatically recognizes speech across 25 supported European languages.
  Choose Whisper to force a language or pass vocabulary hints to the model.
- The Windows preview package includes **Vulkan** and **CPU** transcription
  engines. The Apple Silicon app bundle includes **Metal**. **Automatic** picks
  from the engines available for your hardware. Settings also lets you install
  the pinned Windows CPU or NVIDIA CUDA package from the network or a matching
  ZIP. Optional Windows ROCm and Ryzen AI NPU builds need the matching vendor
  runtime. [Native engine packaging](packaging/README.md)
- Select **Use a custom engine** or set `LOCALSCRIBE_WHISPER` to use your own
  executable. On Apple Silicon, **MLX Whisper** uses your local Python
  environment with `mlx-whisper`. Choose a downloaded model folder containing
  `config.json` and one weights file. The adapter runs with Hugging Face offline
  mode enabled. [MLX Whisper setup](https://github.com/ml-explore/mlx-examples/tree/main/whisper)
- **Live captions** display microphone and meeting speech separately during a
  recording. Successful live captions become transcript lines. When audio is
  retained, LocalScribe uses it to fill gaps if the caption model falls behind
  or fails. Transcript-only recordings keep the available text and report any
  gaps. Automatic engine selection can retry on another accelerator or on the
  CPU. Completed transcripts record the engine that produced them.
- **Open folder** accepts a local library root containing `sessions/` or an
  individual session folder. Opening the preview again restores the existing
  window for this profile. A folder passed at launch opens there when the
  current view is ready. Use **Filter recordings** to find a title or a
  matching transcript line. Filter by collection or include archived sessions.
  Search projected transcript text, original words,
  and speaker names across the library. Results open at the matching line.
  **Collections** groups recordings by project, client, or case. Create a
  collection and use **Choose recordings** to add completed meetings. A recording
  can belong to several collections, including when you start a recording or
  import a file. **Manage people** keeps names and roles available for speaker
  assignment. Collection vocabulary guides transcription and corrects spellings
  in live captions and the transcript view while preserving the original speech
  text. Existing .NET Matters appear here with their recordings and people.
- **Related passages** finds ideas and paraphrases in transcripts after exact
  matches are shown. Set up a local search model in Settings. Search filters
  apply to collection, date range, and meeting app. The vector index stays
  on this computer and refreshes from the current transcript when you search.
- **Settings → Vocabulary** lets you add names, preferred spellings, and
  corrections for all recordings on this computer. A matching collection
  correction takes priority for that collection's recordings. Preferred terms
  guide the speech model during recording, import, and re-transcription.
- **Edit selected line** saves a correction while preserving the original
  machine output. You can split a line, change its speaker, or add a line where
  the recording had speech the machine missed. Changes stay with the selected
  transcript version. **Re-transcribe** creates a new version from retained WAV
  or FLAC audio. You can review earlier versions and choose which one opens by
  default. **Verify integrity** checks the displayed version's seal.
- **Edit several lines** lets you review corrections, splits, added lines,
  and speaker changes before saving them together. Undo a pending edit or
  discard the batch. Playback remains available while you edit.
  In **Edit split parts**, adjust an estimated start, choose the speaker for
  a part, or split it again. The first part keeps the original start time.
  **Change speaker** can apply to one line, a turn, or all lines for that
  speaker on the same audio track.
- **Save and review spelling** saves your transcript correction and opens
  suggested spellings for review. Choose all recordings or one of the
  recording's collections. Each spelling can guide new transcription or also
  correct matching text in the notebook. Use **Keep correction only** to keep
  the edit without saving vocabulary.
- **Speakers** separates voices within each retained audio track. Detection runs
  locally after recording, import, or re-transcription. New capture can interrupt
  it and automatic work resumes afterward. Turn it off in **Settings** or choose
  **Detect speakers** on a past recording. Under **Detection options** you can
  choose a track or enter the expected number of speakers. Names, manual
  assignments and transcript edits survive a rerun.
- In **Speakers**, **Play sample** lets you hear a short excerpt from the
  selected voice’s own track. It pauses ordinary playback and keeps your
  playback position and track settings.
- In **Speakers**, select a sample transcript line or name a voice throughout
  the current transcript. Select **Remember this voice** to store a voice sample
  on this computer. Later notebooks can show possible matches from the people
  in their collections. **Search all saved voices** checks your full local list.
  Remove one sample, a person's voice data, or all voice data from **Saved
  voices** in Settings. Forgetting all voice data also clears derived vectors
  and suggestion provenance from the open local library while keeping names
  and speaker assignments. The preview bundles the offline Sherpa-ONNX runtime and
  verifies the runtime and model downloads before packaging. [Sherpa-ONNX release](https://github.com/k2-fsa/sherpa-onnx/releases/tag/v2.0.3)
- In **Settings → Saved voices**, **Scan recordings for known voices…** lists
  samples from finished local recordings for people with existing profiles.
  Review each match, then save the samples you select to this computer.
- In **Settings → Saved voices**, **Evaluate labelled voices** checks a dataset
  for the current model and saved voices. Once it passes, select **Propose
  evaluated names for this run** in **Speakers**, run detection, and review the
  names before saving. Changing saved voices requires a fresh evaluation.
  Evaluation and matching run on this computer.
  [Labelled dataset format and thresholds](docs/voice-qualification.md)
  For batch evaluation, run `localscribe-desktop --evaluate-voices dataset.json report.json`.
  The command returns 0 for a passing evaluation, 2 when the dataset falls
  below the thresholds, and 1 when the input or output could not be processed.
- During a recording, choose **Watch Teams speaker cues…** and select a
  Teams window to use its visible speaking labels as suggestions. The Chrome
  companion can take the same cues from its paired meeting tab when you opt in.
  macOS requires Accessibility permission for the native Teams window. Select
  **Suggest names from saved voices** to compare meeting audio with previously
  remembered voices on this computer. Saved cues remain provisional and can
  prefill a name for your review.
- **Session details** edits the title, description, and meeting medium.
  **Archive session** hides the notebook from the main local library. Open
  **Show archived** to find it and restore it to the library.
- In a local notebook, **Move recording to Trash** sends the recording folder
  to the system Trash after confirmation. A collection can go to Trash after
  its recording links are removed. **Rebuild collection index** restores the
  list from the collection files and current links.
- In the reader, **Find in transcript** jumps between matching turns.
  **Copy text** and **Copy with citation** copy the selected turns. Playback
  has independent microphone and meeting volume and mute controls, timestamp
  seeking, and optional transcript following.
- **Export** saves Word, Markdown, plain text, or a ZIP session archive.
  Time-range exports include whole turns and display the actual exported span.
  The ZIP keeps the original media, transcript versions, and integrity seals.
  Personal notebook material and voice embeddings stay out of the ZIP.
- **Export collection archive** saves a collection and its finished recordings
  together, using the same exclusions as a session archive.
- **Settings → Export filename** controls transcript filenames. **Refresh all
  notebooks** rebuilds the open library's saved plain-text and Markdown
  transcripts using its current vocabulary and edits.
- On Windows, **Settings → Screen sharing** controls whether the app windows
  are excluded from supported screen capture. On macOS, press **⌘H** or choose
  **Hide LocalScribe** before sharing your entire screen. Recording continues
  while the app is hidden. Use the menu bar to control recording or reopen it.
- **Diagnostics** keeps a local timeline of recording and summary stages,
  recovery, and error categories. Open the diagnostics folder to see that
  history, or copy the latest error as a support report.
- **Meeting summary** and **Ask** share a local assistant. Install its engine and use
  the model recommended for your available memory, or select a different model in
  **Settings**. Summaries and recap drafts can reuse the question model or choose
  their own. **Settings → Assistant** turns off new assistant generation on this
  computer. Saved summaries, drafts, and conversations stay available. On Windows,
  an existing .NET model download can be reused. Summary
  generation uses the selected transcript version. A live draft appears during
  generation and only completed revisions are saved. **Review summary** opens
  an editable copy in your text editor. **Save reviewed revision** adds it to
  the notebook's history and links it to the original.
- **Recordings** and **Collections** let you open saved summaries, identify
  summaries that need updating, and generate a first summary from a row.
  The remote generation shortcut names its destination. Back returns you to
  the list you opened the summary from.
  The managed engine runs through a private local llama.cpp connection. [llama.cpp server](https://github.com/ggml-org/llama.cpp/tree/b10221/tools/server)
- In **Settings**, test installed assistant and search models with built-in sample text.
  The results include local timing and available memory measurements.
  An **Automatic** assistant engine uses the fastest compatible measurement
  for the selected model and task. **Faster** also uses these results to choose
  among models. To compare engines, select and test each one, then restore
  automatic engine selection. If an automatic engine fails to start and
  another installed engine has enough memory, the assistant can try that
  engine once before generation begins. On Apple Silicon, **Processor (CPU)**
  uses the same engine download as **Metal (Apple Silicon)**.
- Recording takes priority over assistant jobs. Starting capture cancels active
  generation, and requests made during recording or saving wait until the
  recording is ready. Summaries, questions, recaps and speaker detection for
  saved recordings run one at a time.
- Select **Ask** in a notebook or **Ask across recordings** in a collection. The
  local assistant uses the relevant transcript text and tells you when it could
  review only part of the material. Open a checked quote to jump to the source
  transcript. Named conversations can be archived and restored.
- To use an OpenAI-compatible server for summaries, questions, or recaps,
  open **Settings → Remote assistant**, save the server address and optional
  model and API key, then select **Use remote assistant**. Each action names
  the destination and the notebook material it will send. Revisions record the
  model reported by the server, or the configured model when omitted.
- **Settings → Remote re-transcription** can offer a separate server for
  retained audio. In **Re-transcribe**, select **Remote server** for that run
  and choose the model and language. The new transcript records the destination
  and model. Live captions, recording, import, and related-passage search keep
  their local engines. Windows Credential Manager and macOS Keychain store
  each optional API key on the device.
- Mark a bookmark, decision, or action during recording, or add it later under
  **Notebook moments**. Select a timestamp to return to the transcript. **Draft a
  recap** uses the transcript, your notes, moments, and saved slide text. Review
  a draft before adding it to your notes. Existing .NET moments and draft
  revisions open in the Rust app.
- During a recording, choose **Choose Teams window** to preview a meeting or
  presentation in Teams desktop. Drag around the presentation or enter its
  edges as percentages, then confirm the area. LocalScribe saves stable changes
  in that area. **Save slide now** pins the current view. Pausing, ending the
  recording, or resizing the window ends capture of that selection. On macOS,
  allow screen recording for LocalScribe when it is requested.
- **Slides** shows the saved crop and its text. LocalScribe recognizes new
  meeting slides after saving the recording. For an existing slide, select
  **Recognize slide text** or **Retry text recognition**. Search finds saved
  slide text across recordings and opens the matching slide.
- **Settings → Slide text recognition** follows the requested slide languages.
  Automatic checks Windows OCR or Apple Vision first and can use local
  Tesseract 5 when it covers more of the selected languages. For Tesseract,
  choose its installed data or download a faster or more detailed language pack.

Native capture and MLX inference require a hardware run on the target Mac.

## App updates

The Windows and macOS release packages have their own update feeds under the
`LocalScribeRust` package ID. In **Settings → App updates**, choose a release
folder or HTTPS directory you trust, then choose **Check for updates**.
The default feed filenames are `releases.win-x64.json` and
`releases.osx-arm64.json`. A named channel such as `preview` uses
`releases.preview-win-x64.json` or `releases.preview-osx-arm64.json`.

Startup checks and automatic downloads are off by default. LocalScribe verifies
the downloaded package against the feed's SHA-256 and size. **Restart and apply**
checks the package again on this computer and applies it after the app closes.
Unpacked development builds can check the feed. Use a matching Velopack release
package to enable downloads and restart from the app.

## Chrome companion

The existing companion can send isolated Meet or Teams web audio and cropped
slides to a recording. In a packaged build, choose **Settings → Set up
Chrome**, then **Copy extension folder path**. In `chrome://extensions`, turn
on Developer mode, choose **Load unpacked**, and paste the path.
In the Rust recording setup, turn on **Chrome companion**. For isolated meeting
audio, also enable **Chrome tab audio** before starting. **Prefer Chrome
meeting tab audio** preselects it in new recording setups. Use the pairing code
shown in the recorder and pair again after resuming.

For a development build, register the local native messaging host from the
command line. On macOS, with the bundle in its final location, generate a
user-level Chrome manifest.

```sh
"target/Sonafolio.app/Contents/MacOS/localscribe-browser-host" --write-manifest \
  "$HOME/Library/Application Support/Google/Chrome/NativeMessagingHosts/ai.localscribe.meeting.json"
```

On Windows, run from the `rust` directory after a native release build.

```powershell
$manifest = Join-Path $env:LOCALAPPDATA 'LocalScribePreview\browser\ai.localscribe.meeting.json'
& .\target\release\localscribe-browser-host.exe --write-manifest $manifest
if ($LASTEXITCODE -eq 0) {
    reg.exe ADD 'HKCU\Software\Google\Chrome\NativeMessagingHosts\ai.localscribe.meeting' /ve /t REG_SZ /d $manifest /f
}
```

Use an unused manifest path for a first registration. Opening a completed
notebook shows the saved slides and their recording times. [Chrome native messaging](https://developer.chrome.com/docs/extensions/develop/concepts/native-messaging)

## Share notebooks

Select **Share notebook…** for a ZIP of saved notes and marked moments. Turn
on slide images and recognized slide text independently. You can save the
ZIP from a local notebook or a verified shared notebook.

For ongoing work across computers, create a dedicated folder available offline
in Google Drive for desktop. On each computer, open **Settings → Shared notebooks**
and choose that folder. [Google Drive offline help](https://support.google.com/drive/answer/2375012?hl=en)

From a completed local notebook, use **Publish to shared folder** and confirm the
destination. A full shared notebook can include retained audio, original source
media, transcripts, notes, slides, and assistant work. On the other computer,
select **Open shared notebooks**, open the notebook, and select **Get a local
working copy** before editing. **Refresh** checks for revisions that have arrived
since the list was opened.

If you already have a working copy of the same notebook in the selected local
recording library, LocalScribe opens it with your edits intact. Republishing
a working copy uses the shared revision it came from. Concurrent edits
appear as separate current branches for review.

The CLI can also publish and inspect revisions.

```text
localscribe-sync <shared-folder> init
localscribe-sync <shared-folder> discover
localscribe-sync <shared-folder> <library-uuid> <item-uuid> publish-session <session-folder> [parent-revision-uuid]
localscribe-sync <shared-folder> <library-uuid> <item-uuid> heads
localscribe-sync <shared-folder> <library-uuid> <item-uuid> apply <revision-uuid> <new-local-folder>
localscribe-sync <shared-folder> <library-uuid> <item-uuid> resolve <chosen-revision-uuid> <reviewed-tip-uuid> <other-reviewed-tip-uuid> [...]
```

Build the tool with `cargo build --bin localscribe-sync`.
Generate a UUID once per shared notebook and reuse it for later revisions. Use the
last revision you opened as the parent when publishing edits. Open the shared
folder in the preview to browse revisions. If two devices publish from the same
parent, both branches appear. The preview verifies the selected revision and
opens a temporary local copy. Wait for Drive to make all files available if the
preview reports a pending transfer.

After reviewing the branches, open the revision you want to keep and choose
**Make this version current**. The app publishes your choice and retains the
original branches. In the CLI, pass all current tip UUIDs to `resolve`.

Publishing and selecting revisions are manual in this preview. Keep the active
recording folder local and publish completed notebooks to the shared folder.

## Read notebooks from MCP clients

Open **Settings → External tools (MCP)**, enable access, and choose the
collections you want the client to read. A recording in several collections
requires access to each one. The setting for recordings outside collections
is separate. Select **Copy client configuration** to set up a local stdio
client. [MCP stdio transport](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/stdio)

Clients can list recordings and collections, search transcripts, read
corrected transcript passages, and retrieve saved summaries. Related-passage
search uses the desktop’s current local indexes. Its response includes
coverage so a client can account for recordings that still need indexing.
Changes to access take effect on the next request.

**Show access log folder** opens the local tool log. The log records requests
and result counts. The standalone server also accepts
`localscribe-mcp --storage-root FOLDER`.
