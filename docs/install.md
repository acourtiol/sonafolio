# Install Sonafolio

The [Sonafolio home page](https://sonafolio.acourtiol.com/) suggests an installer for your computer. Check the operating system and processor before downloading. You can also download it from [Sonafolio releases](https://github.com/acourtiol/sonafolio/releases). Sonafolio does not require an app account.

## Choose a download

Apple hasn’t notarized Sonafolio, and the Windows installer has no publisher signature. You may see a warning when you open the app or install an update. Check the [Mac](#macos) or [Windows](#windows) instructions before you continue.

If your computer reports malware, says the file is damaged, or shows a different checksum, stop. Don’t turn off security protections. Download a fresh copy from the official release page or ask your IT team to check the file.

| Computer | Package |
| --- | --- |
| Mac with Apple silicon, macOS 15 or later | `Sonafolio-VERSION-macos-arm64.dmg` |
| Windows 11, x64 | `Sonafolio-VERSION-windows-x64.exe` |
| Windows 11, ARM64 | `Sonafolio-VERSION-windows-arm64.exe` |
| Linux, x64 | `Sonafolio-VERSION-linux-x64.AppImage` |
| Linux, ARM64 | `Sonafolio-VERSION-linux-arm64.AppImage` |

On Windows, check **Settings → System → About → System type**. Choose x64 for an Intel or AMD PC and ARM64 for a Snapdragon PC.

## App updates

If you use 1.1.2 or earlier, download the latest version from the website and install it once. Older versions look for a release with DEB and RPM packages and may report that you're up to date.

Open **Settings → Downloads → App updates** to check your schedule. By default, Sonafolio checks daily and downloads verified updates while idle. Save your work before applying an update. Active recordings and unsaved edits block restart.

## macOS

Open the DMG and drag **Sonafolio** to **Applications**. Eject the disk image, then start Sonafolio from **Applications**.

### If your Mac won’t open Sonafolio

You may see “Apple could not verify…” or “Élément Sonafolio non ouvert”. This means Apple couldn’t verify the app. Sonafolio uses an ad hoc signature and has no Apple Developer ID certificate.

1. Dismiss the message. [Check the installer](#verify-a-download) against the official GitHub release.
2. If you trust the download, open **System Settings → Privacy & Security** (**Réglages Système → Confidentialité et sécurité**).
3. Scroll to **Security** and find Sonafolio. Choose **Open Anyway** (**Ouvrir quand même**) and confirm. The button appears for about an hour after a launch attempt. If it’s missing, try opening the app from Applications again.

If your organization manages your Mac, your IT team may need to approve the app. [Apple’s guide to opening apps](https://support.apple.com/en-us/102445)

### Why your Mac may ask again after an update

Each build has a different signature. macOS can treat the update as a new app, even if you previously chose **Always Allow**. Keep one copy in Applications. Before your next call, check **Privacy & Security**.

- **Microphone** lets Sonafolio record your voice.
- **Screen & System Audio Recording** controls the sound from the meeting. Audio-only access is enough for sound. Grant screen access only if you also want to capture slides.
- **Keychain** stores your Google connection. If calendar updates pause, open **Agenda → Refresh calendar**. Only approve a Keychain request you expected. If you cancel, you can retry later.

If a prompt repeats on the same version, note the wording and app version. [Report the issue](https://github.com/acourtiol/sonafolio/issues) without sharing passwords, meeting details or calendar links.

## Windows

Open the Setup file for your processor. It installs Microsoft’s Visual C++ runtime if needed.

### If Windows protects your PC

The installer has no Authenticode signature. Windows may show **Unknown publisher** or SmartScreen may show **Windows protected your PC**. A new version can trigger the warning again.

1. [Check the installer](#verify-a-download) against the official GitHub release.
2. If you trust the file and SmartScreen offers **More info**, select it, check the file name and choose **Run anyway**.
3. If Windows blocks the installer without that choice, stop. Smart App Control has no exception for a single app. On a work computer, send your IT team the release link and checksum for review.

[Microsoft’s SmartScreen guide](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/smartscreen-reputation) and [Smart App Control FAQ](https://support.microsoft.com/en-gb/windows/security/threat-malware-protection/smart-app-control-frequently-asked-questions)

Closing the app window keeps Sonafolio available in the notification area beside the clock. Select its icon to reopen it. To exit, right-click the icon and choose **Quit Sonafolio**.

### NVIDIA graphics

Sonafolio checks your NVIDIA driver and GPU memory before offering CUDA transcription. [CUDA requirements and other transcription engines](local-engines.md#transcription)

## Linux

Save the AppImage to a permanent folder. Allow it to run as a program in your file manager, then double-click it. In a terminal, use the commands below from that folder. Replace `VERSION` with the release number and `x64` with `arm64` on ARM machines.

```sh
chmod +x Sonafolio-VERSION-linux-x64.AppImage
./Sonafolio-VERSION-linux-x64.AppImage
```

The builds target Ubuntu 24.04 or compatible systems. If you move the file, refresh the Chrome companion and MCP registrations. Versions through 1.1.2 used DEB and RPM packages.

With **Automatic** selected, Sonafolio records your microphone and the default audio monitor if PulseAudio or PipeWire-Pulse provides one. The Chrome companion can capture a meeting tab you select.

Setup downloads FFmpeg for media import if it can’t find a system installation. Sonafolio checks which local engines work on your computer and can fall back to the CPU. For app updates, check **Settings → Downloads** and replace the AppImage with the new version for your processor. Recording links are available on Windows and macOS. For presentation capture on Linux, see the [system picker requirements](user-guide.md#record).

Linux Calendar connections use Secret Service. Start and unlock a desktop keyring before connecting a Google account.

## First use

In version 1.2.1, open **Advanced options** to find **Transcription preference** and the list of files. If you already see **Transcription preference** on the first screen, you can choose it there.

Start with **Balanced** if you’re unsure. Choose **Faster** to see words sooner during a call or **More detail** (also called **More accurate**) if you can wait a little longer. Choose automatic language detection if your meetings use several languages.

If you keep the audio, Sonafolio can listen again after the call to correct words it missed. This takes extra time. It keeps the original transcript and skips meetings you’ve already edited.

Setup shows the total download size. These files let your computer transcribe and summarize meetings locally. If you see **Download details**, open it to review the individual files. You can start the download now or let Sonafolio handle it in the background. Adding your name and calendar is optional. [Local engines and models](local-engines.md)

Joining a call now? Choose **Open recording setup** while the device check runs. Check the audio source and retention before pressing Start. If transcription is unavailable, you need to keep the audio to transcribe later. In **Settings**, choose English or French for the interface and light or dark appearance. Both follow your system by default.

Open **Today** for recent meetings and your next recording. During a recording, use the private notepad and mark actions, decisions, questions, or bookmarks. Afterward, review the transcript and use **Prepare minutes** to choose what to export.

In a desktop release with Google Calendar enabled, open **Settings → Connections** and choose **Connect Google Calendar**. Sonafolio requests read-only access to events on calendars you own. You can also add a calendar link in Agenda. To use Google Drive, choose a dedicated synced folder in **Settings → Connections → Shared notebooks** on Windows or macOS. On Linux, save a full backup ZIP and transfer it through the Drive website. [Calendar connection guide and release status](https://sonafolio.acourtiol.com/#calendar) and [Drive setup](https://sonafolio.acourtiol.com/#drive)

## Verify a download

Find your version on [GitHub Releases](https://github.com/acourtiol/sonafolio/releases) and open **SHA256SUMS** under **Assets**. Find the line with your exact installer name. Compare its long string of letters and numbers with the result from your computer.

- **Mac**. In Terminal, type `shasum -a 256` followed by a space, drag the DMG into Terminal and press Return.
- **Windows**. In PowerShell, type `Get-FileHash -Algorithm SHA256` followed by a space, drag the installer into the window and press Enter. Compare the **Hash** value. Uppercase and lowercase letters count as the same.
- **Linux**. Run `sha256sum` followed by the path to the AppImage.

A match means the file matches the release. It doesn’t guarantee that the software is safe. If the values differ, discard the file.

### Verify who published the checksums

GitHub Actions signs the checksum list with Sigstore. This lets you verify which workflow published it. Gatekeeper and SmartScreen use separate checks. Download both `SHA256SUMS` and `SHA256SUMS.sigstore.json` into the same folder. To verify the release signature, install Cosign 3 and use the exact tag for your installer. This example verifies version 1.2.1.

```sh
cosign verify-blob --bundle SHA256SUMS.sigstore.json --certificate-identity "https://github.com/acourtiol/sonafolio/.github/workflows/desktop-preview.yml@refs/tags/v1.2.1" --certificate-oidc-issuer "https://token.actions.githubusercontent.com" SHA256SUMS
```

[Sigstore verification](https://docs.sigstore.dev/cosign/verifying/verify/)
