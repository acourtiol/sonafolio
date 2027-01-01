//! Build lines from one audio track before assigning transcript sequence numbers.

use crate::SpeakerSpan;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io, ops::Range};
use unicode_linebreak::linebreaks;
use unicode_normalization::char::is_combining_mark;

const PAUSE_MS: u64 = 500;
const LINE_LIMIT_MS: u64 = 12_000;

/// A timed unit emitted by the speech engine. Chinese and Japanese engines can emit
/// character-sized units. Times are elapsed milliseconds in the recording.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimedWord {
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

/// A draft line. The publisher assigns sequence numbers after merging the tracks
/// and stores the raw timing units in the optional JSONL `words` field.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TimedLine {
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub words: Vec<TimedWord>,
    pub speaker_cluster: Option<u32>,
}

/// Validate and group the words from a single track. The original transcript
/// supplies display text and spacing. It can include punctuation omitted by the
/// timing engine. Pass an empty speaker track when diarization is unavailable.
///
/// Choose legal Unicode line-break boundaries so speaker timing and the length
/// limit cannot tear apart a contraction or an indivisible written word. Such
/// units can exceed the nominal line length. This function never edits a notebook.
pub fn build_timed_lines(
    text: &str,
    words: &[TimedWord],
    duration_ms: u64,
    speakers: &[SpeakerSpan],
) -> io::Result<Vec<TimedLine>> {
    let mut previous_end = 0;
    for word in words {
        if word.text.trim().is_empty()
            || word.start_ms < previous_end
            || word.start_ms >= word.end_ms
            || word.end_ms > duration_ms
        {
            return Err(invalid("Invalid transcript word or timestamp"));
        }
        previous_end = word.end_ms;
    }
    let ranges = align_words(text, words)?;
    if words.is_empty() {
        return Ok(Vec::new());
    }

    let breaks: Vec<_> = linebreaks(text).map(|(index, _)| index).collect();
    let mut cuts = Vec::with_capacity(words.len() + 1);
    cuts.push(Some(0));
    for pair in ranges.windows(2) {
        cuts.push(line_cut(text, &breaks, pair[0].end, pair[1].start));
    }
    cuts.push(Some(text.len()));

    let speaker_runs = exclusive_speaker_runs(speakers, duration_ms);
    let mut speaker_index = 0;
    let labels: Vec<_> = words
        .iter()
        .map(|word| {
            while speaker_runs
                .get(speaker_index)
                .is_some_and(|run| run.end_ms <= word.start_ms)
            {
                speaker_index += 1;
            }
            let mut coverage = BTreeMap::<u32, u64>::new();
            for run in speaker_runs[speaker_index..]
                .iter()
                .take_while(|run| run.start_ms < word.end_ms)
            {
                let overlap = run.end_ms.min(word.end_ms) - run.start_ms.max(word.start_ms);
                *coverage.entry(run.cluster).or_default() += overlap;
            }
            // Only a clear, exclusive match can introduce a speaker boundary.
            coverage.into_iter().find_map(|(cluster, overlap)| {
                (u128::from(overlap) * 5 >= u128::from(word.end_ms - word.start_ms) * 4)
                    .then_some(cluster)
            })
        })
        .collect();

    let mut lines = Vec::new();
    let mut start = 0;
    let mut byte_start = 0;
    let mut last_cut = start;
    let mut cluster = None;
    for index in 1..=words.len() {
        if cluster.is_none() {
            cluster = labels[index - 1];
        }
        let Some(cut) = cuts[index] else {
            // Keep a contraction or compound intact even if its timings disagree
            // about the speaker. Leave the preceding words on their own line.
            if last_cut > start
                && cluster
                    .zip(labels[index])
                    .is_some_and(|(previous, next)| previous != next)
            {
                let previous_cut = cuts[last_cut].expect("last_cut is a line break");
                emit_line(
                    &mut lines,
                    &words[start..last_cut],
                    &labels[start..last_cut],
                    &text[byte_start..previous_cut],
                );
                start = last_cut;
                byte_start = previous_cut;
                cluster = labels[start..index].iter().copied().flatten().next();
            }
            continue;
        };
        let pause = words
            .get(index)
            .is_some_and(|next| next.start_ms - words[index - 1].end_ms >= PAUSE_MS);
        if words[index - 1].end_ms - words[start].start_ms > LINE_LIMIT_MS && last_cut > start {
            let previous_cut = cuts[last_cut].expect("last_cut is a line break");
            emit_line(
                &mut lines,
                &words[start..last_cut],
                &labels[start..last_cut],
                &text[byte_start..previous_cut],
            );
            start = last_cut;
            byte_start = previous_cut;
            cluster = labels[start..index].iter().copied().flatten().next();
        }
        let speaker_changed = cluster
            .zip(labels.get(index).copied().flatten())
            .is_some_and(|(previous, next)| previous != next);
        let line = text[byte_start..cut].trim();
        let too_long = words[index - 1].end_ms - words[start].start_ms >= LINE_LIMIT_MS;
        if index == words.len() || pause || speaker_changed || ends_sentence(line) || too_long {
            emit_line(
                &mut lines,
                &words[start..index],
                &labels[start..index],
                &text[byte_start..cut],
            );
            start = index;
            byte_start = cut;
            cluster = None;
        }
        last_cut = index;
    }
    Ok(lines)
}

fn emit_line(lines: &mut Vec<TimedLine>, words: &[TimedWord], labels: &[Option<u32>], text: &str) {
    let start_ms = words[0].start_ms;
    let end_ms = words[words.len() - 1].end_ms;
    let mut identified_ms = 0u64;
    let mut total_ms = 0u64;
    let mut speaker_cluster = None;
    let mut conflict = false;
    for (word, cluster) in words.iter().zip(labels.iter().copied()) {
        let duration = word.end_ms - word.start_ms;
        total_ms += duration;
        if let Some(cluster) = cluster {
            identified_ms += duration;
            conflict |= *speaker_cluster.get_or_insert(cluster) != cluster;
        }
    }
    if conflict || identified_ms <= total_ms / 2 {
        speaker_cluster = None;
    }
    lines.push(TimedLine {
        text: text.trim().to_owned(),
        start_ms,
        end_ms,
        words: words.to_vec(),
        speaker_cluster,
    });
}

fn line_cut(text: &str, breaks: &[usize], previous_end: usize, next_start: usize) -> Option<usize> {
    let first = breaks.partition_point(|index| *index < previous_end);
    let after = breaks.partition_point(|index| *index <= next_start);
    let candidates = &breaks[first..after];
    // Opening quotes and dialogue dashes belong with the phrase they introduce.
    if let Some(cut) = candidates.iter().copied().find(|&cut| {
        text[cut..next_start]
            .trim_start()
            .starts_with(['«', '“', '‘', '「', '『', '—', '–'])
    }) {
        return Some(cut);
    }
    candidates.iter().copied().rev().find(|&cut| {
        let mut left = text[..cut].chars().rev();
        // UAX #14 allows a break after a hyphen, including in a compound word.
        !(left.next().is_some_and(|c| matches!(c, '-' | '‐' | '‑'))
            && left.next().is_some_and(lexical)
            && text[cut..].chars().next().is_some_and(lexical))
    })
}

fn ends_sentence(text: &str) -> bool {
    text.trim_end_matches(['"', '\'', '’', '”', '»', ')', ']', '}', '」', '』'])
        .trim_end()
        .ends_with(['.', '!', '?', '…', '。', '！', '？', '؟', '।'])
}

fn lexical(character: char) -> bool {
    character.is_alphanumeric() || is_combining_mark(character)
}

/// Check that timing has kept every written lexical character in order.
/// Punctuation may be attached to a word timing unit or supplied by the raw text.
fn align_words(text: &str, words: &[TimedWord]) -> io::Result<Vec<Range<usize>>> {
    if text.trim().is_empty() != words.is_empty() {
        return Err(invalid("Timed words do not match the transcript text"));
    }
    let mut ranges = Vec::with_capacity(words.len());
    let mut end = 0;
    for word in words {
        let mut start = None;
        let mut raw = text[end..]
            .char_indices()
            .map(|(offset, character)| (end + offset, character))
            .filter(|(_, character)| lexical(*character));
        let mut last = end;
        for expected in word.text.chars().filter(|character| lexical(*character)) {
            let Some((index, actual)) = raw.next().filter(|(_, actual)| *actual == expected) else {
                return Err(invalid("Timed words do not match the transcript text"));
            };
            start.get_or_insert(index);
            last = index + actual.len_utf8();
        }
        let start = if let Some(start) = start {
            start
        } else {
            // Some token-based engines attach a duration to punctuation by itself.
            let symbol = word.text.trim();
            let offset = text[end..]
                .find(symbol)
                .filter(|offset| !text[end..end + offset].chars().any(lexical))
                .ok_or_else(|| invalid("Timed words do not match the transcript text"))?;
            let start = end + offset;
            last = start + symbol.len();
            start
        };
        ranges.push(start..last);
        end = last;
    }
    if text[end..].chars().any(lexical) {
        return Err(invalid("Timed words do not cover the transcript text"));
    }
    Ok(ranges)
}

/// Convert possibly overlapping diarization into sorted spans where exactly one
/// cluster is active. Multiple spans of the same speaker still count as one.
fn exclusive_speaker_runs(speakers: &[SpeakerSpan], duration_ms: u64) -> Vec<SpeakerSpan> {
    let mut events = Vec::new();
    for span in speakers {
        let end_ms = span.end_ms.min(duration_ms);
        if span.start_ms < end_ms {
            events.push((span.start_ms, true, span.cluster));
            events.push((end_ms, false, span.cluster));
        }
    }
    events.sort_unstable();

    let mut active = BTreeMap::<u32, usize>::new();
    let mut runs: Vec<SpeakerSpan> = Vec::new();
    let mut previous = 0;
    for (time, starts, cluster) in events {
        if previous < time
            && active.len() == 1
            && let Some((&cluster, _)) = active.first_key_value()
        {
            if let Some(last) = runs
                .last_mut()
                .filter(|run| run.cluster == cluster && run.end_ms == previous)
            {
                last.end_ms = time;
            } else {
                runs.push(SpeakerSpan {
                    start_ms: previous,
                    end_ms: time,
                    cluster,
                });
            }
        }
        if starts {
            *active.entry(cluster).or_default() += 1;
        } else if let Some(count) = active.get_mut(&cluster) {
            *count -= 1;
            if *count == 0 {
                active.remove(&cluster);
            }
        }
        previous = time;
    }
    runs
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Notebook, verify_integrity};
    use serde_json::json;
    use sha2::{Digest, Sha256};

    fn word(text: &str, start_ms: u64, end_ms: u64) -> TimedWord {
        TimedWord {
            text: text.to_owned(),
            start_ms,
            end_ms,
        }
    }

    fn span(cluster: u32, start_ms: u64, end_ms: u64) -> SpeakerSpan {
        SpeakerSpan {
            start_ms,
            end_ms,
            cluster,
        }
    }

    #[test]
    fn splits_at_sentence_endings_pauses_and_duration_limit() {
        let words = [
            word("D’accord", 0, 100),
            word("On", 100, 200),
            word("commence", 200, 300),
            word("Ensuite", 800, 1_000),
            word("on", 1_270, 7_000),
            word("continue", 7_010, 12_790),
            word("ensemble", 12_795, 13_100),
        ];
        let lines = build_timed_lines(
            "D’accord ! On commence Ensuite on continue ensemble",
            &words,
            13_100,
            &[],
        )
        .unwrap();
        assert_eq!(
            lines
                .iter()
                .map(|line| (&*line.text, line.start_ms, line.end_ms))
                .collect::<Vec<_>>(),
            [
                ("D’accord !", 0, 100),
                ("On commence", 100, 300),
                ("Ensuite on continue", 800, 12_790),
                ("ensemble", 12_795, 13_100),
            ]
        );
        assert_eq!(
            lines
                .into_iter()
                .flat_map(|line| line.words)
                .collect::<Vec<_>>(),
            words
        );
    }

    #[test]
    fn splits_a_clear_short_speaker_turn_and_ignores_ambiguous_overlap() {
        let words = [
            word("Je", 200, 350),
            word("propose", 350, 720),
            word("lundi", 800, 1_200),
            word("Oui", 1_250, 1_410),
            word("merci", 1_500, 1_800),
        ];
        let speakers = [
            span(3, 1_200, 1_450),
            span(2, 1_450, 2_000),
            span(2, 0, 1_230),
            span(4, 750, 1_100), // An overlap alone provides no reliable switch.
        ];
        let lines =
            build_timed_lines("Je propose lundi Oui merci", &words, 2_000, &speakers).unwrap();
        assert_eq!(
            lines
                .iter()
                .map(|line| (&*line.text, line.speaker_cluster))
                .collect::<Vec<_>>(),
            [
                ("Je propose lundi", Some(2)),
                ("Oui", Some(3)),
                ("merci", Some(2)),
            ]
        );
    }

    #[test]
    fn keeps_contractions_punctuation_and_unspaced_scripts() {
        let words = [
            word("l'", 0, 150),
            word("été", 900, 1_100),
            word("arrive", 1_250, 1_400),
            word("你", 2_000, 2_100),
            word("好", 2_100, 2_200),
            word("。", 2_200, 2_300),
        ];
        let lines = build_timed_lines("« l’été arrive. » 你好。", &words, 2_500, &[]).unwrap();
        assert_eq!(lines[0].text, "« l’été arrive. »");
        assert_eq!(lines[1].text, "你好。");
    }

    #[test]
    fn keeps_opening_punctuation_with_the_next_turn() {
        let words = [
            word("Oui", 0, 100),
            word("Non", 100, 200),
            word("Oui", 200, 300),
        ];
        let lines = build_timed_lines("Oui. — Non. « Oui »", &words, 300, &[]).unwrap();
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            ["Oui.", "— Non.", "« Oui »"],
        );
    }

    #[test]
    fn preserves_labels_around_an_indivisible_word_with_a_conflict() {
        let words = [
            word("Je", 0, 100),
            word("pense", 100, 200),
            word("à", 200, 300),
            word("l’", 300, 400),
            word("été", 400, 500),
        ];
        let spans = [span(2, 0, 400), span(3, 400, 501)];
        let lines = build_timed_lines("Je pense à l’été", &words, 500, &spans).unwrap();
        assert_eq!(
            lines
                .iter()
                .map(|line| (line.text.as_str(), line.speaker_cluster))
                .collect::<Vec<_>>(),
            [("Je pense à", Some(2)), ("l’été", None)],
        );
        let lines = build_timed_lines(
            "peut-être",
            &[word("peut-", 0, 100), word("être", 700, 800)],
            800,
            &[],
        )
        .unwrap();
        assert_eq!(lines[0].text, "peut-être");
        assert_eq!(lines.len(), 1);
    }

    #[test]
    fn merges_exclusive_coverage_and_leaves_mostly_unknown_turns_unlabelled() {
        let words = [
            word("Merci", 0, 1_000),
            word("Bien", 1_000, 2_000),
            word("entendu", 2_000, 3_000),
            word("en", 3_000, 4_000),
            word("effet", 4_000, 5_000),
        ];
        let speakers = [
            span(2, 0, 1_000),
            span(3, 1_000, 1_450),
            span(3, 1_550, 2_000),
            span(4, 3_000, 4_000),
            span(5, 3_000, 4_001),
            span(1, 5_001, 6_000),
        ];
        let lines =
            build_timed_lines("Merci Bien entendu en effet", &words, 5_000, &speakers).unwrap();
        assert_eq!(
            lines
                .iter()
                .map(|line| (line.text.as_str(), line.speaker_cluster))
                .collect::<Vec<_>>(),
            [("Merci", Some(2)), ("Bien entendu en effet", None)],
        );
    }

    #[test]
    fn rejects_incomplete_mismatched_and_invalid_timing() {
        assert!(build_timed_lines("", &[], 2_000, &[]).unwrap().is_empty());
        for (text, words, duration) in [
            ("Bonjour", vec![], 500),
            ("Bon", vec![word("Bonjour", 0, 500)], 500),
            ("Bonjour perdu", vec![word("Bonjour", 0, 500)], 500),
            ("Bonjour", vec![word("Bonjour", 0, 501)], 500),
            ("Bonjour", vec![word("Bonjour", 1, 1)], 500),
            (
                "Un mot",
                vec![word("Un", 0, 105), word("mot", 100, 200)],
                500,
            ),
        ] {
            assert_eq!(
                build_timed_lines(text, &words, duration, &[])
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData,
                "{text}"
            );
        }
    }

    #[test]
    fn optional_words_survive_edits_and_integrity_covers_the_raw_timing() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        std::fs::write(
            path.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
        let transcript = path.join("transcript.jsonl");
        let raw = [
            json!({"seq":1,"kind":"segment","source":"Local","text":"Ancienne ligne","startMs":5,"endMs":20}),
            json!({"seq":2,"kind":"segment","source":"Remote","text":"Bonjour","startMs":20,"endMs":30,
                  "words":[word("Bonjour", 20, 30)]}),
        ]
        .iter()
        .map(serde_json::Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        std::fs::write(&transcript, &raw).unwrap();
        std::fs::write(
            path.join("manifest.json"),
            json!({"schemaVersion":1,"sessionId":"meeting","versionId":"v1","files":[{
                "name":"transcript.jsonl","sizeBytes":raw.len(),"sha256":hex::encode(Sha256::digest(&raw))
            }]})
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            path.join("edits.json"),
            r#"{"corrections":{"2":{"text":"Bonsoir"}}}"#,
        )
        .unwrap();
        let notebook = Notebook::open(path).unwrap();
        assert_eq!(notebook.transcript[0].text, "Ancienne ligne");
        assert_eq!(notebook.transcript[1].text, "Bonsoir");
        assert_eq!(
            notebook.transcript[1].original_text.as_deref(),
            Some("Bonjour")
        );
        assert_eq!(std::fs::read_to_string(&transcript).unwrap(), raw);
        assert!(
            verify_integrity(path, "meeting", "v1")
                .unwrap()
                .unwrap()
                .changed
                .is_empty()
        );
        let (legacy, timed) = raw.split_once('\n').unwrap();
        let mut row: serde_json::Value = serde_json::from_str(timed).unwrap();
        row["words"][0]["startMs"] = json!(21);
        let modified = format!("{legacy}\n{row}");
        assert_ne!(modified, raw);
        std::fs::write(transcript, modified).unwrap();
        assert_eq!(
            verify_integrity(path, "meeting", "v1")
                .unwrap()
                .unwrap()
                .changed,
            ["transcript.jsonl"]
        );
    }
}
