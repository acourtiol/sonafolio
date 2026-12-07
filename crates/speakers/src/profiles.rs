//! Private, cross-session voice profiles and advisory CAM++ matching.
//!
//! This registry contains copied embeddings, not audio. All mutations share a stable sidecar
//! lock and publish a synced temporary file atomically so concurrent enrollment and purge cannot
//! silently discard one another's updates.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

pub const EMBEDDING_METHOD: &str = "campplus-zh-en";
pub const SUGGEST_THRESHOLD: f64 = 0.55;
pub const RUNNER_UP_MARGIN: f64 = 0.05;
pub const MAX_ENROLLMENTS_PER_PERSON: usize = 20;
const MAX_EMBEDDING_DIMENSION: usize = 4096;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceRegistry {
    #[serde(default = "registry_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub people: Vec<VoicePerson>,
    #[serde(flatten)]
    extra_fields: Map<String, Value>,
}

impl VoiceRegistry {
    /// A snapshot of the whole local registry for reviewing additions across recordings.
    pub fn review_fingerprint(&self) -> io::Result<[u8; 32]> {
        let bytes = serde_json::to_vec(self).map_err(io::Error::other)?;
        Ok(Sha256::digest(bytes).into())
    }

    /// Return one advisory best match. Similarity is the maximum over each person's
    /// same-method enrollments; close runner-ups suppress the result.
    pub fn suggest(&self, embedding: &[f32]) -> Option<VoiceSuggestion> {
        self.suggest_with_method(
            embedding,
            EMBEDDING_METHOD,
            SUGGEST_THRESHOLD,
            RUNNER_UP_MARGIN,
        )
    }

    /// Suggest with an explicitly qualified method and thresholds. The ordinary advisory API
    /// above retains its established defaults; qualification uses this same scoring path.
    pub(crate) fn suggest_with_method(
        &self,
        embedding: &[f32],
        method: &str,
        threshold: f64,
        runner_up_margin: f64,
    ) -> Option<VoiceSuggestion> {
        if !threshold.is_finite()
            || !(0.0..=1.0).contains(&threshold)
            || !runner_up_margin.is_finite()
            || !(0.0..=1.0).contains(&runner_up_margin)
        {
            return None;
        }
        if !valid_embedding(embedding) {
            return None;
        }
        let mut best: Option<VoiceSuggestion> = None;
        let mut runner_up = f64::NEG_INFINITY;
        for person in &self.people {
            let score = person
                .voiceprint
                .iter()
                .filter(|enrollment| enrollment.method == method)
                .map(|enrollment| cosine(embedding, &enrollment.embedding))
                .fold(None, |best: Option<f64>, score| {
                    Some(best.map_or(score, |current| current.max(score)))
                });
            let Some(score) = score else { continue };
            if best.as_ref().is_none_or(|current| score > current.score) {
                if let Some(current) = &best {
                    runner_up = runner_up.max(current.score);
                }
                best = Some(VoiceSuggestion {
                    person_id: person.id.clone(),
                    person_name: person.name.clone(),
                    score,
                });
            } else {
                runner_up = runner_up.max(score);
            }
        }
        let best = best?;
        if best.score < threshold
            || (runner_up.is_finite() && best.score - runner_up < runner_up_margin)
        {
            return None;
        }
        Some(best)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoicePerson {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    #[serde(default)]
    pub created_utc: String,
    #[serde(default)]
    pub voiceprint: Vec<VoiceEnrollment>,
    #[serde(flatten)]
    extra_fields: Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceEnrollment {
    pub id: String,
    pub embedding: Vec<f32>,
    pub method: String,
    pub source_session_id: String,
    pub source_cluster_key: String,
    pub enrolled_at_utc: String,
    #[serde(flatten)]
    extra_fields: Map<String, Value>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct VoiceSampleSource {
    pub session_id: String,
    pub cluster_key: String,
}

pub struct ReviewedVoiceSample {
    pub person_id: String,
    pub source: VoiceSampleSource,
    pub embedding: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VoiceSuggestion {
    pub person_id: String,
    pub person_name: String,
    pub score: f64,
}

pub struct VoiceProfileStore {
    path: PathBuf,
}

impl VoiceProfileStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Read the registry. A missing file is a valid, empty registry.
    pub fn load(&self) -> io::Result<VoiceRegistry> {
        let _lock = self.lock()?;
        self.load_unlocked()
    }

    /// Run a read action while holding the same stable registry lock used by enrollment, forget,
    /// and purge. Callers can revalidate a qualification and commit a related user action without
    /// a voice-profile mutation racing between the check and commit.
    pub fn with_registry<T>(
        &self,
        action: impl FnOnce(VoiceRegistry) -> io::Result<T>,
    ) -> io::Result<T> {
        let _lock = self.lock()?;
        action(self.load_unlocked()?)
    }

    /// Enroll one manually authorized vector. `person_id` links an existing person;
    /// otherwise an exact ordinal name match is reused or a person is created.
    pub fn enroll(
        &self,
        name: &str,
        person_id: Option<&str>,
        source: &VoiceSampleSource,
        embedding: Vec<f32>,
    ) -> io::Result<VoiceEnrollment> {
        validate_sample(source, &embedding)?;
        let _lock = self.lock()?;
        let mut registry = self.load_unlocked()?;
        let person_index = if let Some(id) = person_id {
            registry
                .people
                .iter()
                .position(|person| person.id == id)
                .ok_or_else(|| invalid("The selected person no longer exists."))?
        } else {
            let name = name.trim();
            if name.is_empty() || name.encode_utf16().count() > 200 {
                return Err(invalid("Enter a person name of 1 to 200 characters."));
            }
            match registry
                .people
                .iter()
                .position(|person| person.name == name)
            {
                Some(index) => index,
                None => {
                    let created_utc = now_utc()?;
                    registry.people.push(VoicePerson {
                        id: Uuid::new_v4().to_string(),
                        name: name.to_owned(),
                        created_utc,
                        ..VoicePerson::default()
                    });
                    registry.people.len() - 1
                }
            }
        };
        let (enrollment, changed) =
            insert_enrollment(&mut registry, person_index, source, embedding)?;
        if changed {
            self.save_unlocked(&registry)?;
        }
        Ok(enrollment)
    }

    /// Add explicitly reviewed samples to existing people in one registry write.
    pub fn enroll_reviewed(
        &self,
        fingerprint: &[u8; 32],
        samples: Vec<ReviewedVoiceSample>,
        cancelled: &AtomicBool,
    ) -> io::Result<usize> {
        let _lock = self.lock()?;
        let mut registry = self.load_unlocked()?;
        if registry.review_fingerprint()? != *fingerprint {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Saved voices changed. Review the recordings again.",
            ));
        }
        let mut saved = 0;
        for sample in samples {
            check_review_cancelled(cancelled)?;
            validate_sample(&sample.source, &sample.embedding)?;
            let index = registry
                .people
                .iter()
                .position(|person| person.id == sample.person_id)
                .ok_or_else(|| invalid("The selected person no longer exists."))?;
            if registry.people[index].voiceprint.len() >= MAX_ENROLLMENTS_PER_PERSON {
                continue;
            }
            let (_, changed) =
                insert_enrollment(&mut registry, index, &sample.source, sample.embedding)?;
            saved += usize::from(changed);
        }
        check_review_cancelled(cancelled)?;
        if saved != 0 {
            self.save_unlocked(&registry)?;
        }
        Ok(saved)
    }

    /// Remove one enrollment, or all voiceprints for a person when no enrollment id is given.
    /// Missing people/enrollments are a no-op, matching the .NET registry operations.
    pub fn forget(&self, person_id: &str, enrollment_id: Option<&str>) -> io::Result<()> {
        let _lock = self.lock()?;
        let mut registry = self.load_unlocked()?;
        let Some(person) = registry
            .people
            .iter_mut()
            .find(|person| person.id == person_id)
        else {
            return Ok(());
        };
        let before = person.voiceprint.len();
        if let Some(enrollment_id) = enrollment_id {
            person.voiceprint.retain(|entry| entry.id != enrollment_id);
        } else {
            person.voiceprint.clear();
        }
        if person.voiceprint.len() != before {
            self.save_unlocked(&registry)?;
        }
        Ok(())
    }

    /// Delete every stored embedding while retaining each person's name and roster identity.
    pub fn purge(&self) -> io::Result<()> {
        let _lock = self.lock()?;
        let mut registry = self.load_unlocked()?;
        let changed = registry
            .people
            .iter()
            .any(|person| !person.voiceprint.is_empty());
        if changed {
            for person in &mut registry.people {
                person.voiceprint.clear();
            }
            self.save_unlocked(&registry)?;
        }
        Ok(())
    }

    fn lock(&self) -> io::Result<File> {
        let parent = self.parent_dir();
        fs::create_dir_all(parent)?;
        let lock_path = self.path.with_extension(format!(
            "{}.lock",
            self.path
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or("json")
        ));
        let mut options = OpenOptions::new();
        options.create(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let guard = options.open(lock_path)?;
        guard.lock()?;
        Ok(guard)
    }

    fn load_unlocked(&self) -> io::Result<VoiceRegistry> {
        let mut file = match File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(VoiceRegistry::default());
            }
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let registry: VoiceRegistry = serde_json::from_slice(&bytes).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid voice profile registry: {error}"),
            )
        })?;
        if registry.schema_version > 1 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Voice profile registry uses a newer unsupported schema.",
            ));
        }
        Ok(registry)
    }

    fn save_unlocked(&self, registry: &VoiceRegistry) -> io::Result<()> {
        let parent = self.parent_dir();
        fs::create_dir_all(parent)?;
        let mut registry = registry.clone();
        registry.schema_version = 1;
        let mut staged = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut staged, &registry).map_err(io::Error::other)?;
        staged.write_all(b"\n")?;
        staged.as_file().sync_all()?;
        staged.persist(&self.path).map_err(|error| error.error)?;
        Ok(())
    }

    fn parent_dir(&self) -> &Path {
        self.path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
    }
}

impl Default for VoiceRegistry {
    fn default() -> Self {
        Self {
            schema_version: 1,
            people: Vec::new(),
            extra_fields: Map::new(),
        }
    }
}

fn registry_version() -> u32 {
    1
}

fn now_utc() -> io::Result<String> {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(io::Error::other)
}

fn check_review_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Acquire) {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        Ok(())
    }
}

fn validate_sample(source: &VoiceSampleSource, embedding: &[f32]) -> io::Result<()> {
    validate_embedding(embedding)?;
    if source.session_id.trim().is_empty() || source.cluster_key.trim().is_empty() {
        return Err(invalid("Voice sample provenance is incomplete."));
    }
    Ok(())
}

fn insert_enrollment(
    registry: &mut VoiceRegistry,
    person_index: usize,
    source: &VoiceSampleSource,
    embedding: Vec<f32>,
) -> io::Result<(VoiceEnrollment, bool)> {
    let person_id = registry.people[person_index].id.clone();

    // A source cluster is one sample, regardless of how often Confirm is retried.
    for person in &registry.people {
        for existing in &person.voiceprint {
            if existing.source_session_id == source.session_id
                && existing.source_cluster_key == source.cluster_key
            {
                if person.id == person_id {
                    return Ok((existing.clone(), false));
                }
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "This source voice is already enrolled to another person.",
                ));
            }
        }
    }

    let dimension = embedding.len();
    if registry
        .people
        .iter()
        .flat_map(|person| &person.voiceprint)
        .any(|existing| {
            existing.method == EMBEDDING_METHOD
                && valid_embedding(&existing.embedding)
                && existing.embedding.len() != dimension
        })
    {
        return Err(invalid(
            "Voice embedding dimensions do not match the stored CAM++ profiles.",
        ));
    }
    let enrollment = VoiceEnrollment {
        id: Uuid::new_v4().to_string(),
        embedding,
        method: EMBEDDING_METHOD.to_owned(),
        source_session_id: source.session_id.clone(),
        source_cluster_key: source.cluster_key.clone(),
        enrolled_at_utc: now_utc()?,
        extra_fields: Map::new(),
    };
    let person = &mut registry.people[person_index];
    person.voiceprint.push(enrollment.clone());
    if person.voiceprint.len() > MAX_ENROLLMENTS_PER_PERSON {
        let excess = person.voiceprint.len() - MAX_ENROLLMENTS_PER_PERSON;
        person.voiceprint.drain(0..excess);
    }
    Ok((enrollment, true))
}

fn validate_embedding(vector: &[f32]) -> io::Result<()> {
    if !valid_embedding(vector) {
        return Err(invalid(
            "Voice embedding must be finite, nonempty, and nonzero.",
        ));
    }
    Ok(())
}

fn valid_embedding(vector: &[f32]) -> bool {
    !vector.is_empty()
        && vector.len() <= MAX_EMBEDDING_DIMENSION
        && vector.iter().all(|value| value.is_finite())
        && vector.iter().any(|value| *value != 0.0)
}

pub(crate) fn cosine(left: &[f32], right: &[f32]) -> f64 {
    if !valid_embedding(left) || !valid_embedding(right) || left.len() != right.len() {
        return 0.0;
    }
    let (mut dot, mut left_norm, mut right_norm) = (0.0f64, 0.0f64, 0.0f64);
    for (&left, &right) in left.iter().zip(right) {
        let (left, right) = (f64::from(left), f64::from(right));
        dot += left * right;
        left_norm += left * left;
        right_norm += right * right;
    }
    if left_norm == 0.0 || right_norm == 0.0 {
        return 0.0;
    }
    (dot / (left_norm.sqrt() * right_norm.sqrt())).clamp(-1.0, 1.0)
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(index: usize) -> VoiceSampleSource {
        VoiceSampleSource {
            session_id: format!("session-{index}"),
            cluster_key: format!("Local:{index}"),
        }
    }

    fn store(temp: &tempfile::TempDir) -> VoiceProfileStore {
        VoiceProfileStore::new(temp.path().join("people/people.json"))
    }

    #[test]
    fn enrollment_uses_camel_case_schema_copies_vectors_and_deduplicates_sources() {
        let temp = tempfile::tempdir().unwrap();
        let store = store(&temp);
        let first = store
            .enroll("Sarah Chen", None, &source(1), vec![1.0, 0.0])
            .unwrap();
        assert_eq!(first.method, EMBEDDING_METHOD);
        assert_eq!(first.source_session_id, "session-1");
        let duplicate = store
            .enroll("Sarah Chen", None, &source(1), vec![0.0, 1.0])
            .unwrap();
        assert_eq!(duplicate.id, first.id);
        assert_eq!(
            store
                .enroll("Another person", None, &source(1), vec![1.0, 0.0])
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        let registry = store.load().unwrap();
        assert_eq!(registry.schema_version, 1);
        assert_eq!(registry.people.len(), 1);
        assert_eq!(registry.people[0].name, "Sarah Chen");
        assert_eq!(registry.people[0].voiceprint.len(), 1);
        let raw: Value = serde_json::from_slice(&fs::read(store.path).unwrap()).unwrap();
        assert_eq!(
            raw["people"][0]["voiceprint"][0]["sourceSessionId"],
            "session-1"
        );
        assert_eq!(
            raw["people"][0]["voiceprint"][0]["method"],
            EMBEDDING_METHOD
        );
        assert!(raw["people"][0]["createdUtc"].as_str().is_some());
    }

    #[test]
    fn reviewed_samples_are_atomic_and_require_the_reviewed_people_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let store = store(&temp);
        store
            .enroll("Sarah", None, &source(1), vec![1.0, 0.0])
            .unwrap();
        let baseline = store.load().unwrap();
        let version = baseline.review_fingerprint().unwrap();
        let id = &baseline.people[0].id;
        let sample = |person_id: &str, index| ReviewedVoiceSample {
            person_id: person_id.into(),
            source: source(index),
            embedding: vec![0.9, 0.1],
        };
        let cancel = AtomicBool::new(false);
        assert!(
            store
                .enroll_reviewed(
                    &version,
                    vec![sample(id, 2), sample("not-in-registry", 3)],
                    &cancel
                )
                .is_err()
        );
        assert_eq!(store.load().unwrap().review_fingerprint().unwrap(), version);
        cancel.store(true, Ordering::Release);
        assert_eq!(
            store
                .enroll_reviewed(&version, vec![sample(id, 2)], &cancel)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        cancel.store(false, Ordering::Release);
        assert_eq!(
            store
                .enroll_reviewed(&version, vec![sample(id, 2), sample(id, 3)], &cancel)
                .unwrap(),
            2
        );
        assert_eq!(store.load().unwrap().people[0].voiceprint.len(), 3);
        assert_eq!(
            store
                .enroll_reviewed(&version, vec![sample(id, 4)], &cancel)
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn store_preserves_unknown_fields_and_rejects_person_and_vector_errors() {
        let temp = tempfile::tempdir().unwrap();
        let store = store(&temp);
        fs::create_dir_all(store.path.parent().unwrap()).unwrap();
        fs::write(
            &store.path,
            r#"{"schemaVersion":1,"futureRegistry":{"keep":true},"people":[{"id":"p1","name":"Alex","createdUtc":"2026-01-01T00:00:00Z","futurePerson":7,"voiceprint":[{"id":"e1","embedding":[1.0,0.0],"method":"campplus-zh-en","sourceSessionId":"old","sourceClusterKey":"Local:0","enrolledAtUtc":"2026-01-01T00:00:00Z","futureEnrollment":"keep"}]}]}"#,
        )
        .unwrap();
        assert_eq!(store.load().unwrap().people[0].voiceprint.len(), 1);
        assert!(
            store
                .enroll("", Some("missing"), &source(2), vec![1.0])
                .is_err()
        );
        assert!(
            store
                .enroll("", Some("p1"), &source(2), vec![f32::NAN])
                .is_err()
        );
        assert!(
            store
                .enroll("", Some("p1"), &source(2), vec![0.0, 0.0])
                .is_err()
        );
        assert!(
            store
                .enroll("", Some("p1"), &source(2), vec![1.0, 2.0, 3.0])
                .is_err()
        );
        store
            .enroll("", Some("p1"), &source(2), vec![1.0, 0.0])
            .unwrap();
        let raw: Value = serde_json::from_slice(&fs::read(&store.path).unwrap()).unwrap();
        assert_eq!(raw["futureRegistry"]["keep"], true);
        assert_eq!(raw["people"][0]["futurePerson"], 7);
        assert_eq!(
            raw["people"][0]["voiceprint"][0]["futureEnrollment"],
            "keep"
        );
    }

    #[test]
    fn enrollments_keep_fifo_limit_and_forget_and_purge_retain_people() {
        let temp = tempfile::tempdir().unwrap();
        let store = store(&temp);
        let mut first_id = String::new();
        for index in 0..25 {
            let enrollment = store
                .enroll("Alex", None, &source(index), vec![1.0, index as f32 + 1.0])
                .unwrap();
            if index == 0 {
                first_id = enrollment.id;
            }
        }
        let registry = store.load().unwrap();
        let person = &registry.people[0];
        assert_eq!(person.voiceprint.len(), MAX_ENROLLMENTS_PER_PERSON);
        assert!(!person.voiceprint.iter().any(|entry| entry.id == first_id));
        assert_eq!(person.voiceprint[0].source_session_id, "session-5");
        let target_id = person.voiceprint[3].id.clone();
        store.forget(&person.id, Some(&target_id)).unwrap();
        assert!(
            !store.load().unwrap().people[0]
                .voiceprint
                .iter()
                .any(|entry| entry.id == target_id)
        );
        store.forget(&person.id, None).unwrap();
        assert!(store.load().unwrap().people[0].voiceprint.is_empty());
        store
            .enroll("Alex", None, &source(90), vec![1.0, 0.0])
            .unwrap();
        store.purge().unwrap();
        let cleared = store.load().unwrap();
        assert_eq!(cleared.people.len(), 1);
        assert_eq!(cleared.people[0].name, "Alex");
        assert!(cleared.people[0].voiceprint.is_empty());
    }

    #[test]
    fn suggestion_matches_max_enrollment_and_suppresses_close_runner_up() {
        let temp = tempfile::tempdir().unwrap();
        let store = store(&temp);
        store
            .enroll("First", None, &source(1), vec![1.0, 0.0])
            .unwrap();
        store
            .enroll("First", None, &source(2), vec![0.8, 0.6])
            .unwrap();
        store
            .enroll("Second", None, &source(3), vec![0.0, 1.0])
            .unwrap();
        let registry = store.load().unwrap();
        let result = registry.suggest(&[1.0, 0.0]).unwrap();
        assert_eq!(result.person_name, "First");
        assert!((result.score - 1.0).abs() < 1e-6);
        assert!(registry.suggest(&[0.0, 1.0]).unwrap().person_name == "Second");
        store
            .enroll("Close", None, &source(4), vec![0.99, 0.141067])
            .unwrap();
        assert!(store.load().unwrap().suggest(&[1.0, 0.0]).is_none());
        assert!(registry.suggest(&[1.0, 0.0, 0.0]).is_none());
        assert!(registry.suggest(&[f32::INFINITY, 0.0]).is_none());
    }

    #[test]
    fn concurrent_enrollments_do_not_lose_updates_or_duplicate_person() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("people/people.json");
        let workers = (0..8)
            .map(|index| {
                let path = path.clone();
                std::thread::spawn(move || {
                    VoiceProfileStore::new(path)
                        .enroll("Alex", None, &source(index), vec![1.0, index as f32 + 1.0])
                        .unwrap();
                })
            })
            .collect::<Vec<_>>();
        for worker in workers {
            worker.join().unwrap();
        }
        let registry = VoiceProfileStore::new(path).load().unwrap();
        assert_eq!(registry.people.len(), 1);
        assert_eq!(registry.people[0].voiceprint.len(), 8);
    }
}
