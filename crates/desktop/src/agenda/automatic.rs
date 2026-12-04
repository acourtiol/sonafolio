use super::{
    Agenda, Reader, Scope,
    access::access,
    language,
    store::{AutomaticBackupState, Cache, changed, library_key},
};
use chrono::Utc;
use gpui::{AppContext, Context, Task};
use sha2::{Digest, Sha256};
use sonafolio_notebook::Notebook;
use std::{
    fs,
    io::{self, Read, Seek},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, UNIX_EPOCH},
};

const BACKUP_CHECK_INTERVAL: Duration = Duration::from_secs(30);

struct Candidate {
    key: String,
    library: String,
    path: PathBuf,
    title: String,
    fingerprint: String,
    owner_id: String,
}

fn files(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut pending = vec![root.to_path_buf()];
    let mut result = Vec::new();
    while let Some(directory) = pending.pop() {
        for item in fs::read_dir(directory)? {
            let item = item?;
            let kind = item.file_type()?;
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                pending.push(item.path());
            } else if kind.is_file() && item.file_name() != "session.lock" {
                result.push(item.path());
            }
        }
    }
    result.sort();
    Ok(result)
}

fn fingerprint(session: &Path) -> io::Result<(String, i64)> {
    let mut files = files(session)?;
    files.retain(|path| {
        path.strip_prefix(session)
            .is_ok_and(|relative| !sonafolio_notebook::backup::is_excluded_path(relative))
    });
    let mut hash = Sha256::new();
    let mut latest = i64::MIN;
    for path in files {
        let relative = path.strip_prefix(session).map_err(io::Error::other)?;
        let metadata = fs::metadata(&path)?;
        let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
        let nanos = modified
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let millis = modified
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        latest = latest.max(millis);
        hash.update(relative.as_os_str().as_encoded_bytes());
        hash.update(metadata.len().to_le_bytes());
        hash.update(nanos.to_le_bytes());
    }
    Ok((hex::encode(hash.finalize()), latest))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BackupDecision {
    Baseline,
    Unchanged,
    Upload,
}

fn backup_decision(
    state: Option<&AutomaticBackupState>,
    library: &str,
    fingerprint: &str,
    modified_ms: i64,
    created_after_opt_in: bool,
    since_ms: i64,
    backfill: bool,
) -> BackupDecision {
    if let Some(state) = state {
        if state.library == library
            && state.fingerprint == fingerprint
            && (!backfill || state.backed_up_at.is_some())
        {
            return BackupDecision::Unchanged;
        }
        return BackupDecision::Upload;
    }
    if !backfill && !created_after_opt_in && modified_ms < since_ms {
        BackupDecision::Baseline
    } else {
        BackupDecision::Upload
    }
}

fn should_backfill_library(selected: Option<&Path>, current: &Path) -> bool {
    selected.is_some_and(|selected| selected == current)
}

fn directory_created_after(path: &Path, timestamp_ms: i64) -> bool {
    fs::metadata(path)
        .and_then(|metadata| metadata.created())
        .ok()
        .and_then(|created| created.duration_since(UNIX_EPOCH).ok())
        .is_some_and(|created| created.as_millis() as i64 >= timestamp_ms)
}

impl Agenda {
    fn set_automatic_backups(
        &mut self,
        enabled: bool,
        backfill_library: Option<PathBuf>,
    ) -> io::Result<()> {
        let path = self
            .path
            .clone()
            .ok_or_else(|| io::Error::other("Sonafolio’s settings directory is unavailable."))?;
        let now = Utc::now().timestamp_millis();
        let displayed_grant = self.cache.drive;
        self.cache = Cache::update(&path, |cache| {
            if cache.drive != displayed_grant || (enabled && cache.drive.is_none()) {
                return Err(changed());
            }
            if enabled {
                let root = backfill_library
                    .ok_or_else(|| io::Error::other("Choose a local recording folder first."))?;
                if !cache.automatic_drive_backups {
                    cache.automatic_drive_backups = true;
                    cache.automatic_drive_backups_since = Some(now);
                    cache.backup_device.get_or_insert_with(uuid::Uuid::new_v4);
                }
                if cache.automatic_drive_backfill_library.is_none() {
                    cache.backup_libraries.insert(root.clone());
                    cache.automatic_drive_backfill_library = Some(root);
                }
            } else {
                cache.automatic_drive_backups = false;
                cache.automatic_drive_backups_since = None;
                cache.automatic_drive_backfill_library = None;
                cache.automatic_backups.clear();
                cache.backup_libraries.clear();
            }
            Ok(())
        })?;
        if !enabled {
            self.backup_timer = None;
            if self.drive_op.as_ref().is_some_and(|op| op.automatic_backup) {
                self.drive_op = None;
            }
        }
        Ok(())
    }
}

impl Reader {
    pub(crate) fn onboarding_enable_drive_backups(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let library = enabled
            .then(|| self.onboarding_drive_backup_library())
            .flatten();
        match self.agenda.set_automatic_backups(enabled, library) {
            Ok(()) => {
                self.agenda.drive_message.clear();
                if enabled {
                    self.refresh_drive_backup_jobs(cx);
                } else {
                    cx.notify();
                }
            }
            Err(error) => self.agenda.drive_message = error.to_string(),
        }
        cx.notify();
    }

    pub(crate) fn onboarding_drive_backups_enabled(&self) -> bool {
        self.agenda.cache.automatic_drive_backups
    }

    pub(crate) fn onboarding_drive_backups_include_existing(&self) -> bool {
        self.agenda.cache.automatic_drive_backfill_library.is_some()
    }

    pub(crate) fn onboarding_drive_backup_library(&self) -> Option<PathBuf> {
        self.agenda
            .cache
            .automatic_drive_backfill_library
            .clone()
            .or_else(|| self.local_recordings_path())
            .or_else(|| self.recording.library.clone())
            .or_else(|| crate::recording::fallback_library(None))
    }

    pub(crate) fn onboarding_include_existing_drive_backups(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.onboarding_drive_backup_library() else {
            self.agenda.drive_message = language(cx)
                .pick(
                    "Choose a notebook library before including existing notebooks.",
                    "Choisissez une bibliothèque avant d’inclure les carnets existants.",
                )
                .into();
            cx.notify();
            return;
        };
        match self.agenda.set_automatic_backups(true, Some(root)) {
            Ok(()) => self.refresh_drive_backup_jobs(cx),
            Err(error) => self.agenda.drive_message = error.to_string(),
        }
        cx.notify();
    }

    pub(crate) fn remember_backup_library(&mut self, root: &Path) {
        if !self.agenda.cache.automatic_drive_backups
            || self.agenda.cache.backup_libraries.contains(root)
        {
            return;
        }
        let Some(grant) = self.agenda.cache.drive else {
            return;
        };
        let result = self.agenda.path().and_then(|path| {
            Cache::update(&path, |cache| {
                if cache.drive != Some(grant) || !cache.automatic_drive_backups {
                    return Err(changed());
                }
                cache.backup_libraries.insert(root.to_owned());
                cache.backup_device.get_or_insert_with(uuid::Uuid::new_v4);
                Ok(())
            })
        });
        match result {
            Ok(cache) => self.agenda.reconcile(cache),
            Err(error) => self.agenda.drive_message = error.to_string(),
        }
    }

    pub(crate) fn refresh_drive_backup_jobs(&mut self, cx: &mut Context<Self>) {
        if !self.agenda.cache.automatic_drive_backups || self.agenda.cache.drive.is_none() {
            self.agenda.backup_timer = None;
            return;
        }
        if let Some(root) = self
            .local_recordings_path()
            .or_else(|| self.recording.library.clone())
        {
            self.remember_backup_library(&root);
        }
        if self.agenda.backup_timer.is_some() {
            self.reconcile_automatic_backups(cx);
            return;
        }
        let timer: Task<()> = cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor().timer(BACKUP_CHECK_INTERVAL).await;
                let keep_running = reader
                    .update(cx, |reader, cx| {
                        if !reader.agenda.cache.automatic_drive_backups
                            || reader.agenda.cache.drive.is_none()
                        {
                            return false;
                        }
                        reader.reconcile_automatic_backups(cx);
                        true
                    })
                    .unwrap_or(false);
                if !keep_running {
                    break;
                }
            }
        });
        self.agenda.backup_timer = Some(timer);
        self.reconcile_automatic_backups(cx);
    }

    fn reconcile_automatic_backups(&mut self, cx: &mut Context<Self>) {
        if self.agenda.drive_op.is_some() {
            return;
        }
        let Some(grant) = self.agenda.cache.drive else {
            return;
        };
        if self.agenda.cache.backup_libraries.is_empty() {
            return;
        }
        let Ok(path) = self.agenda.path() else {
            return;
        };
        let Some(cancel) = self.agenda.begin_automatic_backup(language(cx).pick(
            "Checking and backing up notebooks…",
            "Vérification et sauvegarde des carnets…",
        )) else {
            return;
        };
        let label = language(cx);
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let stopped = cancel.clone();
            let result = cx
                .background_spawn(async move {
                    let cache = Cache::load(&path)?;
                    let consent = BackupConsent {
                        grant,
                        since: cache.automatic_drive_backups_since,
                        backfill_library: cache.automatic_drive_backfill_library.clone(),
                    };
                    consent.check(&cache, &stopped)?;
                    let since = cache.automatic_drive_backups_since.ok_or_else(changed)?;
                    let mut candidates = Vec::new();
                    let mut owners = Vec::new();
                    let mut baselines = Vec::new();
                    let mut notices = Vec::new();
                    let device = cache.backup_device.ok_or_else(changed)?;
                    for library_root in &cache.backup_libraries {
                        let library = library_key(library_root);
                        let listings = match Notebook::discover(library_root) {
                            Ok(listings) => listings,
                            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                            Err(error) => {
                                add_notice(&mut notices, error.to_string());
                                continue;
                            }
                        };
                        for listing in listings {
                            if stopped.load(Ordering::Acquire) {
                                break;
                            }
                            let Ok((current_fingerprint, modified)) = fingerprint(&listing.path)
                            else {
                                add_notice(
                                    &mut notices,
                                    format!("{} could not be checked", listing.title),
                                );
                                continue;
                            };
                            let key = format!("{library}:{}", listing.id);
                            // IDs alone are shared when a notebook is copied to another device.
                            // Scope ownership to this local library so retention can never remove
                            // an automatic copy made from a different device/library.
                            let owner_id =
                                hex::encode(Sha256::digest(format!("{device}:{key}").as_bytes()));
                            // The invitation or imported recording date can be in the future.
                            // Eligibility follows local creation and edits.
                            let created = directory_created_after(&listing.path, since);
                            let state = cache.automatic_backups.get(&key);
                            let backfill_library = should_backfill_library(
                                cache.automatic_drive_backfill_library.as_deref(),
                                library_root,
                            );
                            let decision = backup_decision(
                                state,
                                &library,
                                &current_fingerprint,
                                modified,
                                created,
                                since,
                                backfill_library,
                            );
                            if state.is_some_and(|state| state.retention_pending) {
                                owners.push((key.clone(), owner_id.clone()));
                            }
                            match decision {
                                BackupDecision::Baseline => baselines.push((
                                    key,
                                    AutomaticBackupState {
                                        library: library.clone(),
                                        fingerprint: current_fingerprint,
                                        backed_up_at: None,
                                        retention_pending: false,
                                    },
                                )),
                                BackupDecision::Unchanged => {}
                                BackupDecision::Upload => candidates.push(Candidate {
                                    key,
                                    library: library.clone(),
                                    path: listing.path,
                                    title: listing.title,
                                    fingerprint: current_fingerprint,
                                    owner_id,
                                }),
                            }
                        }
                    }
                    if !baselines.is_empty() {
                        Cache::update(&path, |cache| {
                            consent.check(cache, &stopped)?;
                            for (key, baseline) in baselines {
                                cache.automatic_backups.entry(key).or_insert(baseline);
                            }
                            Ok(())
                        })?;
                    }
                    owners.sort();
                    owners.dedup();
                    if candidates.is_empty() && owners.is_empty() {
                        return Ok(notices.join("; "));
                    }
                    let (google, tokens) = access(&path, Scope::Drive, grant, &stopped)?;
                    let token = &tokens.access_token;
                    let mut uploaded = 0usize;
                    for candidate in candidates {
                        if stopped.load(Ordering::Acquire) {
                            break;
                        }
                        if let Err(error) =
                            upload_candidate(&google, token, &path, &consent, &candidate, &stopped)
                        {
                            if stopped.load(Ordering::Acquire)
                                || matches!(
                                    error.kind(),
                                    io::ErrorKind::Interrupted | io::ErrorKind::PermissionDenied
                                )
                            {
                                return Err(error);
                            }
                            add_notice(&mut notices, error.to_string());
                            continue;
                        }
                        uploaded += 1;
                        owners.push((candidate.key.clone(), candidate.owner_id.clone()));
                    }
                    if uploaded > 0 {
                        add_notice(
                            &mut notices,
                            label.pick(
                                format!("Automatically backed up {uploaded} notebook(s)."),
                                format!("Sauvegarde automatique de {uploaded} carnet(s) terminée."),
                            ),
                        );
                    }
                    owners.sort();
                    owners.dedup();
                    if !owners.is_empty() {
                        let failed = prune_automatic_backups(
                            &google, token, &path, &consent, &owners, &stopped,
                        )?;
                        for (owner, error) in failed {
                            add_notice(&mut notices, format!("Backup retention: {error}"));
                            owners.retain(|(key, _)| key != &owner);
                        }
                        mark_retention_complete(&path, &consent, &owners, &stopped)?;
                    }
                    Ok::<_, io::Error>(notices.join("; "))
                })
                .await;
            let _ = reader.update(cx, |reader, cx| {
                let was_cancelled = cancel.load(Ordering::Acquire);
                if reader.agenda.finish(Scope::Drive, &cancel) {
                    if !was_cancelled {
                        match result {
                            Ok(message) if !message.is_empty() => {
                                reader.agenda.drive_message = message
                            }
                            Err(error) => reader.agenda.drive_message = error.to_string(),
                            _ => {}
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

struct BackupConsent {
    grant: super::Connection,
    since: Option<i64>,
    backfill_library: Option<PathBuf>,
}

impl BackupConsent {
    fn check(&self, cache: &Cache, stopped: &AtomicBool) -> io::Result<()> {
        if stopped.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Drive backup cancelled.",
            ));
        }
        if !cache.automatic_drive_backups
            || cache.drive != Some(self.grant)
            || cache.automatic_drive_backups_since != self.since
            || cache.automatic_drive_backfill_library != self.backfill_library
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Automatic Drive backup permission changed.",
            ));
        }
        Ok(())
    }

    fn check_latest(&self, path: &Path, stopped: &AtomicBool) -> io::Result<()> {
        self.check(&Cache::load(path)?, stopped)
    }
}

fn upload_candidate(
    google: &sonafolio_google::GoogleClient,
    token: &str,
    path: &Path,
    consent: &BackupConsent,
    candidate: &Candidate,
    stopped: &AtomicBool,
) -> io::Result<()> {
    consent.check_latest(path, stopped)?;
    let temp = tempfile::tempdir()?;
    let archive_path = temp.path().join("notebook.zip");
    sonafolio_notebook::backup::export_backup(&candidate.path, &archive_path)?;
    let mut archive = fs::File::open(&archive_path)?;
    let size = archive.metadata()?.len();
    let id = archive_digest(&mut archive, stopped)?;
    consent.check_latest(path, stopped)?;
    let title = format!("{}.sonafolio.zip", safe_title(&candidate.title));
    google
        .upload_backup_archive(
            token,
            sonafolio_google::BackupArchive {
                id: &id,
                name: &title,
                size,
                automatic_owner: Some(&candidate.owner_id),
            },
            &mut archive,
            stopped,
        )
        .map_err(io::Error::other)?;
    let (latest, _) = fingerprint(&candidate.path)?;
    if latest != candidate.fingerprint {
        return Ok(());
    }
    consent.check_latest(path, stopped)?;
    Cache::update(path, |cache| {
        consent.check(cache, stopped)?;
        cache.automatic_backups.insert(
            candidate.key.clone(),
            AutomaticBackupState {
                library: candidate.library.clone(),
                fingerprint: candidate.fingerprint.clone(),
                backed_up_at: Some(Utc::now().to_rfc3339()),
                retention_pending: true,
            },
        );
        Ok(())
    })?;
    Ok(())
}

fn prune_automatic_backups(
    google: &sonafolio_google::GoogleClient,
    token: &str,
    path: &Path,
    consent: &BackupConsent,
    owners: &[(String, String)],
    stopped: &AtomicBool,
) -> io::Result<Vec<(String, String)>> {
    consent.check_latest(path, stopped)?;
    let backups = google
        .list_drive_backups(token, stopped)
        .map_err(io::Error::other)?;
    let mut failed = Vec::new();
    for (key, owner_id) in owners {
        let mut errors = Vec::new();
        for old in retention_victims(&backups, owner_id) {
            consent.check_latest(path, stopped)?;
            if let Err(error) = google.delete_automatic_drive_backup(token, old, owner_id, stopped)
            {
                if stopped.load(Ordering::Acquire) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, error));
                }
                errors.push(error.to_string());
            }
        }
        if !errors.is_empty() {
            failed.push((key.clone(), errors.join(", ")));
        }
    }
    Ok(failed)
}

fn retention_victims<'a>(
    backups: &'a [sonafolio_google::DriveBackup],
    owner_id: &str,
) -> Vec<&'a sonafolio_google::DriveBackup> {
    let mut owned = Vec::new();
    for backup in backups
        .iter()
        .filter(|backup| backup.automatic_notebook_id.as_deref() == Some(owner_id))
    {
        let Ok(created) = chrono::DateTime::parse_from_rfc3339(&backup.created_time) else {
            // An unorderable version cannot safely participate in retention.
            return Vec::new();
        };
        owned.push((created, backup));
    }
    owned.sort_by(|(left_time, left), (right_time, right)| {
        right_time
            .cmp(left_time)
            .then_with(|| right.id.cmp(&left.id))
    });
    owned
        .into_iter()
        .skip(2)
        .map(|(_, backup)| backup)
        .collect()
}

fn mark_retention_complete(
    path: &Path,
    consent: &BackupConsent,
    owners: &[(String, String)],
    stopped: &AtomicBool,
) -> io::Result<()> {
    if owners.is_empty() {
        return Ok(());
    }
    Cache::update(path, |cache| {
        consent.check(cache, stopped)?;
        for (key, _) in owners {
            if let Some(state) = cache.automatic_backups.get_mut(key) {
                state.retention_pending = false;
            }
        }
        Ok(())
    })?;
    Ok(())
}

fn add_notice(notices: &mut Vec<String>, message: String) {
    if notices.len() < 4 {
        notices.push(message);
    }
}

fn archive_digest(file: &mut fs::File, cancel: &AtomicBool) -> io::Result<String> {
    file.rewind()?;
    let mut hash = Sha256::new();
    let mut bytes = [0; 64 * 1024];
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Drive backup cancelled.",
            ));
        }
        let count = file.read(&mut bytes)?;
        if count == 0 {
            break;
        }
        hash.update(&bytes[..count]);
    }
    file.rewind()?;
    Ok(hex::encode(hash.finalize()))
}

fn safe_title(title: &str) -> String {
    let title: String = title
        .chars()
        .filter(|ch| !ch.is_control())
        .take(120)
        .collect();
    let title = title.trim();
    if title.is_empty() {
        "Notebook".to_owned()
    } else {
        title.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backup(id: &str, owner: Option<&str>, date: &str) -> sonafolio_google::DriveBackup {
        sonafolio_google::DriveBackup {
            id: id.into(),
            backup_id: id.into(),
            name: format!("{id}.zip"),
            size: 10,
            created_time: date.into(),
            modified_time: date.into(),
            md5_checksum: None,
            automatic_notebook_id: owner.map(str::to_owned),
        }
    }

    #[test]
    fn backup_decision_baselines_pre_opt_in_and_skips_unchanged_notebooks() {
        assert_eq!(
            backup_decision(None, "library", "one", 100, false, 200, false),
            BackupDecision::Baseline
        );
        assert_eq!(
            backup_decision(None, "library", "one", 100, true, 200, false),
            BackupDecision::Upload
        );
        assert_eq!(
            backup_decision(None, "library", "one", 200, false, 200, false),
            BackupDecision::Upload
        );
        let state = AutomaticBackupState {
            library: "library".into(),
            fingerprint: "one".into(),
            backed_up_at: Some("2026-12-04T10:00:00Z".into()),
            retention_pending: false,
        };
        assert_eq!(
            backup_decision(Some(&state), "library", "one", 500, true, 200, false),
            BackupDecision::Unchanged
        );
        assert_eq!(
            backup_decision(Some(&state), "library", "two", 500, true, 200, false),
            BackupDecision::Upload
        );
    }

    #[test]
    fn backfill_uploads_old_baselines_and_skips_successful_copies() {
        let baseline = AutomaticBackupState {
            library: "library".into(),
            fingerprint: "one".into(),
            ..Default::default()
        };
        assert_eq!(
            backup_decision(None, "library", "one", 100, false, 200, true),
            BackupDecision::Upload
        );
        assert_eq!(
            backup_decision(Some(&baseline), "library", "one", 100, false, 200, true),
            BackupDecision::Upload
        );
        let uploaded = AutomaticBackupState {
            backed_up_at: Some("last success".into()),
            ..baseline
        };
        assert_eq!(
            backup_decision(Some(&uploaded), "library", "one", 100, false, 200, true),
            BackupDecision::Unchanged
        );
    }

    #[test]
    fn existing_notebook_backfill_is_limited_to_the_selected_library() {
        let selected = Path::new("/recordings/primary");
        assert!(should_backfill_library(Some(selected), selected));
        assert!(!should_backfill_library(
            Some(selected),
            Path::new("/recordings/other")
        ));
        assert!(!should_backfill_library(None, selected));
    }

    #[test]
    fn fingerprint_ignores_files_excluded_from_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("session.json"), "session").unwrap();
        let first = fingerprint(dir.path()).unwrap().0;
        fs::write(dir.path().join("embeddings.json"), "first").unwrap();
        fs::write(dir.path().join(".sonafolio-shared-cache"), "first").unwrap();
        let after_excluded = fingerprint(dir.path()).unwrap().0;
        assert_eq!(first, after_excluded);
        fs::write(dir.path().join("notes.json"), "private notebook notes").unwrap();
        let after_included = fingerprint(dir.path()).unwrap().0;
        assert_ne!(after_excluded, after_included);
    }

    #[test]
    fn retention_preserves_manual_and_other_library_files() {
        let mut backups = vec![
            backup("old-a", Some("local-a"), "2026-01-01T00:00:00Z"),
            backup("new-a", Some("local-a"), "2026-01-03T00:00:00Z"),
            backup("middle-a", Some("local-a"), "2026-01-02T00:00:00Z"),
            backup("manual", None, "2026-01-04T00:00:00Z"),
            backup("other-library", Some("local-b"), "2026-01-05T00:00:00Z"),
        ];
        let victims = retention_victims(&backups, "local-a");
        assert_eq!(
            victims
                .iter()
                .map(|file| file.id.as_str())
                .collect::<Vec<_>>(),
            ["old-a"]
        );
        assert!(retention_victims(&backups, "local-b").is_empty());
        backups.push(backup("unorderable", Some("local-a"), "unknown"));
        assert!(retention_victims(&backups, "local-a").is_empty());
    }

    #[test]
    fn backup_permission_guard_rejects_cancellation_and_changed_consent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agenda.json");
        let grant = super::super::Connection {
            id: uuid::Uuid::new_v4(),
            method: super::super::Method::Feed,
            client: None,
        };
        Cache::update(&path, |cache| {
            cache.automatic_drive_backups = true;
            cache.drive = Some(grant);
            Ok(())
        })
        .unwrap();
        let consent = BackupConsent {
            grant,
            since: None,
            backfill_library: None,
        };
        let cancel = AtomicBool::new(false);
        assert!(consent.check_latest(&path, &cancel).is_ok());
        cancel.store(true, Ordering::Release);
        assert_eq!(
            consent.check_latest(&path, &cancel).err().unwrap().kind(),
            io::ErrorKind::Interrupted
        );
        cancel.store(false, Ordering::Release);
        Cache::update(&path, |cache| {
            cache.automatic_drive_backups_since = Some(2);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            consent.check_latest(&path, &cancel).err().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
    }
}
