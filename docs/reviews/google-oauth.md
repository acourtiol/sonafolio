# Google Calendar OAuth review

Use the `sonafolio-production` project, the **Sonafolio Desktop** OAuth client, and the `sonafolio@acourtiol.com` support address. Sign in as the project owner who verified the `acourtiol.com` Domain property in Search Console. [Google’s domain verification instructions](https://support.google.com/cloud/answer/13804266)

## Check HTTPS and publish branding

Check the three public URLs before starting Google’s review. This checks the certificate and confirms that each URL serves the expected page.

```bash
set -euo pipefail
while IFS='|' read -r page title; do
  curl --fail --silent --show-error --max-time 15 \
    "https://sonafolio.acourtiol.com${page}" |
    grep -F "<title>${title}</title>" >/dev/null
done <<'PAGES'
/|Sonafolio
/privacy/|Privacy | Sonafolio
/terms/|Terms | Sonafolio
PAGES
```

Once all three checks pass, enable **Enforce HTTPS** and confirm that the HTTP homepage redirects to the HTTPS homepage. [Repository Pages settings](https://github.com/acourtiol/sonafolio/settings/pages)

```bash
gh api --method PUT repos/acourtiol/sonafolio/pages -F https_enforced=true --silent
curl --silent --show-error --max-time 15 --output /dev/null \
  --write-out '%{http_code} %{redirect_url}\n' http://sonafolio.acourtiol.com/
```

Open [Branding](https://console.cloud.google.com/auth/branding?project=sonafolio-production) and check the home, privacy, and terms URLs against the three HTTPS pages. Check that the authorized domain is `acourtiol.com`. Open **Information and summary** and select **Verify branding**. If the prior homepage issue is still showing, select **View issues**, mark the issue fixed, and retry. Publish branding when Google reports **Ready to publish**. If the check still reports a domain ownership issue, confirm the verified Domain property under the project owner's account and follow the wait or review instructions in the console. [Google’s review steps](https://developers.google.com/identity/protocols/oauth2/production-readiness/sensitive-scope-verification)

## Submit Calendar access

Open [Verification Center](https://console.cloud.google.com/auth/verification?project=sonafolio-production) after branding is published. Check that the requested scope is `https://www.googleapis.com/auth/calendar.events.owned.readonly`. Add the unlisted YouTube URL and the Calendar and privacy links below.

### Scope justification

> Sonafolio is a desktop app for recording, transcribing, and reviewing meetings. When a user connects Google Calendar, Agenda reads the next 14 days of events on their primary calendar. Agenda uses event titles and times to show upcoming meetings. A user can open an event and ask Sonafolio to use its description and guest details to prepare a brief on their computer.
>
> The app calls the Calendar Events list endpoint with read-only access to events on calendars the user owns. Availability access only returns busy periods. Agenda needs the event titles and details to show what each meeting is and prepare for it. Sonafolio reads the primary calendar and never writes to Google Calendar.
>
> Agenda data and generated briefs stay in the app session unless the user chooses to save meeting details in a notebook. The refresh credential stays in the operating system's credential vault. The user can disconnect Calendar in Settings → Connections to stop refreshes, clear unsaved Calendar data, and revoke access.

Use the [Calendar feature page](https://sonafolio.acourtiol.com/#calendar) and [Calendar privacy disclosure](https://sonafolio.acourtiol.com/privacy/#google-data) as the supporting links. [Calendar Events list reference](https://developers.google.com/workspace/calendar/api/v3/reference/events/list)

### Record the demo

Use an English app and browser, an empty app profile with local preparation working, and a Google account that contains only synthetic data. Put these events on its primary calendar within the next week. Leave guests empty so no invitations are sent.

| Event | Date | Description |
| --- | --- | --- |
| Project Atlas planning | Tomorrow, 10:00–10:30 | Review the draft timeline and agree on the launch checklist. |
| Project Atlas follow-up | Three days from now, 14:00–14:15 | Review the open tasks and confirm the next handoff. |

| Show | Narration |
| --- | --- |
| Open **Agenda** and click **Connect Google Calendar**. | “Agenda shows the next 14 days of meetings from my primary calendar. I can connect it here.” |
| Show the browser's real address bar with the production OAuth client ID visible. Select the demo account, show the full English consent screen with the Sonafolio name and Calendar permission, then grant access. | “This is the Sonafolio consent screen. I’m granting read-only access to events on calendars I own.” |
| Return to Agenda. Open **Project Atlas planning** with **Prepare**, then click **Prepare on this device**. Show the title and description from Calendar and the resulting brief. | “The event now appears in Agenda. I can use its description to prepare a brief on this device.” |
| Open **Settings → Connections**, click **Disconnect**, then return to Agenda and show that the events have cleared. | “I can disconnect from Settings. The connection and unsaved Calendar data are cleared.” |

The consent flow can show an unverified-app warning while Google reviews the scope. Capture the real warning and consent flow if it appears. Keep the production client ID readable, and cut any callback screen that displays an authorization code. Check the finished recording for account names, browser bookmarks, private notifications, and system details before uploading it. Upload it to YouTube as **Unlisted**, then check the link in a signed-out browser. [Google’s demo requirements](https://support.google.com/cloud/answer/13804565)

If Google requests a test build, reply through the verification case with access to a compatible review build and point the reviewer to **Agenda → Connect Google Calendar**. Sonafolio itself needs no separate sign-in. [Google’s in-app testing guidance](https://support.google.com/cloud/answer/13807382)

## Qualify the release after approval

Confirm that the published branding and Calendar scope both show approval. Run the signed rehearsal from `main` and verify the installers on the supported platforms. Use a fresh Google account to check that the production consent flow opens without the unverified-app warning. Check denial, restart, disconnect, revocation, and reconnect. Run the Drive folder and ZIP round trips before enabling the release gate and tagging. [Installer qualification and publishing](https://github.com/acourtiol/sonafolio/blob/main/packaging/README.md#public-release-qualification)
