use super::{
    Agenda, Cache, Connection, Meeting, Method, Reader, Scope, event_instant, language,
    store::changed,
};
use crate::credential_store;
use chrono::{TimeDelta, Utc};
use gpui::{AppContext, Context, PathPromptOptions};
use sha2::Digest;
use sonafolio_google::{DriveBackup, Error as GoogleError, GoogleClient, OAuthTokens};
use sonafolio_notebook::calendar_import::feed::FeedWindow;
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use uuid::Uuid;

fn vault_key(id: Uuid) -> String {
    format!("sonafolio.google.{id}")
}
fn missing() -> io::Error {
    io::Error::other("Reconnect Google in Sonafolio to continue.")
}
fn interrupted() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Google operation cancelled.")
}
fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(interrupted())
    } else {
        Ok(())
    }
}
fn error(e: sonafolio_google::Error) -> io::Error {
    io::Error::other(e)
}

fn authorization_message(e: &io::Error, l: crate::appearance::Language) -> String {
    let google = e
        .get_ref()
        .and_then(|source| source.downcast_ref::<GoogleError>());
    match google {
        Some(GoogleError::Cancelled) => l.pick("Sign-in cancelled.", "Connexion annulée."),
        Some(GoogleError::AuthorizationDenied | GoogleError::ScopeMissing) => l.pick(
            "Google access was denied. To connect, try again and grant the requested permission.",
            "Accès Google refusé. Réessayez et accordez l’autorisation demandée.",
        ),
        Some(GoogleError::Timeout) => l.pick(
            "Google sign-in timed out. Connect again to retry.",
            "Délai de connexion Google dépassé. Connectez-vous de nouveau.",
        ),
        _ => {
            return l.pick(
                format!("Could not connect to Google. {e}"),
                format!("Connexion à Google impossible. {e}"),
            );
        }
    }
    .into()
}

enum InitialData {
    Calendar(FeedWindow, i64),
    Drive(Vec<DriveBackup>),
}

impl InitialData {
    fn fetch(
        google: &GoogleClient,
        scope: Scope,
        token: &str,
        cancel: &AtomicBool,
    ) -> io::Result<Self> {
        match scope {
            Scope::Calendar => {
                let at = Utc::now().timestamp_millis();
                let mut window = oauth_events(google, token, cancel)?;
                order(&mut window.meetings);
                Ok(Self::Calendar(window, at))
            }
            Scope::Drive => {
                let mut backups = google.list_drive_backups(token, cancel).map_err(error)?;
                backups.sort_by(|a, b| b.created_time.cmp(&a.created_time));
                Ok(Self::Drive(backups))
            }
            Scope::Profile => unreachable!("profile is onboarding-only"),
        }
    }
}

impl Cache {
    fn grant(&self, scope: Scope) -> Option<Connection> {
        match scope {
            Scope::Calendar => self.calendar,
            Scope::Drive => self.drive,
            Scope::Profile => None,
        }
    }
    fn set_grant(&mut self, scope: Scope, conn: Option<Connection>) {
        match scope {
            Scope::Calendar => self.set_calendar(conn),
            Scope::Drive => {
                if self.drive != conn {
                    self.automatic_drive_backups = false;
                    self.automatic_drive_backups_since = None;
                    self.automatic_drive_backfill_library = None;
                    self.automatic_backups.clear();
                    self.automatic_drive_canonical_root = None;
                }
                self.drive = conn;
            }
            Scope::Profile => {}
        }
    }
}

fn client(id: Option<Uuid>) -> io::Result<GoogleClient> {
    match id {
        Some(id) => GoogleClient::from_installed_json(
            &credential_store::load(&vault_key(id))?.ok_or_else(missing)?,
        ),
        None => GoogleClient::from_build_env(),
    }
    .map_err(error)
}

fn install_grant(
    path: &Path,
    scope: Scope,
    previous: Option<Connection>,
    grant: Connection,
    secret: &str,
    cancel: &AtomicBool,
    initialize: impl FnOnce(&mut Cache) -> io::Result<()>,
) -> io::Result<Cache> {
    check(cancel)?;
    let result = Cache::update(path, |c| {
        check(cancel)?;
        if c.grant(scope) != previous {
            return Err(changed());
        }
        credential_store::save(&vault_key(grant.id), secret)?;
        check(cancel)?;
        c.set_grant(scope, Some(grant));
        initialize(c)
    });
    if result.is_err() {
        let _ = credential_store::remove(&vault_key(grant.id));
    } else if let Some(old) = previous {
        let _ = credential_store::remove(&vault_key(old.id));
    }
    result
}

pub(super) fn access(
    path: &Path,
    scope: Scope,
    grant: Connection,
    cancel: &AtomicBool,
) -> io::Result<(GoogleClient, OAuthTokens)> {
    check(cancel)?;
    if grant.method != Method::OAuth || Cache::load(path)?.grant(scope) != Some(grant) {
        return Err(changed());
    }
    let google = client(grant.client)?;
    let key = vault_key(grant.id);
    let existing = credential_store::load(&key)?.ok_or_else(missing)?;
    let tokens = google.refresh(&existing, scope, cancel).map_err(error)?;
    check(cancel)?;
    if let Some(next) = &tokens.refresh_token
        && next != &existing
    {
        Cache::update(path, |c| {
            if c.grant(scope) != Some(grant) {
                return Err(changed());
            }
            credential_store::save(&key, next)
        })?;
    }
    Ok((google, tokens))
}

fn sync_feed(url: &str, cancel: &AtomicBool) -> io::Result<FeedWindow> {
    let bytes = sonafolio_google::fetch_calendar_feed(url, cancel).map_err(error)?;
    let account = url
        .split("/ical/")
        .nth(1)
        .and_then(|s| s.split('/').next())
        .and_then(|s| percent_encoding::percent_decode_str(s).decode_utf8().ok());
    let now = Utc::now();
    sonafolio_notebook::calendar_import::feed::window(
        &bytes,
        now,
        now + TimeDelta::days(14),
        account.as_deref(),
        cancel,
    )
}

fn events(path: &Path, grant: Connection, cancel: &AtomicBool) -> io::Result<FeedWindow> {
    if grant.method == Method::Feed {
        if Cache::load(path)?.calendar != Some(grant) {
            return Err(changed());
        }
        return sync_feed(
            &credential_store::load(&vault_key(grant.id))?.ok_or_else(missing)?,
            cancel,
        );
    }
    let (google, tokens) = access(path, Scope::Calendar, grant, cancel)?;
    oauth_events(&google, &tokens.access_token, cancel)
}

fn oauth_events(google: &GoogleClient, token: &str, cancel: &AtomicBool) -> io::Result<FeedWindow> {
    let start = time::OffsetDateTime::now_utc();
    let events = google
        .list_calendar_events(token, start, start + time::Duration::days(14), cancel)
        .map_err(error)?;
    let meetings = events
        .into_iter()
        .map(|e| Meeting {
            series_id: e
                .recurring_event_id
                .as_deref()
                .map(|id| hex::encode(sha2::Sha256::digest(format!("google\0{id}")))),
            id: e.id,
            title: e.summary,
            start: e.start,
            end: e.end,
            all_day: e.all_day,
            time_zone: e.time_zone.unwrap_or_default(),
            description: e.description.unwrap_or_default(),
            attendees: e
                .attendees
                .into_iter()
                .filter_map(|a| a.name.or(a.email))
                .collect(),
        })
        .collect();
    Ok(FeedWindow {
        meetings,
        skipped: 0,
    })
}

fn order(events: &mut [Meeting]) {
    events.sort_by(|a, b| {
        event_instant(a, false)
            .cmp(&event_instant(b, false))
            .then_with(|| a.id.cmp(&b.id))
    });
}

impl Agenda {
    pub(crate) fn has_client(&self) -> bool {
        self.cache.client.is_some() || sonafolio_google::GoogleClient::has_build_credentials()
    }
}

impl Reader {
    pub(super) fn refresh_calendar(&mut self, cx: &mut Context<Self>) {
        let Some(grant) = self.agenda.cache.calendar else {
            return;
        };
        let Ok(path) = self.agenda.path() else {
            return;
        };
        let l = language(cx);
        let Some(flag) = self.agenda.begin(
            Scope::Calendar,
            l.pick("Refreshing your calendar…", "Actualisation de l’agenda…"),
        ) else {
            return;
        };
        self.agenda.last_refresh_attempt = Some(std::time::Instant::now());
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let cancel = flag.clone();
            let result = cx
                .background_spawn(async move {
                    let at = Utc::now().timestamp_millis();
                    let mut meetings = events(&path, grant, &cancel)?;
                    order(&mut meetings.meetings);
                    check(&cancel)?;
                    Cache::update(&path, |c| c.replace_events(grant, meetings, at))
                })
                .await;
            _ = reader.update(cx, |r, c| {
                if r.agenda.finish(Scope::Calendar, &flag) {
                    match result {
                        Ok(cache) => r.agenda.reconcile(cache),
                        Err(e) => {
                            if let Ok(cache) = r.agenda.path().and_then(|path| Cache::load(&path)) {
                                r.agenda.reconcile(cache);
                            }
                            r.agenda.calendar_message = l.pick(
                                format!("Could not refresh the agenda. {e}"),
                                format!("Actualisation impossible. {e}"),
                            );
                        }
                    }
                    c.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn subscribe_calendar(&mut self, cx: &mut Context<Self>) {
        let Ok(path) = self.agenda.path() else {
            return;
        };
        let l = language(cx);
        let secret = self.agenda.input.read(cx).value().trim().to_owned();
        let previous = self.agenda.cache.calendar;
        let Some(flag) = self.agenda.begin(
            Scope::Calendar,
            l.pick("Checking your calendar link…", "Vérification du lien…"),
        ) else {
            return;
        };
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let cancel = flag.clone();
            let result = cx
                .background_spawn(async move {
                    let at = Utc::now().timestamp_millis();
                    let mut meetings = sync_feed(&secret, &cancel)?;
                    order(&mut meetings.meetings);
                    let grant = Connection {
                        id: Uuid::new_v4(),
                        method: Method::Feed,
                        client: None,
                    };
                    check(&cancel)?;
                    let result = Cache::update(&path, |c| {
                        check(&cancel)?;
                        if c.calendar != previous {
                            return Err(changed());
                        }
                        credential_store::save(&vault_key(grant.id), &secret)?;
                        c.set_calendar(Some(grant));
                        c.replace_events(grant, meetings, at)
                    });
                    if result.is_err() {
                        let _ = credential_store::remove(&vault_key(grant.id));
                    } else if let Some(old) = previous {
                        let _ = credential_store::remove(&vault_key(old.id));
                    }
                    result
                })
                .await;
            _ = reader.update(cx, |r, c| {
                if !r.agenda.finish(Scope::Calendar, &flag) {
                    return;
                }
                match result {
                    Ok(cache) => {
                        r.agenda.reconcile(cache);
                        r.agenda.feed_form = false;
                        r.agenda.input.update(c, |input, c| input.set_value("", c));
                        r.start_calendar_refreshes(c);
                    }
                    Err(e) => {
                        r.agenda.calendar_message = l.pick(
                            format!("Could not connect this calendar. {e}"),
                            format!("Connexion à cet agenda impossible. {e}"),
                        )
                    }
                }
                c.notify();
            });
        })
        .detach();
    }

    pub(super) fn connect_google(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.connect_google_with_profile(scope, false, cx);
    }

    pub(crate) fn onboarding_connect_google(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.connect_google_with_profile(scope, true, cx);
    }

    fn connect_google_with_profile(
        &mut self,
        scope: Scope,
        include_profile: bool,
        cx: &mut Context<Self>,
    ) {
        if self.agenda.operation(scope).is_some() {
            return;
        }
        let l = language(cx);
        let path = match self.agenda.path() {
            Ok(path) => path,
            Err(e) => {
                self.agenda.message(scope, authorization_message(&e, l));
                cx.notify();
                return;
            }
        };
        let previous = self.agenda.connection(scope);
        let config = previous
            .filter(|grant| grant.method == Method::OAuth)
            .map_or(self.agenda.cache.client, |grant| grant.client);
        let Some(flag) = self.agenda.begin(
            scope,
            l.pick(
                "Finish signing in in your browser…",
                "Terminez la connexion dans votre navigateur…",
            ),
        ) else {
            return;
        };
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let cancel = flag.clone();
            let result = cx
                .background_spawn(async move {
                    let google = client(config)?;
                    let pending = google
                        .begin_authorization_for_onboarding(
                            scope,
                            Duration::from_secs(180),
                            include_profile,
                        )
                        .map_err(error)?;
                    check(&cancel)?;
                    open::that_detached(pending.authorization_url()).map_err(|_| {
                        io::Error::other(l.pick(
                            "Open your default browser and try connecting again.",
                            "Ouvrez votre navigateur par défaut, puis réessayez.",
                        ))
                    })?;
                    let tokens = pending.wait(&cancel).map_err(error)?;
                    let profile_name = (include_profile && tokens.scopes.contains(&Scope::Profile))
                        .then(|| google.user_profile_name(&tokens.access_token, &cancel).ok())
                        .flatten();
                    let secret = tokens.refresh_token.ok_or_else(missing)?;
                    let initial =
                        InitialData::fetch(&google, scope, &tokens.access_token, &cancel)?;
                    let grant = Connection {
                        id: Uuid::new_v4(),
                        method: Method::OAuth,
                        client: config,
                    };
                    let mut backups = Vec::new();
                    let cache =
                        install_grant(&path, scope, previous, grant, &secret, &cancel, |c| {
                            match initial {
                                InitialData::Calendar(window, at) => {
                                    c.replace_events(grant, window, at)
                                }
                                InitialData::Drive(entries) => {
                                    backups = entries;
                                    Ok(())
                                }
                            }
                        })?;
                    Ok::<_, io::Error>((cache, profile_name, backups))
                })
                .await;
            _ = reader.update(cx, |r, c| {
                if !r.agenda.finish(scope, &flag) {
                    return;
                }
                match result {
                    Ok((cache, profile_name, backups)) => {
                        r.agenda.reconcile(cache);
                        if let Some(name) = profile_name {
                            r.agenda.google_profile_name = Some(name);
                        }
                        match scope {
                            Scope::Calendar => {
                                r.agenda.feed_form = false;
                                r.agenda.input.update(c, |input, c| input.set_value("", c));
                                r.agenda.last_refresh_attempt = None;
                                r.start_calendar_refreshes(c);
                            }
                            Scope::Drive => {
                                r.agenda.backups = backups;
                                r.refresh_drive_backup_jobs(c);
                            }
                            Scope::Profile => unreachable!("profile is onboarding-only"),
                        }
                    }
                    Err(e) => r.agenda.message(scope, authorization_message(&e, l)),
                }
                c.notify();
            });
        })
        .detach();
    }

    pub(crate) fn onboarding_google_name(&self) -> Option<&str> {
        self.agenda.google_profile_name.as_deref()
    }

    pub(super) fn choose_google_client(&mut self, scope: Scope, cx: &mut Context<Self>) {
        let l = language(cx);
        let Ok(path) = self.agenda.path() else {
            return;
        };
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(
                l.pick(
                    "Choose Google Desktop client JSON",
                    "Choisir le fichier JSON du client Google de bureau",
                )
                .into(),
            ),
        });
        let Some(flag) = self.agenda.begin(
            scope,
            l.pick("Choosing an OAuth client…", "Sélection d’un client OAuth…"),
        ) else {
            return;
        };
        let prev = self.agenda.cache.client;
        cx.notify();
        cx.spawn(async move|reader,cx|{
            let chosen=selected.await;
            let cancel=flag.clone();
            let result=cx.background_spawn(async move{
                let Some(file)=chosen.map_err(|_|io::Error::other("File selection failed."))?.map_err(|_|io::Error::other("File selection failed."))?.and_then(|p|p.into_iter().next())else{return Ok(None);};
                let mut bytes=String::new();File::open(file)?.take(8193).read_to_string(&mut bytes)?;
                if bytes.len()>8192{return Err(io::Error::other("The Google Desktop client JSON is too large."));}
                let fields:serde_json::Value=serde_json::from_str(&bytes).map_err(|_|io::Error::other("Invalid Google Desktop client JSON."))?;
                let obj=&fields["installed"];
                let credentials=serde_json::json!({"installed":{"client_id":obj["client_id"],"client_secret":obj["client_secret"]}}).to_string();
                GoogleClient::from_installed_json(&credentials).map_err(error)?;
                let id=Uuid::new_v4();
                let result=Cache::update(&path,|cache|{
                    check(&cancel)?;
                    if cache.client!=prev || cache.calendar.is_some_and(|c|c.method==Method::OAuth) || cache.drive.is_some(){return Err(io::Error::other("Disconnect Google sign-ins before changing the desktop client."));}
                    credential_store::save(&vault_key(id),&credentials)?;
                    cache.client=Some(id);Ok(())
                });
                if result.is_err(){let _=credential_store::remove(&vault_key(id));}
                else if let Some(old)=prev {let _=credential_store::remove(&vault_key(old));}
                result.map(Some)
            }).await;
            _=reader.update(cx,|r,c|{
                if !r.agenda.finish(scope,&flag){return;}
                match result{Ok(Some(cache))=>{r.agenda.reconcile(cache);r.agenda.message(scope,l.pick("Desktop client configured. You can now connect Google.","Client de bureau configuré. Vous pouvez maintenant connecter Google.").into());},Ok(None)=>{},Err(e)=>r.agenda.message(scope,e.to_string())}
                c.notify();
            });
        }).detach();
    }

    pub(super) fn disconnect_google(&mut self, scope: Scope, cx: &mut Context<Self>) {
        let Some(grant) = self.agenda.connection(scope) else {
            return;
        };
        if self.agenda.operation(scope).is_some() {
            return;
        }
        let result = self.agenda.path().and_then(|p| {
            Cache::update(&p, |cache| {
                if cache.grant(scope) != Some(grant) {
                    return Err(changed());
                }
                credential_store::remove(&vault_key(grant.id))?;
                cache.set_grant(scope, None);
                Ok(())
            })
        });
        match result {
            Ok(cache) => {
                self.agenda.reconcile(cache);
                if scope == Scope::Calendar {
                    self.agenda.timer = None;
                    self.agenda.last_refresh_attempt = None;
                }
                self.agenda.message(scope, String::new());
            }
            Err(e) => self.agenda.message(scope, e.to_string()),
        }
        cx.notify();
    }
}

#[cfg(test)]
mod grant_tests {
    use super::*;

    #[test]
    fn connecting_a_different_drive_account_requires_fresh_backup_consent() {
        let first = Connection {
            id: Uuid::new_v4(),
            method: Method::OAuth,
            client: None,
        };
        let second = Connection {
            id: Uuid::new_v4(),
            ..first
        };
        let mut cache = Cache::default();
        cache.set_grant(Scope::Drive, Some(first));
        cache.automatic_drive_backups = true;
        cache.automatic_drive_backups_since = Some(123);
        cache.automatic_drive_backfill_library = Some("library".into());
        cache.automatic_drive_canonical_root = Some("library".into());
        cache.set_grant(Scope::Calendar, Some(second));
        assert!(cache.automatic_drive_backups);
        cache.set_grant(Scope::Drive, Some(second));
        assert!(!cache.automatic_drive_backups);
        assert!(cache.automatic_drive_backups_since.is_none());
        assert!(cache.automatic_drive_backfill_library.is_none());
        assert!(cache.automatic_drive_canonical_root.is_none());
    }
}
