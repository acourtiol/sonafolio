use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sonafolio_assistant::meeting_prep::Brief;
use sonafolio_notebook::calendar_import::feed::{FeedWindow, Meeting};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;

const LIMIT: u64 = 32 * 1024 * 1024;
fn version() -> u8 {
    1
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Method {
    OAuth,
    Feed,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Connection {
    pub id: Uuid,
    pub method: Method,
    pub client: Option<Uuid>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct SavedBrief {
    pub invitation_hash: String,
    pub library: String,
    pub brief: Brief,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Cache {
    version: u8,
    revision: u64,
    pub client: Option<Uuid>,
    pub calendar: Option<Connection>,
    pub hidden: BTreeSet<String>,
    pub calendar_scope_current: bool,
    #[serde(skip)]
    pub oauth_deadline: Option<std::time::Instant>,
    #[serde(skip)]
    pub legacy_oauth_data: bool,
    pub drive: Option<Connection>,
    pub automatic_drive_backups: bool,
    pub automatic_drive_backups_since: Option<i64>,
    #[serde(default)]
    pub automatic_drive_backfill_library: Option<PathBuf>,
    pub automatic_backups: BTreeMap<String, AutomaticBackupState>,
    pub automatic_drive_canonical_root: Option<PathBuf>,
    pub backup_device: Option<Uuid>,
    pub refreshed: Option<i64>,
    pub meetings: Vec<Meeting>,
    pub skipped: usize,
    pub briefs: BTreeMap<String, SavedBrief>,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            version: version(),
            revision: 0,
            client: None,
            calendar: None,
            hidden: Default::default(),
            calendar_scope_current: false,
            oauth_deadline: None,
            legacy_oauth_data: false,
            drive: None,
            automatic_drive_backups: false,
            automatic_drive_backups_since: None,
            automatic_drive_backfill_library: None,
            automatic_backups: BTreeMap::new(),
            automatic_drive_canonical_root: None,
            backup_device: None,
            refreshed: None,
            meetings: vec![],
            skipped: 0,
            briefs: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct AutomaticBackupState {
    pub library: String,
    pub fingerprint: String,
    pub backed_up_at: Option<String>,
    pub retention_pending: bool,
    pub too_large: bool,
}

pub(super) fn changed() -> io::Error {
    io::Error::other("The Google connection or invitation changed. Open the agenda again.")
}

impl Cache {
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn load(path: &Path) -> io::Result<Self> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let mut bytes = Vec::new();
        file.take(LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            return Err(io::Error::other("The local agenda cache is too large."));
        }
        let mut cache: Self = serde_json::from_slice(&bytes)
            .map_err(|_| io::Error::other("The local agenda cache could not be read."))?;
        if cache.version != version() {
            return Err(io::Error::other(
                "This agenda cache requires a different Sonafolio version.",
            ));
        }
        if cache.oauth_calendar() {
            cache.legacy_oauth_data =
                !cache.meetings.is_empty() || !cache.briefs.is_empty() || cache.refreshed.is_some();
            cache.clear_agenda();
        } else {
            cache.meetings.retain(|meeting| !meeting.all_day);
        }
        Ok(cache)
    }

    /// The lock guards the read, comparison and replacement, including when two
    /// app processes refresh concurrently. Credentials are stored in the OS vault.
    pub fn update(
        path: &Path,
        change: impl FnOnce(&mut Self) -> io::Result<()>,
    ) -> io::Result<Self> {
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("Missing settings directory."))?;
        fs::create_dir_all(parent)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path.with_extension("lock"))?;
        lock.lock()?;
        let mut cache = Self::load(path)?;
        change(&mut cache)?;
        cache.revision = cache
            .revision
            .checked_add(1)
            .ok_or_else(|| io::Error::other("Agenda revision overflow."))?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        // Calendar API data and derived briefs are used only in the active app session.
        // Leave the iCal cache and the connection metadata on disk.
        if cache.oauth_calendar() {
            let meetings = std::mem::take(&mut cache.meetings);
            let briefs = std::mem::take(&mut cache.briefs);
            let refreshed = cache.refreshed.take();
            serde_json::to_writer(&mut tmp, &cache)?;
            cache.meetings = meetings;
            cache.briefs = briefs;
            cache.refreshed = refreshed;
            cache.legacy_oauth_data = false;
        } else {
            serde_json::to_writer(&mut tmp, &cache)?;
        }
        tmp.flush()?;
        if tmp.as_file().metadata()?.len() > LIMIT {
            return Err(io::Error::other(
                "This agenda exceeds the local cache limit.",
            ));
        }
        tmp.as_file().sync_all()?;
        tmp.persist(path).map_err(|e| e.error)?;
        Ok(cache)
    }

    pub fn set_calendar(&mut self, connection: Option<Connection>) {
        if self.calendar != connection {
            self.hidden.clear();
        }
        self.calendar = connection;
        self.calendar_scope_current = false;
        self.clear_agenda();
    }

    pub fn oauth_calendar(&self) -> bool {
        self.calendar
            .is_some_and(|grant| grant.method == Method::OAuth)
    }

    pub fn clear_agenda(&mut self) {
        self.oauth_deadline = None;
        self.meetings.clear();
        self.skipped = 0;
        self.briefs.clear();
        self.refreshed = None;
    }

    pub fn replace_events(
        &mut self,
        owner: Connection,
        window: FeedWindow,
        started: i64,
    ) -> io::Result<()> {
        if self.calendar != Some(owner) {
            return Err(changed());
        }
        if self.refreshed.is_some_and(|last| last > started) {
            return Ok(());
        }
        let mut meetings = window.meetings;
        meetings.retain(|meeting| !meeting.all_day);
        let keys: BTreeSet<_> = meetings.iter().map(|m| m.id.as_str()).collect();
        self.briefs.retain(|key, _| keys.contains(key.as_str()));
        self.meetings = meetings;
        self.skipped = window.skipped;
        self.refreshed = Some(started);
        Ok(())
    }
}

pub(super) fn invitation_hash(meeting: &Meeting) -> String {
    hex::encode(Sha256::digest(
        serde_json::to_vec(meeting).expect("serializable invitation"),
    ))
}

pub(super) fn library_key(root: &Path) -> String {
    hex::encode(Sha256::digest(root.as_os_str().as_encoded_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_preferences_survive_refresh_but_not_disconnection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agenda.json");
        let account = Connection {
            id: Uuid::new_v4(),
            method: Method::OAuth,
            client: None,
        };
        Cache::update(&path, |cache| {
            cache.set_calendar(Some(account));
            cache.hidden.insert("hash".into());
            cache.replace_events(account, FeedWindow::default(), 0)
        })
        .unwrap();
        let mut cache = Cache::load(&path).unwrap();
        assert!(cache.hidden.contains("hash"));
        cache.set_calendar(None);
        assert!(cache.hidden.is_empty());
    }
    #[test]
    fn sync_keeps_timed_meetings_and_discards_all_day_calendar_events() {
        let all_day = Meeting {
            id: "all-day".into(),
            start: "2026-12-09".into(),
            end: "2026-12-11".into(),
            all_day: true,
            ..Default::default()
        };
        let timed = Meeting {
            id: "timed".into(),
            start: "2026-12-09T14:00:00+01:00".into(),
            end: "2026-12-09T15:00:00+01:00".into(),
            ..Default::default()
        };
        for method in [Method::OAuth, Method::Feed] {
            let connection = Connection {
                id: Uuid::new_v4(),
                method,
                client: None,
            };
            let mut cache = Cache::default();
            cache.set_calendar(Some(connection));
            cache
                .replace_events(
                    connection,
                    FeedWindow {
                        meetings: vec![all_day.clone(), timed.clone()],
                        skipped: 0,
                    },
                    1,
                )
                .unwrap();
            assert_eq!(cache.meetings.len(), 1);
            assert_eq!(cache.meetings[0].id, timed.id);
            assert_eq!(cache.skipped, 0);
        }
    }

    #[test]
    fn load_discards_all_day_events_from_older_feed_snapshots() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("agenda.json");
        let mut old = Cache::default();
        old.set_calendar(Some(Connection {
            id: Uuid::new_v4(),
            method: Method::Feed,
            client: None,
        }));
        old.meetings = vec![
            Meeting {
                id: "all-day".into(),
                all_day: true,
                ..Default::default()
            },
            Meeting {
                id: "timed".into(),
                ..Default::default()
            },
        ];
        serde_json::to_writer(File::create(&file).unwrap(), &old).unwrap();
        let cache = Cache::load(&file).unwrap();
        assert_eq!(cache.meetings.len(), 1);
        assert_eq!(cache.meetings[0].id, "timed");
    }

    #[test]
    fn oauth_agenda_keeps_events_out_of_settings_and_scrubs_legacy_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("agenda.json");
        let grant = Connection {
            id: Uuid::new_v4(),
            method: Method::OAuth,
            client: None,
        };
        let meeting = Meeting {
            id: "synthetic".into(),
            title: "Synthetic invitation".into(),
            ..Default::default()
        };
        let snapshot = Cache::update(&file, |cache| {
            cache.set_calendar(Some(grant));
            cache.calendar_scope_current = true;
            cache.replace_events(
                grant,
                FeedWindow {
                    meetings: vec![meeting],
                    skipped: 0,
                },
                1,
            )
        })
        .unwrap();
        assert_eq!(snapshot.meetings.len(), 1);
        assert!(
            !fs::read_to_string(&file)
                .unwrap()
                .contains("Synthetic invitation")
        );
        let reloaded = Cache::load(&file).unwrap();
        assert!(reloaded.meetings.is_empty());
        assert!(reloaded.calendar_scope_current);

        fs::write(&file, serde_json::to_vec(&snapshot).unwrap()).unwrap();
        assert!(Cache::load(&file).unwrap().legacy_oauth_data);
        Cache::update(&file, |_| Ok(())).unwrap();
        assert!(
            !fs::read_to_string(&file)
                .unwrap()
                .contains("Synthetic invitation")
        );
    }

    #[test]
    fn automatic_backup_opt_in_and_fingerprints_survive_cache_reload() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("agenda.json");
        Cache::update(&file, |cache| {
            cache.automatic_drive_backups = true;
            cache.automatic_drive_backups_since = Some(1_800_000_000_000);
            cache.automatic_backups.insert(
                "library:notebook".into(),
                AutomaticBackupState {
                    library: "library".into(),
                    fingerprint: "archive-fingerprint".into(),
                    backed_up_at: Some("2026-12-04T10:00:00Z".into()),
                    retention_pending: true,
                    too_large: false,
                },
            );
            Ok(())
        })
        .unwrap();

        let cache = Cache::load(&file).unwrap();
        assert!(cache.automatic_drive_backups);
        assert_eq!(cache.automatic_drive_backups_since, Some(1_800_000_000_000));
        let state = &cache.automatic_backups["library:notebook"];
        assert_eq!(state.library, "library");
        assert_eq!(state.fingerprint, "archive-fingerprint");
        assert_eq!(state.backed_up_at.as_deref(), Some("2026-12-04T10:00:00Z"));
        assert!(state.retention_pending);
    }

    #[test]
    fn historical_automatic_backup_cache_defaults_to_forward_only() {
        let cache: Cache = serde_json::from_str(
            r#"{"version":1,"automatic_drive_backups":true,"automatic_drive_backups_since":1800000000000}"#,
        )
        .unwrap();
        assert!(cache.automatic_drive_backups);
        assert!(cache.automatic_drive_backfill_library.is_none());
    }

    #[test]
    fn disconnect_wins_over_stale_jobs_and_failed_updates_preserve_the_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("agenda.json");
        let connection = Connection {
            id: Uuid::new_v4(),
            method: Method::Feed,
            client: None,
        };
        let meeting = Meeting {
            id: "a".into(),
            title: "Private meeting".into(),
            ..Default::default()
        };
        Cache::update(&file, |c| {
            c.set_calendar(Some(connection));
            c.replace_events(
                connection,
                FeedWindow {
                    meetings: vec![meeting.clone()],
                    skipped: 1,
                },
                4,
            )
        })
        .unwrap();
        Cache::update(&file, |c| {
            c.replace_events(connection, FeedWindow::default(), 3)
        })
        .unwrap();
        assert_eq!(Cache::load(&file).unwrap().meetings[0].title, meeting.title);
        assert_eq!(Cache::load(&file).unwrap().skipped, 1);
        Cache::update(&file, |c| {
            c.set_calendar(None);
            Ok(())
        })
        .unwrap();
        assert!(
            Cache::update(&file, |c| c.replace_events(
                connection,
                FeedWindow {
                    meetings: vec![meeting],
                    skipped: 0
                },
                7
            ))
            .is_err()
        );
        assert!(Cache::load(&file).unwrap().meetings.is_empty());
    }
}
