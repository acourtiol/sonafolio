# Sonafolio meeting capture

## Store description

Bring the sound or slides from one Google Meet or Microsoft Teams web call into your Sonafolio meeting notebook. Choose tab audio to record the voices in that call while you listen through your usual headset. Choose presentation capture to save the region you select, whenever you pin a frame or a slide changes. You can also use both together.

Start a recording in Sonafolio, open the extension on the meeting tab, choose what to capture, and approve that tab and mode in Sonafolio. Each saved slide has a timestamp so you can find that moment later. Pausing the recorder, navigating away or closing the capture window ends the connection. Reconnecting requires a new approval. Older versions offer a pairing-code fallback.

Requires the Sonafolio desktop app on the same computer. The companion sends the selected material directly to that app. The app records your microphone separately.

## Permission explanations for the publisher

The extension’s single purpose is to add user-selected audio and presentation images from one supported meeting tab to an active, local Sonafolio notebook.

| Chrome permission | Reason |
| --- | --- |
| `activeTab` | Read the URL of the tab on which the user invoked the extension and bind the local recording to that meeting. |
| `tabCapture` | Preview the selected presentation, capture its confirmed crop, or record the chosen tab’s sound. The user selects the mode before capture starts. |
| `scripting` | Show the capture indicator, detect leaving a call, and read visible status or speaker cues when the user enables them. |
| `nativeMessaging` | Pair with the Sonafolio desktop app and send the selected media and enabled cues to its current recording on the same computer. |

The extension remembers only the last successfully connected capture mode in its Chrome profile. It does not store a tab URL, approval, token, headset choice, or cue preference. All executable code and fonts ship in the ZIP. There are no persistent site permissions. The privacy notice describes the meeting content, URL, optional speaker names and local retention. Use it when completing the dashboard’s current privacy questions.

## Screenshot

Caption: After approving the selected meeting tab in Sonafolio, tab audio is active and the companion shows that sound is arriving. The screenshot uses a synthetic call and contains no participant data.

## First publication

1. Generate the upload with `python3 packaging/build-chrome.py --store --output target/Sonafolio-Chrome-Web-Store.zip`. In the Chrome Web Store Developer Dashboard, choose **Add new item** and upload that ZIP. The dashboard assigns the new item ID. The bundled unpacked pilot retains its existing ID.
2. Use the store description above, the 128 × 128 icon, and a 1280 × 800 screenshot of the real companion. Host the accompanying `privacy.html` at a publicly accessible HTTPS address. Enter that URL and the publisher’s support contact in the dashboard.
3. Before submitting, build a reviewer copy of the desktop app and native host with `SONAFOLIO_CHROME_STORE_ID` set to the assigned ID. Use the item’s public key from the dashboard in a separate unpacked verification copy to exercise the exact store identity. Supply the reviewer with the compatible desktop build and the pairing steps above. Choose the distribution settings and submit for review.
4. Once the listing is available to the intended users, set the repository Actions variable `SONAFOLIO_CHROME_STORE_ID` to that item ID and build the desktop release. Verify **Add to Chrome…** on the installed release, then pair from the published extension. Existing pilot installs still work.

Google documents upload, required listing assets and testing an item’s assigned identity. [Publish an item](https://developer.chrome.com/docs/webstore/publish/) · [Listing assets](https://developer.chrome.com/docs/webstore/cws-dashboard-listing) · [Verify the extension ID](https://developer.chrome.com/docs/extensions/reference/manifest/key)
