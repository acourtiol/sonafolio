use super::{
    LocalSpeakers, Notebook, Reader, TimeRange, VoiceAudio, button, confined_audio, language,
    profile_store, unique_profile_named, voice_track,
};
use gpui::{Context, Div, Role, div, prelude::*};
use localscribe_notebook::{Participant, matters::MatterRosterMember, vocabulary::collections};
use localscribe_speakers::profiles::{
    MAX_ENROLLMENTS_PER_PERSON, ReviewedVoiceSample, VoicePerson, VoiceRegistry, VoiceSampleSource,
};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const PAGE_SIZE: usize = 8;

#[derive(Default)]
pub(super) struct VoiceBackfill {
    scan: Option<Scan>,
    selected: BTreeSet<usize>,
    page: usize,
}

impl VoiceBackfill {
    pub(super) fn render(&self, working: bool, cx: &mut Context<Reader>) -> Div {
        let locale = language(cx);
        let heading = locale.pick("Review voice samples", "Vérifier les échantillons vocaux");
        let mut panel = div().flex().flex_col().gap_3().child(
            div()
                .id("voice-backfill-heading")
                .role(Role::Heading)
                .aria_level(4)
                .aria_label(heading)
                .child(heading),
        );
        if working {
            let stage = if self.scan.is_some() {
                locale.pick(
                    "Preparing the selected samples…",
                    "Préparation des échantillons sélectionnés…",
                )
            } else {
                locale.pick(
                    "Scanning finished recordings…",
                    "Analyse des enregistrements terminés…",
                )
            };
            return panel
                .child(
                    div()
                        .id("voice-backfill-progress")
                        .role(Role::Status)
                        .aria_label(stage)
                        .child(stage),
                )
                .child(button(
                    "cancel-voice-backfill",
                    locale.pick("Cancel", "Annuler").into(),
                    Reader::cancel_voice_backfill,
                    cx,
                ));
        }
        if let Some(scan) = &self.scan {
            let counts = locale.pick(
                format!(
                    "{} recordings checked · {} samples available",
                    scan.checked,
                    scan.candidates.len()
                ),
                format!(
                    "{} enregistrements vérifiés · {} échantillons disponibles",
                    scan.checked,
                    scan.candidates.len()
                ),
            );
            panel = panel.child(
                div()
                    .id("voice-backfill-counts")
                    .role(Role::Status)
                    .aria_label(counts.clone())
                    .child(counts),
            );
            if scan.unreadable > 0 {
                panel = panel.child(locale.pick(
                    format!("{} recordings could not be opened.", scan.unreadable),
                    format!("Impossible d’ouvrir {} enregistrements.", scan.unreadable),
                ));
            }
            if !scan.has_profiles {
                panel = panel.child(locale.pick(
                    "Add a named voice from a finished recording to start building your saved voices.",
                    "Ajoutez une voix nommée depuis un enregistrement terminé pour commencer à mémoriser des voix.",
                ));
            } else if !scan.candidates.is_empty() {
                panel = panel.child(locale.pick(
                    "Select each sample you want to add to that person's local voice profile.",
                    "Sélectionnez chaque échantillon à ajouter au profil vocal local de cette personne.",
                ));
            }
            let from = self.page * PAGE_SIZE;
            for (index, candidate) in scan
                .candidates
                .iter()
                .enumerate()
                .skip(from)
                .take(PAGE_SIZE)
            {
                let mut label = format!("{} · {}", candidate.person_name, candidate.title);
                if candidate.name_match_only {
                    label.push_str(locale.pick(
                        " · Name match to confirm",
                        " · Correspondance de nom à confirmer",
                    ));
                }
                if self.selected.contains(&index) {
                    label = locale.pick(
                        format!("Selected · {label}"),
                        format!("Sélectionné · {label}"),
                    );
                }
                panel = panel.child(button(
                    ("voice-backfill-candidate", index),
                    label,
                    move |reader, cx| reader.toggle_voice_backfill_sample(index, cx),
                    cx,
                ));
            }
            let mut controls = div().flex().flex_wrap().gap_2();
            if self.page > 0 {
                controls = controls.child(button(
                    "voice-backfill-prev",
                    locale
                        .pick("Previous recordings", "Enregistrements précédents")
                        .into(),
                    |reader, cx| reader.step_voice_backfill_page(false, cx),
                    cx,
                ));
            }
            if from + PAGE_SIZE < scan.candidates.len() {
                controls = controls.child(button(
                    "voice-backfill-next",
                    locale
                        .pick("More recordings", "Autres enregistrements")
                        .into(),
                    |reader, cx| reader.step_voice_backfill_page(true, cx),
                    cx,
                ));
            }
            if !self.selected.is_empty() {
                let count = self.selected.len();
                controls = controls.child(button(
                    "save-reviewed-voice-samples",
                    locale.pick(
                        format!("Save selected samples ({count})"),
                        format!("Enregistrer les échantillons sélectionnés ({count})"),
                    ),
                    Reader::save_voice_backfill,
                    cx,
                ));
            }
            panel = panel.child(controls);
        }
        panel.child(button(
            "close-voice-backfill",
            locale.pick("Close review", "Fermer la vérification").into(),
            Reader::cancel_voice_backfill,
            cx,
        ))
    }
}

impl Reader {
    pub(super) fn start_voice_backfill(&mut self, cx: &mut Context<Self>) {
        if self.loading
            || self.speakers.review.enrollment.is_some()
            || self.recording.busy_with_audio()
            || self.speaker_detection_running()
        {
            return;
        }
        let locale = language(cx);
        let Some(root) = self
            .local_voice_cleanup_root()
            .or_else(|| self.recording.library.clone())
            .or_else(|| crate::recording::fallback_library(None))
        else {
            self.status = locale
                .pick(
                    "Choose a local recordings folder first.",
                    "Choisissez d’abord un dossier d’enregistrements local.",
                )
                .into();
            cx.notify();
            return;
        };
        self.speakers.review.backfill = Some(VoiceBackfill::default());
        let cancel = Arc::new(AtomicBool::new(false));
        self.speakers.review.enrollment = Some(cancel.clone());
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { scan_recordings(root, &cancel) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                reader.speakers.review.enrollment = None;
                match result {
                    Ok(scan) => {
                        if let Some(review) = &mut reader.speakers.review.backfill {
                            review.scan = Some(scan);
                        }
                    }
                    Err(error) => {
                        reader.speakers.review.backfill = None;
                        reader.status = if error.kind() == io::ErrorKind::Interrupted {
                            locale.pick("Scan cancelled.", "Analyse annulée.").into()
                        } else {
                            locale.pick(
                                format!("Could not scan local recordings. {error}"),
                                format!(
                                    "Impossible d’analyser les enregistrements locaux. {error}"
                                ),
                            )
                        };
                    }
                }
                reader.continue_speaker_detection(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_voice_backfill_sample(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.loading
            && let Some(backfill) = &mut self.speakers.review.backfill
            && backfill
                .scan
                .as_ref()
                .is_some_and(|scan| index < scan.candidates.len())
        {
            if !backfill.selected.remove(&index) {
                backfill.selected.insert(index);
            }
            cx.notify();
        }
    }

    fn step_voice_backfill_page(&mut self, next: bool, cx: &mut Context<Self>) {
        if !self.loading
            && let Some(backfill) = &mut self.speakers.review.backfill
            && let Some(scan) = &backfill.scan
        {
            let last = scan.candidates.len().saturating_sub(1) / PAGE_SIZE;
            backfill.page = if next {
                (backfill.page + 1).min(last)
            } else {
                backfill.page.saturating_sub(1)
            };
            cx.notify();
        }
    }

    fn cancel_voice_backfill(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = &self.speakers.review.enrollment {
            cancel.store(true, Ordering::Release);
        } else {
            self.speakers.review.backfill = None;
        }
        cx.notify();
    }

    fn save_voice_backfill(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.recording.busy_with_audio() || self.speaker_detection_running() {
            return;
        }
        let Some(review) = &self.speakers.review.backfill else {
            return;
        };
        let Some(scan) = &review.scan else { return };
        let candidates = review
            .selected
            .iter()
            .filter_map(|index| scan.candidates.get(*index))
            .cloned()
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return;
        }
        let root = scan.root.clone();
        let fingerprint = scan.fingerprint;
        let cancelled = Arc::new(AtomicBool::new(false));
        self.speakers.review.enrollment = Some(cancelled.clone());
        self.loading = true;
        self.status.clear();
        let locale = language(cx);
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    save_selected(&root, &fingerprint, &candidates, &cancelled)
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                reader.speakers.review.enrollment = None;
                match result {
                    Ok(saved) => {
                        reader.speakers.review.backfill = None;
                        reader.speakers.review.profiles = Some(saved.profiles);
                        reader.check_voice_evaluation(cx);
                        reader.status = locale.pick(
                            format!(
                                "{} voice samples saved · {} skipped",
                                saved.added, saved.skipped
                            ),
                            format!(
                                "{} échantillons vocaux enregistrés · {} ignorés",
                                saved.added, saved.skipped
                            ),
                        );
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                        reader.status = locale
                            .pick(
                                "Voice sample preparation cancelled.",
                                "Préparation des échantillons vocaux annulée.",
                            )
                            .into();
                    }
                    Err(error) => {
                        reader.status = locale.pick(
                            format!("Could not add the voice samples. {error}"),
                            format!("Impossible d’ajouter les échantillons vocaux. {error}"),
                        );
                    }
                }
                reader.continue_speaker_detection(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

#[derive(Clone)]
struct Candidate {
    directory: PathBuf,
    title: String,
    version: String,
    participant_id: String,
    person_id: String,
    person_name: String,
    name_match_only: bool,
    source: VoiceSampleSource,
}

struct Scan {
    root: PathBuf,
    fingerprint: [u8; 32],
    has_profiles: bool,
    checked: usize,
    unreadable: usize,
    candidates: Vec<Candidate>,
}

fn scan_recordings(root: PathBuf, cancel: &AtomicBool) -> io::Result<Scan> {
    let registry = profile_store()?.load()?;
    scan_for_people(root, &registry, cancel)
}

fn scan_for_people(
    root: PathBuf,
    registry: &VoiceRegistry,
    cancel: &AtomicBool,
) -> io::Result<Scan> {
    let mut scan = Scan {
        root,
        fingerprint: registry.review_fingerprint()?,
        has_profiles: !registry.people.is_empty(),
        checked: 0,
        unreadable: 0,
        candidates: Vec::new(),
    };
    if !scan.has_profiles {
        return Ok(scan);
    }
    let sessions = scan.root.join("sessions");
    let base = match sessions.canonicalize() {
        Ok(base) => base,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(scan),
        Err(error) => return Err(error),
    };
    if !base.starts_with(scan.root.canonicalize()?) {
        return Err(io::Error::other(
            "The recordings folder points outside the selected library.",
        ));
    }
    let mut paths = Vec::new();
    for entry in fs::read_dir(&sessions)? {
        check_cancelled(cancel)?;
        match entry.and_then(|entry| Ok((entry.file_type()?, entry.path()))) {
            Ok((kind, path)) if kind.is_dir() => paths.push(path),
            Ok(_) => {}
            Err(_) => scan.unreadable += 1,
        }
    }
    paths.sort_unstable_by(|a, b| b.cmp(a));
    let mut available: HashMap<_, _> = registry
        .people
        .iter()
        .map(|person| {
            (
                person.id.as_str(),
                MAX_ENROLLMENTS_PER_PERSON.saturating_sub(person.voiceprint.len()),
            )
        })
        .collect();
    let mut seen: HashSet<_> = registry
        .people
        .iter()
        .flat_map(|person| &person.voiceprint)
        .map(|sample| VoiceSampleSource {
            session_id: sample.source_session_id.clone(),
            cluster_key: sample.source_cluster_key.clone(),
        })
        .collect();
    for directory in paths {
        check_cancelled(cancel)?;
        let book = directory.canonicalize().and_then(|path| {
            if !path.starts_with(&base) {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
            Notebook::open(&directory)
        });
        let Ok(book) = book else {
            scan.unreadable += 1;
            continue;
        };
        scan.checked += 1;
        let roster = roster_members(&scan.root, &book);
        for participant in &book.participants {
            let Some(cluster_key) = participant.assigned_voice_cluster() else {
                continue;
            };
            let Some((person, name_match_only)) = known_person(participant, &roster, registry)
            else {
                continue;
            };
            let Some(capacity) = available
                .get_mut(person.id.as_str())
                .filter(|capacity| **capacity > 0)
            else {
                continue;
            };
            if candidate_audio(&directory, &book, participant, cluster_key).is_none() {
                continue;
            }
            let source = VoiceSampleSource {
                session_id: book.id.clone(),
                cluster_key: cluster_key.into(),
            };
            if !seen.insert(source.clone()) {
                continue;
            }
            *capacity -= 1;
            scan.candidates.push(Candidate {
                directory: directory.clone(),
                title: book.title.clone(),
                version: book.active_version.clone(),
                participant_id: participant.id.clone(),
                person_id: person.id.clone(),
                person_name: person.name.clone(),
                name_match_only,
                source,
            });
        }
    }
    Ok(scan)
}

fn roster_members(root: &Path, book: &Notebook) -> Vec<MatterRosterMember> {
    collections(root, &book.matter_ids)
        .into_iter()
        .flat_map(|collection| collection.roster)
        .collect()
}

fn known_person<'a>(
    participant: &Participant,
    roster: &[MatterRosterMember],
    registry: &'a VoiceRegistry,
) -> Option<(&'a VoicePerson, bool)> {
    let name = participant.name.trim();
    if name.is_empty() {
        return None;
    }
    if let Some(id) = participant.saved_person_id() {
        return registry
            .people
            .iter()
            .find(|person| person.id == id)
            .map(|person| (person, false));
    }
    let linked: HashSet<_> = roster
        .iter()
        .filter(|member| member.name.trim() == name)
        .filter_map(|member| member.person_id.as_deref())
        .collect();
    if !linked.is_empty() {
        if linked.len() != 1 {
            return None;
        }
        return registry
            .people
            .iter()
            .find(|person| linked.contains(person.id.as_str()))
            .map(|person| (person, false));
    }
    unique_profile_named(registry, name).map(|person| (person, true))
}

fn candidate_audio(
    directory: &Path,
    book: &Notebook,
    participant: &Participant,
    cluster_key: &str,
) -> Option<VoiceAudio> {
    let source = cluster_key.split_once(':')?.0;
    if participant.side != source
        || book
            .participants
            .iter()
            .filter(|person| person.assigned_voice_cluster() == Some(cluster_key))
            .take(2)
            .count()
            != 1
    {
        return None;
    }
    let ranges = book
        .transcript
        .iter()
        .filter(|row| {
            row.source == source
                && !row.marker
                && row.insertion_id.is_none()
                && row.start_ms < row.end_ms
                && row.machine_cluster_key.as_deref() == Some(cluster_key)
                && row.cluster_key.as_deref() == Some(cluster_key)
                && row
                    .speaker_participant_id
                    .as_ref()
                    .is_none_or(|id| id == &participant.id)
        })
        .map(|row| TimeRange {
            start_ms: row.start_ms,
            end_ms: row.end_ms,
        })
        .collect::<Vec<_>>();
    let path = voice_track(book, source)?.clone();
    confined_audio(directory, &path).ok()?;
    (!ranges.is_empty()).then_some(VoiceAudio { path, ranges })
}

fn current_audio(
    root: &Path,
    candidate: &Candidate,
    registry: &VoiceRegistry,
) -> io::Result<VoiceAudio> {
    if !candidate
        .directory
        .canonicalize()?
        .starts_with(root.join("sessions").canonicalize()?)
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let book = Notebook::open(&candidate.directory)?;
    if book.id != candidate.source.session_id || book.active_version != candidate.version {
        return Err(changed_recording());
    }
    let participant = book
        .participants
        .iter()
        .find(|person| {
            person.id == candidate.participant_id
                && person.assigned_voice_cluster() == Some(&candidate.source.cluster_key)
        })
        .ok_or_else(changed_recording)?;
    let roster = roster_members(root, &book);
    let (person, uncertain) =
        known_person(participant, &roster, registry).ok_or_else(changed_recording)?;
    if person.id != candidate.person_id || uncertain != candidate.name_match_only {
        return Err(changed_recording());
    }
    candidate_audio(
        &candidate.directory,
        &book,
        participant,
        &candidate.source.cluster_key,
    )
    .ok_or_else(changed_recording)
}

fn changed_recording() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "A selected recording or speaker changed during review.",
    )
}

fn check_cancelled(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        Ok(())
    }
}

struct Saved {
    profiles: VoiceRegistry,
    added: usize,
    skipped: usize,
}

struct PreparedSample<'a> {
    candidate: &'a Candidate,
    audio: VoiceAudio,
    path: PathBuf,
    before: fs::Metadata,
    sample: ReviewedVoiceSample,
}

impl PreparedSample<'_> {
    fn still_matches(&self, root: &Path, registry: &VoiceRegistry) -> io::Result<bool> {
        let current = self.path.metadata()?;
        Ok(self.before.len() == current.len()
            && self.before.modified().ok() == current.modified().ok()
            && self.audio.path.canonicalize()? == self.path
            && current_audio(root, self.candidate, registry)? == self.audio)
    }
}

fn save_selected(
    root: &Path,
    fingerprint: &[u8; 32],
    candidates: &[Candidate],
    cancel: &AtomicBool,
) -> io::Result<Saved> {
    let store = profile_store()?;
    let registry = store.load()?;
    if &registry.review_fingerprint()? != fingerprint {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Saved voices changed. Review the recordings again.",
        ));
    }
    let engine = LocalSpeakers::discover()?;
    let mut prepared = Vec::new();
    for candidate in candidates {
        check_cancelled(cancel)?;
        let sample: io::Result<_> = (|| {
            let audio = current_audio(root, candidate, &registry)?;
            let path = confined_audio(&candidate.directory, &audio.path)?;
            let before = path.metadata()?;
            let embedding = engine.embed(&path, audio.ranges.clone(), cancel)?;
            Ok(PreparedSample {
                candidate,
                audio,
                path,
                before,
                sample: ReviewedVoiceSample {
                    person_id: candidate.person_id.clone(),
                    source: candidate.source.clone(),
                    embedding,
                },
            })
        })();
        match sample {
            Ok(sample) => prepared.push(sample),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
            Err(_) => {}
        }
    }
    let mut samples = Vec::new();
    for sample in prepared {
        check_cancelled(cancel)?;
        if sample.still_matches(root, &registry).unwrap_or(false) {
            samples.push(sample.sample);
        }
    }
    let added = store.enroll_reviewed(fingerprint, samples, cancel)?;
    Ok(Saved {
        profiles: store.load()?,
        added,
        skipped: candidates.len() - added,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use localscribe_speakers::profiles::VoiceProfileStore;
    use serde_json::json;

    #[test]
    fn scan_limits_each_sample_to_a_reviewable_confirmed_cluster() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let store = VoiceProfileStore::new(root.join("people.json"));
        store
            .enroll(
                "Morgan",
                None,
                &VoiceSampleSource {
                    session_id: "old".into(),
                    cluster_key: "Local:0".into(),
                },
                vec![1.0, 0.0],
            )
            .unwrap();
        let registry = store.load().unwrap();
        let folder = root.join("sessions/new");
        fs::create_dir_all(&folder).unwrap();
        let save = |filename: &str, data: serde_json::Value| {
            fs::write(folder.join(filename), serde_json::to_vec(&data).unwrap()).unwrap()
        };
        save(
            "session.json",
            json!({"schemaVersion":4,"id":"new","endedAtUtc":"2026-01-01T10:01:00Z","durationMs":8000,"retainedAudioSources":["Local"],"audioRetention":"wav"}),
        );
        save(
            "meta.json",
            json!({"schemaVersion":2,"title":"Prepared meeting","participants":[
                {"id":"morgan","name":"Morgan","side":"Local","clusterKey":"Local:0"},
                {"id":"different","name":"Different person","side":"Local"}
            ]}),
        );
        save(
            "speakers.json",
            json!({"schemaVersion":1,"assignments":{"Local":{"1":"Local:0"}}}),
        );
        save(
            "transcript.jsonl",
            json!({"seq":1,"kind":"segment","source":"Local","startMs":1000,"endMs":6500,"text":"machine line"}),
        );
        save(
            "edits.json",
            json!({"schemaVersion":1,"splits":{"1":{"source":"Local","parts":[
                {"text":"first part","startMs":1000,"derivedStart":false},
                {"text":"explicitly reassigned part","startMs":4500,"derivedStart":true,"speakerParticipantId":"different"}
            ]}}}),
        );
        fs::write(folder.join("local.wav"), b"fixture placeholder").unwrap();

        let scan = scan_for_people(root.to_owned(), &registry, &AtomicBool::new(false)).unwrap();
        assert_eq!(scan.checked, 1);
        assert_eq!(scan.candidates.len(), 1);
        let candidate = &scan.candidates[0];
        assert!(candidate.name_match_only);
        assert_eq!(candidate.person_id, registry.people[0].id);
        let file = current_audio(root, candidate, &registry).unwrap();
        assert_eq!(
            file.ranges,
            [TimeRange {
                start_ms: 1000,
                end_ms: 4500
            }]
        );

        save(
            "meta.json",
            json!({"schemaVersion":2,"title":"Prepared meeting","participants":[
                {"id":"morgan","name":"Morgan","side":"Local","clusterKey":"Local:0","personId":"removed-id"}
            ]}),
        );
        assert!(current_audio(root, candidate, &registry).is_err());
        assert!(
            scan_for_people(root.to_owned(), &registry, &AtomicBool::new(false))
                .unwrap()
                .candidates
                .is_empty()
        );
    }
}
