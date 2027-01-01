# Install Sonafolio

Sonafolio runs without an app account. Download the installer for your operating system and processor from the website or GitHub Releases. [Sonafolio website](https://sonafolio.acourtiol.com/) · [GitHub Releases](https://github.com/acourtiol/sonafolio/releases)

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

## macOS

Open the DMG, drag **Sonafolio** to **Applications**, eject the disk image, then start Sonafolio from **Applications**.

You can also run the installer in Terminal.

```sh
curl -fsSL https://raw.githubusercontent.com/acourtiol/sonafolio/main/packaging/macos/install.sh | /bin/sh
```

The script downloads the latest stable DMG, checks it against the release’s `SHA256SUMS` and installs Sonafolio in your user Applications folder (`~/Applications`). Gatekeeper settings stay as they were.

### If your Mac won’t open Sonafolio

Sonafolio uses an ad hoc signature. Apple notarization requires a paid Apple Developer account. Without it, you may see “Apple could not verify…” or “Élément Sonafolio non ouvert”.

1. Dismiss the message. [Check the installer](#verify-a-download) against the official GitHub release.
2. If you trust the download, open **System Settings**, then **Privacy & Security** (**Réglages Système**, **Confidentialité et sécurité**).
3. Scroll to **Security** and find Sonafolio. Choose **Open Anyway** (**Ouvrir quand même**) and confirm. The button appears for about an hour after a launch attempt. If it’s missing, try opening the app from Applications again.

If your organization manages your Mac, your IT team may need to approve the app. [Apple’s guide to opening apps](https://support.apple.com/en-us/102445)

### Why your Mac may ask again after an update

Each build has a different signature. macOS can treat the update as a new app, even if you previously chose **Always Allow**. Use the same installation method for updates. If you switched methods, keep just one copy of the app in either `/Applications` or `~/Applications`. Before your next call, check **Privacy & Security**.

- **Microphone** lets Sonafolio record your voice.
- **Screen & System Audio Recording** controls the sound from the meeting. Audio-only access is enough for sound. Grant screen access only if you also want to capture slides.
- **Keychain** stores your Google connection. If calendar updates pause, open **Agenda** and select **Refresh calendar**. Only approve a Keychain request you expected. If you cancel, you can retry later.

If a prompt repeats on the same version, note the wording and app version. [Report the issue](https://github.com/acourtiol/sonafolio/issues) without sharing passwords, meeting details or calendar links.

## Windows

Open the Setup file for your processor. It installs Microsoft’s Visual C++ runtime if needed.

You can also run the installer in PowerShell.

```powershell
irm https://raw.githubusercontent.com/acourtiol/sonafolio/main/packaging/windows/install.ps1 | iex
```

The script selects the package for your processor and checks it against the latest stable release’s `SHA256SUMS` before it starts Setup. Smart App Control can still block unsigned files. See the [Windows security prompts](#if-windows-protects-your-pc).

### If Windows protects your PC

The installer has no Authenticode signature. Windows may show **Unknown publisher** or SmartScreen may show **Windows protected your PC**. A new version can trigger the warning again.

1. [Check the installer](#verify-a-download) against the official GitHub release.
2. If you trust the file and SmartScreen offers **More info**, select it, check the file name and choose **Run anyway**.
3. If Windows blocks the installer without that choice, stop. Smart App Control has no exception for a single app. On a work computer, send your IT team the release link and checksum for review.

[Microsoft’s SmartScreen guide](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/smartscreen-reputation) and [Smart App Control FAQ](https://support.microsoft.com/en-gb/windows/security/threat-malware-protection/smart-app-control-frequently-asked-questions)

Closing the app window keeps Sonafolio available in the notification area beside the clock. Select its icon to reopen it. To exit, right-click the icon and choose **Quit Sonafolio**.

## Linux

Save the AppImage to a permanent folder. Allow it to run as a program in your file manager, then double-click it. In a terminal, use the commands below from that folder. Replace `VERSION` with the release number and `x64` with `arm64` on ARM machines.

```sh
chmod +x Sonafolio-VERSION-linux-x64.AppImage
./Sonafolio-VERSION-linux-x64.AppImage
```

The builds target Ubuntu 24.04 and compatible systems. If you move the file, repair the Chrome connection and update the path in any MCP client configuration.

For meeting audio on Linux, Sonafolio uses the default PulseAudio or PipeWire-Pulse monitor. For a specific Chrome tab, use the [Chrome companion](chrome-capture.md). See the [presentation picker requirements](user-guide.md#record). Start and unlock a Secret Service keyring before connecting Google Calendar.

## First use

Check the meeting language on the setup screen. Sonafolio suggests your system language when it recognizes it. Choose **Auto-detect** if the language varies between meetings. Review the total before selecting **Set up**. **Download details** shows which files Sonafolio needs to transcribe, identify speakers and draft minutes on your computer. Download the models before your first call if you can. A name and calendar connection are optional.

If the meeting is about to start, open **Advanced options** and choose **Open recording setup**. To transcribe a meeting after recording without a model, keep the audio. The [first meeting checklist](user-guide.md#your-first-meeting) covers permissions and the ten-second audio test.

## App updates

Open **Settings**, then **Downloads** and **App updates**. By default, Sonafolio checks daily and downloads verified updates while idle. Save your changes before choosing **Restart and apply**. An active recording or unsaved edits block restart.

If you're upgrading from version 1.1.2 or earlier, download and install the current version once. Earlier builds look for a release with DEB and RPM packages and may report that you're up to date.

## Recover unfinished recordings from the former .NET app

Open each old local library in this release and let recovery finish. Check the recovered audio and transcript, then back up the library. A later release will retire recovery for unfinished .NET recordings. Completed notebooks remain readable.

## Verify a download

Find your version on [GitHub Releases](https://github.com/acourtiol/sonafolio/releases) and open **SHA256SUMS** under **Assets**. Find the line with your exact installer name. Compare its long string of letters and numbers with the result from your computer.

- **Mac**. In Terminal, type `shasum -a 256` followed by a space, drag the DMG into Terminal and press Return.
- **Windows**. In PowerShell, type `Get-FileHash -Algorithm SHA256` followed by a space, drag the installer into the window and press Enter. Compare the **Hash** value. Uppercase and lowercase letters count as the same.
- **Linux**. Run `sha256sum` followed by the path to the AppImage.

A match means the file matches the release. It doesn’t guarantee that the software is safe. If the values differ, discard the file.

### Verify who published the checksums

GitHub Actions signs the checksum list with Sigstore. This lets you verify which workflow published it. Gatekeeper and SmartScreen use separate checks. Download both `SHA256SUMS` and `SHA256SUMS.sigstore.json` into the same folder. To verify the release signature, install Cosign 3 and use the exact tag for your installer. This example verifies version 1.4.1.

```sh
cosign verify-blob --bundle SHA256SUMS.sigstore.json --certificate-identity "https://github.com/acourtiol/sonafolio/.github/workflows/desktop-preview.yml@refs/tags/v1.4.1" --certificate-oidc-issuer "https://token.actions.githubusercontent.com" SHA256SUMS
```

[Sigstore verification](https://docs.sigstore.dev/cosign/verifying/verify/)
