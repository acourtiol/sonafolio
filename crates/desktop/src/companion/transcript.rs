use sonafolio_recorder::{Caption, CaptionSource, LiveSpeaker, LiveSpeakerSpan, caption_speaker};

const MAX_GAP_MS: u64 = 1500;
const MAX_CHARACTERS: usize = 280;

#[derive(Clone)]
pub(crate) struct Paragraph {
    pub source: CaptionSource,
    pub starts: Vec<u64>,
    pub speaker: Option<LiveSpeaker>,
    pub text: String,
    end_ms: u64,
    characters: usize,
}

impl Paragraph {
    pub(crate) fn render_line(
        &self,
        locale: crate::localization::Language,
        cited: bool,
        cx: &gpui::App,
    ) -> gpui::Div {
        use gpui::{div, prelude::*, px};
        let p = crate::appearance::colors(cx);
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .w_full()
            .gap_1()
            .py_2()
            .border_b_1()
            .border_color(p.border)
            .when(cited, |row| row.bg(p.selected))
            .child(
                crate::controls::action_row()
                    .justify_between()
                    .child(
                        div()
                            .min_w_0()
                            .max_w_full()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(self.label(locale)),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(p.muted)
                            .child(crate::timestamp(self.starts[0])),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .text_size(px(15.))
                    .line_height(px(23.))
                    .child(self.text.clone()),
            )
    }

    pub(crate) fn label(&self, l: crate::localization::Language) -> String {
        match &self.speaker {
            Some(sonafolio_recorder::LiveSpeaker::Person(number)) => {
                l.message("live-speaker-person", &[("number", number.to_string())])
            }
            Some(sonafolio_recorder::LiveSpeaker::Known(name)) if name.is_empty() => {
                l.text("live-speaker-you").to_owned()
            }
            Some(sonafolio_recorder::LiveSpeaker::Known(name)) => name.clone(),
            None => l
                .text(match self.source {
                    CaptionSource::Microphone => "companion-mic-label",
                    CaptionSource::Meeting => "meeting-audio",
                })
                .to_owned(),
        }
    }
}

pub(crate) fn paragraphs(
    captions: &[Caption],
    spans: &[LiveSpeakerSpan],
    mic_name: Option<&str>,
) -> Vec<Paragraph> {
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
        let speaker = match caption.source {
            CaptionSource::Microphone => mic_name.map(|name| LiveSpeaker::Known(name.to_owned())),
            CaptionSource::Meeting => {
                caption_speaker(spans, caption.start_ms, caption.end_ms).cloned()
            }
        };
        let count = text.chars().count();
        if let Some(last) = result.last_mut()
            && last.source == caption.source
            && last.speaker == speaker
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
                speaker,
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
    fn speaker_changes_break_paragraphs_and_mic_uses_local_identity() {
        let captions = [
            CaptionSource::Microphone,
            CaptionSource::Meeting,
            CaptionSource::Meeting,
        ]
        .into_iter()
        .enumerate()
        .map(|(index, source)| Caption {
            source,
            start_ms: index as u64 * 1000,
            end_ms: (index as u64 + 1) * 1000,
            text: "Speech.".into(),
            language: None,
        })
        .collect::<Vec<_>>();
        let spans = [
            LiveSpeakerSpan {
                start_ms: 1000,
                end_ms: 2000,
                speaker: LiveSpeaker::Person(1),
            },
            LiveSpeakerSpan {
                start_ms: 2000,
                end_ms: 3000,
                speaker: LiveSpeaker::Known("Camille".into()),
            },
        ];
        let result = paragraphs(&captions, &spans, Some("Alex"));
        assert_eq!(result.len(), 3);
        assert_eq!(result[0].speaker, Some(LiveSpeaker::Known("Alex".into())));
        assert_eq!(result[1].speaker, Some(LiveSpeaker::Person(1)));
        assert_eq!(
            result[2].speaker,
            Some(LiveSpeaker::Known("Camille".into()))
        );
    }

    #[test]
    fn short_pauses_join_and_late_rows_keep_their_citation() {
        let row = |source, start_ms, end_ms, text: &str| Caption {
            source,
            start_ms,
            end_ms,
            text: text.into(),
            language: None,
        };
        let rows = paragraphs(
            &[
                row(Microphone, 1700, 2000, " ça va marcher."),
                row(Meeting, 2300, 2400, "Oui."),
                row(Microphone, 0, 900, "Bonjour, je pense que "),
                row(Microphone, 950, 1000, " "),
                row(Meeting, 4001, 4200, "Autre sujet."),
            ],
            &[],
            None,
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].text, "Bonjour, je pense que ça va marcher.");
        assert_eq!(rows[0].starts, [0, 1700]);
        assert_eq!(rows[1].text, "Oui.");
        assert_eq!(rows[2].text, "Autre sujet.");

        let long = "é".repeat(280);
        let rows = paragraphs(
            &[
                row(Microphone, 0, 900, &long),
                row(Microphone, 1000, 2000, "suite"),
            ],
            &[],
            None,
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].text, long);
    }
}
