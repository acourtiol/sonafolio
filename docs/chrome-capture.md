# Use Sonafolio during a Chrome meeting

Sonafolio opens beside the call in Google Meet, Microsoft Teams web and Zoom Web App. The desktop app on the same computer records the selected tab and runs transcription and the assistant locally.

## Set up the companion

1. In Sonafolio, open **Settings → Connections** and choose **Add to Chrome…**. This registers the native host that links Chrome to the desktop app.
2. Install from the Chrome Web Store. To use the bundled developer build, open `chrome://extensions`, enable **Developer mode**, and choose **Load unpacked**. Select the folder Sonafolio copied to your clipboard. [Chrome's instructions for unpacked extensions](https://developer.chrome.com/docs/extensions/get-started/tutorial/hello-world#load-unpacked)
3. On your meeting tab, open Sonafolio from Chrome's toolbar. The panel connects to the desktop app and starts it if needed. Choose **Connect Sonafolio** and approve this Chrome profile in the desktop app the first time.
4. After an app update, retry from the side panel. If you move the app, use **Add to Chrome…** again to repair the native host registration. To revoke trust, choose **Disconnect trusted Chrome profiles** in Connections.

## During a call

- Join the meeting, open the panel, check the selected capture mode and press **Start**. Tab audio and the configured microphone are the default for a fresh recording. Choose presentation capture if you also want to save slides. Sonafolio may open setup for missing permissions or ask you to confirm attaching to an existing recording.
- Use **Notes** for private writing and **Prep** for a matching cached event and brief. To find a brief when the meeting link cannot be matched, open Agenda. **Transcript** shows the captured speech with timestamps. **Summary** updates while you view it. **Ask** uses the current meeting's transcript and links answers to it.
- Close the side panel to give the call more space. The toolbar badge shows when tab capture is active. Reopen the panel for controls. **Hide content** keeps the controls visible while you prepare to share your screen. Sharing the meeting tab keeps Chrome's side panel outside the shared tab.
- Use **Pause** or **Stop and save** from the panel or desktop. Leaving, navigating, reloading or closing the meeting tab also ends tab capture. When tab capture ends independently, check the recording state in Sonafolio. The microphone can keep recording, and only an explicit source change can widen capture to other computer audio.
- Choose your headset under **Audio output** if the system output is wrong. Chrome may ask for temporary device access to list outputs. If the headset disconnects, tab capture stops unless you allowed the system default output to take over.

The transcript and assistant require installed local models. Follow the setup action if either is unavailable. You can continue taking notes while the recorder and the assistant catch up. Older compatible desktop builds open the classic capture window, where you approve each tab and keep that capture window open.

The panel shows separate statuses for your microphone and the meeting audio. If either signal is interrupted while people are speaking, check that source. Use **Reconnect tab** when Chrome loses access to the meeting audio.

## Access and storage

Chrome grants access to the meeting tab you chose. Sonafolio receives meeting audio and any confirmed presentation crop over the local native messaging connection. Optional visible cues can suggest speaker names and show device or presentation state. Review speaker suggestions in the notebook. The panel displays private notes on this device. When sharing an entire screen or browser window, hide the panel content or close it first.
