# localscribe-google

Blocking Google Calendar and Drive client helpers for the desktop application.
The crate owns transport and OAuth protocol handling; the desktop application
owns UI, account selection, and storage of refresh tokens in the OS credential
vault.

## Desktop OAuth

Configure the native Desktop OAuth client with `GoogleClient::new`, import its
`installed` JSON using `GoogleClient::from_installed_json`, or provide the
build variables `LOCALSCRIBE_GOOGLE_CLIENT_ID` and
`LOCALSCRIBE_GOOGLE_CLIENT_SECRET` and use `GoogleClient::from_build_env`.
Installed JSON `auth_uri` and `token_uri` values are ignored; the crate uses
Google's fixed HTTPS endpoints. Web application credentials are rejected.
`GoogleClient::has_build_credentials` checks configuration without creating a
TLS client.

Start a distinct authorization flow for each `Scope`:

```rust,ignore
let pending = client.begin_authorization(Scope::Calendar, timeout)?;
open::that(pending.authorization_url())?;
let tokens = pending.wait(&cancel)?;
```

The callback listens only on a random loopback port, uses PKCE S256 and state,
and observes the caller's cancellation flag and timeout. Verify returned token
scopes before persisting a refresh token. Keep tokens out of logs and command
arguments; `TokenSet` redacts its debug representation. On `Error::NeedsReconnect`,
ask the user to authorize that scope again. The calendar scope is read only and
the Drive scope is limited to the application's private `appDataFolder`.

Use `list_calendar_events` with an access token and a complete time window.
It expands recurring events and paginates before returning, so callers can
replace a cached window atomically only after success. Drive helpers list,
upload, and download immutable app-created archives. Downloads stream into a
caller-owned temporary file; publish it only after the method returns success.

## Release setup

Enable the Google Calendar and Drive APIs and configure a native Desktop OAuth
client for your release. Onboarding can also request `openid profile` to suggest
a display name. Sonafolio reads that name once and lets the user edit it or
provide a name locally. [Desktop release setup](../../packaging/README.md#google-calendar-and-drive)

Linux builds use the user's Secret Service default collection, such as GNOME
Keyring or KWallet. Connecting and using Google services requires an available,
unlocked collection. macOS and Windows use their native credential vaults.

Automatic Drive backups require a separate opt-in. Sonafolio uploads full
archives of notebooks created or edited afterward to its private
`appDataFolder`. Retention keeps the two newest automatic copies per local
notebook and library. Manual backups and automatic copies from other libraries
are preserved.

## Google Calendar iCal subscriptions

`validate_calendar_feed_url` and `fetch_calendar_feed` support only secret or
public Google Calendar iCal feed URLs at `calendar.google.com`. Requests disable
redirects and proxies, have finite timeouts, observe cancellation, and cap
responses at 25 MiB. Treat a private feed URL as a credential and never log it.

## Limits

HTTP responses and fields have explicit bounds. Calendar requests are read only;
Drive operations are restricted to `appDataFolder`. The caller remains
responsible for validating archive contents and for atomic local cache/file
replacement.
