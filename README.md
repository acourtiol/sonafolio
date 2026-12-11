# Sonafolio

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/brand/wordmark-reverse.svg">
  <img src="assets/brand/wordmark.svg" width="250" alt="Sonafolio">
</picture>

Sonafolio is a free, MIT-licensed desktop notebook for meetings. Record locally, correct the transcript, keep notes beside the conversation, and review decisions with links back to the source. It runs on Windows, macOS, and Linux, with English and French interfaces.

[Website](https://sonafolio.acourtiol.com/) · [Online docs](https://sonafolio.acourtiol.com/docs/) · [Installer releases](https://github.com/acourtiol/sonafolio/releases) · [Build from source](docs/development.md)

## Try Sonafolio

1. When a tagged installer release is available, download it for your computer and follow the [installation guide](docs/install.md).
2. Choose **Try a bilingual sample** to explore the app. You can do this before downloading any models.
3. Choose **New recording**, write a title, check the selected audio source, and start when the meeting is ready.
4. Review the transcript and mark actions, decisions, and questions. See the [user guide](docs/user-guide.md) for recording, sharing, and integrations.

Recordings, transcripts, notes, and remembered voices stay on your computer by default. Local transcription and the assistant use models installed on that computer. Connecting a remote service or sharing a file sends information only after you choose that feature.

## Google Calendar and Drive

Calendar linking uses Google's read-only access to events on calendars you own. In a desktop release with Google Calendar enabled, connect from **Settings → Connections**. You can also add a calendar link in Agenda. [Calendar connection guide and release status](https://sonafolio.acourtiol.com/#calendar) · [Privacy policy](https://sonafolio.acourtiol.com/privacy/)

On Windows and macOS, you can copy completed notebooks through a folder synced by Google Drive for desktop. On Linux, back up a notebook as a ZIP and move it through Drive in a browser. Sonafolio does not directly link a Google Drive account. [Drive instructions](https://sonafolio.acourtiol.com/#drive)

## For developers

The [development guide](docs/development.md) covers local builds. To add or improve a desktop translation, see [Translate Sonafolio](docs/translating.md). Packaging and release qualification are in [packaging/README.md](packaging/README.md). [Report an issue](https://github.com/acourtiol/sonafolio/issues) if you find a problem.
