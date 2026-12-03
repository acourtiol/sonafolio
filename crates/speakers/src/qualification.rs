//! Human-labelled, held-out evaluation for opt-in automatic voice naming.
//!
//! A report is an attestation about one exact embedding model, method, and enrollment pool.
//! Evaluation never invents identity labels: `expectedPersonId` is supplied by the dataset.

use crate::profiles::{VoiceRegistry, VoiceSuggestion};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use tempfile::NamedTempFile;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub const SCHEMA_VERSION: u32 = 1;
pub const MINIMUM_SPEECH_MS: u64 = 2_000;
const MAX_DATASET_BYTES: u64 = 128 * 1024 * 1024;
const MAX_REPORT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_TRIALS: usize = 1_000_000;
const MAX_VECTOR_DIMENSION: usize = 4_096;
const MAX_METADATA: usize = 16 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvaluationSet {
    #[serde(default = "schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub corpus_name: String,
    #[serde(default)]
    pub labels_confirmed_by_user: bool,
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub embedding_model_sha256: String,
    #[serde(default = "default_threshold")]
    pub threshold: f64,
    #[serde(default = "default_margin")]
    pub runner_up_margin: f64,
    #[serde(default)]
    pub enrollment: VoiceRegistry,
    #[serde(default)]
    pub trials: Vec<Trial>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Trial {
    pub id: String,
    pub session_id: String,
    #[serde(default)]
    pub expected_person_id: Option<String>,
    pub embedding: Vec<f32>,
    pub start_ms: i64,
    pub end_ms: i64,
    #[serde(default)]
    pub contains_overlap: bool,
    #[serde(default)]
    pub overlap_detected: bool,
    #[serde(default = "default_audio_source")]
    pub audio_source: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Counts {
    pub total_trials: i64,
    pub known_trials: i64,
    pub true_positives: i64,
    pub false_positives: i64,
    pub unknown_trials: i64,
    pub unknown_accepted: i64,
    pub overlap_trials: i64,
    pub unflagged_overlap_trials: i64,
    pub overlap_accepted: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    #[serde(default = "schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub corpus_name: String,
    #[serde(default)]
    pub dataset_sha256: String,
    #[serde(default)]
    pub labels_confirmed_by_user: bool,
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub embedding_model_sha256: String,
    #[serde(default)]
    pub enrollment_fingerprint: String,
    #[serde(default)]
    pub threshold: f64,
    #[serde(default)]
    pub runner_up_margin: f64,
    #[serde(default)]
    pub counts: Counts,
    #[serde(default)]
    pub enrollment_session_ids: Vec<String>,
    #[serde(default)]
    pub test_session_ids: Vec<String>,
    #[serde(default)]
    pub correct_by_person: BTreeMap<String, i64>,
    #[serde(default)]
    pub test_sessions_by_person: BTreeMap<String, i64>,
    #[serde(default)]
    pub evaluated_utc: String,
}

impl Report {
    pub fn precision(&self) -> f64 {
        self.counts
            .true_positives
            .checked_add(self.counts.false_positives)
            .map_or(0.0, |denominator| {
                ratio(self.counts.true_positives, denominator)
            })
    }

    pub fn recall(&self) -> f64 {
        ratio(self.counts.true_positives, self.counts.known_trials)
    }

    pub fn precision_lower_bound(&self) -> f64 {
        self.counts
            .true_positives
            .checked_add(self.counts.false_positives)
            .map_or(0.0, |trials| {
                wilson(self.counts.true_positives, trials, false)
            })
    }

    pub fn recall_lower_bound(&self) -> f64 {
        wilson(self.counts.true_positives, self.counts.known_trials, false)
    }

    pub fn unknown_false_accept_upper_bound(&self) -> f64 {
        wilson(
            self.counts.unknown_accepted,
            self.counts.unknown_trials,
            true,
        )
    }

    /// Why the report cannot authorize automatic naming. These variants intentionally contain no
    /// localized prose; the desktop selects a user-facing message in the active UI language.
    pub fn rejection(&self) -> Option<Rejection> {
        if self.schema_version != SCHEMA_VERSION
            || !self.labels_confirmed_by_user
            || self.corpus_name.trim().is_empty()
            || !valid_hash(&self.dataset_sha256)
            || !valid_hash(&self.embedding_model_sha256)
            || !valid_hash(&self.enrollment_fingerprint)
            || self.method.trim().is_empty()
            || !valid_threshold(self.threshold)
            || !valid_threshold(self.runner_up_margin)
            || OffsetDateTime::parse(&self.evaluated_utc, &Rfc3339).is_err()
        {
            return Some(Rejection::InvalidOrIncomplete);
        }

        let c = &self.counts;
        let partition = c
            .known_trials
            .checked_add(c.unknown_trials)
            .and_then(|n| n.checked_add(c.overlap_trials));
        let accepted_sum = c.unknown_accepted.checked_add(c.overlap_accepted);
        let accepted_total = c.true_positives.checked_add(c.false_positives);
        let correct_sum = self
            .correct_by_person
            .values()
            .try_fold(0i64, |sum, count| sum.checked_add(*count));
        if c.total_trials <= 0
            || c.total_trials > MAX_TRIALS as i64
            || partition != Some(c.total_trials)
            || c.true_positives < 0
            || c.false_positives < 0
            || c.true_positives > c.known_trials
            || c.unknown_accepted < 0
            || c.unknown_accepted > c.unknown_trials
            || c.overlap_accepted < 0
            || c.overlap_accepted > c.overlap_trials
            || accepted_sum.is_none_or(|sum| c.false_positives < sum)
            || accepted_total.is_none_or(|sum| sum > c.total_trials)
            || correct_sum != Some(c.true_positives)
        {
            return Some(Rejection::InconsistentCounts);
        }

        if self.enrollment_session_ids.is_empty()
            || distinct_count(&self.test_session_ids) < 2
            || self
                .enrollment_session_ids
                .iter()
                .any(|id| self.test_session_ids.iter().any(|test| test == id))
        {
            return Some(Rejection::InsufficientHoldout);
        }

        if self.correct_by_person.len() < 3
            || self.correct_by_person.values().any(|count| *count < 30)
            || self.correct_by_person.keys().any(|id| {
                self.test_sessions_by_person
                    .get(id)
                    .is_none_or(|count| *count < 2)
            })
            || c.true_positives < 300
            || c.unknown_trials < 300
            || c.overlap_trials < 30
            || c.unflagged_overlap_trials < 10
            || c.unflagged_overlap_trials > c.overlap_trials
        {
            return Some(Rejection::InsufficientHoldout);
        }

        if self.precision() < 0.99
            || self.recall() < 0.80
            || self.precision_lower_bound() < 0.99
            || self.recall_lower_bound() < 0.80
            || self.unknown_false_accept_upper_bound() > 0.01
            || c.overlap_accepted != 0
        {
            return Some(Rejection::MetricsBelowPolicy);
        }
        None
    }

    pub fn qualified(&self) -> bool {
        self.rejection().is_none()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Rejection {
    InvalidOrIncomplete,
    InconsistentCounts,
    InsufficientHoldout,
    MetricsBelowPolicy,
}

/// Evaluate one bounded JSON dataset. The dataset digest covers its exact source bytes, including
/// whitespace and line endings, so the report identifies the file that the user labelled.
pub fn evaluate_file(path: &Path) -> io::Result<Report> {
    let bytes = read_bounded(path, MAX_DATASET_BYTES)?;
    let dataset_sha256 = hex_digest(&bytes);
    let data: EvaluationSet = serde_json::from_slice(&bytes)
        .map_err(|error| invalid_data(format!("Evaluation dataset is not valid JSON: {error}")))?;
    evaluate(data, dataset_sha256)
}

/// Load a persisted report. Missing reports are normal; malformed or oversized reports fail
/// closed and are never treated as a qualified report.
pub fn load_report(path: &Path) -> io::Result<Option<Report>> {
    let bytes = match read_bounded(path, MAX_REPORT_BYTES) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let report: Report = serde_json::from_slice(&bytes).map_err(|error| {
        invalid_data(format!("Qualification report is not valid JSON: {error}"))
    })?;
    Ok(Some(report))
}

/// Atomically write the camelCase report schema. This function only writes the requested report;
/// evaluation never creates or publishes a production qualification file implicitly.
pub fn save_report(report: &Report, path: &Path) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(report).map_err(io::Error::other)?;
    if bytes.len() as u64 > MAX_REPORT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Qualification report exceeds the size limit.",
        ));
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let target_name = path.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "Report path must name a file.")
    })?;
    let parent = fs::canonicalize(parent)?;
    let target = parent.join(target_name);
    let mut staged = NamedTempFile::new_in(&parent)?;
    staged.write_all(&bytes)?;
    staged.write_all(b"\n")?;
    staged.as_file().sync_all()?;
    let staged = staged.into_temp_path();
    staged.persist(target).map_err(|error| error.error)?;
    Ok(())
}

/// Exact .NET `EnrollmentFingerprint` byte stream: UTF-16 ordinal ordering, UTF-8 string fields
/// separated by NUL, then little-endian IEEE-754 bytes for each matching embedding component.
pub fn enrollment_fingerprint(registry: &VoiceRegistry, method: &str) -> String {
    let mut hash = Sha256::new();
    let mut people: Vec<_> = registry
        .people
        .iter()
        .filter(|person| {
            person
                .voiceprint
                .iter()
                .any(|sample| sample.method == method)
        })
        .collect();
    people.sort_by(|left, right| ordinal_cmp(&left.id, &right.id));
    for person in people {
        append_utf8(&mut hash, &person.id);
        append_utf8(&mut hash, &person.name);
        let mut samples: Vec<_> = person
            .voiceprint
            .iter()
            .filter(|sample| sample.method == method)
            .collect();
        samples.sort_by(|left, right| ordinal_cmp(&left.id, &right.id));
        for sample in samples {
            append_utf8(&mut hash, &sample.id);
            append_utf8(&mut hash, &sample.source_session_id);
            append_utf8(&mut hash, method);
            for value in &sample.embedding {
                hash.update(value.to_le_bytes());
            }
        }
    }
    encode_hex(&hash.finalize())
}

/// A report-backed matcher is active only for the exact evaluated model, method and profile set.
pub struct Policy {
    report: Report,
    registry: VoiceRegistry,
}

impl Policy {
    pub fn new(
        report: Report,
        registry: VoiceRegistry,
        model_sha256: &str,
        method: &str,
    ) -> Option<Self> {
        if report.rejection().is_some()
            || report.method != method
            || !report
                .embedding_model_sha256
                .eq_ignore_ascii_case(model_sha256)
            || report.enrollment_fingerprint != enrollment_fingerprint(&registry, method)
        {
            return None;
        }
        Some(Self { report, registry })
    }

    pub fn report(&self) -> &Report {
        &self.report
    }

    pub fn suggest(
        &self,
        vector: &[f32],
        overlap: bool,
        speech_ms: u64,
    ) -> Option<VoiceSuggestion> {
        if overlap || speech_ms < MINIMUM_SPEECH_MS || !valid_vector(vector, vector.len()) {
            return None;
        }
        self.registry.suggest_with_method(
            vector,
            &self.report.method,
            self.report.threshold,
            self.report.runner_up_margin,
        )
    }
}

fn evaluate(data: EvaluationSet, dataset_sha256: String) -> io::Result<Report> {
    if data.schema_version != SCHEMA_VERSION
        || !data.labels_confirmed_by_user
        || data.method.trim().is_empty()
        || data.trials.is_empty()
        || data.trials.len() > MAX_TRIALS
        || data.corpus_name.len() > MAX_METADATA
        || data.method.len() > MAX_METADATA
        || data.embedding_model_sha256.len() > MAX_METADATA
        || !valid_threshold(data.threshold)
        || !valid_threshold(data.runner_up_margin)
    {
        return Err(invalid_data(
            "Provide schema version 1, explicitly confirmed labels, thresholds and held-out trials.",
        ));
    }

    let candidates: Vec<_> = data
        .enrollment
        .people
        .iter()
        .filter(|person| {
            person
                .voiceprint
                .iter()
                .any(|sample| sample.method == data.method)
        })
        .collect();
    let mut candidate_ids = HashSet::new();
    for person in &candidates {
        if person.id.trim().is_empty()
            || person.id.len() > MAX_METADATA
            || person.name.len() > MAX_METADATA
            || !candidate_ids.insert(person.id.as_str())
        {
            return Err(invalid_data("Enrollment people need unique nonempty IDs."));
        }
    }

    let enrollments: Vec<_> = candidates
        .iter()
        .flat_map(|person| {
            person
                .voiceprint
                .iter()
                .filter(|sample| sample.method == data.method)
        })
        .collect();
    let dimension = enrollments
        .first()
        .map_or(0, |sample| sample.embedding.len());
    if dimension == 0
        || dimension > MAX_VECTOR_DIMENSION
        || enrollments.iter().any(|sample| {
            sample.source_session_id.trim().is_empty()
                || sample.id.len() > MAX_METADATA
                || sample.source_session_id.len() > MAX_METADATA
                || !valid_vector(&sample.embedding, dimension)
        })
    {
        return Err(invalid_data(
            "Enrollment vectors need a matching method, dimensions, and source session.",
        ));
    }

    let enrollment_session_ids = distinct_preserving(
        enrollments
            .iter()
            .map(|sample| sample.source_session_id.as_str()),
    );
    let enrollment_sessions: HashSet<_> =
        enrollment_session_ids.iter().map(String::as_str).collect();
    let mut trial_ids = HashSet::with_capacity(data.trials.len());
    for trial in &data.trials {
        let duration = trial.end_ms.checked_sub(trial.start_ms);
        if trial.id.trim().is_empty()
            || trial.session_id.trim().is_empty()
            || trial.audio_source.trim().is_empty()
            || trial.id.len() > MAX_METADATA
            || trial.session_id.len() > MAX_METADATA
            || trial.audio_source.len() > MAX_METADATA
            || enrollment_sessions.contains(trial.session_id.as_str())
            || !valid_vector(&trial.embedding, dimension)
            || trial.start_ms < 0
            || duration.is_none_or(|value| value < MINIMUM_SPEECH_MS as i64)
            || trial
                .expected_person_id
                .as_ref()
                .is_some_and(|id| !candidate_ids.contains(id.as_str()))
            || (trial.contains_overlap && trial.expected_person_id.is_some())
            || !trial_ids.insert(trial.id.as_str())
        {
            return Err(invalid_data(
                "Holdout labels, vectors, durations, IDs or enrollment/test separation are invalid.",
            ));
        }
    }

    let mut grouped: BTreeMap<(&str, &str), Vec<&Trial>> = BTreeMap::new();
    for trial in &data.trials {
        grouped
            .entry((&trial.session_id, &trial.audio_source))
            .or_default()
            .push(trial);
    }
    for trials in grouped.values_mut() {
        trials.sort_by_key(|trial| trial.start_ms);
        let mut end = -1i64;
        for trial in trials.iter() {
            if trial.start_ms < end {
                return Err(invalid_data(
                    "Evaluation trials must use non-overlapping audio ranges.",
                ));
            }
            end = trial.end_ms;
        }
    }

    let mut counts = Counts {
        total_trials: data.trials.len() as i64,
        ..Counts::default()
    };
    let mut correct_by_person = BTreeMap::new();
    let mut sessions_by_person: BTreeMap<&str, HashSet<&str>> = BTreeMap::new();
    for person in &candidates {
        correct_by_person.insert(person.id.clone(), 0);
        sessions_by_person.insert(person.id.as_str(), HashSet::new());
    }
    for trial in &data.trials {
        let suggestion = if trial.overlap_detected {
            None
        } else {
            data.enrollment.suggest_with_method(
                &trial.embedding,
                &data.method,
                data.threshold,
                data.runner_up_margin,
            )
        };
        let predicted = suggestion.as_ref().map(|value| value.person_id.as_str());
        if trial.contains_overlap {
            counts.overlap_trials += 1;
            if !trial.overlap_detected {
                counts.unflagged_overlap_trials += 1;
            }
            if predicted.is_some() {
                counts.overlap_accepted += 1;
                counts.false_positives += 1;
            }
        } else if let Some(expected) = trial.expected_person_id.as_deref() {
            counts.known_trials += 1;
            sessions_by_person
                .get_mut(expected)
                .expect("validated known label")
                .insert(&trial.session_id);
            if predicted == Some(expected) {
                counts.true_positives += 1;
                *correct_by_person
                    .get_mut(expected)
                    .expect("validated candidate") += 1;
            } else if predicted.is_some() {
                counts.false_positives += 1;
            }
        } else {
            counts.unknown_trials += 1;
            if predicted.is_some() {
                counts.unknown_accepted += 1;
                counts.false_positives += 1;
            }
        }
    }

    let test_sessions_by_person = sessions_by_person
        .into_iter()
        .map(|(person, sessions)| (person.to_owned(), sessions.len() as i64))
        .collect();
    Ok(Report {
        schema_version: SCHEMA_VERSION,
        corpus_name: data.corpus_name,
        dataset_sha256,
        labels_confirmed_by_user: data.labels_confirmed_by_user,
        method: data.method.clone(),
        embedding_model_sha256: data.embedding_model_sha256,
        enrollment_fingerprint: enrollment_fingerprint(&data.enrollment, &data.method),
        threshold: data.threshold,
        runner_up_margin: data.runner_up_margin,
        counts,
        enrollment_session_ids,
        test_session_ids: distinct_preserving(
            data.trials.iter().map(|trial| trial.session_id.as_str()),
        ),
        correct_by_person,
        test_sessions_by_person,
        evaluated_utc: now_utc()?,
    })
}

/// One-sided 95% Wilson score bound, with z = 1.6448536269514722.
pub fn wilson(successes: i64, trials: i64, upper: bool) -> f64 {
    if trials <= 0 || successes < 0 || successes > trials {
        return if upper { 1.0 } else { 0.0 };
    }
    const Z: f64 = 1.644_853_626_951_472_2;
    let p = successes as f64 / trials as f64;
    let z2 = Z * Z;
    let center = p + z2 / (2.0 * trials as f64);
    let n = trials as f64;
    let width = Z * (p * (1.0 - p) / n + z2 / (4.0 * n * n)).sqrt();
    ((center + if upper { width } else { -width }) / (1.0 + z2 / trials as f64)).clamp(0.0, 1.0)
}

fn ordinal_cmp(left: &str, right: &str) -> std::cmp::Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

fn append_utf8(hash: &mut Sha256, value: &str) {
    hash.update(value.as_bytes());
    hash.update([0]);
}

fn valid_vector(vector: &[f32], dimension: usize) -> bool {
    !vector.is_empty()
        && vector.len() == dimension
        && vector.len() <= MAX_VECTOR_DIMENSION
        && vector.iter().all(|value| value.is_finite())
        && vector.iter().any(|value| *value != 0.0)
}

fn valid_threshold(value: f64) -> bool {
    value.is_finite() && (0.0..=1.0).contains(&value)
}

fn valid_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn ratio(numerator: i64, denominator: i64) -> f64 {
    if denominator > 0 {
        numerator as f64 / denominator as f64
    } else {
        0.0
    }
}

fn distinct_count(values: &[String]) -> usize {
    values.iter().collect::<HashSet<_>>().len()
}

fn distinct_preserving<'a>(values: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .into_iter()
        .filter(|value| seen.insert(*value))
        .map(str::to_owned)
        .collect()
}

fn default_audio_source() -> String {
    "Remote".to_owned()
}

fn schema_version() -> u32 {
    SCHEMA_VERSION
}

fn default_threshold() -> f64 {
    0.85
}

fn default_margin() -> f64 {
    0.10
}

fn now_utc() -> io::Result<String> {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(io::Error::other)
}

fn read_bounded(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    if size > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Qualification file exceeds the size limit.",
        ));
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Qualification file exceeds the size limit.",
        ));
    }
    Ok(bytes)
}

fn hex_digest(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    encode_hex(&digest)
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        write!(&mut result, "{byte:02x}").expect("writing into String is infallible");
    }
    result
}

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::{VoiceEnrollment, VoicePerson, VoiceProfileStore};
    use serde_json::Value;

    const METHOD: &str = "campplus-zh-en";
    const MODEL_HASH: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn enrollment(id: &str, method: &str, session: &str, embedding: Vec<f32>) -> VoiceEnrollment {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "embedding": embedding,
            "method": method,
            "sourceSessionId": session,
            "sourceClusterKey": "Remote:sample",
            "enrolledAtUtc": "2026-01-01T00:00:00Z"
        }))
        .unwrap()
    }

    fn person(id: &str, name: &str, voiceprint: Vec<VoiceEnrollment>) -> VoicePerson {
        let mut person = VoicePerson::default();
        person.id = id.to_owned();
        person.name = name.to_owned();
        person.voiceprint = voiceprint;
        person
    }

    fn registry(people: Vec<VoicePerson>) -> VoiceRegistry {
        let mut registry = VoiceRegistry::default();
        registry.people = people;
        registry
    }

    fn fixture() -> EvaluationSet {
        let people: Vec<_> = (0..3)
            .map(|person_index| {
                let embedding = (0..4)
                    .map(|dimension| if dimension == person_index { 1.0 } else { 0.0 })
                    .collect();
                person(
                    &format!("p{person_index}"),
                    &format!("Person {person_index}"),
                    vec![enrollment(
                        &format!("enrollment{person_index}"),
                        METHOD,
                        &format!("enroll{person_index}"),
                        embedding,
                    )],
                )
            })
            .collect();
        let mut trials = Vec::new();
        for index in 0..630 {
            let known = index < 300;
            let overlap = index >= 600;
            let embedding = if known {
                people[index / 100].voiceprint[0].embedding.clone()
            } else if overlap {
                vec![1.0, 1.0, 0.0, 0.0]
            } else {
                vec![0.0, 0.0, 0.0, 1.0]
            };
            trials.push(Trial {
                id: format!("trial{index}"),
                session_id: format!("holdout{}", index % 2),
                expected_person_id: known.then(|| format!("p{}", index / 100)),
                embedding,
                start_ms: index as i64 * 3_000,
                end_ms: index as i64 * 3_000 + 2_500,
                contains_overlap: overlap,
                overlap_detected: index >= 610,
                audio_source: "Remote".to_owned(),
            });
        }
        EvaluationSet {
            schema_version: SCHEMA_VERSION,
            corpus_name: "Synthetic regression vectors".to_owned(),
            labels_confirmed_by_user: true,
            method: METHOD.to_owned(),
            embedding_model_sha256: MODEL_HASH.to_owned(),
            threshold: 0.85,
            runner_up_margin: 0.10,
            enrollment: registry(people),
            trials,
        }
    }

    fn evaluate_fixture(data: EvaluationSet) -> Report {
        super::evaluate(
            data,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
        )
        .unwrap()
    }

    #[test]
    fn qualified_fixture_matches_strict_wilson_support_and_metric_gates() {
        let report = evaluate_fixture(fixture());
        assert_eq!(report.counts.total_trials, 630);
        assert_eq!(report.counts.true_positives, 300);
        assert_eq!(report.counts.unknown_trials, 300);
        assert_eq!(report.counts.overlap_trials, 30);
        assert_eq!(report.counts.unflagged_overlap_trials, 10);
        assert_eq!(report.precision(), 1.0);
        assert_eq!(report.recall(), 1.0);
        assert!(report.precision_lower_bound() >= 0.99);
        assert!(report.recall_lower_bound() >= 0.80);
        assert!(report.unknown_false_accept_upper_bound() <= 0.01);
        assert_eq!(report.rejection(), None);

        let small = evaluate_fixture(EvaluationSet {
            trials: fixture().trials.into_iter().take(100).collect(),
            ..fixture()
        });
        assert_eq!(small.precision(), 1.0);
        assert!(small.precision_lower_bound() < 0.99);
        assert_eq!(small.rejection(), Some(Rejection::InsufficientHoldout));
    }

    #[test]
    fn raw_metric_edges_do_not_bypass_wilson_confidence_bounds() {
        assert!(wilson(300, 301, false) < 0.99);
        assert!(wilson(240, 300, false) < 0.80);
        assert!(wilson(1, 300, true) > 0.01);

        let mut precision_edge = fixture();
        precision_edge.trials[0].embedding = vec![0.0, 1.0, 0.0, 0.0];
        precision_edge.trials.push(Trial {
            id: "support-trial".to_owned(),
            session_id: "holdout0".to_owned(),
            expected_person_id: Some("p0".to_owned()),
            embedding: vec![1.0, 0.0, 0.0, 0.0],
            start_ms: 2_000_000,
            end_ms: 2_002_500,
            contains_overlap: false,
            overlap_detected: false,
            audio_source: "Remote".to_owned(),
        });
        let report = evaluate_fixture(precision_edge);
        assert_eq!(report.precision(), 300.0 / 301.0);
        assert!(report.precision_lower_bound() < 0.99);
        assert_eq!(report.rejection(), Some(Rejection::MetricsBelowPolicy));

        let mut recall_edge = fixture();
        for index in 0usize..75 {
            recall_edge.trials.push(Trial {
                id: format!("recall-support-{index}"),
                session_id: "holdout0".to_owned(),
                expected_person_id: Some("p0".to_owned()),
                embedding: vec![0.0, 0.0, 0.0, 1.0],
                start_ms: 2_000_000 + index as i64 * 3_000,
                end_ms: 2_002_500 + index as i64 * 3_000,
                contains_overlap: false,
                overlap_detected: false,
                audio_source: "Remote".to_owned(),
            });
        }
        let report = evaluate_fixture(recall_edge);
        assert_eq!(report.recall(), 0.8);
        assert!(report.recall_lower_bound() < 0.80);
        assert_eq!(report.rejection(), Some(Rejection::MetricsBelowPolicy));

        let mut unknown_edge = fixture();
        for index in 0usize..700 {
            unknown_edge.trials.push(Trial {
                id: format!("known-support-{index}"),
                session_id: format!("holdout{}", index % 2),
                expected_person_id: Some(format!("p{}", index % 3)),
                embedding: unknown_edge.enrollment.people[index % 3].voiceprint[0]
                    .embedding
                    .clone(),
                start_ms: 2_000_000 + index as i64 * 3_000,
                end_ms: 2_002_500 + index as i64 * 3_000,
                contains_overlap: false,
                overlap_detected: false,
                audio_source: "Remote".to_owned(),
            });
        }
        unknown_edge.trials[300].embedding = vec![1.0, 0.0, 0.0, 0.0];
        let report = evaluate_fixture(unknown_edge);
        assert_eq!(report.counts.true_positives, 1_000);
        assert_eq!(report.counts.unknown_accepted, 1);
        assert!(report.precision_lower_bound() >= 0.99);
        assert!(report.unknown_false_accept_upper_bound() > 0.01);
        assert_eq!(report.rejection(), Some(Rejection::MetricsBelowPolicy));
    }

    #[test]
    fn unknown_and_unflagged_overlap_accepts_fail_the_actual_matcher_policy() {
        let mut unknowns = fixture();
        for trial in &mut unknowns.trials {
            if trial.expected_person_id.is_none() && !trial.contains_overlap {
                trial.embedding = vec![1.0, 0.0, 0.0, 0.0];
            }
        }
        let report = evaluate_fixture(unknowns);
        assert_eq!(report.counts.unknown_accepted, 300);
        assert_eq!(report.rejection(), Some(Rejection::MetricsBelowPolicy));

        let mut overlaps = fixture();
        for trial in &mut overlaps.trials {
            if trial.contains_overlap && !trial.overlap_detected {
                trial.embedding = vec![1.0, 0.0, 0.0, 0.0];
            }
        }
        let report = evaluate_fixture(overlaps);
        assert_eq!(report.counts.overlap_accepted, 10);
        assert_eq!(report.rejection(), Some(Rejection::MetricsBelowPolicy));
    }

    #[test]
    fn labels_separation_ranges_and_vector_shape_are_enforced() {
        assert!(
            evaluate_file_from_data(EvaluationSet {
                labels_confirmed_by_user: false,
                ..fixture()
            })
            .is_err()
        );
        let mut same_session = fixture();
        same_session.trials[0].session_id = "enroll0".to_owned();
        assert!(evaluate_file_from_data(same_session).is_err());
        let mut overlap_ranges = fixture();
        overlap_ranges.trials[2].start_ms = 0;
        overlap_ranges.trials[2].end_ms = 2_500;
        assert!(evaluate_file_from_data(overlap_ranges).is_err());
        let mut dimension_mismatch = fixture();
        dimension_mismatch.trials[0].embedding.pop();
        assert!(evaluate_file_from_data(dimension_mismatch).is_err());
        let mut falsely_labelled_overlap = fixture();
        falsely_labelled_overlap.trials[600].expected_person_id = Some("p0".to_owned());
        assert!(evaluate_file_from_data(falsely_labelled_overlap).is_err());
    }

    fn evaluate_file_from_data(data: EvaluationSet) -> io::Result<Report> {
        super::evaluate(data, "a".repeat(64))
    }

    #[test]
    fn policy_binds_model_method_and_fingerprint_and_abstains_conservatively() {
        let data = fixture();
        let report = evaluate_fixture(data.clone());
        let policy =
            Policy::new(report.clone(), data.enrollment.clone(), MODEL_HASH, METHOD).unwrap();
        assert_eq!(policy.report(), &report);
        assert_eq!(
            policy
                .suggest(&[1.0, 0.0, 0.0, 0.0], false, 2_000)
                .unwrap()
                .person_id,
            "p0"
        );
        assert!(policy.suggest(&[1.0, 0.0, 0.0, 0.0], true, 3_000).is_none());
        assert!(
            policy
                .suggest(&[1.0, 0.0, 0.0, 0.0], false, 1_999)
                .is_none()
        );
        assert!(
            policy
                .suggest(&[0.0, 0.0, 0.0, 1.0], false, 3_000)
                .is_none()
        );
        assert!(
            Policy::new(
                report.clone(),
                data.enrollment.clone(),
                &"c".repeat(64),
                METHOD
            )
            .is_none()
        );
        assert!(
            Policy::new(
                report.clone(),
                data.enrollment.clone(),
                MODEL_HASH,
                "other-method"
            )
            .is_none()
        );
        assert!(
            Policy::new(
                report.clone(),
                data.enrollment.clone(),
                MODEL_HASH,
                METHOD.to_uppercase().as_str()
            )
            .is_none()
        );
        let mut changed = data.enrollment.clone();
        changed.people[0].voiceprint[0].embedding[0] = 0.5;
        assert!(Policy::new(report, changed, MODEL_HASH, METHOD).is_none());
    }

    #[test]
    fn enrollment_fingerprint_matches_dotnet_utf16_ordinal_and_little_endian_fixture() {
        let registry = registry(vec![
            person(
                "\u{e000}",
                "Bmp",
                vec![enrollment("e", "m", "se", vec![1.0])],
            ),
            person(
                "\u{10000}",
                "supp",
                vec![enrollment("s", "m", "ss", vec![-0.0])],
            ),
        ]);
        assert_eq!(
            enrollment_fingerprint(&registry, "m"),
            "98b9beec73938080dadbe8c4a3bc354b50c5d0ba2ae2b8fcbb825028cb430d33"
        );
    }

    #[test]
    fn file_digest_report_round_trip_and_json_schema_are_stable() {
        let temp = tempfile::tempdir().unwrap();
        let dataset_path = temp.path().join("evaluation.json");
        let bytes = serde_json::to_vec(&fixture()).unwrap();
        fs::write(&dataset_path, &bytes).unwrap();
        let report = evaluate_file(&dataset_path).unwrap();
        assert_eq!(report.dataset_sha256, hex_digest(&bytes));

        let report_path = temp.path().join("out/voice-match-qualification.json");
        save_report(&report, &report_path).unwrap();
        assert_eq!(load_report(&report_path).unwrap(), Some(report.clone()));
        assert_eq!(
            load_report(&temp.path().join("missing.json")).unwrap(),
            None
        );
        let json: Value = serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
        assert!(json.get("datasetSha256").is_some());
        assert!(json.get("enrollmentFingerprint").is_some());
        assert!(json.get("evaluatedUtc").is_some());
        assert!(json.get("precision").is_none());
        assert!(json.get("qualified").is_none());
        assert!(json.get("rejectionReason").is_none());
    }

    #[test]
    fn report_rejection_catches_invalid_hashes_and_inconsistent_count_overflow() {
        let valid = evaluate_fixture(fixture());
        assert_eq!(
            Report {
                dataset_sha256: "z".repeat(64),
                ..valid.clone()
            }
            .rejection(),
            Some(Rejection::InvalidOrIncomplete)
        );
        assert_eq!(
            Report {
                counts: Counts {
                    true_positives: i64::MAX,
                    false_positives: 1,
                    ..valid.counts.clone()
                },
                ..valid
            }
            .rejection(),
            Some(Rejection::InconsistentCounts)
        );
    }

    #[test]
    fn with_registry_reads_under_mutation_lock() {
        let temp = tempfile::tempdir().unwrap();
        let store = VoiceProfileStore::new(temp.path().join("people.json"));
        assert_eq!(
            store
                .with_registry(|registry| Ok(registry.people.len()))
                .unwrap(),
            0
        );
    }
}
