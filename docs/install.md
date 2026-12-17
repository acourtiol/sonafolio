# Install Sonafolio

The [Sonafolio home page](https://sonafolio.acourtiol.com/) suggests an installer for your computer. Check the operating system and processor before downloading. You can also download it from [Sonafolio releases](https://github.com/acourtiol/sonafolio/releases). Sonafolio does not require an app account.

| Computer | Package |
| --- | --- |
| Mac with Apple silicon, macOS 15 or later | `Sonafolio-VERSION-macos-arm64.dmg` |
| Windows 11, x64 | `Sonafolio-VERSION-windows-x64.exe` |
| Ubuntu 24.04 or compatible x86-64 Linux | `sonafolio_VERSION_amd64.deb` |
| Fedora 44 or compatible x86-64 Linux | `sonafolio-VERSION-1.x86_64.rpm` |

## App updates

In version 1.1.1 or later, open **Settings → Downloads → App updates**. On Windows x64 and Apple silicon, enable **Download updates automatically** to check daily while the app is open. An existing automatic schedule stays in effect. Sonafolio downloads a signed update while idle and shows a notice in the sidebar. Save your work and choose **Restart and apply** when ready. Active recordings and unsaved edits block restart.

If you use 1.0.0, install the new version once from the website. This enables future app updates and connects Sonafolio to the new source for runtime downloads. Linux uses your package manager for installation. Preview builds and unpackaged copies can use the release page.

### Native ARM64 previews

The **Native ARM64 desktop preview** workflow builds a Windows 11 installer and
portable ZIP, an `arm64` DEB for Ubuntu 24.04 and compatible systems, and an
`aarch64` RPM for Fedora 44 and compatible systems. These CI artifacts check the
native binaries and package installation. Physical device qualification is
tracked per accelerator and workload.

## macOS

Open the DMG and drag **Sonafolio** to **Applications**. Eject the disk image, then start Sonafolio from **Applications**.

The app's current signature is ad hoc. If macOS blocks the first launch, choose **Done**. Confirm that the download came from the Sonafolio release page, then open **System Settings → Privacy & Security**. Find the Sonafolio notice under **Security**, choose **Open Anyway**, and confirm. Apple makes this option available for about an hour after the first launch attempt. [Apple's first-launch guide](https://support.apple.com/en-us/102445)

On a managed Mac, your IT team may control this setting. Send them the release link, version, and checksum files.

## Windows

Open the installer and follow Setup. It installs Microsoft's Visual C++ runtime if your computer needs it.

Windows SmartScreen may show **Windows protected your PC** because the installer does not carry an Authenticode publisher signature. Check that the installer came from the Sonafolio releases page and compare its checksum with the release files. If you trust the download and choose to continue, open **More info** and then **Run anyway**. On a managed computer, ask your IT team to review the release link and checksum instead. [Microsoft SmartScreen guidance](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/smartscreen-reputation)

Closing the app window keeps Sonafolio available in the notification area beside the clock. Select its icon to reopen it. To exit, right-click the icon and choose **Quit Sonafolio**.

### NVIDIA graphics

Sonafolio checks your NVIDIA driver and GPU memory before offering CUDA transcription. [CUDA requirements and other transcription engines](local-engines.md#transcription)

## Ubuntu and Fedora

Open the downloaded package with your software installer and confirm the installation. You can also install it from a terminal. Replace the filename with the name of the package you downloaded.

```sh
sudo apt install ./sonafolio_VERSION_amd64.deb
sudo dnf install ./sonafolio-VERSION-1.x86_64.rpm
```

These are standalone packages. They are not signed as an APT or RPM repository. Ask your IT team to review them if your organization requires installation from an approved package repository.

With **Automatic** selected, Sonafolio records your microphone and the default audio monitor if PulseAudio or PipeWire-Pulse provides one. The Chrome companion can capture a meeting tab you select.

Setup downloads FFmpeg for media import if it can’t find a system installation. Sonafolio checks which local engines work on your computer and can fall back to the CPU. For app updates, check **Settings → Downloads** and install the matching DEB or RPM with your package manager. Recording links are available on Windows and macOS. For presentation capture on Linux, see the [system picker requirements](user-guide.md#record).

Linux Calendar connections use Secret Service. Start and unlock a desktop keyring before connecting a Google account.

## First use

On first launch, Sonafolio checks your computer and shows the combined download size for transcription and the local assistant before you start. Setup selects models for transcription, meeting preparation, summaries, and questions. Choose **Advanced options** to review individual downloads or adjust transcription settings. **Connections and name** is optional. [Local engines and models](local-engines.md)

Joining a call now? Choose **Open recording setup** while the device check runs. Check the audio source and retention before pressing Start. If transcription is unavailable, you need to keep the audio to transcribe later. In **Settings**, choose English or French for the interface and light or dark appearance. Both follow your system by default.

Open **Today** for recent meetings and your next recording. During a recording, use the private notepad and mark actions, decisions, questions, or bookmarks. Afterward, review the transcript and use **Prepare minutes** to choose what to export.

In a desktop release with Google Calendar enabled, open **Settings → Connections** and choose **Connect Google Calendar**. Sonafolio requests read-only access to events on calendars you own. You can also add a calendar link in Agenda. To use Google Drive, choose a dedicated synced folder in **Settings → Connections → Shared notebooks** on Windows or macOS. On Linux, save a full backup ZIP and transfer it through the Drive website. [Calendar connection guide and release status](https://sonafolio.acourtiol.com/#calendar) · [Drive setup](https://sonafolio.acourtiol.com/#drive)

## Verify a download

Each desktop release includes a checksum file and a Sigstore signature bundle. To verify the release signature, install Cosign 3 and use the exact tag for your installer. This example verifies version 1.0.0.

```sh
cosign verify-blob --bundle SHA256SUMS.sigstore.json --certificate-identity "https://github.com/acourtiol/sonafolio/.github/workflows/desktop-preview.yml@refs/tags/v1.0.0" --certificate-oidc-issuer "https://token.actions.githubusercontent.com" SHA256SUMS
```

Then compare your installer with its entry in `SHA256SUMS`. Use `shasum -a 256 <filename>` on Mac, `Get-FileHash -Algorithm SHA256 <filename>` in PowerShell, or `sha256sum <filename>` on Linux. Discard the installer if the checksum differs. [Sigstore verification](https://docs.sigstore.dev/cosign/verifying/verify/)
