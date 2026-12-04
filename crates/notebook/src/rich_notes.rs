use serde::{Deserialize, Serialize};
use std::io;

const VERSION: u8 = 1;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum NoteInlineStyle {
    Bold,
    Italic,
    Underline,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum NoteBlockStyle {
    Paragraph,
    Title,
    Heading,
    Subheading,
    Bulleted,
    Numbered { number: usize },
    Checklist { checked: bool },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct NoteSpan {
    pub start: usize,
    pub end: usize,
    pub style: NoteInlineStyle,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct NoteBlock {
    pub start: usize,
    pub end: usize,
    pub style: NoteBlockStyle,
}

/// Versioned formatting metadata. The associated notes field remains plain text.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RichNotes {
    pub version: u8,
    pub spans: Vec<NoteSpan>,
    pub blocks: Vec<NoteBlock>,
}

impl Default for RichNotes {
    fn default() -> Self {
        Self {
            version: VERSION,
            spans: Vec::new(),
            blocks: Vec::new(),
        }
    }
}

impl RichNotes {
    /// Treat a missing rich document and an empty versioned document as equivalent.
    pub fn option_eq(left: Option<&Self>, right: Option<&Self>) -> bool {
        match (left, right) {
            (None, None) => true,
            (Some(left), Some(right)) => left == right,
            (Some(value), None) | (None, Some(value)) => {
                value.version == VERSION && value.spans.is_empty() && value.blocks.is_empty()
            }
        }
    }

    pub fn validate(&self, text: &str) -> io::Result<()> {
        if self.version != VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Unsupported private note format.",
            ));
        }
        if self.spans.iter().any(|span| {
            span.start >= span.end
                || span.end > text.len()
                || !text.is_char_boundary(span.start)
                || !text.is_char_boundary(span.end)
        }) || self.blocks.iter().any(|block| {
            block.start > block.end
                || block.end > text.len()
                || !text.is_char_boundary(block.start)
                || !text.is_char_boundary(block.end)
        }) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Private note formatting does not match the saved text.",
            ));
        }
        Ok(())
    }

    pub fn toggle_inline(&mut self, start: usize, end: usize, style: NoteInlineStyle, text: &str) {
        let start = text.floor_char_boundary(start.min(text.len()));
        let end = text.floor_char_boundary(end.min(text.len()));
        if start >= end {
            return;
        }
        let already_set = self
            .spans
            .iter()
            .any(|span| span.style == style && span.start <= start && span.end >= end);
        let mut next = Vec::new();
        for span in self.spans.drain(..) {
            if span.style != style || span.end <= start || span.start >= end {
                next.push(span);
                continue;
            }
            if span.start < start {
                next.push(NoteSpan {
                    end: start,
                    ..span.clone()
                });
            }
            if span.end > end {
                next.push(NoteSpan { start: end, ..span });
            }
        }
        if !already_set {
            next.push(NoteSpan { start, end, style });
        }
        next.sort_by_key(|span| (span.style as u8, span.start));
        self.spans = merge_spans(next);
    }

    pub fn set_block(&mut self, start: usize, end: usize, style: NoteBlockStyle, text: &str) {
        let start = text.floor_char_boundary(start.min(text.len()));
        let end = text.floor_char_boundary(end.min(text.len()));
        if start > end {
            return;
        }
        let current: Vec<_> = self
            .blocks
            .iter()
            .filter(|block| block.start >= start && block.end <= end)
            .collect();
        let remove = !current.is_empty() && current.iter().all(|block| block.style == style);
        self.blocks.retain(|block| {
            if start == end {
                block.start != start || block.end != end
            } else {
                block.end <= start || block.start >= end
            }
        });
        if !remove && start == end {
            self.blocks.push(NoteBlock { start, end, style });
        } else if !remove && start < end {
            for block_start in line_starts(&text[start..end]) {
                let block_start = start + block_start;
                let block_end = text[block_start..end]
                    .find('\n')
                    .map_or(end, |offset| block_start + offset);
                if block_start < block_end {
                    let block_style = match style {
                        NoteBlockStyle::Numbered { number } => NoteBlockStyle::Numbered {
                            number: number.saturating_add(
                                self.blocks
                                    .iter()
                                    .filter(|block| {
                                        block.start >= start && block.start < block_start
                                    })
                                    .count(),
                            ),
                        },
                        style => style,
                    };
                    self.blocks.push(NoteBlock {
                        start: block_start,
                        end: block_end,
                        style: block_style,
                    });
                }
            }
        }
        self.blocks.sort_by_key(|block| block.start);
    }

    pub fn replace_range(&mut self, start: usize, end: usize, replacement: &str) {
        let delta = replacement.len() as isize - (end - start) as isize;
        let mut next = Vec::new();
        for span in self.spans.drain(..) {
            if end <= span.start {
                next.push(NoteSpan {
                    start: shift(span.start, delta),
                    end: shift(span.end, delta),
                    ..span
                });
            } else if start >= span.end {
                next.push(span);
            } else {
                if span.start < start {
                    next.push(NoteSpan {
                        end: start,
                        ..span.clone()
                    });
                }
                if span.end > end {
                    next.push(NoteSpan {
                        start: start + replacement.len(),
                        end: shift(span.end, delta),
                        ..span
                    });
                }
            }
        }
        self.spans = merge_spans(next);
        let mut blocks = Vec::new();
        for block in self.blocks.drain(..) {
            if start == end
                && !replacement.contains('\n')
                && block.start <= start
                && start <= block.end
            {
                blocks.push(NoteBlock {
                    end: block.end + replacement.len(),
                    ..block
                });
            } else if block.end <= start {
                blocks.push(block);
            } else if block.start >= end {
                blocks.push(NoteBlock {
                    start: shift(block.start, delta),
                    end: shift(block.end, delta),
                    ..block
                });
            } else if block.start < start {
                blocks.push(NoteBlock {
                    end: start,
                    ..block
                });
            } else if block.end > end {
                blocks.push(NoteBlock {
                    start: start + replacement.len(),
                    end: shift(block.end, delta),
                    ..block
                });
            }
        }
        self.blocks = blocks;
    }
}

fn shift(offset: usize, delta: isize) -> usize {
    offset.saturating_add_signed(delta)
}

fn merge_spans(mut spans: Vec<NoteSpan>) -> Vec<NoteSpan> {
    spans.sort_by_key(|span| (span.style as u8, span.start));
    let mut merged: Vec<NoteSpan> = Vec::new();
    for span in spans {
        if let Some(previous) = merged
            .last_mut()
            .filter(|previous| previous.style == span.style && previous.end == span.start)
        {
            previous.end = span.end;
        } else {
            merged.push(span);
        }
    }
    merged
}

fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(
            text.match_indices('\n')
                .map(|(index, newline)| index + newline.len()),
        )
        .filter(|start| *start < text.len())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_styles_are_utf8_bounded_and_independent() {
        let text = "Résumé ✅";
        let mut notes = RichNotes::default();
        notes.toggle_inline(0, 7, NoteInlineStyle::Bold, text);
        notes.toggle_inline(0, 7, NoteInlineStyle::Italic, text);
        notes.validate(text).unwrap();
        assert_eq!(notes.spans.len(), 2);
        notes.toggle_inline(0, 7, NoteInlineStyle::Bold, text);
        assert_eq!(notes.spans.len(), 1);
        assert_eq!(notes.spans[0].style, NoteInlineStyle::Italic);
    }

    #[test]
    fn text_replacements_keep_surrounding_format_ranges_aligned() {
        let mut notes = RichNotes::default();
        notes.toggle_inline(0, 6, NoteInlineStyle::Bold, "before after");
        notes.replace_range(3, 3, "🙂");
        assert_eq!(
            notes
                .spans
                .iter()
                .map(|span| (span.start, span.end))
                .collect::<Vec<_>>(),
            vec![(0, 3), (7, 10)]
        );
        notes.replace_range(0, 3, "new");
        assert_eq!(
            notes
                .spans
                .iter()
                .map(|span| (span.start, span.end))
                .collect::<Vec<_>>(),
            vec![(7, 10)]
        );
        notes.validate("new🙂ore after").unwrap();
    }

    #[test]
    fn block_styles_round_trip_their_versioned_state() {
        let mut notes = RichNotes::default();
        let text = "Title\nTask";
        notes.set_block(
            0,
            text.len(),
            NoteBlockStyle::Checklist { checked: false },
            text,
        );
        assert_eq!(notes.blocks.len(), 2);
        let encoded = serde_json::to_string(&notes).unwrap();
        let decoded: RichNotes = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, notes);
        notes.set_block(
            0,
            text.len(),
            NoteBlockStyle::Checklist { checked: false },
            text,
        );
        assert!(notes.blocks.is_empty());
    }

    #[test]
    fn ordered_blocks_continue_and_empty_paragraphs_can_be_styled() {
        let text = "First\nSecond";
        let mut notes = RichNotes::default();
        notes.set_block(0, text.len(), NoteBlockStyle::Numbered { number: 1 }, text);
        assert_eq!(
            notes.blocks[0].style,
            NoteBlockStyle::Numbered { number: 1 }
        );
        assert_eq!(
            notes.blocks[1].style,
            NoteBlockStyle::Numbered { number: 2 }
        );
        notes.replace_range(5, 5, "\n");
        notes.validate("First\n\nSecond").unwrap();
        let empty = "First\n\nSecond";
        notes.set_block(6, 6, NoteBlockStyle::Checklist { checked: false }, empty);
        assert!(notes.blocks.iter().any(|block| {
            block.start == 6
                && block.end == 6
                && block.style == NoteBlockStyle::Checklist { checked: false }
        }));
    }
}
