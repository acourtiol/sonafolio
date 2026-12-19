# Sonafolio user guide

For installation, first-launch prompts, and platform-specific requirements, see [Install Sonafolio](install.md).

## Your first meeting

Choose **New recording** to create a private notepad, add a title, check the selected audio source, and start recording. Give Sonafolio access to your microphone or system audio when your operating system asks.

After setup, Sonafolio downloads recommended tools and models for this computer. This can take several gigabytes. Check progress and retry downloads in **Settings → Downloads**. Automatic mode also fills in missing recommendations after an upgrade when the app is idle. You can still open recording setup while downloads run. In 1.2.1, open **Advanced options** to review the files and audio source. If your setup screen shows **Download details** and **Which audio will I record?**, use those controls instead. The **Test microphone** check shows input levels and does not save audio.

Choose **Transcription language** in recording setup or during first use. Choose automatic detection if the meeting switches languages. For a fixed language, Sonafolio selects a compatible model. Whisper Large-v3 and Turbo offer up to 100 languages. Parakeet detects speech automatically within its 25-language coverage.

Use **Output language** in the assistant panel to choose the language of a summary or recap. **Follow transcript language** is the default. Writing quality depends on the selected assistant model and language.

Recordings and transcripts are saved in your local library. A new library starts in the Sonafolio folder in your home directory. You can open a different library from the app. Disk encryption depends on your operating system and storage settings.

Open **Settings → General → Meeting preferences** to review your name, vocabulary and saved voices. Find audio retention under **Recording & presentations** and connected services under **Connections**. Your name and voice samples are separate. Changing the global vocabulary affects all meetings on this computer.

## Write and review notes

During recording, write in the private notepad. The bottom controls show the active audio source and let you pause or stop. Open **Recording options** to change the source. When live captions are available, choose **Transcript** to read along.

After saving, **Notes** shows your private notes alongside decisions, actions and any recap draft. In a narrow window, switch between **Private notes** and **Recap**. Choose **View source** to see a transcript excerpt beside a claim. Use **Check transcript** to see the full exchange or **Play from here** if you kept audio. **Return to recap** takes you back to the excerpt. **Ask about this** starts an editable question about this meeting. You can remove the quoted text before submitting. An unlinked time may have more than one matching speaker or no available transcript.

| Desktop shortcut | Action |
| --- | --- |
| Ctrl+, | Open Settings |
| Ctrl+N | Open recording setup |
| Ctrl+Shift+T | Toggle the live transcript, or switch between saved notes and transcript |
| Ctrl+Shift+P | Pause or resume capture |
| Ctrl+Shift+L | Collapse or expand the sidebar on a wide window |

Additional shortcuts in version 1.2 and later

| Shortcut | Action |
| --- | --- |
| Ctrl+Shift+M | Mute or unmute your microphone in Sonafolio |
| Ctrl+Shift+R | Stop and save the recording |
| Ctrl+Shift+K | Open the meeting companion |
| Ctrl+1 through Ctrl+3 | Open Today, Agenda or Meetings in the main window |
| Ctrl+1 through Ctrl+5 | Choose a tab in the desktop companion, from Notes to Ask |
| Ctrl+Shift+I / Ctrl+Shift+E | Import / export |
| F1 | Open this guide |

On macOS use Command in place of Ctrl. The sidebar also collapses when you select the Sonafolio mark.

## Agenda and Calendar

Open **Settings → Connections** and choose **Connect Google Calendar**. Google sign-in opens in your browser. Sonafolio requests read-only access to events on calendars you own. Agenda shows the next 14 days from your primary calendar. It can use event titles and details to show upcoming meetings and prepare a brief on this computer.

**Today** and **Agenda** start in **Calls**. Google Meet, Zoom and Teams links identify calls. Choose **All events** for other timed appointments. When calls overlap, choose **Record** beside the one you want. The general recording button starts a separate meeting when several calls are due.

Choose **••• → Hide event** or **Hide series** to silence reminders and remove an item from the list on this computer. Choose **Undo hide** immediately or **Hidden** to restore it when it appears in the calendar window. Disconnecting clears those choices. Your calendar stays unchanged.

Select an event title to open its details. Choose **Prepare on this device** to create a brief with your local assistant. **Use in new recording** adds the event and brief to a new notebook. Disconnect Calendar from **Settings → Connections**. This clears the saved credential and unsaved Agenda data. [Calendar privacy details](https://sonafolio.acourtiol.com/privacy/#google-data)

You can also choose **Use a calendar link** to subscribe with a private iCalendar address. Treat that link like a password. On **Today**, turn on **Remind me before meetings** to see a reminder in the ten minutes before a visible call while Sonafolio is open.

## Record

For back-to-back calls, stop the first recording and choose **New recording** as soon as the microphone is free. Sonafolio finishes the previous transcript in the background. You can start the next meeting without skipping transcription. Let the app finish saving before shutting down your computer.

Sonafolio can capture a microphone and system audio. On Linux, system audio uses the default PulseAudio or PipeWire-Pulse monitor. The recording setup lets you choose **Microphone only**, **System audio**, **Chrome meeting tab**, **Teams desktop**, or another app when that source is supported. Check the source before recording because system audio can include notifications and other apps.

With live captions enabled, the recording screen and companion show provisional labels when the local voice matcher is available. The microphone uses your configured name. On the meeting track, several short voice samples can support the same label. If no single voice covers at least 60% of a caption, you see the audio source. Check names after the meeting, especially with overlapping speech or a shared microphone.

Use the notepad while recording. Mark decisions, actions, questions, or bookmarks as they come up. The recording screen shows separate input levels. Select the microphone to mute or unmute it. A red microphone with a slash shows that Sonafolio has muted the input. Select the pause bars to pause, the triangle to resume, or the square to stop and save. On Windows and macOS, the notification area or menu bar keeps recording controls available when the main window is closed.

Choose **Collapse console** for floating captions and recording controls. Use **Settings → Recording & presentations → Audio retention** to keep FLAC or WAV audio, or choose **Transcript only** to keep text. Transcript-only recording needs a local transcription model. Imported source files are always retained.

If you requested transcription and the model is unavailable, Sonafolio can start recording with audio retention enabled. Look for the warning and check the input meters. After saving, a missing transcript is queued locally. Complete model setup in the same library. Keep the original version unedited for automatic recovery. If you chose audio only, cancelled transcription, or have an older recording, use **Re-transcribe** yourself.

Choose **Capture shared presentation** and select the Zoom or Teams window that shows the shared content. On Linux, choose the window in the system picker when recording starts. In the preview, draw a rectangle around the presentation and confirm it. Use the pin control to keep a particular frame. If the window changes size, confirm the area again. Stop presentation capture when the presenter finishes sharing so you don’t capture the returning gallery view.

On macOS open **Settings → Recording & presentations** to check screen recording, microphone and optional Accessibility access. Use **Show Sonafolio in Finder** and the **+** button in System Settings if the app is missing. Return to Sonafolio and reopen the picker. On macOS 27.3 or later, optional Teams speaker cues and mute reminders use per-app access. In **Privacy & Security → System & App Protection Override**, add Sonafolio with **+**, choose **Choose Apps**, select just the meeting app and choose **Ask First**. Approve the request when using the feature. Temporary access can expire. Slides alone require neither this override nor Full Disk Access.

On Linux the system picker requires an XDG ScreenCast portal with window support, Python GI, GStreamer and PipeWire.

Sonafolio saves changed frames with the recording. Open **Presentations** to browse the captured images, read recognized text, and jump to the corresponding transcript.

## Review and organize

If playback stops after a device disconnects, choose **Audio output** and select an available device. You can also export the audio to check it in another player. The recording may still be intact.

Open a completed notebook to read and correct the transcript. You can add or split lines and change speakers. Choose **Re-transcribe** to create another transcript version from retained audio. A newly downloaded compatible model appears in the open picker. The job shows its current stage and a percentage when the engine reports progress. Cancel to keep reviewing the existing version. Use a timestamp to return to the recording.

**Settings → Recording & presentations → Improve the transcript after each meeting** enables a second local pass when you retain audio and a distinct higher-quality model qualifies on your device. It defaults on when no preference has been saved. Existing choices are preserved. Run **Test transcription on this computer** after installing models. The automatic pass keeps the original transcript and skips notebooks with existing edits or alternate versions.

With automatic speaker detection enabled, Sonafolio analyzes retained speech tracks after transcription. This full pass can revise the provisional speaker groups. Automatic recaps wait for queued speaker analysis and slide text, then read the updated notebook. If a recognizer fails, the recap can use the remaining evidence. Select the languages you use in **Review this device's setup** and check the recommendations for live and final transcription.

When you’re the only person listed on the microphone and the call has a separate meeting track, Sonafolio keeps the name you recorded with. If you shared the microphone, open **People** and run speaker detection on the microphone track. You can specify how many people spoke.

The transcript shows possible matches from saved voices. In a collection, Sonafolio checks the roster first. Outside a collection, only strong matches appear automatically. Use **Search all saved voices** in **People** to check other candidates. Confirm the name before using it in a recap.

Use **Session details** to change the title or description. Use **People** to listen to a speaker sample and review proposed names. Choose **Remember this voice** to use a name in future meetings. [Speaker name checks](voice-qualification.md)

**Notebook moments** keeps decisions, actions, questions, and bookmarks alongside their source. Enter a date or a phrase such as “tomorrow” when you set an action’s deadline. Sonafolio interprets relative dates from the meeting date and shows the original wording. **Today → Your commitments** lists open actions assigned to you, including actions in meetings outside a collection. Turn on **Remind me about due commitments** on **Today** for a daily reminder while Sonafolio is open. In a recurring meeting’s Agenda details, **Open from earlier meetings** links to the original actions and questions.

When a decision replaces an earlier one, open **Notebook moments** and choose **This replaces an earlier decision…**. Pick a decision from the same meeting series or collection. You can reopen its transcript from the link.

Use **Import transcript** for timed SRT and WebVTT, text, Markdown, or supported transcript JSON. Select several files to see a result for each one. Open Granola CSV and iCalendar files individually to choose what to import. Media import saves the original file and prepares audio for playback and transcription.

## Teach Sonafolio a spelling

Choose **Correct spelling** in **Transcript** or beside the private recap. Enter the word you heard and its preferred spelling. If you already used **Find**, the search text fills the first field. Check the matching lines and choose **Correct & remember**. Sonafolio updates this transcript and the selected private recap, keeping the previous draft in history. If no draft is selected, it checks the latest draft for that transcript.

**Match case** starts on. For example, changing “Solide” to “SOLEAD” leaves “une base solide” alone. The new name becomes a preferred spelling on this device. When the surrounding words suggest a name, Sonafolio can propose it in another transcript. Click the suggestion to review the line before saving. For a one-off correction, clear **Add the new spelling to preferred vocabulary** or use **Edit selected line**.

Correct a word in a transcript line, notes or a summary review and choose **Save & remember**. Sonafolio saves the edit and looks for a single spelling change. Ambiguous words become spelling hints. Use the regular save action to keep an edit local to that document.

For a saved summary or minutes preview, choose **Correct spelling**, enter the original and corrected words, and select **Correct & remember**. This creates a reviewed summary revision or changes the outgoing minutes preview and saves the spelling on this device. To change a direct quote, correct the source transcript. Check the preview before sharing.

For more control, edit a transcript line and choose **Save and review spelling**. Review the proposed changes, then choose a collection for project-specific terms or this computer for words you use across libraries. Use **Prefer this spelling** for ambiguous acronyms. A replacement rule can change other occurrences of the same words. Choose **Save spellings** to confirm.

In **Settings → General → Meeting preferences → Vocabulary**, use **Words** to add names or phrases. New words get a star. Click the star to change their priority. In **Corrections**, enter the recurring mistake on the left and the desired spelling on the right. Press Enter or click **Add**, then **Save**. Compatible transcription engines receive preferred spellings. Summaries, recaps and automatic meeting prep receive a short list of approved spellings found in the selected evidence. These choices do not train a model or rewrite existing drafts. Regenerate a draft to use new feedback.

## Prepare, summarize, and search

Sonafolio can prepare a brief from a calendar event using related meetings and imported material in the current library. Open source references to check the matches. Switch to **selected meetings only** to restrict the brief. Prepare offline using previously saved information. Refreshing Calendar or Drive requires a connection. With a local assistant installed, the app prepares a private recap after the transcript is ready. Open **Review drafts** to check a cited passage and mark it as an action, decision, or question. Choosing a revision for this transcript changes the draft shown in Notes. **Use for this meeting series** remembers the template for future recaps in that calendar series. Reset the series default to remove that preference. When a previous outline is available, review the headings and choose **Use the standard outline for the next draft only** to skip them once.

**Meeting timeline** brings speech, slides, and marked moments together. You can also ask questions about a notebook or collection and write summaries.

**Related passages** and **Ask library** can search the current local library. In **Search meetings**, use **Import a document…** to add a text PDF, Word document (.docx), PowerPoint presentation (.pptx), Markdown, or plain-text file. Search results open the matching page. Select up to six pages for a question, then enter it under **Ask about selected pages**. You can select pages across different searches and open the source page beside each answer. This uses the local assistant. Use **Save this search** to rerun the same words and filters. Search indexes and models stay on this computer. Collection access limits which recordings external MCP tools can read.

### Earlier meetings and Drive files

With local indexing enabled, Agenda can find earlier discussions even when the meeting title and series differ. To restrict the brief to handpicked notebooks, switch to manual selection. Check the original recording before relying on a flagged difference. A proposal may have changed, or the two speakers may have meant different things.

In the summary, open **Earlier meetings** to check dates and excerpts. **Open source** jumps to the earlier recording. **Summarize with this source** creates a new draft and includes the reference. **Add to summary** appends the excerpt to a reviewed revision. Dismissing a suggestion hides it for this view.

In Agenda or a summary, choose **Paste Drive link** to attach a link. Pasting grants no access to the contents. If your build offers **Attach from Drive**, use it to authorize a Google Doc, Slides presentation or plain text file. You can attach up to three files. Sonafolio reads up to 2 MB of text per file. After restarting, choose **Reload text** before preparing a new brief. A recording started from the event inherits its attachments.

Choose **Create Google Doc** on a saved summary or in the minutes preview. Check any links you want to include in the minutes. The new document opens in your browser. Sharing the document does not grant access to the linked files.

## Share and move notebooks

### Send minutes

Open **Share & export** and choose **Prepare minutes**. Sonafolio selects the transcript summary if one is available. You can deselect it and choose individual lines from the current recap, marked moments, transcript quotes or slide text. Including private notes adds the entire notes field.

Check the preview before copying or saving the minutes. Choose HTML for a file the recipient can open in a browser, or use Word, PDF, Markdown, or plain text. If you have connected a shared folder, use **Advanced sharing → Save HTML to shared folder** to save one reviewed revision there. **Open email draft** opens your mail app. For long messages, Sonafolio asks before replacing your clipboard. Paste the copied minutes into the draft and check the recipients before sending. A full backup includes private notes even if you excluded them from minutes.

### Export or back up a notebook

In **Notes** or **Transcript**, choose **Export transcript** to save the version you are viewing, including corrections and speaker labels. Choose **Export audio** to save the microphone or meeting track in its original FLAC or WAV format. Open **Session archive** for a ZIP of the session files. Use **Full notebook backup** and **Restore backup** to move a notebook with its retained media, transcript versions, notes, and revisions. The backup verifies file checksums and preserves the meeting ID.

### Share a copy with Google Drive

On Windows and macOS, open **Settings → Connections → Shared notebooks**. Choose a dedicated folder that Google Drive for desktop syncs.

Open a completed notebook, choose **Publish to shared folder**, then open the same folder on another computer and choose **Get a local working copy**. Check the folder's sharing permissions before publishing. Keep the active recording library on a local disk.

Open a shared revision and use **Revision feedback** to leave a comment about that copy. Anyone with access to the shared folder can read it. Use **Refresh** to pick up new comments.

Concurrent edits appear as separate shared revisions. Open the revision you want to keep and choose **Make this version current**. Sonafolio preserves the earlier branches.

On Linux, save a full backup ZIP and transfer it with the Drive website in your browser. Restore the ZIP in Sonafolio. The app does not directly link a Google Drive account. [Drive setup](https://sonafolio.acourtiol.com/#drive)

## Meeting companion

Starting a desktop recording opens **Meeting companion** by default. Keep browsing your notebooks or Agenda in the main window. Closing the companion leaves capture running. Reopen it from the recording bar or tray. Move the window beside your call and use **Hide content** when sharing your display. The companion stays above ordinary windows on Mac and Windows. On Mac, click the Sonafolio status icon for recording controls or choose **Meeting companion** to bring it forward over a fullscreen call. Use **Show content** to return to your notes after hiding them. In **Notes**, select text and use the formatting toolbar for emphasis, headings, lists and checklists. On narrow windows, hover over a tab icon to see its name.

In desktop version 1.2, the microphone button stays beside Pause and Stop. With Sonafolio focused, use **Ctrl+Shift+M** on Windows and Linux or **Command+Shift+M** on Mac. The desktop app also accepts **Alt+A** on Windows and Linux or **Command+Shift+A** on Mac. Outside text fields, **Ctrl+D** or **Command+D** works too. These shortcuts affect only the recording microphone. Meeting audio continues.

To mute the recording when you mute the call, enable **Settings → Recording & presentations → Mute with meeting**. On Mac, allow Accessibility access for Teams, Zoom or Webex. On Windows the meeting app must report its microphone state to Windows. In the updated Chrome companion, enable **Meeting cues → Microphone and presentation cues** for the selected tab. Detection can lag or miss a change if controls are hidden or ambiguous. Check for the crossed-out microphone before speaking privately. Unmute in Sonafolio to record your voice again.

Use **Notes**, **Prep**, **Transcript**, **Summary**, and **Ask** while the call is visible. The transcript and assistant run on your device. Summary catches up from captured speech and refreshes while you view it. Open a timestamp to see the source. Stop saves the meeting to your local library.

Choose **Settings → Recording & presentations → Live speaker labels** for the next recording. **Automatic** uses the local speaker runtime when there are at least eight available CPU threads and 8 GiB of available memory. **On** runs when the runtime is available. The transcript can show your configured name on the microphone track, match enrolled voices on the meeting track, or use labels such as **Person 1**. Short or ambiguous turns can stay unlabeled.

In Chrome, the Sonafolio side panel is the companion for Google Meet, Teams web, and Zoom Web App. Connect the Chrome profile once, then start from the panel in each meeting. Closing the panel leaves an approved capture running. [Chrome companion setup](chrome-capture.md)

## External tools

In **Settings → Connections → MCP server**, turn on **Enable local access**. The server is built into Sonafolio and runs only when a client starts it. Select the collections and types of content to share. For meetings without a collection, check **Include recordings outside collections**. A notebook in several collections requires access to each one. Changes apply to the next request.

Open **Setup guide** and choose **Copy JSON**. Merge the Sonafolio entry into your local MCP client’s configuration. If it has separate fields for a local stdio server, use **Copy command** and **Copy arguments**. The arguments are a JSON array. For apps with one argument per line, enter each array item separately. Restart the client and ask it to list your Sonafolio meetings. All apps using this configuration share the same permissions. If older connections have separate permissions, choose **Revoke older connections** and reconnect them with the shared configuration. Disabling MCP revokes access for all configurations in this library.

Clients that only accept a remote URL cannot launch this local server. Use **Copy context for AI** in a notebook to share a selected excerpt with them.

The local server uses standard input and output. A connected AI client may send information you approve to its own provider. Check the client's data practices before connecting. The app records a local access log with the time, client profile, tool name, outcome, and counts.

## Updates and troubleshooting

Open **Settings → Downloads → App updates** to check for a new Sonafolio release. On Windows and Apple silicon, turn on **Download updates automatically** to download signed updates while the app is idle. Save your work and choose **Restart and apply** when ready. Linux users install an updated package from the release page.

Open **Settings → Downloads** to check progress or retry a runtime or model download. For recording problems, open **Diagnostics** in Sonafolio and copy the latest error for a support request. Do not send recordings, calendar links, or access tokens with a report.
