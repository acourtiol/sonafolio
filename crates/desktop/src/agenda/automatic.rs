use super::{
    Agenda, Reader, Scope,
    access::access,
    drive::upload_notebook,
    language,
    store::{AutomaticBackupState, Cache, changed, library_key},
};
use chrono::Utc;
use gpui::{AppContext, Context, Task};
use sha2::{Digest, Sha256};
use sonafolio_notebook::Notebook;
use std::{
    fs, io,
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

fn fingerprint(session: &Path) -> io::Result<String> {
    let mut files = files(session)?;
    files.retain(|path| {
        path.strip_prefix(session)
            .is_ok_and(|relative| !sonafolio_notebook::backup::is_excluded_path(relative))
    });
    let mut hash = Sha256::new();
    for path in files {
        let relative = path.strip_prefix(session).map_err(io::Error::other)?;
        let metadata = fs::metadata(&path)?;
        let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
        let nanos = modified
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        hash.update(relative.as_os_str().as_encoded_bytes());
        hash.update(metadata.len().to_le_bytes());
        hash.update(nanos.to_le_bytes());
    }
    Ok(hex::encode(hash.finalize()))
}

fn approved_root(root: &Path) -> io::Result<PathBuf> {
    let root = root.canonicalize()?;
    if !root.is_dir() {
        return Err(io::Error::other("Choose a local recording folder first."));
    }
    Ok(root)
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
                }
                cache.backup_device.get_or_insert_with(uuid::Uuid::new_v4);
                if cache.automatic_drive_canonical_root.is_none() {
                    fs::create_dir_all(&root)?;
                    cache.automatic_drive_canonical_root = Some(approved_root(&root)?);
                    cache.automatic_drive_backfill_library = Some(root);
                }
            } else {
                cache.automatic_drive_backups = false;
                cache.automatic_drive_backups_since = None;
                cache.automatic_drive_backfill_library = None;
                cache.automatic_backups.clear();
                cache.automatic_drive_canonical_root = None;
            }
            Ok(())
        })?;
        if !enabled {
            self.backup_timer = None;
        }
        if self.drive_op.as_ref().is_some_and(|op| op.automatic_backup) {
            self.drive_op = None;
        }
        Ok(())
    }
}

fn automatic_backups_available(cache: &Cache) -> bool {
    super::DIRECT_DRIVE_AVAILABLE && cache.automatic_drive_backups && cache.drive.is_some()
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

    pub(crate) fn drive_backup_library_approved(&self) -> bool {
        self.agenda.cache.automatic_drive_canonical_root.is_some()
    }

    pub(crate) fn onboarding_drive_backup_library(&self) -> Option<PathBuf> {
        self.agenda
            .cache
            .automatic_drive_canonical_root
            .clone()
            .or_else(|| self.local_recordings_path())
            .or_else(|| self.recording.library.clone())
            .or_else(|| crate::recording::fallback_library(None))
    }

    pub(crate) fn approve_legacy_drive_backup_library(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.onboarding_drive_backup_library() else {
            self.agenda.drive_message = language(cx)
                .text("choose-a-notebook-library-before-including-existing")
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

    pub(crate) fn refresh_drive_backup_jobs(&mut self, cx: &mut Context<Self>) {
        if !automatic_backups_available(&self.agenda.cache) {
            self.agenda.backup_timer = None;
            return;
        }
        if self.agenda.cache.automatic_drive_canonical_root.is_none() {
            let Some(legacy) = self.agenda.cache.automatic_drive_backfill_library.clone() else {
                return;
            };
            let grant = self.agenda.cache.drive;
            let migrated = self.agenda.path().and_then(|path| {
                Cache::update(&path, |cache| {
                    if cache.drive != grant
                        || !cache.automatic_drive_backups
                        || cache.automatic_drive_backfill_library.as_ref() != Some(&legacy)
                    {
                        return Err(changed());
                    }
                    if cache.automatic_drive_canonical_root.is_none() {
                        cache.automatic_drive_canonical_root = Some(approved_root(&legacy)?);
                    }
                    Ok(())
                })
            });
            match migrated {
                Ok(cache) => self.agenda.reconcile(cache),
                Err(error) => {
                    self.agenda.drive_message = error.to_string();
                    return;
                }
            }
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
        if self.agenda.drive_locked || self.agenda.drive_op.is_some() {
            return;
        }
        let Some(grant) = self.agenda.cache.drive else {
            return;
        };
        let Some(root) = self.agenda.cache.automatic_drive_canonical_root.clone() else {
            return;
        };
        let Ok(path) = self.agenda.path() else {
            return;
        };
        let Some(cancel) = self
            .agenda
            .begin_automatic_backup(language(cx).text("checking-and-backing-up-notebooks"))
        else {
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
                        root,
                        since: cache.automatic_drive_backups_since,
                        backfill_library: cache.automatic_drive_backfill_library.clone(),
                    };
                    consent.check(&cache, &stopped)?;
                    let mut candidates = Vec::new();
                    let mut owners = Vec::new();
                    let mut notices = Vec::new();
                    let device = cache.backup_device.ok_or_else(changed)?;
                    let legacy_root = consent.backfill_library.as_ref().ok_or_else(changed)?;
                    let library = library_key(legacy_root);
                    let sessions = consent.root.join("sessions");
                    if consent.root.canonicalize()? != consent.root {
                        return Err(changed());
                    }
                    match sessions.canonicalize() {
                        Ok(path) if path == sessions => {}
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {
                            return Ok(String::new());
                        }
                        Err(error) => return Err(error),
                        Ok(_) => return Err(changed()),
                    }
                    let listings = Notebook::discover(&consent.root)?;
                    for listing in listings {
                        if stopped.load(Ordering::Acquire) {
                            break;
                        }
                        if !consent.permits_session(&listing.path) {
                            continue;
                        }
                        let Ok(current_fingerprint) = fingerprint(&listing.path) else {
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
                        let state = cache.automatic_backups.get(&key);
                        if state.is_some_and(|state| state.retention_pending) {
                            owners.push((key.clone(), owner_id.clone()));
                        }
                        if state.is_some_and(|state| {
                            state.fingerprint == current_fingerprint
                                && (state.backed_up_at.is_some() || state.too_large)
                        }) {
                            continue;
                        }
                        candidates.push(Candidate {
                            key,
                            library: library.clone(),
                            path: listing.path,
                            title: listing.title,
                            fingerprint: current_fingerprint,
                            owner_id,
                        });
                    }
                    owners.sort();
                    owners.dedup();
                    if candidates.is_empty() && owners.is_empty() {
                        return Ok(notices.join("; "));
                    }
                    let (google, tokens) = access(
                        &path,
                        Scope::Drive,
                        grant,
                        &stopped,
                        crate::credential_store::Interaction::Background,
                    )?;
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
                            if error.kind() == io::ErrorKind::FileTooLarge {
                                Cache::update(&path, |cache| {
                                    consent.check(cache, &stopped)?;
                                    cache.automatic_backups.insert(
                                        candidate.key.clone(),
                                        AutomaticBackupState {
                                            library: candidate.library.clone(),
                                            fingerprint: candidate.fingerprint.clone(),
                                            too_large: true,
                                            ..AutomaticBackupState::default()
                                        },
                                    );
                                    Ok(())
                                })?;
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
                            label.message(
                                "automatically-backed-up-notebook-s",
                                &[("uploaded", (uploaded).to_string())],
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
                            Err(error) if crate::credential_store::needs_interaction(&error) => {
                                reader.agenda.drive_locked = true;
                                reader.agenda.drive_message =
                                    language(cx).text("drive-keychain-paused").into();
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
    root: PathBuf,
    since: Option<i64>,
    backfill_library: Option<PathBuf>,
}

impl BackupConsent {
    fn permits_session(&self, path: &Path) -> bool {
        path.parent() == Some(self.root.join("sessions").as_path())
            && path.canonicalize().ok().as_deref() == Some(path)
    }

    fn check(&self, cache: &Cache, stopped: &AtomicBool) -> io::Result<()> {
        if stopped.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Drive backup cancelled.",
            ));
        }
        if !cache.automatic_drive_backups
            || cache.drive != Some(self.grant)
            || cache.automatic_drive_canonical_root.as_ref() != Some(&self.root)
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
    if !consent.permits_session(&candidate.path) {
        return Err(changed());
    }
    upload_notebook(
        google,
        token,
        &candidate.path,
        &candidate.title,
        Some(&candidate.owner_id),
        stopped,
        || {
            consent.check_latest(path, stopped)?;
            if !consent.permits_session(&candidate.path) {
                return Err(changed());
            }
            Ok(())
        },
    )?;
    let latest = fingerprint(&candidate.path)?;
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
                too_large: false,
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
    fn saved_pilot_grant_cannot_enable_public_drive_jobs() {
        let directory = tempfile::tempdir().unwrap();
        let cache = Cache::update(&directory.path().join("agenda.json"), |cache| {
            cache.drive = Some(super::super::Connection {
                id: uuid::Uuid::new_v4(),
                method: super::super::Method::OAuth,
                client: None,
            });
            cache.automatic_drive_backups = true;
            Ok(())
        })
        .unwrap();
        assert!(!automatic_backups_available(&cache));
    }

    #[test]
    fn fingerprint_ignores_files_excluded_from_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("session.json"), "session").unwrap();
        let first = fingerprint(dir.path()).unwrap();
        fs::write(dir.path().join("embeddings.json"), "first").unwrap();
        fs::write(dir.path().join(".sonafolio-shared-cache"), "first").unwrap();
        let after_excluded = fingerprint(dir.path()).unwrap();
        assert_eq!(first, after_excluded);
        fs::write(dir.path().join("notes.json"), "private notebook notes").unwrap();
        let after_included = fingerprint(dir.path()).unwrap();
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
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("agenda.json");
        let grant = super::super::Connection {
            id: uuid::Uuid::new_v4(),
            method: super::super::Method::Feed,
            client: None,
        };
        Cache::update(&path, |cache| {
            cache.automatic_drive_backups = true;
            cache.drive = Some(grant);
            cache.automatic_drive_canonical_root = Some(root.clone());
            Ok(())
        })
        .unwrap();
        let consent = BackupConsent {
            grant,
            root,
            since: None,
            backfill_library: None,
        };
        let approved = consent.root.join("sessions/one");
        let other = consent.root.join("second-library/sessions/two");
        fs::create_dir_all(&approved).unwrap();
        fs::create_dir_all(&other).unwrap();
        assert!(consent.permits_session(&approved));
        assert!(!consent.permits_session(&other));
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
