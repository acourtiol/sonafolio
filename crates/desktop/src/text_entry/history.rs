//! Byte ranges are boundaries in the editor's normalized UTF-8 string.
use std::{collections::VecDeque, ops::Range};

struct Edit {
    start: usize,
    before: String,
    after: String,
}

#[derive(Default)]
pub(super) struct History {
    undo: VecDeque<Edit>,
    redo: Vec<Edit>,
}

impl History {
    pub fn record(&mut self, content: &str, range: &Range<usize>, text: &str) {
        let before = &content[range.clone()];
        if before == text {
            return;
        }
        self.redo.clear();
        // Keep history bounded even when pasting a complete imported transcript.
        let mut bytes = before.len() + text.len();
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
                bytes <= 2 * 1024 * 1024
            })
            .count();
        self.undo.drain(..self.undo.len() - retained);
        self.undo.push_back(Edit {
            start: range.start,
            before: before.into(),
            after: text.into(),
        });
    }

    pub fn undo(&mut self, value: &mut String) -> Option<usize> {
        let edit = self.undo.pop_back()?;
        value.replace_range(edit.start..edit.start + edit.after.len(), &edit.before);
        let cursor = edit.start + edit.before.len();
        self.redo.push(edit);
        Some(cursor)
    }

    pub fn redo(&mut self, value: &mut String) -> Option<usize> {
        let edit = self.redo.pop()?;
        value.replace_range(edit.start..edit.start + edit.before.len(), &edit.after);
        let cursor = edit.start + edit.after.len();
        self.undo.push_back(edit);
        Some(cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn undo_and_redo_preserve_multiline_unicode_and_discard_superseded_edits() {
        let mut history = History::default();
        let mut text = String::from("a🙂\nb");
        history.record(&text, &(1..5), "é");
        text.replace_range(1..5, "é");
        assert_eq!(history.undo(&mut text), Some(5));
        assert_eq!(text, "a🙂\nb");
        assert_eq!(history.redo(&mut text), Some(3));
        assert_eq!(text, "aé\nb");
        history.undo(&mut text);
        history.record(&text, &(0..1), "x");
        text.replace_range(0..1, "x");
        assert_eq!(history.redo(&mut text), None);
    }
}
