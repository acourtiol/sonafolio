# Sonafolio user guide

This guide covers the main ways to record, review, and share a meeting. For installation, first-launch prompts, and platform-specific requirements, see [Install Sonafolio](install.md).

## Your first meeting

Choose **Try a bilingual sample** to explore the reader. Choose **New recording** to create a private notepad, add a title, check the selected audio source, and start recording. Give Sonafolio access to your microphone or system audio when your operating system asks.

The recommended setup selects transcription and assistant models for the computer. Choose **Advanced options** to review individual downloads, languages, and recording sources. The **Test microphone** check shows input levels and does not save audio.

Choose **Transcription language** in recording setup or advanced onboarding. Use **Detect language** when the language is uncertain or the meeting switches languages. For a fixed language, Sonafolio selects a compatible model. Whisper Large-v3 and Turbo offer up to 100 languages. Parakeet detects speech automatically within its 25-language coverage.

Use **Output language** in the assistant panel to choose the language of a summary or recap. **Follow transcript language** is the default. Writing quality depends on the selected assistant model and language.

Recordings and transcripts are saved in your local library. A new library starts in the Sonafolio folder in your home directory. You can open a different library from the app. Disk encryption depends on your operating system and storage settings.

## Agenda and Calendar

Open **Settings → Connections** and choose **Connect Google Calendar**. Google sign-in opens in your browser. Agenda reads the next 14 days of events on calendars you own. It can use event titles and details to show upcoming meetings and prepare a brief on this computer.

Google has verified Sonafolio’s branding. Public Calendar linking still needs Google’s approval for Calendar access.

Select an event and choose **Prepare** to open its details. Choose **Prepare on this device** to create a brief with your local assistant. **Use in new recording** adds the event and brief to a new notebook. Disconnect Calendar from **Settings → Connections**. This clears the saved credential and unsaved Agenda data. [Calendar privacy details](https://sonafolio.acourtiol.com/privacy/#google-data)

You can also choose **Use a calendar link** to subscribe with a private iCalendar address. Treat that link like a password. On **Today**, turn on **Remind me before meetings** to see a reminder in the ten minutes before a timed event while Sonafolio is open.

## Record

Sonafolio can capture a microphone and system audio. On Linux, system audio uses the default PulseAudio or PipeWire-Pulse monitor. The recording setup lets you choose **Microphone only**, **System audio**, **Chrome meeting tab**, **Teams desktop**, or another app when that source is supported. Check the source before recording because system audio can include notifications and other apps.

Use the notepad while recording. Mark decisions, actions, questions, or bookmarks as they come up. The recording screen shows separate input levels. Select the microphone to mute or unmute it. A red microphone with a slash shows that Sonafolio has muted the input. Select the pause bars to pause, the triangle to resume, or the square to stop and save. On Windows and macOS, the notification area or menu bar keeps recording controls available when the main window is closed.

Choose **Collapse console** for floating captions and recording controls. Use **Settings → Audio retention** to keep FLAC or WAV audio, or choose **Transcript only** to keep text. Transcript-only recording needs a local transcription model. Imported source files are always retained.

For slides, use **Presentation capture** on Windows or macOS to select part of a meeting window. Sonafolio saves changed frames with the recording. Open **Presentations** to browse the captured images, read recognized text, and jump to the corresponding transcript.

## Review and organize

Open a completed notebook to read and correct the transcript. You can add or split lines, change speakers, and create another transcript version from retained audio. Use a timestamp to return to the recording.

Use **Session details** to change the title or description. Use **People** to listen to a speaker sample and review proposed names. Choose **Remember this voice** to use a name in future meetings. [Speaker name checks](voice-qualification.md)

**Notebook moments** keeps decisions, actions, questions, and bookmarks alongside their source. Enter a date or a phrase such as “tomorrow” when you set an action’s deadline. Sonafolio interprets relative dates from the meeting date and shows the original wording. **Today → Your commitments** lists open actions assigned to you, including actions in meetings outside a collection. Turn on **Remind me about due commitments** on **Today** for a daily reminder while Sonafolio is open. In a recurring meeting’s Agenda details, **Open from earlier meetings** links to the original actions and questions.

When a decision replaces an earlier one, open **Notebook moments** and choose **This replaces an earlier decision…**. Pick a decision from the same meeting series or collection. You can reopen its transcript from the link.

Use **Import transcript** for timed SRT and WebVTT, text, Markdown, or supported transcript JSON. Select several files to see a result for each one. Open Granola CSV and iCalendar files individually to choose what to import. Media import saves the original file and prepares audio for playback and transcription.

## Prepare, summarize, and search

Sonafolio can prepare a brief from a calendar event and selected local notebooks. With a local assistant installed, the app prepares a private recap after the transcript is ready. Open **Review drafts** to check a cited passage and mark it as an action, decision, or question. **Meeting timeline** brings speech, slides, and marked moments together. You can also ask questions about a notebook or collection and write summaries.

For an OpenAI-compatible remote assistant, open **Settings → Remote assistant**, add the server address and optional model or key, then choose **Use remote assistant**. Sonafolio names the destination and notebook material before it sends a request. API keys stay in the operating system's credential store.

You can configure a separate server for retained audio under **Settings → Remote re-transcription**. In **Re-transcribe**, select **Remote server** when you want to send audio to it. Recording, live captions, and related-passage search use local engines.

**Related passages** and **Ask library** can search the current local library. In **Search meetings**, use **Import a document…** to add a text PDF, Markdown, or plain-text file. Search results open the matching page. Select up to six pages for a question, then enter it under **Ask about selected pages**. You can select pages across different searches and open the source page beside each answer. This uses the local assistant. Use **Save this search** to rerun the same words and filters. Search indexes and models stay on this computer. Collection access limits which recordings external MCP tools can read.

## Share and move notebooks

Choose **Share minutes** in a notebook to select a summary, marked moments, transcript quotes, or slide text. The preview shows what goes into the clipboard or file. Choose HTML for a file the recipient can open in a browser, or use Word, PDF, Markdown, or plain text. If you have connected a shared folder, use **Advanced sharing → Save HTML to shared folder** to save one reviewed revision there. Include private notes only when you want the recipient to read them.

Use **Full notebook backup** and **Restore backup** to move a notebook with its retained media, transcript versions, notes, and revisions. The backup verifies file checksums and preserves the meeting ID.

On Windows and macOS, choose a dedicated folder synced by Google Drive for desktop under **Settings → Shared notebooks**. Open a completed notebook, choose **Publish to shared folder**, then open the same folder on another computer and choose **Get a local working copy**. Check the folder's sharing permissions before publishing. Keep the active recording library on a local disk.

Open a shared revision and use **Revision feedback** to leave a comment about that copy. Anyone with access to the shared folder can read it. Use **Refresh** to pick up new comments.

Concurrent edits appear as separate shared revisions. Open the revision you want to keep and choose **Make this version current**. Sonafolio preserves the earlier branches.

On Linux, save a full backup ZIP and transfer it with the Drive website in your browser. Restore the ZIP in Sonafolio. The app does not directly link a Google Drive account. [Drive setup](https://sonafolio.acourtiol.com/#drive)

## Meeting companion

Starting a desktop recording opens **Meeting companion** by default. Keep browsing your notebooks or Agenda in the main window. Closing the companion leaves capture running. Reopen it from the recording bar or tray. Move the window beside your call and use **Hide content** when sharing your display. Windows and macOS can keep the companion on top.

Use **Notes**, **Prep**, **Transcript**, **Summary**, and **Ask** while the call is visible. The transcript and assistant run on your device. Summary catches up from captured speech and refreshes while you view it. Open a timestamp to see the source. Stop saves the meeting to your local library.

Choose **Settings → Recording → Live speaker labels** for the next recording. **Automatic** uses the local speaker runtime when there are at least eight available CPU threads and 8 GiB of available memory. **On** runs when the runtime is available. The transcript can show your configured name on the microphone track, match enrolled voices on the meeting track, or use labels such as **Person 1**. Short or ambiguous turns can stay unlabeled.

In Chrome, the Sonafolio side panel is the companion for Google Meet, Teams web, and Zoom Web App. Connect the Chrome profile once, then start from the panel in each meeting. Closing the panel leaves an approved capture running. [Chrome companion setup](chrome-capture.md)

## External tools

In **Settings → External tools (MCP)**, choose a client and the collections it may read. Access to transcripts, generated summaries, and approved minutes is separate. A notebook in several collections requires access to each one. Changes apply to the next request.

- For Claude Desktop, open the bundled extension from that screen.
- For Gemini CLI, merge the copied server entry into the `mcpServers` object in `~/.gemini/settings.json`. [Gemini CLI configuration](https://geminicli.com/docs/tools/mcp-server/)
- For another local client, choose **Copy client configuration**. Use **Copy context for AI** in a notebook to share a selected excerpt with a client that cannot run a local server.

The local server uses standard input and output. A connected AI client may send information you approve to its own provider. Check the client's data practices before connecting. The app records a local access log with the time, client profile, tool name, outcome, and counts.

## Updates and troubleshooting

On Windows and macOS, open **Settings → General → App updates** to check for a new Sonafolio release. Choose Manual, Every startup, or a daily, weekly, or monthly check at startup. When an update is available, open its release page to get the installer. Linux users install an updated package from the release page.

Open **Settings → Downloads** to check progress or retry a runtime or model download. For recording problems, open **Diagnostics** in Sonafolio and copy the latest error for a support request. Do not send recordings, calendar links, or access tokens with a report.
