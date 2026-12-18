# Sonafolio

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/brand/wordmark-reverse.svg">
  <img src="assets/brand/wordmark.svg" width="250" alt="Sonafolio">
</picture>

Sonafolio records meetings on your computer. Take notes during a call, then use timestamps to find a slide or replay the conversation if you kept the audio. You can correct names in the transcript and save the spelling for future meetings.

The desktop app is free and MIT-licensed. It runs on Windows, macOS, and Linux in English and French.

[Website](https://sonafolio.acourtiol.com/) · [Online docs](https://sonafolio.acourtiol.com/docs/) · [Installer releases](https://github.com/acourtiol/sonafolio/releases) · [Build from source](docs/development.md)

## Try Sonafolio

1. Download the installer for your computer and follow the [installation guide](docs/install.md).
2. Review the recommended local models and recording source during setup.
3. Choose **New recording**, write a title, check the selected audio source, and start when the meeting is ready.
4. Review the transcript and mark actions, decisions, and questions. See the [user guide](docs/user-guide.md) for recording, sharing, and integrations.

Recordings, transcripts, notes, and remembered voices stay on your computer by default. Local transcription and the assistant use models installed on that computer. You control which notebooks and excerpts you share with other people and external tools.

## Google Calendar and Drive

Open **Settings → Connections** to connect Google Calendar. Sonafolio asks for read-only access to events on calendars you own. Agenda shows calls by default. Choose **All events** to see other appointments. You can also add a calendar link without signing in. [Calendar connection guide and release status](https://sonafolio.acourtiol.com/#calendar) · [Privacy policy](https://sonafolio.acourtiol.com/privacy/)

On Windows and macOS, you can copy completed notebooks through a folder synced by Google Drive for desktop. On Linux, back up a notebook as a ZIP and move it through Drive in a browser. Starting with 1.2, you can attach a Drive link to a meeting or create a Google Doc from a summary or reviewed minutes. [Drive instructions](https://sonafolio.acourtiol.com/#drive)

## Downloads and integrations

The [Chrome companion](docs/chrome-capture.md) can record a meeting tab. The [MCP server](docs/user-guide.md#external-tools) comes with the desktop app. You choose which collections a client can read.

Sonafolio downloads speech and assistant tools for your computer. You can review the [signed runtime catalog](https://github.com/acourtiol/sonafolio-runtimes/releases/latest) or check progress in **Settings → Downloads**.

## For developers

The [development guide](docs/development.md) covers local builds. To add or improve a desktop translation, see [Translate Sonafolio](docs/translating.md). Packaging and release qualification are in [packaging/README.md](packaging/README.md). [Report an issue](https://github.com/acourtiol/sonafolio/issues) if you find a problem.
