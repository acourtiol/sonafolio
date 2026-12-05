# Capture a meeting in Chrome

Use the Sonafolio companion to capture slides or audio from one Google Meet or Microsoft Teams web tab. You choose the tab and approve each capture request in the desktop app.

## Install the companion

1. In Sonafolio, choose **Add to Chrome…** under **Settings → Connections**. This option is also available during setup and when you choose **Chrome meeting tab** as the recording source.
2. If Sonafolio opens a Chrome Web Store listing, install the companion there and skip to capture. For the bundled extension, Sonafolio copies the folder path and opens the extensions page. You can also open `chrome://extensions` in Google Chrome.
3. On the extensions page, turn on **Developer mode** and choose **Load unpacked**. In the folder picker, press **Ctrl+L** on Linux, **Alt+D** on Windows, or **⌘⇧G** on macOS. Paste the path and confirm. If you need the path again, choose **Copy folder path again** in Sonafolio. [Chrome's unpacked extension instructions](https://developer.chrome.com/docs/extensions/get-started/tutorial/hello-world#load-unpacked)

If you move Sonafolio to a different folder, choose **Add to Chrome…** again so Chrome can find it.

## Capture slides or tab audio

If you want only the meeting tab's audio and your microphone, select **Chrome meeting tab** before you start recording. This keeps sounds from other tabs and apps out of the recording from the start.

1. Start a Sonafolio recording and open the companion on your Meet or Teams web tab.
2. Choose slides, tab audio, or both. Approve the request in Sonafolio. Older versions can use a pairing code. The companion remembers the last capture mode that connected in this Chrome profile.
3. For slides, preview the tab and confirm the area you want to capture. Save a frame manually or turn on automatic slide capture. For tab audio, choose the output you use for the meeting. Available outputs depend on Chrome permissions and your system. Windows can use its default output as a fallback if you allow it.

Keep the companion window open during capture. It shows when tab audio is arriving, quiet, or stalled. If the meeting is audible and capture stays quiet, check the selected output or reconnect. Slide-only capture leaves audio routing as it was.

Pausing the recording, reloading the tab, or closing the companion ends capture. After you resume, open the companion and approve a new request. When tab capture stops, Chrome restores its ordinary playback and Sonafolio keeps the microphone separate. To switch to system audio, choose it in the desktop app.

## What the companion can read

The companion can read the meeting tab you authorize. For slides, it sends only the area you confirm. Audio-only capture sends no images. The companion can use visible meeting controls as optional speaker and presentation hints. It does not read the meeting chat or transcript. Review suggested names in the saved notebook, especially if several people share a device.
