use sonafolio_recorder::{Caption, CaptionSource};

const MAX_GAP_MS: u64 = 1500;
const MAX_CHARACTERS: usize = 280;

#[derive(Clone)]
pub(crate) struct Paragraph {
    pub source: CaptionSource,
    pub starts: Vec<u64>,
    pub text: String,
    end_ms: u64,
    characters: usize,
}

pub(crate) fn paragraphs(captions: &[Caption]) -> Vec<Paragraph> {
    let mut captions: Vec<_> = captions.iter().collect();
    captions.sort_by_key(|caption| {
        (
            caption.start_ms,
            caption.end_ms,
            caption.source == CaptionSource::Meeting,
        )
    });
    let mut result: Vec<Paragraph> = Vec::new();
    for caption in captions {
        let text = caption.text.trim();
        if text.is_empty() {
            continue;
        }
        let count = text.chars().count();
        if let Some(last) = result.last_mut()
            && last.source == caption.source
            && caption.start_ms.saturating_sub(last.end_ms) <= MAX_GAP_MS
            && last.characters + 1 + count <= MAX_CHARACTERS
        {
            last.text.push(' ');
            last.text.push_str(text);
            last.starts.push(caption.start_ms);
            last.end_ms = last.end_ms.max(caption.end_ms);
            last.characters += 1 + count;
        } else {
            result.push(Paragraph {
                source: caption.source,
                starts: vec![caption.start_ms],
                text: text.to_owned(),
                end_ms: caption.end_ms,
                characters: count,
            });
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use CaptionSource::{Meeting, Microphone};

    #[test]
    fn short_pauses_join_and_late_rows_keep_their_citation() {
        let row = |source, start_ms, end_ms, text: &str| Caption {
            source,
            start_ms,
            end_ms,
            text: text.into(),
            language: None,
        };
        let rows = paragraphs(&[
            row(Microphone, 1700, 2000, " ça va marcher."),
            row(Meeting, 2300, 2400, "Oui."),
            row(Microphone, 0, 900, "Bonjour, je pense que "),
            row(Microphone, 950, 1000, " "),
            row(Meeting, 4001, 4200, "Autre sujet."),
        ]);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].text, "Bonjour, je pense que ça va marcher.");
        assert_eq!(rows[0].starts, [0, 1700]);
        assert_eq!(rows[1].text, "Oui.");
        assert_eq!(rows[2].text, "Autre sujet.");

        let long = "é".repeat(280);
        let rows = paragraphs(&[
            row(Microphone, 0, 900, &long),
            row(Microphone, 1000, 2000, "suite"),
        ]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].text, long);
    }
}
