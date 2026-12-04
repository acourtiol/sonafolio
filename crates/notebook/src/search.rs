//! In-memory search over the active, projected transcript version.
//!
//! The caller builds `SearchSession` values from the same projection used by the
//! reader, so this module performs no storage writes and never searches stale
//! transcript versions.
pub const SNIPPET_RADIUS: usize = 60;

#[derive(Clone, Debug, Default)]
pub struct SearchQuery {
    pub text: String,
    pub matter_id: Option<String>,
    /// ISO-8601 UTC values. `from_utc` is inclusive and `to_utc` exclusive.
    pub from_utc: Option<String>,
    pub to_utc: Option<String>,
    pub app: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SearchLine {
    pub seq: i64,
    pub part_index: u32,
    pub insertion_id: Option<String>,
    pub start_ms: Option<u64>,
    pub text: String,
    pub original_text: Option<String>,
    pub speaker: String,
}

#[derive(Clone, Debug)]
pub struct SearchSlide {
    pub id: String,
    pub sha256: String,
    pub start_ms: u64,
    pub ocr_text: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SearchSession {
    pub session_id: String,
    pub title: String,
    pub matter_ids: Vec<String>,
    pub started_at_utc: Option<String>,
    pub app: String,
    pub participants: Vec<String>,
    pub lines: Vec<SearchLine>,
    pub slides: Vec<SearchSlide>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub seq: i64,
    pub part_index: u32,
    pub insertion_id: Option<String>,
    pub start_ms: Option<u64>,
    pub speaker: String,
    pub snippet: String,
    pub matched_term: String,
    pub matches_original_only: bool,
    pub is_speaker_name_match: bool,
    /// Set only for OCR hits; this is the exact current notebook slide target.
    pub slide_id: Option<String>,
    pub slide_sha256: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SearchResult {
    pub session: SearchSession,
    pub hits: Vec<SearchHit>,
}

impl From<&crate::Notebook> for SearchSession {
    fn from(notebook: &crate::Notebook) -> Self {
        Self {
            session_id: notebook.id.clone(),
            title: notebook.title.clone(),
            matter_ids: notebook.matter_ids.clone(),
            started_at_utc: notebook.started_at_utc.clone(),
            app: notebook.app.clone(),
            participants: notebook
                .participants
                .iter()
                .map(|person| person.name.clone())
                .collect(),
            lines: notebook
                .transcript
                .iter()
                .filter(|row| !row.marker)
                .map(|row| SearchLine {
                    seq: row.seq as i64,
                    part_index: row.part_index,
                    insertion_id: row.insertion_id.clone(),
                    start_ms: (!row.timing_unavailable).then_some(row.start_ms),
                    text: row.text.clone(),
                    original_text: row.original_text.clone(),
                    speaker: row.label.clone(),
                })
                .collect(),
            slides: notebook
                .slides
                .iter()
                .map(|slide| SearchSlide {
                    id: slide.id.clone(),
                    sha256: slide.sha256.clone(),
                    start_ms: slide.elapsed_ms,
                    ocr_text: slide.ocr_text.clone(),
                })
                .collect(),
        }
    }
}

/// Runs case-insensitive substring search. Whitespace-separated terms are ANDed
/// across the session; a term may be satisfied by transcript text or a speaker.
pub fn search(sessions: &[SearchSession], query: &SearchQuery) -> Vec<SearchResult> {
    let terms: Vec<&str> = query.text.split_whitespace().collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let mut results = Vec::new();
    for session in sessions {
        if !passes_facets(session, query) {
            continue;
        }
        if let Some(hits) = match_session(session, &terms) {
            results.push(SearchResult {
                session: session.clone(),
                hits,
            });
        }
    }
    results.sort_by(|a, b| {
        b.hits
            .len()
            .cmp(&a.hits.len())
            .then_with(|| b.session.started_at_utc.cmp(&a.session.started_at_utc))
            .then_with(|| a.session.session_id.cmp(&b.session.session_id))
    });
    results
}

/// Match a library filter using the same projected text as full search.
pub fn first_hit(session: &SearchSession, text: &str) -> Option<SearchHit> {
    let terms: Vec<_> = text.split_whitespace().collect();
    if terms.is_empty() {
        return None;
    }
    match_session(session, &terms)?.into_iter().next()
}

pub fn passes_facets(session: &SearchSession, query: &SearchQuery) -> bool {
    matches_metadata(
        &session.matter_ids,
        session.started_at_utc.as_deref(),
        &session.app,
        query,
    )
}

pub fn listing_passes_facets(listing: &crate::NotebookListing, query: &SearchQuery) -> bool {
    matches_metadata(
        &listing.matter_ids,
        listing.started_at_utc.as_deref(),
        &listing.app,
        query,
    )
}

fn matches_metadata(
    matter_ids: &[String],
    started_at_utc: Option<&str>,
    app: &str,
    query: &SearchQuery,
) -> bool {
    if query
        .matter_id
        .as_ref()
        .is_some_and(|id| !matter_ids.iter().any(|m| m == id))
    {
        return false;
    }
    if query.from_utc.as_ref().is_some_and(|from| {
        started_at_utc.is_none_or(|date| {
            compare_instants(date, from).is_none_or(|order| order == std::cmp::Ordering::Less)
        })
    }) {
        return false;
    }
    if query.to_utc.as_ref().is_some_and(|to| {
        started_at_utc.is_none_or(|date| {
            compare_instants(date, to).is_none_or(|order| order != std::cmp::Ordering::Less)
        })
    }) {
        return false;
    }
    if query
        .app
        .as_ref()
        .is_some_and(|filter| !app.eq_ignore_ascii_case(filter))
    {
        return false;
    }
    true
}

fn compare_instants(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    Some(parse_instant(a)?.cmp(&parse_instant(b)?))
}

fn parse_instant(value: &str) -> Option<i128> {
    let b = value.as_bytes();
    if b.len() < 10 || b.get(4) != Some(&b'-') || b.get(7) != Some(&b'-') {
        return None;
    }
    let year = digits(b, 0, 4)? as i64;
    let month = digits(b, 5, 2)? as i64;
    let day = digits(b, 8, 2)? as i64;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut hour = 0i64;
    let mut minute = 0i64;
    let mut second = 0i64;
    let mut fraction = 0i128;
    let mut offset_seconds = 0i64;
    if b.len() > 10 {
        if !matches!(b.get(10), Some(b'T' | b't' | b' ')) || b.len() < 19 {
            return None;
        }
        hour = digits(b, 11, 2)? as i64;
        minute = digits(b, 14, 2)? as i64;
        second = digits(b, 17, 2)? as i64;
        if b.get(13) != Some(&b':')
            || b.get(16) != Some(&b':')
            || hour > 23
            || minute > 59
            || second > 60
        {
            return None;
        }
        let mut i = 19;
        if b.get(i) == Some(&b'.') {
            i += 1;
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i == start {
                return None;
            }
            let digits = std::str::from_utf8(&b[start..i]).ok()?;
            let nanos = digits.parse::<i128>().ok()?;
            fraction = nanos * 10i128.pow((9usize.saturating_sub(digits.len())).min(9) as u32)
                / if digits.len() > 9 {
                    10i128.pow((digits.len() - 9).min(18) as u32)
                } else {
                    1
                };
        }
        if i < b.len() && matches!(b[i], b'Z' | b'z') {
            i += 1;
        } else if i < b.len() && matches!(b[i], b'+' | b'-') {
            let sign = if b[i] == b'+' { 1 } else { -1 };
            i += 1;
            let oh = digits(b, i, 2)? as i64;
            i += 2;
            if b.get(i) == Some(&b':') {
                i += 1;
            }
            let om = digits(b, i, 2)? as i64;
            i += 2;
            if oh > 23 || om > 59 {
                return None;
            }
            offset_seconds = sign * (oh * 3600 + om * 60);
        }
        if i != b.len() {
            return None;
        }
    }
    let adjusted_year = year - i64::from(month <= 2);
    let era = adjusted_year.div_euclid(400);
    let yoe = adjusted_year - era * 400;
    let adjusted_month = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * adjusted_month + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let seconds = days * 86400 + hour * 3600 + minute * 60 + second - offset_seconds;
    Some(seconds as i128 * 1_000_000_000 + fraction)
}

fn digits(bytes: &[u8], start: usize, len: usize) -> Option<u32> {
    let slice = bytes.get(start..start + len)?;
    if !slice.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(slice).ok()?.parse().ok()
}

fn match_session(session: &SearchSession, terms: &[&str]) -> Option<Vec<SearchHit>> {
    let mut satisfied = vec![false; terms.len()];
    let mut hits = Vec::new();
    for line in &session.lines {
        let mut best_text: Option<(usize, usize, usize)> = None;
        let mut best_original: Option<(usize, usize, usize)> = None;
        for (i, term) in terms.iter().enumerate() {
            if let Some((start, end)) = find_folded(&line.text, term) {
                satisfied[i] = true;
                choose_earliest(&mut best_text, (start, end, i));
            }
            if let Some(original) = &line.original_text
                && let Some((start, end)) = find_folded(original, term)
            {
                satisfied[i] = true;
                choose_earliest(&mut best_original, (start, end, i));
            }
        }
        if let Some((start, end, i)) = best_text {
            hits.push(hit_for(
                line, &line.text, start, end, terms[i], false, false,
            ));
        } else if let Some((start, end, i)) = best_original {
            hits.push(hit_for(
                line,
                line.original_text.as_deref().unwrap_or(""),
                start,
                end,
                terms[i],
                true,
                false,
            ));
        }
    }

    // OCR text is indexed as its own target so a result can open the exact slide rather than
    // pretending the match belongs to a transcript row at a similar timestamp.
    for slide in &session.slides {
        let Some(text) = slide.ocr_text.as_deref() else {
            continue;
        };
        let mut best: Option<(usize, usize, usize)> = None;
        for (i, term) in terms.iter().enumerate() {
            if let Some((start, end)) = find_folded(text, term) {
                satisfied[i] = true;
                choose_earliest(&mut best, (start, end, i));
            }
        }
        if let Some((start, end, i)) = best {
            hits.push(slide_hit_for(slide, text, start, end, terms[i]));
        }
    }

    let mut names: Vec<&str> = session
        .lines
        .iter()
        .map(|l| l.speaker.as_str())
        .chain(session.participants.iter().map(String::as_str))
        .filter(|n| !n.is_empty())
        .collect();
    names.sort();
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    for (i, term) in terms.iter().enumerate() {
        if satisfied[i] {
            continue;
        }
        let name = names
            .iter()
            .find(|name| find_folded(name, term).is_some())?;
        if let Some(line) = session
            .lines
            .iter()
            .find(|line| line.speaker.eq_ignore_ascii_case(name))
        {
            hits.push(hit_for(line, &line.text, 0, 0, term, false, true));
        } else {
            hits.push(SearchHit {
                seq: -1,
                part_index: 0,
                insertion_id: None,
                start_ms: None,
                speaker: (*name).to_owned(),
                snippet: String::new(),
                matched_term: (*term).to_owned(),
                matches_original_only: false,
                is_speaker_name_match: true,
                slide_id: None,
                slide_sha256: None,
            });
        }
    }
    Some(hits)
}

fn choose_earliest(best: &mut Option<(usize, usize, usize)>, candidate: (usize, usize, usize)) {
    if best.is_none_or(|current| candidate.0 < current.0) {
        *best = Some(candidate);
    }
}

fn hit_for(
    line: &SearchLine,
    text: &str,
    start: usize,
    end: usize,
    term: &str,
    original: bool,
    speaker: bool,
) -> SearchHit {
    SearchHit {
        seq: line.seq,
        part_index: line.part_index,
        insertion_id: line.insertion_id.clone(),
        start_ms: line.start_ms,
        speaker: line.speaker.clone(),
        snippet: snippet(text, start, end),
        matched_term: term.to_owned(),
        matches_original_only: original,
        is_speaker_name_match: speaker,
        slide_id: None,
        slide_sha256: None,
    }
}

fn slide_hit_for(
    slide: &SearchSlide,
    text: &str,
    start: usize,
    end: usize,
    term: &str,
) -> SearchHit {
    SearchHit {
        seq: -1,
        part_index: 0,
        insertion_id: None,
        start_ms: Some(slide.start_ms),
        speaker: String::new(),
        snippet: snippet(text, start, end),
        matched_term: term.to_owned(),
        matches_original_only: false,
        is_speaker_name_match: false,
        slide_id: Some(slide.id.clone()),
        slide_sha256: Some(slide.sha256.clone()),
    }
}

/// The returned range is always on UTF-8 character boundaries, including for
/// case mappings that expand to multiple characters (for example `ß`).
fn find_folded(text: &str, needle: &str) -> Option<(usize, usize)> {
    let (folded, map) = fold_with_offsets(text);
    let target: String = needle.chars().flat_map(char::to_lowercase).collect();
    if target.is_empty() {
        return None;
    }
    let pos = folded.find(&target)?;
    let end_folded = pos + target.len();
    let start = *map.get(pos)?;
    let end = if end_folded >= map.len() {
        text.len()
    } else {
        map[end_folded]
    };
    Some((start, end))
}

fn fold_with_offsets(text: &str) -> (String, Vec<usize>) {
    let mut folded = String::new();
    let mut offsets = Vec::new();
    for (byte, ch) in text.char_indices() {
        for lower in ch.to_lowercase() {
            let encoded = lower.len_utf8();
            offsets.extend(std::iter::repeat_n(byte, encoded));
            folded.push(lower);
        }
    }
    offsets.push(text.len());
    (folded, offsets)
}

fn snippet(text: &str, start: usize, end: usize) -> String {
    let mut left = start.saturating_sub(SNIPPET_RADIUS);
    while !text.is_char_boundary(left) {
        left -= 1;
    }
    let mut right = end.saturating_add(SNIPPET_RADIUS).min(text.len());
    while !text.is_char_boundary(right) {
        right -= 1;
    }
    format!(
        "{}{}{}",
        if left > 0 { "…" } else { "" },
        &text[left..right],
        if right < text.len() { "…" } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> SearchSession {
        SearchSession {
            session_id: "session-1".into(),
            title: "Interview".into(),
            matter_ids: vec!["case-1".into()],
            started_at_utc: Some("2026-01-02T03:04:05Z".into()),
            app: "Teams".into(),
            participants: vec!["Zoë Person".into()],
            lines: vec![SearchLine {
                seq: 42,
                part_index: 1,
                insertion_id: None,
                start_ms: Some(1200),
                text: "The café discussed a contract".into(),
                original_text: Some("The cafe discussed a contract".into()),
                speaker: "Zoë Person".into(),
            }],
            slides: Vec::new(),
        }
    }

    #[test]
    fn and_terms_can_match_across_lines_and_facets_are_applied() {
        let mut session = sample();
        session.lines.push(SearchLine {
            seq: 43,
            part_index: 0,
            insertion_id: Some("human-1".into()),
            start_ms: Some(2200),
            text: "Next steps tomorrow".into(),
            original_text: None,
            speaker: "Speaker 2".into(),
        });
        let results = search(
            &[session.clone()],
            &SearchQuery {
                text: "CONTRACT tomorrow".into(),
                matter_id: Some("case-1".into()),
                from_utc: Some("2026-01-02T00:00:00Z".into()),
                to_utc: Some("2026-01-03T00:00:00Z".into()),
                app: Some("teams".into()),
            },
        );
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].hits.len(), 2);
        assert_eq!(
            search(
                &[session],
                &SearchQuery {
                    text: "contract absent".into(),
                    ..Default::default()
                }
                .clone()
            )
            .len(),
            0
        );
    }

    #[test]
    fn corrected_and_unicode_matches_preserve_original_ranges_and_navigation() {
        let session = sample();
        let result = search(
            &[session],
            &SearchQuery {
                text: "CAFE".into(),
                ..Default::default()
            },
        );
        assert_eq!(result.len(), 1);
        assert!(result[0].hits[0].matches_original_only);
        assert_eq!(result[0].hits[0].seq, 42);
        let (start, end) = find_folded("a Straße", "STRAẞE").unwrap();
        assert_eq!(&"a Straße"[start..end], "Straße");
    }

    #[test]
    fn french_ocr_hits_are_explicit_and_can_combine_with_transcript_terms() {
        let mut session = sample();
        session.slides.push(SearchSlide {
            id: "00000000-0000-0000-0000-000000000022".into(),
            sha256: "a".repeat(64),
            start_ms: 4_250,
            ocr_text: Some("Réunion d’équipe : budget prévisionnel".into()),
        });
        let results = search(
            &[session],
            &SearchQuery {
                text: "RÉUNION contract".into(),
                ..Default::default()
            },
        );
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].hits.len(), 2);
        let slide = results[0]
            .hits
            .iter()
            .find(|hit| hit.slide_id.is_some())
            .unwrap();
        let expected_hash = "a".repeat(64);
        assert_eq!(
            slide.slide_id.as_deref(),
            Some("00000000-0000-0000-0000-000000000022")
        );
        assert_eq!(slide.slide_sha256.as_deref(), Some(expected_hash.as_str()));
        assert_eq!(slide.start_ms, Some(4_250));
        assert!(slide.snippet.contains("Réunion"));
        assert_eq!(slide.matched_term, "RÉUNION");
    }

    #[test]
    fn date_facets_compare_offsets_as_instants() {
        assert_eq!(
            compare_instants("2026-01-02T05:00:00+02:00", "2026-01-02T03:00:00Z"),
            Some(std::cmp::Ordering::Equal)
        );
        assert!(passes_facets(
            &sample(),
            &SearchQuery {
                text: "contract".into(),
                from_utc: Some("2026-01-02T04:04:05+01:00".into()),
                ..Default::default()
            }
        ));
    }
}
