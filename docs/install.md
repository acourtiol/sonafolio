# Install Sonafolio

Download the installer for your computer from the project's release page. Installing and using Sonafolio locally requires no Sonafolio account. [Sonafolio releases](https://github.com/acourtiol/sonafolio/releases)

| Your computer | Download |
| --- | --- |
| Mac with Apple silicon, macOS 15 or later | `Sonafolio-VERSION-macos-arm64.dmg` |
| Windows 11 with an Intel or AMD processor | `Sonafolio-VERSION-windows-x64.exe` |
| Ubuntu 24.04 or a compatible x86-64 distribution | `sonafolio_VERSION_amd64.deb` |
| Fedora 44 or a compatible x86-64 distribution | `sonafolio-VERSION-1.x86_64.rpm` |

### Mac

1. Open the downloaded **.dmg**. In the Finder window, drag **Sonafolio** onto **Applications**. If an earlier copy is there, quit Sonafolio before replacing it.
2. Eject the disk image. Open **Applications** and double-click **Sonafolio**.
3. The pilot uses an ad-hoc code signature. If macOS says it cannot verify the developer, dismiss the message with **Done**. After checking that you downloaded the official release, open **System Settings → Privacy & Security**, scroll to **Security**, choose **Open Anyway** beside Sonafolio and confirm. Apple makes this option available for about an hour after the first launch attempt. macOS remembers the exception for that copy. [Apple’s first-launch instructions](https://support.apple.com/en-us/102445)
4. On a company Mac, IT policy can hide **Open Anyway**. Give IT the release link, version and checksum bundle so they can approve the app. A damaged-download or malware alert calls for a fresh download or an IT check. [Apple’s guidance for managed Macs](https://support.apple.com/guide/deployment/gatekeeper-and-runtime-protection-dep323ab8aa3/web)

### Windows

Open the **.exe** and follow Setup. Setup downloads Microsoft’s Visual C++ runtime if your computer needs it. Pilot downloads show an unknown publisher. If SmartScreen displays **Windows protected your PC**, check the release source and filename. On a personal PC, **More info → Run anyway** may be available. If Windows or your organization's policy blocks the installer, give IT the release link and checksum bundle. Changing system-wide security settings is unnecessary. [Microsoft’s SmartScreen guidance](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/smartscreen-reputation)

Closing the Sonafolio window keeps it running in the Windows notification area beside the clock. Select its icon to reopen your meeting. Windows may put the icon under **Show hidden icons**. Right-click the icon and choose **Quit Sonafolio** to exit.

#### Windows PCs with NVIDIA graphics

Install a current NVIDIA display driver and restart Sonafolio after a driver change. First-run setup detects the GPU and driver on the device. When the driver exposes CUDA 12.4 or newer and at least 4 GiB of video memory is available, a fresh automatic setup includes the CUDA transcription engine. The assistant also considers NVIDIA acceleration when the model fits the available memory. Confirm the download once. The publisher packages include the CUDA runtime libraries. For this release the two engines together download about 1.50 GB, plus the models you choose. Sonafolio can use Vulkan or CPU when CUDA is unavailable. The local calibration results in **Settings → Advanced → Models & hardware** show what worked on that machine. [NVIDIA driver compatibility](https://docs.nvidia.com/deploy/cuda-compatibility/)

### Ubuntu and Fedora

Open the downloaded package with your software installer and confirm the installation. Open **Sonafolio** from the applications menu. The package manager might request your computer's administrator password. Users who prefer a terminal can run one of these commands, replacing the filename with the downloaded one.

```sh
sudo apt install ./sonafolio_VERSION_amd64.deb
sudo dnf install ./sonafolio-VERSION-1.x86_64.rpm
```

These are standalone packages distributed by the Sonafolio project. If your organization requires packages signed by a trusted APT or RPM repository, give IT the release link for approval. On Linux, Automatic captures your microphone and the default playback monitor when PulseAudio or PipeWire-Pulse provides one. The Chrome companion can capture a selected meeting tab. To import MP3, M4A, FLAC or video, install FFmpeg through your software manager. Sonafolio finds it on your PATH. Automatic inference setup uses the CPU. Native presentation capture requires Windows or macOS. Linux Google connections use an unlocked Secret Service keyring. [APT local packages](https://documentation.ubuntu.com/server/how-to/software/package-management/) · [DNF install](https://dnf5.readthedocs.io/en/latest/commands/install.8.html)

### First use

On first launch, Sonafolio checks your hardware and shows the combined download size for transcription and the local assistant. **Download and open sample** starts those downloads and opens a bilingual meeting you can explore while they run. Setup automatically selects a model for meeting prep, summaries, and questions. Use **Advanced options** to review individual downloads and adjust transcription preferences. **Connections and name** is optional. **Try the sample** lets you explore without downloading models.

Open **Settings → Connections** to connect Google Calendar and Google Drive through your browser. Calendar loads upcoming events into Agenda. To back up a single meeting, open **Share minutes → Advanced sharing → Back up notebook to Google Drive** in its notebook. To restore, connect the same Google account and choose **Open backups** under Google Drive. The restore screen shows the destination library before you choose a backup.

Open **Today** for your next recording and recent meetings. Fresh installs use **Automatic** meeting audio. Review the source before your first recording. Once your setup is ready, you can start a current or imminent calendar meeting by name with one click. **Record another meeting** starts an unscheduled session. You can accept or edit a suggested title inside its notebook after saving.

During recording, type in the private notepad. Select a phrase or leave your cursor on a line and choose **Mark text as decision**. Saved notebooks open on their decisions, actions and available recap. Use a timestamp to review the source, or **Copy decision** to copy just the meeting title, time and decision. Private notes stay in the notebook.

For the unpublished Chrome pilot, **Add to Chrome…** opens Chrome’s extension manager and copies the companion’s folder path. Turn on **Developer mode**, choose **Load unpacked** and paste the path. On each call, open the extension on the meeting tab and approve the displayed tab and capture mode in Sonafolio. The app brings this request forward once, including when its main window is in the tray. The last successful mode is preselected. On Windows, **Use Teams desktop audio…** can select a visible Teams window even while the call is quiet. Audio follows the Teams process tree. On macOS, this action uses identified active Teams playback. [Pilot setup and pairing](../browser/chrome/README.md)

To name voices, enable meeting speaker suggestions for the selected tab or select a Teams window for cues. Open **Review speaker names** from the saved notebook when a proposal is ready. **People** also lets you listen, type a different name, or mark a shared room or account for that meeting. Confirming a name updates the meeting. To enroll a sample for future meetings, choose **Edit name → Remember this voice**. [Speaker evidence and test matrix](reviews/meeting-speaker-evidence.md)

Sonafolio can update supported AI runtimes independently in **Settings → Advanced → Models & hardware → Local runtime updates**. To update the desktop app from the standard release, download the newer installer from the release page and quit Sonafolio before installing it.

### Verify a download

Every tagged release includes `SHA256SUMS` and `SHA256SUMS.sigstore.json`. GitHub grants the release workflow a short-lived identity. Sigstore records its signature over the exact filenames and checksums. This verifies the release origin independently of your operating system's publisher checks. [Sigstore verification](https://docs.sigstore.dev/cosign/verifying/verify/)

For an IT or technical check, download both files from the same release. With Cosign 3 installed, substitute the actual tag for `v0.1.0` in the identity below. The command works as a single line in a shell or PowerShell.

```sh
cosign verify-blob --bundle SHA256SUMS.sigstore.json --certificate-identity "https://github.com/acourtiol/sonafolio/.github/workflows/desktop-preview.yml@refs/tags/v0.1.0" --certificate-oidc-issuer "https://token.actions.githubusercontent.com" SHA256SUMS
```

After verification succeeds, compare the entry for your download with `shasum -a 256 <filename>` on Mac, `Get-FileHash -Algorithm SHA256 <filename>` in PowerShell, or `sha256sum <filename>` on Linux. Discard a download whose digest differs.
