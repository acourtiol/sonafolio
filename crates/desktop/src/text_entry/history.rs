//! Byte ranges are boundaries in the editor's normalized UTF-8 string.
use localscribe_notebook::{NoteBlockStyle, NoteInlineStyle, RichNotes};
use std::{collections::VecDeque, ops::Range};

type TypingState = (Vec<NoteInlineStyle>, Option<NoteBlockStyle>);

struct Edit {
    start: usize,
    before: String,
    after: String,
    before_formatting: RichNotes,
    after_formatting: RichNotes,
    before_typing: Option<TypingState>,
    after_typing: Option<TypingState>,
}

#[derive(Default)]
pub(super) struct History {
    undo: VecDeque<Edit>,
    redo: Vec<Edit>,
}

impl History {
    pub fn record(
        &mut self,
        content: &str,
        range: &Range<usize>,
        text: &str,
        before_formatting: RichNotes,
        after_formatting: RichNotes,
    ) {
        self.push(Edit {
            start: range.start,
            before: content[range.clone()].to_owned(),
            after: text.to_owned(),
            before_formatting,
            after_formatting,
            before_typing: None,
            after_typing: None,
        });
    }

    pub fn record_formatting(
        &mut self,
        cursor: usize,
        before_formatting: RichNotes,
        after_formatting: RichNotes,
        before_typing: TypingState,
        after_typing: TypingState,
    ) {
        self.push(Edit {
            start: cursor,
            before: String::new(),
            after: String::new(),
            before_formatting,
            after_formatting,
            before_typing: Some(before_typing),
            after_typing: Some(after_typing),
        });
    }

    fn push(&mut self, edit: Edit) {
        if edit.before == edit.after
            && edit.before_formatting == edit.after_formatting
            && edit.before_typing == edit.after_typing
        {
            return;
        }
        self.redo.clear();
        // Keep history bounded even when pasting a complete imported transcript.
        let mut bytes = edit.before.len()
            + edit.after.len()
            + estimate(&edit.before_formatting)
            + estimate(&edit.after_formatting);
        if bytes > 2 * 1024 * 1024 {
            self.undo.clear();
            return;
        }
        let retained = self
            .undo
            .iter()
            .rev()
            .take(127)
            .take_while(|edit| {
                bytes += edit.before.len() + edit.after.len();
                bytes += estimate(&edit.before_formatting) + estimate(&edit.after_formatting);
                bytes <= 2 * 1024 * 1024
            })
            .count();
        self.undo.drain(..self.undo.len() - retained);
        self.undo.push_back(edit);
    }

    pub fn record_typing_change(
        &mut self,
        cursor: usize,
        formatting: &RichNotes,
        before: TypingState,
        after: TypingState,
    ) {
        if before == after {
            return;
        }
        self.record_formatting(
            cursor,
            formatting.clone(),
            formatting.clone(),
            before,
            after,
        );
    }

    pub fn undo(
        &mut self,
        value: &mut String,
        formatting: &mut RichNotes,
        typing: &mut TypingState,
    ) -> Option<usize> {
        let edit = self.undo.pop_back()?;
        value.replace_range(edit.start..edit.start + edit.after.len(), &edit.before);
        *formatting = edit.before_formatting.clone();
        if let Some(state) = &edit.before_typing {
            *typing = state.clone();
        }
        let cursor = edit.start + edit.before.len();
        self.redo.push(edit);
        Some(cursor)
    }

    pub fn redo(
        &mut self,
        value: &mut String,
        formatting: &mut RichNotes,
        typing: &mut TypingState,
    ) -> Option<usize> {
        let edit = self.redo.pop()?;
        value.replace_range(edit.start..edit.start + edit.before.len(), &edit.after);
        *formatting = edit.after_formatting.clone();
        if let Some(state) = &edit.after_typing {
            *typing = state.clone();
        }
        let cursor = edit.start + edit.after.len();
        self.undo.push_back(edit);
        Some(cursor)
    }
}

fn estimate(formatting: &RichNotes) -> usize {
    std::mem::size_of_val(formatting)
        + formatting.spans.len() * std::mem::size_of::<localscribe_notebook::NoteSpan>()
        + formatting.blocks.len() * std::mem::size_of::<localscribe_notebook::NoteBlock>()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn undo_and_redo_preserve_multiline_unicode_and_discard_superseded_edits() {
        let mut history = History::default();
        let mut formatting = RichNotes::default();
        let mut typing = (Vec::new(), None);
        let mut text = String::from("a🙂\nb");
        history.record(&text, &(1..5), "é", formatting.clone(), formatting.clone());
        text.replace_range(1..5, "é");
        assert_eq!(
            history.undo(&mut text, &mut formatting, &mut typing),
            Some(5)
        );
        assert_eq!(text, "a🙂\nb");
        assert_eq!(
            history.redo(&mut text, &mut formatting, &mut typing),
            Some(3)
        );
        assert_eq!(text, "aé\nb");
        history.undo(&mut text, &mut formatting, &mut typing);
        history.record(&text, &(0..1), "x", formatting.clone(), formatting.clone());
        text.replace_range(0..1, "x");
        assert_eq!(history.redo(&mut text, &mut formatting, &mut typing), None);
    }

    #[test]
    fn formatting_only_changes_are_undoable_and_redoable() {
        use localscribe_notebook::{NoteInlineStyle, NoteSpan};
        let mut history = History::default();
        let text = String::from("🙂 note");
        let plain = RichNotes::default();
        let formatted = RichNotes {
            spans: vec![NoteSpan {
                start: 0,
                end: 4,
                style: NoteInlineStyle::Bold,
            }],
            ..RichNotes::default()
        };
        let mut typing = (Vec::new(), None);
        history.record(&text, &(4..4), "", plain.clone(), formatted.clone());
        let mut current = formatted;
        assert_eq!(
            history.undo(&mut text.clone(), &mut current, &mut typing),
            Some(4)
        );
        assert_eq!(current, plain);
        assert_eq!(
            history.redo(&mut text.clone(), &mut current, &mut typing),
            Some(4)
        );
        assert_eq!(current.spans.len(), 1);
    }

    #[test]
    fn empty_caret_formatting_state_is_undoable() {
        use localscribe_notebook::NoteInlineStyle;
        let mut history = History::default();
        let formatting = RichNotes::default();
        let before = (Vec::new(), None);
        let after = (vec![NoteInlineStyle::Bold], None);
        history.record_typing_change(0, &formatting, before.clone(), after.clone());
        let mut current = after;
        let mut text = String::new();
        assert_eq!(
            history.undo(&mut text, &mut RichNotes::default(), &mut current),
            Some(0)
        );
        assert_eq!(current, before);
        assert_eq!(
            history.redo(&mut text, &mut RichNotes::default(), &mut current),
            Some(0)
        );
        assert_eq!(current.0, vec![NoteInlineStyle::Bold]);
    }

    #[test]
    fn one_selected_formatting_gesture_restores_document_and_typing_state_together() {
        use localscribe_notebook::{NoteInlineStyle, NoteSpan};
        let text = "🙂 notes".to_owned();
        let plain = RichNotes::default();
        let bold = RichNotes {
            spans: vec![NoteSpan {
                start: 0,
                end: 4,
                style: NoteInlineStyle::Bold,
            }],
            ..RichNotes::default()
        };
        let before_typing = (Vec::new(), None);
        let after_typing = (vec![NoteInlineStyle::Bold], None);
        let mut history = History::default();
        history.record_formatting(
            0,
            plain.clone(),
            bold.clone(),
            before_typing.clone(),
            after_typing.clone(),
        );
        let mut current_text = text.clone();
        let mut current_formatting = bold;
        let mut current_typing = after_typing;
        assert_eq!(
            history.undo(
                &mut current_text,
                &mut current_formatting,
                &mut current_typing,
            ),
            Some(0)
        );
        assert_eq!(current_text, text);
        assert_eq!(current_formatting, plain);
        assert_eq!(current_typing, before_typing);
        assert_eq!(
            history.redo(
                &mut current_text,
                &mut current_formatting,
                &mut current_typing,
            ),
            Some(0)
        );
        assert_eq!(current_formatting.spans.len(), 1);
        assert_eq!(current_typing.0, vec![NoteInlineStyle::Bold]);
    }

    #[test]
    fn empty_line_block_style_and_typing_state_undo_as_one_edit() {
        use localscribe_notebook::{NoteBlock, NoteBlockStyle};
        let plain = RichNotes::default();
        let title = RichNotes {
            blocks: vec![NoteBlock {
                start: 0,
                end: 0,
                style: NoteBlockStyle::Title,
            }],
            ..RichNotes::default()
        };
        let before_typing = (Vec::new(), None);
        let after_typing = (Vec::new(), Some(NoteBlockStyle::Title));
        let mut history = History::default();
        history.record_formatting(
            0,
            plain.clone(),
            title.clone(),
            before_typing.clone(),
            after_typing.clone(),
        );
        let mut text = String::new();
        let mut formatting = title;
        let mut typing = after_typing;
        assert_eq!(
            history.undo(&mut text, &mut formatting, &mut typing),
            Some(0)
        );
        assert_eq!(formatting, plain);
        assert_eq!(typing, before_typing);
        assert_eq!(
            history.redo(&mut text, &mut formatting, &mut typing),
            Some(0)
        );
        assert_eq!(formatting.blocks.len(), 1);
        assert_eq!(typing.1, Some(NoteBlockStyle::Title));
    }
}
