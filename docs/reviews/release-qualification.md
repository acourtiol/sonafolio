# Desktop release checks

Install the signed package on each supported platform. Use a synthetic meeting to test recording, transcription, speaker correction, local preparation, export, backup, and restore. Check keyboard navigation and a screen reader through recording, review, and consent.

- On Windows, confirm the expected GPU backend on compatible NVIDIA, AMD, and Intel hardware. Use the transcript’s backend diagnostic to distinguish actual acceleration from CPU fallback.
- On macOS, check first launch and permission prompts on Apple silicon. Quit through the menu, Dock, and tray during recording and while editing. Verify that pending work is saved or recoverable.
- On Linux, install both native packages and check the available playback monitor, Chrome capture, and Calendar with an unlocked credential vault.

Use a fresh Google account to check the release client after Google approves the brand and scope. Check denial, disconnect, revocation, and reconnect. Round-trip a synthetic notebook through a synced folder on Windows or macOS, and transfer a backup ZIP through the Drive website on Linux.

[Installer and OAuth checks](https://github.com/acourtiol/sonafolio/blob/main/packaging/README.md#public-release-qualification)
