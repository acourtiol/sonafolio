//! Meeting tiles identify a connection. Different acoustic voices behind that connection
//! keep their separate clusters, including after a person names one of them.
use super::{SpeakerHint, interval_total, is_valid, room_tile, tile_key, union_intervals};
use crate::TranscriptRow;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TileKind {
    Individual,
    Room,
    SeveralVoices,
    MarkedShared,
}

#[derive(Clone, Copy, Debug)]
pub struct TileCue<'a> {
    pub name: &'a str,
    pub kind: TileKind,
}

pub enum LineCue<'a> {
    SavedVoice(&'a str),
    MeetingTile(TileCue<'a>),
}

#[derive(Clone)]
enum LineEvidence {
    Saved(String),
    Tile(String),
}

#[derive(Default, Clone)]
pub struct MeetingCues {
    names_to_review: usize,
    lines: BTreeMap<(u64, u64), LineEvidence>,
    voices: BTreeMap<String, VoiceCues>,
    several_voices: BTreeSet<String>,
    marked_shared: BTreeSet<String>,
}

#[derive(Default, Clone)]
struct VoiceCues {
    remembered: Option<String>,
    tile: Option<String>,
}

struct Observation<'a> {
    name: &'a str,
    key: String,
    start: u64,
    end: u64,
    latest_end: u64,
}

struct Index<'a>(Vec<Observation<'a>>);

#[derive(Default)]
struct Coverage<'a> {
    display_name: &'a str,
    ms: u128,
    through: u64,
}

impl<'a> Index<'a> {
    fn new(hints: impl Iterator<Item = &'a SpeakerHint>) -> Self {
        let mut spans: Vec<_> = hints
            .filter(|hint| is_valid(hint))
            .map(|hint| Observation {
                name: hint.name.trim(),
                key: tile_key(&hint.name),
                start: hint.start_ms,
                end: hint.end_ms,
                latest_end: 0,
            })
            .collect();
        spans.sort_by_key(|s| s.start);
        let mut latest = 0;
        for span in &mut spans {
            latest = latest.max(span.end);
            span.latest_end = latest;
        }
        Self(spans)
    }

    // Ranges are sorted and disjoint. Only visit observations that can meet each range.
    fn coverage(&self, ranges: &[(u64, u64)]) -> BTreeMap<&str, Coverage<'_>> {
        let mut names = BTreeMap::new();
        for &(from, until) in ranges {
            let first = self.0.partition_point(|s| s.latest_end <= from);
            for span in self.0[first..].iter().take_while(|s| s.start < until) {
                let start = span.start.max(from);
                let end = span.end.min(until);
                if start >= end {
                    continue;
                }
                let covered = names.entry(span.key.as_str()).or_insert(Coverage {
                    display_name: span.name,
                    ..Coverage::default()
                });
                covered.ms += u128::from(end.saturating_sub(start.max(covered.through)));
                covered.through = covered.through.max(end);
            }
        }
        names
    }
}

fn one_name(names: &BTreeMap<&str, Coverage<'_>>, duration: u128) -> Option<String> {
    if names.len() != 1 || duration == 0 {
        return None;
    }
    let coverage = names.values().next()?;
    (coverage.ms * 2 >= duration).then(|| coverage.display_name.to_owned())
}

impl MeetingCues {
    pub(crate) fn build(
        rows: &[TranscriptRow],
        detected: &BTreeMap<String, Vec<[u64; 2]>>,
        hints: &[SpeakerHint],
        marked_shared: BTreeSet<String>,
    ) -> Self {
        let mut cues = Self {
            marked_shared,
            ..Self::default()
        };
        if hints.is_empty() {
            return cues;
        }
        let mut ranges: BTreeMap<&str, Vec<(u64, u64)>> = BTreeMap::new();
        for row in rows.iter().filter(|r| {
            r.source == "Remote" && !r.marker && !r.timing_unavailable && r.end_ms > r.start_ms
        }) {
            if let Some(key) = row
                .cluster_key
                .as_deref()
                .or(row.machine_cluster_key.as_deref())
            {
                ranges
                    .entry(key)
                    .or_default()
                    .push((row.start_ms, row.end_ms));
            }
        }
        // Diarization boundaries are more precise than transcript line boundaries.
        for (key, times) in detected.iter().filter(|(k, _)| k.starts_with("Remote:")) {
            let valid: Vec<_> = times
                .iter()
                .filter(|[start, end]| end > start)
                .map(|[start, end]| (*start, *end))
                .collect();
            if !valid.is_empty() {
                ranges.insert(key.as_str(), valid);
            }
        }
        let tiles = Index::new(hints.iter().filter(|h| !h.remembered()));
        let remembered = Index::new(hints.iter().filter(|h| h.remembered()));
        let mut seen = BTreeSet::new();
        for (voice, spans) in ranges {
            let spans = union_intervals(spans.into_iter());
            let total = interval_total(spans.iter().copied());
            let screen = tiles.coverage(&spans);
            for (name, coverage) in &screen {
                // A tiny overlap at a turn boundary alone does not establish a shared tile.
                if (coverage.ms >= 1000 || coverage.ms * 2 >= total) && !seen.insert(*name) {
                    cues.several_voices.insert((*name).to_owned());
                }
            }
            cues.voices.insert(
                voice.to_owned(),
                VoiceCues {
                    tile: one_name(&screen, total),
                    remembered: one_name(&remembered.coverage(&spans), total),
                },
            );
        }
        for row in rows.iter().filter(|row| {
            row.source == "Remote"
                && !row.marker
                && !row.timing_unavailable
                && row.speaker_participant_id.is_none()
                && row.end_ms > row.start_ms
        }) {
            let time = (row.start_ms, row.end_ms);
            let duration = u128::from(time.1 - time.0);
            let observation = one_name(&remembered.coverage(&[time]), duration)
                .map(LineEvidence::Saved)
                .or_else(|| one_name(&tiles.coverage(&[time]), duration).map(LineEvidence::Tile));
            if let Some(observation) = observation {
                cues.lines.insert(time, observation);
            }
        }
        let mut pending = BTreeSet::new();
        for row in rows.iter().filter(|r| {
            r.source == "Remote"
                && !r.marker
                && r.speaker_participant_id.is_none()
                && r.anonymous_speaker().is_some()
        }) {
            if let Some(key) = row.cluster_key.as_deref()
                && (cues.remembered(key).is_some()
                    || cues
                        .tile(key)
                        .is_some_and(|t| t.kind == TileKind::Individual))
            {
                pending.insert(key);
            }
        }
        cues.names_to_review = pending.len();
        cues
    }

    pub fn names_to_review(&self) -> usize {
        self.names_to_review
    }

    pub fn line(&self, start: u64, end: u64) -> Option<LineCue<'_>> {
        Some(match self.lines.get(&(start, end))? {
            LineEvidence::Saved(name) => LineCue::SavedVoice(name),
            LineEvidence::Tile(name) => LineCue::MeetingTile(TileCue {
                name,
                kind: self.kind(name),
            }),
        })
    }

    pub fn remembered(&self, voice: &str) -> Option<&str> {
        self.voices.get(voice)?.remembered.as_deref()
    }

    pub fn tile(&self, voice: &str) -> Option<TileCue<'_>> {
        let name = self.voices.get(voice)?.tile.as_deref()?;
        Some(TileCue {
            name,
            kind: self.kind(name),
        })
    }

    pub fn kind(&self, name: &str) -> TileKind {
        let key = tile_key(name);
        if self.marked_shared.contains(&key) {
            TileKind::MarkedShared
        } else if room_tile(name) {
            TileKind::Room
        } else if self.several_voices.contains(&key) {
            TileKind::SeveralVoices
        } else {
            TileKind::Individual
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speaker_hints::{load_evidence, save, set_shared_tile};

    const A: &str = "Remote:0";
    const B: &str = "Remote:1";

    fn hint(name: &str, source: &str, start_ms: u64, end_ms: u64) -> SpeakerHint {
        SpeakerHint {
            name: name.into(),
            source: source.into(),
            start_ms,
            end_ms,
            process_id: 0,
            window_handle: 0,
        }
    }

    fn line(key: &str, name: &str, start: u64, end: u64) -> TranscriptRow {
        TranscriptRow {
            timing_unavailable: false,
            seq: start,
            part_index: 0,
            insertion_id: None,
            speaker_participant_id: None,
            cluster_key: Some(key.into()),
            machine_cluster_key: Some(key.into()),
            pinned: false,
            original_text: None,
            start_ms: start,
            end_ms: end,
            source: "Remote".into(),
            label: name.into(),
            text: "Synthetic voice".into(),
            marker: false,
            split: false,
        }
    }

    #[test]
    fn one_person_several_turns_and_separate_saved_voice_evidence() {
        let turns = [
            line(A, "Remote Speaker 1", 0, 1000),
            line(A, "Remote Speaker 1", 5000, 6000),
        ];
        let hints = [
            hint("Clara", "Browser · Google Meet", 0, 1000),
            hint("clara", "Browser · Google Meet", 5000, 6000),
            hint("Amal", "Remembered voice suggestion", 0, 1000),
        ];
        let cues = MeetingCues::build(&turns, &BTreeMap::new(), &hints, BTreeSet::new());
        assert_eq!(cues.names_to_review(), 1);
        assert_eq!(cues.remembered(A), Some("Amal"));
        assert_eq!(cues.tile(A).unwrap().kind, TileKind::Individual);
        assert!(matches!(
            cues.line(0, 1000),
            Some(LineCue::SavedVoice("Amal"))
        ));
        assert!(matches!(
            cues.line(5000, 6000),
            Some(LineCue::MeetingTile(TileCue {
                kind: TileKind::Individual,
                ..
            }))
        ));
    }

    #[test]
    fn shared_personal_login_spans_distinct_voices_even_after_one_was_named() {
        let mut named = line(A, "Iris", 0, 4000);
        named.speaker_participant_id = Some("participant-iris".into());
        let turns = [named, line(B, "Remote Speaker 2", 5000, 8000)];
        let hints = [
            hint("Clara   Jones", "Teams visible label", 0, 4000),
            hint("clara jones", "Teams visible label", 5000, 8000),
        ];
        let cues = MeetingCues::build(&turns, &BTreeMap::new(), &hints, BTreeSet::new());
        assert_eq!(cues.names_to_review(), 0);
        for key in [A, B] {
            assert_eq!(cues.tile(key).unwrap().kind, TileKind::SeveralVoices);
        }
        assert!(cues.line(0, 4000).is_none());
        assert!(matches!(
            cues.line(5000, 8000),
            Some(LineCue::MeetingTile(TileCue {
                kind: TileKind::SeveralVoices,
                ..
            }))
        ));
    }

    #[test]
    fn diarization_boundaries_take_precedence_over_coarse_text_times_and_ignore_tiny_bleed() {
        let detected =
            BTreeMap::from([(A.into(), vec![[0, 1200]]), (B.into(), vec![[1200, 4800]])]);
        let turns = [
            line(A, "Remote Speaker 1", 0, 3500),
            line(B, "Remote Speaker 2", 500, 4800),
        ];
        let hints = [
            hint("Clara", "Teams visible label", 0, 1260),
            hint("Amal", "Teams visible label", 1300, 4800),
        ];
        let cues = MeetingCues::build(&turns, &detected, &hints, BTreeSet::new());
        assert_eq!(cues.tile(A).unwrap().kind, TileKind::Individual);
        // Conflicting labels suppress the second suggestion even though one dominates.
        assert!(cues.tile(B).is_none());
        assert_eq!(cues.kind("Clara"), TileKind::Individual);
    }

    #[test]
    fn room_names_and_partial_overlapping_or_local_only_observations_cannot_assign_a_person() {
        let mut mic = line("Local:0", "Local Speaker 1", 6000, 8000);
        mic.source = "Local".into();
        let turns = [
            line(A, "Remote Speaker 1", 0, 2000),
            line(B, "Remote Speaker 2", 3000, 5000),
            mic,
        ];
        let hints = [
            hint("Salle Horizon", "Teams visible label", 0, 1800),
            hint("Alice", "Browser · Google Meet", 3000, 3100),
            hint("Alice", "Browser · Google Meet", 3000, 3100),
            hint("Amal", "Browser · Google Meet", 6000, 8000),
        ];
        let cues = MeetingCues::build(&turns, &BTreeMap::new(), &hints, BTreeSet::new());
        assert_eq!(cues.tile(A).unwrap().kind, TileKind::Room);
        assert!(cues.tile(B).is_none());
        assert!(cues.tile("Local:0").is_none());
        assert!(cues.line(6000, 8000).is_none());
        assert_eq!(cues.kind("Orion RoomVision"), TileKind::Room);
        assert_eq!(cues.kind("Rose Bloom"), TileKind::Individual);
    }

    #[test]
    fn explicit_shared_override_survives_recorder_save_and_can_be_undone() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let path = root.join("speaker-hints.json");
        std::fs::write(
            &path,
            r#"{"schemaVersion":1,"hints":[],"other":{"keep":true}}"#,
        )
        .unwrap();
        let hints = [
            hint("Clara", "Browser · Google Meet", 0, 3000),
            hint("Amal", "Remembered voice suggestion", 0, 3000),
        ];
        save(root, &hints).unwrap();
        assert!(set_shared_tile(root, "Amal", true).is_err());
        set_shared_tile(root, " CLARA ", true).unwrap();
        save(root, &hints).unwrap();
        let (stored, shared) = load_evidence(root).unwrap();
        let cues = MeetingCues::build(
            &[line(A, "Remote Speaker 1", 0, 3000)],
            &BTreeMap::new(),
            &stored,
            shared,
        );
        assert_eq!(cues.tile(A).unwrap().kind, TileKind::MarkedShared);
        assert_eq!(cues.remembered(A), Some("Amal"));
        set_shared_tile(root, "Clara", false).unwrap();
        let (stored, shared) = load_evidence(root).unwrap();
        assert_eq!(stored.len(), 2);
        assert!(shared.is_empty());
        let document: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(document["other"]["keep"], true);
    }
}
