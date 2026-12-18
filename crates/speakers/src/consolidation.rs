//! Check a possible two-way split against independent samples of sustained speech.
use super::{Analysis, TimeRange, overlapping_speech, profiles::cosine};
use std::collections::BTreeMap;

type Samples = BTreeMap<String, Vec<TimeRange>>;

pub(super) fn samples(analysis: &Analysis) -> Option<Samples> {
    let mut groups = BTreeMap::<u32, Vec<TimeRange>>::new();
    let overlap = overlapping_speech(&analysis.spans);
    for span in &analysis.spans {
        if groups.len() == 2 && !groups.contains_key(&span.cluster) {
            return None;
        }
        let ranges = groups.entry(span.cluster).or_default();
        let at = overlap.partition_point(|r| r.end_ms <= span.start_ms);
        if span.end_ms > span.start_ms && overlap.get(at).is_none_or(|r| r.start_ms >= span.end_ms)
        {
            ranges.push(TimeRange {
                start_ms: span.start_ms,
                end_ms: span.end_ms,
            });
        }
    }
    if groups.len() != 2 {
        return None;
    }
    let mut samples = Samples::new();
    for (index, mut ranges) in groups.into_values().enumerate() {
        ranges.sort_by_key(|r| r.start_ms);
        let (first, last) = ranges.split_at(ranges.len() / 2);
        for (half, slice) in [first, last].into_iter().enumerate() {
            if slice.iter().map(|r| r.end_ms - r.start_ms).sum::<u64>() < 10_000 {
                return None;
            }
            samples.insert(format!("{index}-{half}"), slice.to_vec());
        }
    }
    Some(samples)
}

pub(super) fn consolidate(analysis: &mut Analysis, vectors: &BTreeMap<String, Vec<f32>>) {
    let [Some(a), Some(b), Some(c), Some(d)] = ["0-0", "0-1", "1-0", "1-1"].map(|k| vectors.get(k))
    else {
        return;
    };
    // Require consistency within each group and across both halves. A single
    // high score (for example from microphone bleed) is insufficient.
    if cosine(a, b) >= 0.75
        && cosine(c, d) >= 0.75
        && [cosine(a, c), cosine(a, d), cosine(b, c), cosine(b, d)]
            .into_iter()
            .all(|s| s >= 0.68)
    {
        for span in &mut analysis.spans {
            span.cluster = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SpeakerSpan;
    #[test]
    fn independent_halves_must_agree_and_short_turns_do_not_merge() {
        let mut analysis = Analysis {
            detected_overlap: Some(vec![]),
            spans: (0..4)
                .map(|i| SpeakerSpan {
                    start_ms: i * 12_000,
                    end_ms: i * 12_000 + 11_000,
                    cluster: (i % 2) as u32,
                })
                .collect(),
        };
        let mut vectors: BTreeMap<_, _> = samples(&analysis)
            .unwrap()
            .into_keys()
            .map(|k| (k, vec![1., 0.]))
            .collect();
        vectors.insert("1-1".into(), vec![0., 1.]);
        consolidate(&mut analysis, &vectors);
        assert_eq!(analysis.spans[1].cluster, 1);
        analysis.spans[0].end_ms = 500;
        assert!(samples(&analysis).is_none());
        analysis.spans[0].end_ms = 11_000;
        vectors.insert("1-1".into(), vec![1., 0.]);
        consolidate(&mut analysis, &vectors);
        assert!(analysis.spans.iter().all(|s| s.cluster == 0));
    }
}
