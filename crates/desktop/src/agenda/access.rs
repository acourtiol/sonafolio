use super::{
    Agenda, Cache, Connection, Meeting, Method, Reader, Scope, event_instant, language,
    store::changed,
};
use crate::credential_store;
use chrono::{TimeDelta, Utc};
use gpui::{AppContext, Context, PathPromptOptions};
use localscribe_google::{GoogleClient, OAuthTokens};
use localscribe_notebook::calendar_import::feed::FeedWindow;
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
fn error(e: localscribe_google::Error) -> io::Error {
    io::Error::other(e)
}

impl Cache {
    fn grant(&self, scope: Scope) -> Option<Connection> {
        match scope {
            Scope::Calendar => self.calendar,
            Scope::Drive => self.drive,
        }
    }
    fn set_grant(&mut self, scope: Scope, conn: Option<Connection>) {
        match scope {
            Scope::Calendar => self.set_calendar(conn),
            Scope::Drive => self.drive = conn,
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
) -> io::Result<Cache> {
    check(cancel)?;
    let result = Cache::update(path, |c| {
        check(cancel)?;
        if c.grant(scope) != previous {
            return Err(changed());
        }
        credential_store::save(&vault_key(grant.id), secret)?;
        c.set_grant(scope, Some(grant));
        Ok(())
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
    let bytes = localscribe_google::fetch_calendar_feed(url, cancel).map_err(error)?;
    let account = url
        .split("/ical/")
        .nth(1)
        .and_then(|s| s.split('/').next())
        .and_then(|s| percent_encoding::percent_decode_str(s).decode_utf8().ok());
    let now = Utc::now();
    localscribe_notebook::calendar_import::feed::window(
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
    let start = time::OffsetDateTime::now_utc();
    let events = google
        .list_calendar_events(
            &tokens.access_token,
            start,
            start + time::Duration::days(14),
            cancel,
        )
        .map_err(error)?;
    let meetings = events
        .into_iter()
        .map(|e| Meeting {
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
    pub(super) fn has_client(&self) -> bool {
        self.cache.client.is_some() || localscribe_google::GoogleClient::has_build_credentials()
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
        if self.agenda.operation(scope).is_some() {
            return;
        }
        if !self.agenda.has_client() {
            self.choose_google_client(scope, cx);
            return;
        }
        let l = language(cx);
        let Ok(path) = self.agenda.path() else {
            return;
        };
        let config = self.agenda.cache.client;
        let pending = match client(config).and_then(|g| {
            g.begin_authorization(scope, Duration::from_secs(180))
                .map_err(error)
        }) {
            Ok(p) => p,
            Err(e) => {
                self.agenda.message(scope, e.to_string());
                cx.notify();
                return;
            }
        };
        let Some(flag) = self.agenda.begin(
            scope,
            l.pick(
                "Finish signing in in your browser…",
                "Terminez la connexion dans votre navigateur…",
            ),
        ) else {
            return;
        };
        let previous = self.agenda.connection(scope);
        cx.open_url(pending.authorization_url());
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let cancel = flag.clone();
            let result = cx
                .background_spawn(async move {
                    let tokens = pending.wait(&cancel).map_err(error)?;
                    let secret = tokens.refresh_token.ok_or_else(missing)?;
                    let grant = Connection {
                        id: Uuid::new_v4(),
                        method: Method::OAuth,
                        client: config,
                    };
                    install_grant(&path, scope, previous, grant, &secret, &cancel)
                })
                .await;
            _ = reader.update(cx, |r, c| {
                if !r.agenda.finish(scope, &flag) {
                    return;
                }
                match result {
                    Ok(cache) => {
                        r.agenda.reconcile(cache);
                        match scope {
                            Scope::Calendar => {
                                r.refresh_calendar(c);
                                r.start_calendar_refreshes(c);
                            }
                            Scope::Drive => r.refresh_drive(c),
                        }
                    }
                    Err(e) => r.agenda.message(scope, e.to_string()),
                }
                c.notify();
            });
        })
        .detach();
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
                match result{Ok(Some(cache))=>{r.agenda.reconcile(cache);r.connect_google(scope,c);},Ok(None)=>{},Err(e)=>r.agenda.message(scope,e.to_string())}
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
