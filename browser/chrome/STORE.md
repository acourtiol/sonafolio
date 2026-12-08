# Sonafolio meeting companion

## Store description

Keep Sonafolio beside your Google Meet, Microsoft Teams web or Zoom Web App call. Write private notes, read meeting preparation, see a live transcript and summary, and ask questions about the discussion. The companion requires the Sonafolio desktop app on the same computer and the appropriate local models.

Connect your Chrome profile to Sonafolio once. Choose what to capture from the panel and start recording. The app records the configured microphone separately and processes the meeting locally. Closing the panel makes room for the call and keeps approved tab capture running. Reopen it to pause or stop. Meeting tab navigation, closure and leaving also stop tab capture.

## Permission explanations for the publisher

The extension’s single purpose is to pair the selected meeting tab with the local Sonafolio meeting notebook.

| Chrome permission | Reason |
| --- | --- |
| `activeTab` | Read the URL of the selected meeting tab and scope the connection to it. |
| `tabCapture` | Capture the user-selected tab’s audio or confirmed presentation crop. |
| `scripting` | Show the capture indicator, detect active-call controls, and read optional visible cues. |
| `nativeMessaging` | Connect to the desktop app on the same computer and exchange meeting data. |
| `sidePanel` | Show the Sonafolio workspace beside the selected tab. |
| `offscreen` | Maintain an approved tab stream and playback when the side panel is closed. |
| `storage` | Store the random local Chrome profile credential used for one-time trust. |

Executable code and fonts ship in the ZIP. Tab access uses the browser's one-tab permission. See the accompanying privacy notice for data handling and retention.

## Screenshot

Use a synthetic meeting with the Chrome side panel open to Summary or Notes. Show the meeting and the in-call recording controls in the same frame.

## First publication

1. Generate the upload with `python3 packaging/build-chrome.py --store --output target/Sonafolio-Chrome-Web-Store.zip`. In the Chrome Web Store Developer Dashboard, choose **Add new item** and upload the ZIP. The dashboard assigns the listing its extension ID. The bundled unpacked extension keeps its existing ID.
2. Use the store description above, the 128 × 128 icon, and a 1280 × 800 screenshot of the companion. Confirm the privacy notice is live, then enter its URL and the publisher’s support contact in the dashboard. [Sonafolio’s Chrome companion privacy notice](https://sonafolio.acourtiol.com/privacy/#chrome-companion)
3. Before submitting, run **Build and release Sonafolio** with the Chrome Web Store item ID in `chrome_store_id` and leave release rehearsal off. The unsigned preview includes a native host that trusts that item. Use the item’s public key from the dashboard in a separate unpacked copy to verify the exact Store identity. Give the reviewer a download link to a compatible desktop build and the pairing steps. Choose the distribution settings and submit for review.
4. Once the listing is available to users, build the desktop release with the published Store ID in the shared bridge policy. Verify **Add to Chrome…** on the installed release, then pair from the published extension. Existing unpacked installations continue to work.

Google documents upload, required listing assets and testing an item’s assigned identity. [Publish an item](https://developer.chrome.com/docs/webstore/publish/) · [Listing assets](https://developer.chrome.com/docs/webstore/cws-dashboard-listing) · [Verify the extension ID](https://developer.chrome.com/docs/extensions/reference/manifest/key)

## Automated updates

The [Chrome release workflow](../../.github/workflows/chrome-release.yml) uses the existing Sonafolio Web Store item. Pull requests and manual runs run the Chrome and packaging tests and attach the keyless ZIP. Once the workflow is on `main`, manually dispatch **Build and submit Chrome companion** with **Check Store credentials** to verify access using `fetchStatus`.

Configure a service account in the Google Cloud project that has the Chrome Web Store API enabled. Grant only that service account access under **Publisher → Settings** in the Chrome Web Store Developer Dashboard. Configure GitHub Workload Identity Federation through the service account. Scope its trust to this repository's ID and the Chrome release workflow on `main` and `chrome-v*` refs. Use GitHub's `chrome-web-store` environment with those same deployment refs. [Store service accounts](https://developer.chrome.com/docs/webstore/service-accounts/) · [Google Workload Identity Federation](https://github.com/google-github-actions/auth#authenticate-to-google-cloud)

Set these variables in the `chrome-web-store` environment.

| Variable | Value |
| --- | --- |
| `CHROME_WEB_STORE_PUBLISHER_ID` | Publisher ID from the Developer Dashboard |
| `CHROME_WEB_STORE_IDENTITY_PROVIDER` | Full workload identity provider resource name |
| `CHROME_WEB_STORE_SERVICE_ACCOUNT` | Email of the Store-authorized service account |

Bump the Chrome manifest version and merge the change to `main`. Run the read-only access check before pushing a matching `chrome-vMAJOR.MINOR.PATCH` tag. The tagged workflow tests the ZIP and runs the silent Chrome capture fixture before it submits the version. Approval publishes it according to the item's existing distribution settings. Protect the tag pattern so only release maintainers can create it. Avoid manual dashboard uploads during submission because the API submits the current draft. Check the workflow summary and Developer Dashboard for the review outcome. [Chrome Web Store API v2](https://developer.chrome.com/docs/webstore/api/reference/rest)
