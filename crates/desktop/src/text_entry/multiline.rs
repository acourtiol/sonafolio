//! Native, wrapped multiline text input for longer notes.
//!
//! This is separate from `TextEntry` so existing compact fields keep their
//! single-line behavior. Text and selection offsets remain UTF-8 internally;
//! the platform IME contract remains UTF-16.
use super::{Copy, Cut, Paste, SelectAll, utf8_to_utf16, utf16_to_utf8};
use crate::appearance::colors;
use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable, FontStyle, FontWeight,
    GlobalElementId, KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PaintQuad, Pixels, Point, ScrollEvent, ShapedLine, Style, TextAlign, TextRun,
    UTF16Selection, UnderlineStyle, Window, WrappedLine, actions, div, fill, point, prelude::*, px,
    relative, size,
};
use sonafolio_notebook::{NoteBlockStyle, NoteInlineStyle, RichNotes};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

actions!(
    multiline_entry,
    [
        Backspace,
        Delete,
        Left,
        Right,
        Up,
        Down,
        Newline,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        Home,
        End,
        Undo,
        Redo,
        Bold,
        Italic,
        Underline
    ]
);

pub fn bind_keys(cx: &mut App) {
    let rich_notes = Some("MultilineTextInput && rich_notes");
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, Some("MultilineTextInput")),
        KeyBinding::new("delete", Delete, Some("MultilineTextInput")),
        KeyBinding::new("left", Left, Some("MultilineTextInput")),
        KeyBinding::new("right", Right, Some("MultilineTextInput")),
        KeyBinding::new("up", Up, Some("MultilineTextInput")),
        KeyBinding::new("down", Down, Some("MultilineTextInput")),
        KeyBinding::new("enter", Newline, Some("MultilineTextInput")),
        KeyBinding::new("shift-left", SelectLeft, Some("MultilineTextInput")),
        KeyBinding::new("shift-right", SelectRight, Some("MultilineTextInput")),
        KeyBinding::new("shift-up", SelectUp, Some("MultilineTextInput")),
        KeyBinding::new("shift-down", SelectDown, Some("MultilineTextInput")),
        KeyBinding::new("home", Home, Some("MultilineTextInput")),
        KeyBinding::new("end", End, Some("MultilineTextInput")),
        KeyBinding::new("cmd-a", SelectAll, Some("MultilineTextInput")),
        KeyBinding::new("ctrl-a", SelectAll, Some("MultilineTextInput")),
        KeyBinding::new("cmd-v", Paste, Some("MultilineTextInput")),
        KeyBinding::new("ctrl-v", Paste, Some("MultilineTextInput")),
        KeyBinding::new("cmd-c", Copy, Some("MultilineTextInput")),
        KeyBinding::new("ctrl-c", Copy, Some("MultilineTextInput")),
        KeyBinding::new("cmd-x", Cut, Some("MultilineTextInput")),
        KeyBinding::new("ctrl-x", Cut, Some("MultilineTextInput")),
        KeyBinding::new("cmd-z", Undo, Some("MultilineTextInput")),
        KeyBinding::new("ctrl-z", Undo, Some("MultilineTextInput")),
        KeyBinding::new("cmd-shift-z", Redo, Some("MultilineTextInput")),
        KeyBinding::new("ctrl-shift-z", Redo, Some("MultilineTextInput")),
        KeyBinding::new("ctrl-y", Redo, Some("MultilineTextInput")),
        KeyBinding::new("cmd-b", Bold, rich_notes),
        KeyBinding::new("ctrl-b", Bold, rich_notes),
        KeyBinding::new("cmd-i", Italic, rich_notes),
        KeyBinding::new("ctrl-i", Italic, rich_notes),
        KeyBinding::new("cmd-u", Underline, rich_notes),
        KeyBinding::new("ctrl-u", Underline, rich_notes),
    ]);
}

pub struct MultilineTextInput {
    focus_handle: FocusHandle,
    content: String,
    max_utf16: Option<usize>,
    preferred_height: Option<Pixels>,
    fill_editor: bool,
    limit_hit: bool,
    history: super::history::History,
    placeholder: String,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    layouts: Vec<WrappedLine>,
    line_starts: Vec<usize>,
    last_bounds: Option<Bounds<Pixels>>,
    last_line_height: Pixels,
    scroll: Pixels,
    is_selecting: bool,
    formatting: RichNotes,
    typing_styles: Vec<NoteInlineStyle>,
    typing_block: Option<NoteBlockStyle>,
    rich_editing: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormattedNoteKind {
    Title,
    Heading,
    Subheading,
    Paragraph,
    Bulleted,
    Numbered(usize),
    Checklist,
    Checked,
    Spacer,
}

pub struct FormattedNoteBlock {
    pub kind: FormattedNoteKind,
    pub segments: Vec<FormattedNoteSegment>,
}

pub struct FormattedNoteSegment {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

impl MultilineTextInput {
    pub fn new(focus_handle: FocusHandle, placeholder: impl Into<String>) -> Self {
        Self::with_value(focus_handle, placeholder, "")
    }

    pub fn with_value(
        focus_handle: FocusHandle,
        placeholder: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        Self::with_formatting(
            focus_handle,
            placeholder,
            value,
            RichNotes::default(),
            false,
        )
    }

    pub fn with_rich_value(
        focus_handle: FocusHandle,
        placeholder: impl Into<String>,
        value: impl Into<String>,
        formatting: RichNotes,
    ) -> Self {
        Self::with_formatting(focus_handle, placeholder, value, formatting, true)
    }

    fn with_formatting(
        focus_handle: FocusHandle,
        placeholder: impl Into<String>,
        value: impl Into<String>,
        formatting: RichNotes,
        rich_editing: bool,
    ) -> Self {
        let content = normalize_newlines(&value.into());
        let end = content.len();
        let formatting = if formatting.validate(&content).is_ok() {
            formatting
        } else {
            RichNotes::default()
        };
        Self {
            // GPUI takes tab eligibility from the tracked handle.
            focus_handle: focus_handle.tab_stop(true),
            content,
            max_utf16: None,
            preferred_height: None,
            fill_editor: false,
            limit_hit: false,
            history: Default::default(),
            placeholder: placeholder.into(),
            selected_range: end..end,
            selection_reversed: false,
            marked_range: None,
            layouts: Vec::new(),
            line_starts: Vec::new(),
            last_bounds: None,
            last_line_height: px(20.),
            scroll: px(0.),
            is_selecting: false,
            formatting,
            typing_styles: Vec::new(),
            typing_block: None,
            rich_editing,
        }
    }

    pub fn with_height(mut self, height: Pixels) -> Self {
        self.preferred_height = Some(height);
        self
    }

    fn content_height(&self, window: &Window) -> Pixels {
        self.preferred_height.map_or(px(216.), |h| {
            h.min(window.viewport_size().height * 0.26).max(px(36.))
        })
    }

    pub(crate) fn set_fill_editor(&mut self, fill: bool, cx: &mut Context<Self>) {
        self.fill_editor = fill;
        cx.notify();
    }

    pub fn with_limit(mut self, max_utf16: usize) -> Self {
        self.max_utf16 = Some(max_utf16);
        self
    }

    fn edit_content(&mut self, range: &Range<usize>, text: &str, cx: &mut Context<Self>) -> bool {
        self.limit_hit = self
            .max_utf16
            .is_some_and(|limit| !replacement_fits(&self.content, range, text, limit));
        if self.limit_hit {
            cx.notify();
            return false;
        }
        let before_content = self.content.clone();
        let before_formatting = self.formatting.clone();
        self.formatting.replace_range(range.start, range.end, text);
        self.content.replace_range(range.clone(), text);
        if !text.is_empty() {
            let inserted_end = range.start + text.len();
            for style in self.typing_styles.clone() {
                self.formatting
                    .toggle_inline(range.start, inserted_end, style, &self.content);
            }
            if let Some(style) = self.typing_block {
                let already_applied = self.formatting.blocks.iter().any(|block| {
                    block.start <= range.start && block.end >= inserted_end && block.style == style
                });
                if !already_applied {
                    self.formatting
                        .set_block(range.start, inserted_end, style, &self.content);
                }
            }
        }
        self.history.record(
            &before_content,
            range,
            text,
            before_formatting,
            self.formatting.clone(),
        );
        true
    }

    pub fn value(&self) -> &str {
        &self.content
    }

    pub fn formatting(&self) -> &RichNotes {
        &self.formatting
    }

    pub fn selected_text_or_line(&self) -> &str {
        selected_text_or_line(&self.content, &self.selected_range)
    }

    pub(crate) fn apply_external_edit(
        &mut self,
        before: &str,
        after: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.content != before || self.marked_range.is_some() {
            return false;
        }
        let start = before
            .chars()
            .zip(after.chars())
            .take_while(|(a, b)| a == b)
            .map(|(value, _)| value.len_utf8())
            .sum::<usize>();
        let end = before[start..]
            .chars()
            .rev()
            .zip(after[start..].chars().rev())
            .take_while(|(a, b)| a == b)
            .map(|(value, _)| value.len_utf8())
            .sum::<usize>();
        if !self.edit_content(
            &(start..before.len() - end),
            &after[start..after.len() - end],
            cx,
        ) {
            return false;
        }
        let caret = self
            .content
            .floor_char_boundary(self.selected_range.end.min(self.content.len()));
        self.selected_range = caret..caret;
        cx.notify();
        true
    }

    pub fn append_paragraph(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let text = normalize_newlines(text);
        if text.is_empty() || self.content.ends_with(&text) {
            return true;
        }
        let addition = if self.content.is_empty() {
            text
        } else {
            format!("\n\n{text}")
        };
        let end = self.content.len();
        if !self.edit_content(&(end..end), &addition, cx) {
            return false;
        }
        let end = self.content.len();
        self.selected_range = end..end;
        self.marked_range = None;
        self.selection_reversed = false;
        cx.notify();
        true
    }

    /// Apply inline formatting to the selection or current line without adding markup to text.
    pub fn format_inline(&mut self, style: NoteInlineStyle, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let cursor = self.cursor();
            let before = (self.typing_styles.clone(), self.typing_block);
            let active =
                self.typing_styles.contains(&style)
                    || self.formatting.spans.iter().any(|span| {
                        span.style == style && span.start < cursor && cursor <= span.end
                    });
            self.typing_styles.retain(|candidate| *candidate != style);
            if !active {
                self.typing_styles.push(style);
            }
            self.history.record_typing_change(
                cursor,
                &self.formatting,
                before,
                (self.typing_styles.clone(), self.typing_block),
            );
            cx.notify();
            return;
        }
        let selection = self.selected_range.clone();
        let before_typing = (self.typing_styles.clone(), self.typing_block);
        let before = self.formatting.clone();
        self.formatting
            .toggle_inline(selection.start, selection.end, style, &self.content);
        let enabled = self.formatting.spans.iter().any(|span| {
            span.style == style && span.start <= selection.start && span.end >= selection.end
        });
        self.typing_styles.retain(|candidate| *candidate != style);
        if enabled {
            self.typing_styles.push(style);
        }
        self.history.record_formatting(
            selection.start,
            before,
            self.formatting.clone(),
            before_typing,
            (self.typing_styles.clone(), self.typing_block),
        );
        cx.notify();
    }

    /// Apply a paragraph style without adding characters to the plain-text note.
    pub fn toggle_block(&mut self, style: NoteBlockStyle, cx: &mut Context<Self>) {
        let range = if self.selected_range.is_empty() {
            self.cursor()..self.cursor()
        } else {
            self.selected_range.clone()
        };
        let start = self.physical_line_start(range.start);
        let end = self.physical_line_end(range.end);
        if start == end {
            let before = self.formatting.clone();
            let before_typing = (self.typing_styles.clone(), self.typing_block);
            self.formatting.set_block(start, end, style, &self.content);
            self.typing_block = Some(style);
            self.history.record_formatting(
                start,
                before,
                self.formatting.clone(),
                before_typing,
                (self.typing_styles.clone(), self.typing_block),
            );
            cx.notify();
            return;
        }
        let before_typing = (self.typing_styles.clone(), self.typing_block);
        let before = self.formatting.clone();
        self.formatting.set_block(start, end, style, &self.content);
        self.typing_block = self
            .formatting
            .blocks
            .iter()
            .any(|block| block.start <= start && block.end >= end && block.style == style)
            .then_some(style);
        self.history.record_formatting(
            start,
            before,
            self.formatting.clone(),
            before_typing,
            (self.typing_styles.clone(), self.typing_block),
        );
        cx.notify();
    }

    pub fn toggle_checklist_state(&mut self, cx: &mut Context<Self>) {
        let cursor = self.cursor();
        let start = self.physical_line_start(cursor);
        let end = self.physical_line_end(cursor);
        if start == end {
            let before = self.formatting.clone();
            let before_typing = (self.typing_styles.clone(), self.typing_block);
            self.formatting.set_block(
                start,
                end,
                NoteBlockStyle::Checklist { checked: false },
                &self.content,
            );
            self.typing_block = Some(NoteBlockStyle::Checklist { checked: false });
            self.history.record_formatting(
                start,
                before,
                self.formatting.clone(),
                before_typing,
                (self.typing_styles.clone(), self.typing_block),
            );
            cx.notify();
            return;
        }
        let checked = self
            .formatting
            .blocks
            .iter()
            .find(|block| block.start <= cursor && cursor <= block.end)
            .is_some_and(|block| {
                matches!(block.style, NoteBlockStyle::Checklist { checked: false })
            });
        let before = self.formatting.clone();
        let before_typing = (self.typing_styles.clone(), self.typing_block);
        self.formatting.set_block(
            start,
            end,
            NoteBlockStyle::Checklist { checked },
            &self.content,
        );
        self.typing_block = Some(NoteBlockStyle::Checklist { checked });
        self.history.record_formatting(
            start,
            before,
            self.formatting.clone(),
            before_typing,
            (self.typing_styles.clone(), self.typing_block),
        );
        cx.notify();
    }

    pub fn formatted_note(text: &str, formatting: Option<&RichNotes>) -> Vec<FormattedNoteBlock> {
        let Some(formatting) = formatting.filter(|formatting| formatting.validate(text).is_ok())
        else {
            return text
                .split('\n')
                .map(|line| FormattedNoteBlock {
                    kind: if line.is_empty() {
                        FormattedNoteKind::Spacer
                    } else {
                        FormattedNoteKind::Paragraph
                    },
                    segments: vec![FormattedNoteSegment {
                        text: line.to_owned(),
                        bold: false,
                        italic: false,
                        underline: false,
                    }],
                })
                .collect();
        };
        let mut blocks = Vec::new();
        let mut start = 0;
        for line in text.split('\n') {
            let end = start + line.len();
            let style = formatting
                .blocks
                .iter()
                .find(|block| block.start == start && block.end == end)
                .map(|block| block.style)
                .unwrap_or(NoteBlockStyle::Paragraph);
            let kind = match style {
                NoteBlockStyle::Paragraph => FormattedNoteKind::Paragraph,
                NoteBlockStyle::Title => FormattedNoteKind::Title,
                NoteBlockStyle::Heading => FormattedNoteKind::Heading,
                NoteBlockStyle::Subheading => FormattedNoteKind::Subheading,
                NoteBlockStyle::Bulleted => FormattedNoteKind::Bulleted,
                NoteBlockStyle::Numbered { number } => FormattedNoteKind::Numbered(number),
                NoteBlockStyle::Checklist { checked: false } => FormattedNoteKind::Checklist,
                NoteBlockStyle::Checklist { checked: true } => FormattedNoteKind::Checked,
            };
            let mut boundaries = vec![start, end];
            for span in &formatting.spans {
                if span.start < end && span.end > start {
                    boundaries.extend([span.start.max(start), span.end.min(end)]);
                }
            }
            boundaries.sort_unstable();
            boundaries.dedup();
            let segments = boundaries
                .windows(2)
                .filter(|range| range[0] < range[1])
                .map(|range| {
                    let active = formatting
                        .spans
                        .iter()
                        .filter(|span| span.start <= range[0] && span.end >= range[1]);
                    let mut bold = false;
                    let mut italic = false;
                    let mut underline = false;
                    for span in active {
                        match span.style {
                            NoteInlineStyle::Bold => bold = true,
                            NoteInlineStyle::Italic => italic = true,
                            NoteInlineStyle::Underline => underline = true,
                        }
                    }
                    FormattedNoteSegment {
                        text: text[range[0]..range[1]].to_owned(),
                        bold,
                        italic,
                        underline,
                    }
                })
                .collect();
            blocks.push(FormattedNoteBlock { kind, segments });
            start = end.saturating_add(1);
        }
        blocks
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.content.clear();
        self.formatting = RichNotes::default();
        self.typing_styles.clear();
        self.typing_block = None;
        self.history = Default::default();
        self.limit_hit = false;
        self.selected_range = 0..0;
        self.marked_range = None;
        self.selection_reversed = false;
        self.scroll = px(0.);
        cx.notify();
    }

    fn restore_edit(&mut self, cursor: usize, window: &Window, cx: &mut Context<Self>) {
        self.selected_range = cursor..cursor;
        self.selection_reversed = false;
        self.marked_range = None;
        self.limit_hit = false;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn undo(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        let mut typing = (self.typing_styles.clone(), self.typing_block);
        if let Some(cursor) =
            self.history
                .undo(&mut self.content, &mut self.formatting, &mut typing)
        {
            self.typing_styles = typing.0;
            self.typing_block = typing.1;
            self.restore_edit(cursor, window, cx);
        }
    }

    fn redo(&mut self, _: &Redo, window: &mut Window, cx: &mut Context<Self>) {
        let mut typing = (self.typing_styles.clone(), self.typing_block);
        if let Some(cursor) =
            self.history
                .redo(&mut self.content, &mut self.formatting, &mut typing)
        {
            self.typing_styles = typing.0;
            self.typing_block = typing.1;
            self.restore_edit(cursor, window, cx);
        }
    }

    fn bold(&mut self, _: &Bold, _: &mut Window, cx: &mut Context<Self>) {
        self.format_inline(NoteInlineStyle::Bold, cx);
    }

    fn italic(&mut self, _: &Italic, _: &mut Window, cx: &mut Context<Self>) {
        self.format_inline(NoteInlineStyle::Italic, cx);
    }

    fn underline(&mut self, _: &Underline, _: &mut Window, cx: &mut Context<Self>) {
        self.format_inline(NoteInlineStyle::Underline, cx);
    }

    fn cursor(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }
    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(i, _)| (i < offset).then_some(i))
            .unwrap_or(0)
    }
    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(i, _)| (i > offset).then_some(i))
            .unwrap_or(self.content.len())
    }
    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        utf8_to_utf16(&self.content, range.start)..utf8_to_utf16(&self.content, range.end)
    }
    fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        utf16_to_utf8(&self.content, range.start)..utf16_to_utf8(&self.content, range.end)
    }
    fn notify_selection(&self, window: &Window, cx: &mut Context<Self>) {
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }
    fn move_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        let offset = self
            .content
            .floor_char_boundary(offset.min(self.content.len()));
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        self.sync_typing_attributes(offset);
        self.notify_selection(window, cx);
    }
    fn sync_typing_attributes(&mut self, offset: usize) {
        self.typing_styles = self
            .formatting
            .spans
            .iter()
            .filter(|span| span.start < offset && offset <= span.end)
            .map(|span| span.style)
            .collect();
        self.typing_styles.sort_by_key(|style| *style as u8);
        self.typing_styles.dedup();
        self.typing_block = self
            .formatting
            .blocks
            .iter()
            .find(|block| block.start <= offset && offset <= block.end)
            .map(|block| block.style);
    }
    fn select_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        let offset = self
            .content
            .floor_char_boundary(offset.min(self.content.len()));
        if self.selection_reversed {
            self.selected_range.start = offset;
        } else {
            self.selected_range.end = offset;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        self.notify_selection(window, cx);
    }
    fn replace(&mut self, inserted: &str, window: &Window, cx: &mut Context<Self>) {
        let range = self
            .marked_range
            .clone()
            .unwrap_or_else(|| self.selected_range.clone());
        let inserted = normalize_newlines(inserted);
        if !self.edit_content(&range, &inserted, cx) {
            return;
        }
        let end = range.start + inserted.len();
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }
    fn physical_line_start(&self, offset: usize) -> usize {
        self.content[..offset.min(self.content.len())]
            .rfind('\n')
            .map_or(0, |i| i + 1)
    }
    fn physical_line_end(&self, offset: usize) -> usize {
        self.content[offset.min(self.content.len())..]
            .find('\n')
            .map_or(self.content.len(), |i| offset + i)
    }
    fn vertical_move(&self, offset: usize, delta: isize) -> usize {
        if self.layouts.is_empty() {
            let start = self.physical_line_start(offset);
            let end = self.physical_line_end(offset);
            return if delta < 0 { start } else { end };
        }
        let line_height = self.last_line_height;
        let Some(ix) = self
            .line_starts
            .iter()
            .enumerate()
            .rev()
            .find(|(_, start)| **start <= offset)
            .map(|(ix, _)| ix)
        else {
            return 0;
        };
        let line = &self.layouts[ix];
        let start = self.line_starts[ix];
        let local = offset.saturating_sub(start).min(line.len());
        let Some(position) = line.position_for_index(local, line_height) else {
            return offset;
        };
        let (target_ix, target_y) = if delta < 0 {
            if position.y >= line_height {
                (ix, position.y - line_height)
            } else if ix > 0 {
                let prev = &self.layouts[ix - 1];
                (
                    ix - 1,
                    (prev.size(line_height).height - line_height).max(px(0.)),
                )
            } else {
                return 0;
            }
        } else if position.y + line_height < line.size(line_height).height {
            (ix, position.y + line_height)
        } else if ix + 1 < self.layouts.len() {
            (ix + 1, px(0.))
        } else {
            return self.content.len();
        };
        let target = &self.layouts[target_ix];
        let local_target = target
            .closest_index_for_position(point(position.x, target_y), line_height)
            .unwrap_or(target.len());
        self.content.floor_char_boundary(
            (self.line_starts[target_ix] + local_target).min(self.content.len()),
        )
    }
    fn position_for_offset(&self, offset: usize) -> Option<(Point<Pixels>, Pixels)> {
        let line_height = self.last_line_height;
        let ix = self
            .line_starts
            .iter()
            .enumerate()
            .rev()
            .find(|(_, start)| **start <= offset)
            .map(|(ix, _)| ix)?;
        let line = self.layouts.get(ix)?;
        let local = offset.saturating_sub(self.line_starts[ix]).min(line.len());
        let top: Pixels = self
            .layouts
            .iter()
            .take(ix)
            .map(|line| line.size(line_height).height)
            .sum();
        let mut position = line.position_for_index(local, line_height)?;
        position.x += self.visual_indent(offset);
        Some((position, top))
    }
    fn visual_indent(&self, offset: usize) -> Pixels {
        if self.formatting.blocks.iter().any(|block| {
            block.start <= offset
                && offset <= block.end
                && matches!(
                    block.style,
                    NoteBlockStyle::Bulleted
                        | NoteBlockStyle::Numbered { .. }
                        | NoteBlockStyle::Checklist { .. }
                )
        }) {
            px(20.)
        } else {
            px(0.)
        }
    }
    fn index_for_mouse(&self, position: Point<Pixels>) -> usize {
        let Some(bounds) = &self.last_bounds else {
            return 0;
        };
        let line_height = self.last_line_height;
        let local_y = position.y - bounds.top() + self.scroll;
        let mut top = px(0.);
        let mut physical_ix = 0;
        for (ix, layout) in self.layouts.iter().enumerate() {
            let height = layout.size(line_height).height;
            if local_y < top + height || ix + 1 == self.layouts.len() {
                physical_ix = ix;
                break;
            }
            top += height;
        }
        let Some(layout) = self.layouts.get(physical_ix) else {
            return self.content.len();
        };
        let indent = self
            .line_starts
            .get(physical_ix)
            .copied()
            .map_or(px(0.), |offset| self.visual_indent(offset));
        let local = layout
            .closest_index_for_position(
                point(position.x - bounds.left() - px(12.) - indent, local_y - top),
                line_height,
            )
            .unwrap_or(layout.len());
        let start = self
            .line_starts
            .get(physical_ix)
            .copied()
            .unwrap_or(self.content.len());
        self.content
            .floor_char_boundary((start + local).min(self.content.len()))
    }
    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let previous = self.previous_boundary(self.cursor());
            if previous == self.cursor() {
                return;
            }
            self.selected_range = previous..self.cursor();
        }
        self.replace("", window, cx);
    }
    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let next = self.next_boundary(self.cursor());
            if next == self.cursor() {
                return;
            }
            self.selected_range = self.cursor()..next;
        }
        self.replace("", window, cx);
    }
    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(
            if self.selected_range.is_empty() {
                self.previous_boundary(self.cursor())
            } else {
                self.selected_range.start
            },
            window,
            cx,
        );
    }
    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(
            if self.selected_range.is_empty() {
                self.next_boundary(self.cursor())
            } else {
                self.selected_range.end
            },
            window,
            cx,
        );
    }
    fn up(&mut self, _: &Up, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.vertical_move(self.cursor(), -1), window, cx);
    }
    fn down(&mut self, _: &Down, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.vertical_move(self.cursor(), 1), window, cx);
    }
    fn newline(&mut self, _: &Newline, window: &mut Window, cx: &mut Context<Self>) {
        let before_typing = (self.typing_styles.clone(), self.typing_block);
        let cursor = self.cursor();
        let line_start = self.physical_line_start(cursor);
        let line_end = self.physical_line_end(cursor);
        let line_is_empty = self.content[line_start..line_end].trim().is_empty();
        let current_style = self
            .formatting
            .blocks
            .iter()
            .find(|block| block.start <= cursor && cursor <= block.end)
            .map(|block| block.style);
        let continuation = match current_style {
            Some(NoteBlockStyle::Bulleted) if !line_is_empty => Some(NoteBlockStyle::Bulleted),
            Some(NoteBlockStyle::Checklist { checked: _ }) if !line_is_empty => {
                Some(NoteBlockStyle::Checklist { checked: false })
            }
            Some(NoteBlockStyle::Numbered { number }) if !line_is_empty => {
                Some(NoteBlockStyle::Numbered {
                    number: number.saturating_add(1),
                })
            }
            _ => None,
        };
        if line_is_empty
            && matches!(
                current_style,
                Some(NoteBlockStyle::Bulleted)
                    | Some(NoteBlockStyle::Numbered { .. })
                    | Some(NoteBlockStyle::Checklist { .. })
            )
        {
            let before = self.formatting.clone();
            self.formatting.set_block(
                line_start,
                line_end,
                NoteBlockStyle::Paragraph,
                &self.content,
            );
            self.history.record(
                &self.content,
                &(line_start..line_start),
                "",
                before,
                self.formatting.clone(),
            );
        }
        self.replace("\n", window, cx);
        self.typing_block = continuation;
        if let Some(style) = continuation {
            let cursor = self.cursor();
            let before = self.formatting.clone();
            self.formatting
                .set_block(cursor, cursor, style, &self.content);
            self.history.record(
                &self.content,
                &(cursor..cursor),
                "",
                before,
                self.formatting.clone(),
            );
        } else if current_style.is_some() {
            let cursor = self.cursor();
            let end = self.physical_line_end(cursor);
            let before = self.formatting.clone();
            self.formatting
                .set_block(cursor, end, NoteBlockStyle::Paragraph, &self.content);
            self.history.record(
                &self.content,
                &(cursor..cursor),
                "",
                before,
                self.formatting.clone(),
            );
        }
        self.history.record_typing_change(
            self.cursor(),
            &self.formatting,
            before_typing,
            (self.typing_styles.clone(), self.typing_block),
        );
    }
    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor()), window, cx);
    }
    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor()), window, cx);
    }
    fn select_up(&mut self, _: &SelectUp, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.vertical_move(self.cursor(), -1), window, cx);
    }
    fn select_down(&mut self, _: &SelectDown, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.vertical_move(self.cursor(), 1), window, cx);
    }
    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
        self.select_to(self.content.len(), window, cx);
    }
    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.physical_line_start(self.cursor()), window, cx);
    }
    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.physical_line_end(self.cursor()), window, cx);
    }
    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace(&text, window, cx);
        }
    }
    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_owned(),
            ));
        }
    }
    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        self.copy(&Copy, window, cx);
        if !self.selected_range.is_empty() {
            self.replace("", window, cx);
        }
    }
    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.is_selecting = true;
        window.request_virtual_keyboard();
        let index = self.index_for_mouse(event.position);
        if event.modifiers.shift {
            self.select_to(index, window, cx);
        } else {
            self.move_to(index, window, cx);
        }
    }
    fn mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }
    fn mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse(event.position), window, cx);
        }
    }
    fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(self.last_line_height);
        self.scroll = (self.scroll - delta.y).max(px(0.));
        cx.notify();
    }
}

fn replacement_fits(content: &str, range: &Range<usize>, inserted: &str, limit: usize) -> bool {
    if content.len() - range.len() + inserted.len() <= limit {
        return true;
    }
    let removed = content[range.clone()].encode_utf16().count();
    let added = inserted.encode_utf16().count();
    added <= removed || content.encode_utf16().count() - removed + added <= limit
}

fn selected_text_or_line<'a>(content: &'a str, selection: &Range<usize>) -> &'a str {
    if !selection.is_empty() {
        return content[selection.clone()].trim();
    }
    let before = &content[..selection.start];
    let after = &content[selection.start..];
    let start = before.rfind('\n').map_or(0, |index| index + 1);
    let end = selection.start + after.find('\n').unwrap_or(after.len());
    content[start..end].trim()
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

impl EntityInputHandler for MultilineTextInput {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range);
        let actual_range = self.range_to_utf16(&range);
        *actual = Some(actual_range);
        Some(self.content[range].to_owned())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }
    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_range = self.range_from_utf16(&range);
        self.selection_reversed = false;
        self.notify_selection(window, cx);
    }
    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.content.encode_utf16().count())
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_range.as_ref().map(|r| self.range_to_utf16(r))
    }
    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }
    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or(self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        let text = normalize_newlines(text);
        if !self.edit_content(&range, &text, cx) {
            return;
        }
        let cursor = range.start + text.len();
        self.selected_range = cursor..cursor;
        self.selection_reversed = false;
        self.marked_range = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        selected_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or(self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        let text = normalize_newlines(text);
        if !self.edit_content(&range, &text, cx) {
            return;
        }
        self.marked_range = (!text.is_empty()).then_some(range.start..range.start + text.len());
        let base = utf8_to_utf16(&self.content, range.start);
        let inserted_len = text.encode_utf16().count();
        self.selected_range = selected_utf16
            .map(|r| {
                self.range_from_utf16(
                    &(base + r.start.min(inserted_len)..base + r.end.min(inserted_len)),
                )
            })
            .unwrap_or_else(|| range.start + text.len()..range.start + text.len());
        self.selection_reversed = false;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let utf8 = self.range_from_utf16(&range);
        let (position, top) = self.position_for_offset(utf8.start)?;
        Some(Bounds::new(
            point(
                bounds.left() + px(12.) + position.x,
                bounds.top() + top + position.y - self.scroll,
            ),
            size(px(1.), self.last_line_height),
        ))
    }
    fn selection_bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        let range = self.range_from_utf16(&range);
        if range.is_empty() {
            let Some((position, top)) = self.position_for_offset(range.start) else {
                return Vec::new();
            };
            return vec![Bounds::new(
                point(
                    bounds.left() + px(12.) + position.x,
                    bounds.top() + top + position.y - self.scroll,
                ),
                size(px(1.), self.last_line_height),
            )];
        }
        let mut result = Vec::new();
        let line_height = self.last_line_height;
        let mut line_top = px(0.);
        for (ix, line) in self.layouts.iter().enumerate() {
            let line_start = self.line_starts[ix];
            let from = range.start.max(line_start);
            let to = range.end.min(line_start + line.len());
            if from < to {
                let local_from = from - line_start;
                let local_to = to - line_start;
                let mut row_start = 0;
                for row in 0..=line.wrap_boundaries().len() {
                    let row_end = if row < line.wrap_boundaries().len() {
                        let boundary = line.wrap_boundaries()[row];
                        line.unwrapped_layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix].index
                    } else {
                        line.len()
                    };
                    let a = local_from.max(row_start);
                    let b = local_to.min(row_end);
                    if a < b {
                        let indent = self.visual_indent(line_start + a);
                        let pa = line
                            .position_for_index(a, line_height)
                            .unwrap_or(point(px(0.), line_height * row));
                        let pb = line
                            .position_for_index(b, line_height)
                            .unwrap_or(point(px(0.), line_height * row));
                        result.push(Bounds::from_corners(
                            point(
                                bounds.left() + px(12.) + indent + pa.x,
                                bounds.top() + line_top + pa.y - self.scroll,
                            ),
                            point(
                                bounds.left() + px(12.) + indent + pb.x,
                                bounds.top() + line_top + pa.y + line_height - self.scroll,
                            ),
                        ));
                    }
                    row_start = row_end;
                }
            }
            line_top += line.size(line_height).height;
        }
        result
    }
    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        self.last_bounds?;
        Some(utf8_to_utf16(&self.content, self.index_for_mouse(position)))
    }
}

struct MultilineElement {
    input: Entity<MultilineTextInput>,
}
struct PaintState {
    lines: Vec<WrappedLine>,
    markers: Vec<(ShapedLine, Pixels)>,
    indents: Vec<Pixels>,
    cursor: Option<PaintQuad>,
    selection: Vec<PaintQuad>,
    scroll: Pixels,
    starts: Vec<usize>,
}
impl Element for MultilineElement {
    type RequestLayoutState = ();
    type PrepaintState = PaintState;
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = if self.input.read(cx).fill_editor {
            relative(1.).into()
        } else {
            self.input.read(cx).content_height(window).into()
        };
        (window.request_layout(style, [], cx), ())
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> PaintState {
        let input = self.input.read(cx);
        let style = window.text_style();
        let palette = colors(cx);
        let empty = input.content.is_empty();
        let display = if empty {
            input.placeholder.as_str()
        } else {
            input.content.as_str()
        };
        let color = if empty {
            palette.muted.into()
        } else {
            style.color
        };
        let run = TextRun {
            len: display.len(),
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = if empty {
            vec![run]
        } else {
            let mut boundaries = vec![0, display.len()];
            for span in &input.formatting.spans {
                boundaries.extend([span.start, span.end]);
            }
            for block in &input.formatting.blocks {
                boundaries.extend([block.start, block.end]);
            }
            boundaries.sort_unstable();
            boundaries.dedup();
            boundaries
                .windows(2)
                .filter(|range| range[0] < range[1])
                .map(|range| {
                    let mut styled = run.clone();
                    styled.len = range[1] - range[0];
                    for span in &input.formatting.spans {
                        if span.start <= range[0] && span.end >= range[1] {
                            match span.style {
                                NoteInlineStyle::Bold => styled.font.weight = FontWeight::SEMIBOLD,
                                NoteInlineStyle::Italic => styled.font.style = FontStyle::Italic,
                                NoteInlineStyle::Underline => {
                                    styled.underline = Some(UnderlineStyle {
                                        color: Some(color),
                                        thickness: px(1.),
                                        wavy: false,
                                    });
                                }
                            }
                        }
                    }
                    if let Some(block) = input
                        .formatting
                        .blocks
                        .iter()
                        .find(|block| block.start <= range[0] && block.end >= range[1])
                    {
                        match block.style {
                            NoteBlockStyle::Title => styled.font.weight = FontWeight::BOLD,
                            NoteBlockStyle::Heading => styled.font.weight = FontWeight::SEMIBOLD,
                            NoteBlockStyle::Subheading => styled.font.weight = FontWeight::MEDIUM,
                            _ => {}
                        }
                    }
                    styled
                })
                .collect()
        };
        let lines = window
            .text_system()
            .shape_text(
                display.into(),
                style.font_size.to_pixels(window.rem_size()),
                &runs,
                Some(bounds.size.width - px(44.)),
                None,
            )
            .unwrap_or_default()
            .into_iter()
            .collect::<Vec<_>>();
        let mut starts = Vec::with_capacity(lines.len());
        let mut start = 0;
        for line in &lines {
            starts.push(start);
            start += line.text.len() + usize::from(start + line.text.len() < display.len());
        }
        let line_height = window.line_height();
        let mut marker_lines = Vec::new();
        let mut indents = Vec::with_capacity(lines.len());
        let mut marker_top = px(0.);
        for (index, line) in lines.iter().enumerate() {
            let offset = starts[index];
            let block = input
                .formatting
                .blocks
                .iter()
                .find(|block| block.start <= offset && offset < block.end);
            let marker = block.and_then(|block| {
                if block.start != offset {
                    return None;
                }
                match block.style {
                    NoteBlockStyle::Bulleted => Some("•".to_owned()),
                    NoteBlockStyle::Numbered { number } => Some(format!("{number}.")),
                    NoteBlockStyle::Checklist { checked: false } => Some("☐".to_owned()),
                    NoteBlockStyle::Checklist { checked: true } => Some("☑".to_owned()),
                    _ => None,
                }
            });
            let indent = if block.is_some_and(|block| {
                matches!(
                    block.style,
                    NoteBlockStyle::Bulleted
                        | NoteBlockStyle::Numbered { .. }
                        | NoteBlockStyle::Checklist { .. }
                )
            }) {
                px(20.)
            } else {
                px(0.)
            };
            if let Some(marker) = marker {
                let marker_color = palette.muted.into();
                let marker_run = TextRun {
                    len: marker.len(),
                    font: style.font(),
                    color: marker_color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                marker_lines.push((
                    window.text_system().shape_line(
                        marker.into(),
                        style.font_size.to_pixels(window.rem_size()),
                        &[marker_run],
                        None,
                    ),
                    marker_top,
                ));
            }
            indents.push(indent);
            marker_top += line.size(line_height).height;
        }
        let cursor = input.cursor();
        let cursor_line = starts
            .iter()
            .enumerate()
            .rev()
            .find(|(_, start)| **start <= cursor)
            .map(|(i, _)| i)
            .unwrap_or(0);
        let cursor_local = cursor.saturating_sub(starts.get(cursor_line).copied().unwrap_or(0));
        let cursor_position = lines
            .get(cursor_line)
            .and_then(|line| line.position_for_index(cursor_local, line_height))
            .unwrap_or(point(px(0.), px(0.)));
        let cursor_position = point(
            cursor_position.x + input.visual_indent(cursor),
            cursor_position.y,
        );
        let cursor_top: Pixels = lines
            .iter()
            .take(cursor_line)
            .map(|line| line.size(line_height).height)
            .sum();
        let cursor_quad = input.selected_range.is_empty().then(|| {
            fill(
                Bounds::new(
                    point(
                        bounds.left() + px(12.) + cursor_position.x,
                        bounds.top() + cursor_top + cursor_position.y - input.scroll,
                    ),
                    size(px(1.5), line_height),
                ),
                palette.text,
            )
        });
        let mut selection = Vec::new();
        if !input.selected_range.is_empty() {
            let mut line_top = px(0.);
            for (ix, line) in lines.iter().enumerate() {
                let line_start = starts[ix];
                let line_end = line_start + line.text.len();
                let from = input.selected_range.start.max(line_start);
                let to = input.selected_range.end.min(line_end);
                if from < to {
                    let local_from = from - line_start;
                    let local_to = to - line_start;
                    let mut row_start = 0;
                    for row in 0..=line.wrap_boundaries().len() {
                        let row_end = if row < line.wrap_boundaries().len() {
                            let boundary = line.wrap_boundaries()[row];
                            line.unwrapped_layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix]
                                .index
                        } else {
                            line.len()
                        };
                        let a = local_from.max(row_start);
                        let b = local_to.min(row_end);
                        if a < b {
                            let indent = input.visual_indent(line_start + a);
                            let pa = line
                                .position_for_index(a, line_height)
                                .unwrap_or(point(px(0.), line_height * row));
                            let pb = line
                                .position_for_index(b, line_height)
                                .unwrap_or(point(px(0.), line_height * row));
                            selection.push(fill(
                                Bounds::from_corners(
                                    point(
                                        bounds.left() + px(12.) + indent + pa.x,
                                        bounds.top() + line_top + pa.y - input.scroll,
                                    ),
                                    point(
                                        bounds.left() + px(12.) + indent + pb.x,
                                        bounds.top() + line_top + pa.y + line_height - input.scroll,
                                    ),
                                ),
                                palette.selected,
                            ));
                        }
                        row_start = row_end;
                    }
                }
                let _ = ix;
                line_top += line.size(line_height).height;
            }
        }
        let total_height: Pixels = lines.iter().map(|line| line.size(line_height).height).sum();
        let max_scroll = (total_height - bounds.size.height).max(px(0.));
        let scroll = input.scroll.clamp(px(0.), max_scroll);
        PaintState {
            lines,
            markers: marker_lines,
            indents,
            cursor: cursor_quad,
            selection,
            scroll,
            starts,
        }
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        state: &mut PaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        let line_height = window.line_height();
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for selection in state.selection.drain(..) {
                window.paint_quad(selection);
            }
            for (marker, top) in state.markers.drain(..) {
                let _ = marker.paint(
                    point(bounds.left() + px(12.), bounds.top() + top - state.scroll),
                    line_height,
                    TextAlign::Left,
                    Some(bounds.size.width),
                    window,
                    cx,
                );
            }
            let mut line_top = px(0.);
            for (index, line) in state.lines.iter().enumerate() {
                let _ = line.paint(
                    point(
                        bounds.left() + px(12.) + state.indents[index],
                        bounds.top() + line_top - state.scroll,
                    ),
                    line_height,
                    gpui::TextAlign::Left,
                    Some(bounds),
                    window,
                    cx,
                );
                line_top += line.size(line_height).height;
            }
            if focus.is_focused(window)
                && let Some(cursor) = state.cursor.take()
            {
                window.paint_quad(cursor);
            }
        });
        self.input.update(cx, |input, _| {
            input.layouts = std::mem::take(&mut state.lines);
            input.line_starts = std::mem::take(&mut state.starts);
            input.last_bounds = Some(bounds);
            input.scroll = state.scroll;
            input.last_line_height = line_height;
        });
    }
}

impl Render for MultilineTextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let height = self.content_height(window);
        let accent = colors(cx).accent;
        let focus = self.focus_handle.clone();
        div()
            .id("multiline-text-input")
            .role(gpui::Role::TextInput)
            .aria_label(self.placeholder.clone())
            .when(!self.content.is_empty(), |d| {
                d.aria_value(self.content.clone())
            })
            .key_context(if self.rich_editing {
                "MultilineTextInput rich_notes"
            } else {
                "MultilineTextInput"
            })
            .track_focus(&self.focus_handle)
            .on_a11y_action(gpui::AccessibleAction::Focus, move |_, window, cx| {
                window.focus(&focus, cx)
            })
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_action(cx.listener(Self::newline))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_up))
            .on_action(cx.listener(Self::select_down))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_action(cx.listener(Self::bold))
            .on_action(cx.listener(Self::italic))
            .on_action(cx.listener(Self::underline))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_scroll(cx.listener(Self::scroll))
            .flex_1()
            .min_w_0()
            .when_else(
                self.fill_editor,
                |d| d.min_h(px(136.)).text_size(px(15.)).line_height(px(24.)),
                |d| d.h(height + px(14.)),
            )
            .px_3()
            .py_2()
            .bg(colors(cx).background)
            .border_1()
            .border_color(colors(cx).border)
            .focus_visible(|s| s.border_color(accent))
            .rounded_md()
            .child(
                div()
                    .when_else(self.fill_editor, |d| d.h_full(), |d| d.h(height))
                    .w_full()
                    .child(MultilineElement { input: cx.entity() }),
            )
            .when(self.limit_hit, |d| {
                let max = self.max_utf16.unwrap_or_default();
                let msg = crate::appearance::language(cx).message(
                    "this-edit-exceeds-the-character-limit",
                    &[("max", (max).to_string())],
                );
                d.child(
                    div()
                        .id("edit-character-limit")
                        .role(gpui::Role::Status)
                        .text_sm()
                        .child(msg),
                )
            })
    }
}
impl Focusable for MultilineTextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn marking_a_note_only_uses_the_selection_or_current_line() {
        let text = "Private introduction\n  Décider jeudi.  \nPrivate follow-up\n";
        let decision = text.find("Décider").unwrap();
        let word = text.find("jeudi").unwrap();
        assert_eq!(
            super::selected_text_or_line(text, &(decision..decision)),
            "Décider jeudi."
        );
        assert_eq!(
            super::selected_text_or_line(text, &(word..word + 5)),
            "jeudi"
        );
        assert_eq!(
            super::selected_text_or_line(text, &(text.len()..text.len())),
            ""
        );
    }

    #[test]
    fn formatted_notes_respect_metadata_and_leave_legacy_markers_literal() {
        use sonafolio_notebook::{NoteBlockStyle, NoteInlineStyle, NoteSpan, RichNotes};
        let text = "# Heading\n**Done**";
        let formatting = RichNotes {
            blocks: vec![sonafolio_notebook::NoteBlock {
                start: 0,
                end: 9,
                style: NoteBlockStyle::Title,
            }],
            spans: vec![NoteSpan {
                start: 10,
                end: 18,
                style: NoteInlineStyle::Bold,
            }],
            ..RichNotes::default()
        };
        let blocks = super::MultilineTextInput::formatted_note(text, Some(&formatting));
        assert_eq!(blocks[0].kind, super::FormattedNoteKind::Title);
        assert_eq!(blocks[0].segments[0].text, "# Heading");
        assert_eq!(blocks[1].segments[0].text, "**Done**");
        assert!(blocks[1].segments[0].bold);
        let legacy = super::MultilineTextInput::formatted_note("# **literal**", None);
        assert_eq!(legacy[0].segments[0].text, "# **literal**");
    }

    use super::{normalize_newlines, utf8_to_utf16, utf16_to_utf8};

    #[test]
    fn oversized_paste_and_ime_replacement_preserve_the_previous_draft() {
        let text = "a".repeat(99_998) + "🙂";
        assert!(!super::replacement_fits(
            &text,
            &(text.len()..text.len()),
            "b",
            100_000
        ));
        assert!(super::replacement_fits(
            &text,
            &(99_998..text.len()),
            "éé",
            100_000
        ));
        assert!(!super::replacement_fits(
            &text,
            &(99_998..text.len()),
            "🙂b",
            100_000
        ));
    }

    #[test]
    fn multiline_text_preserves_lines_and_normalizes_platform_newlines() {
        assert_eq!(
            normalize_newlines("first\r\nsecond\rthird"),
            "first\nsecond\nthird"
        );
        assert_eq!(normalize_newlines("one\n\ntwo\n"), "one\n\ntwo\n");
    }

    #[test]
    fn multiline_ime_offsets_round_trip_across_lines_and_non_bmp_characters() {
        let text = "A🙂\n漢字";
        for utf8 in [0, 1, 5, 6, 9, 12] {
            assert_eq!(utf16_to_utf8(text, utf8_to_utf16(text, utf8)), utf8);
        }
        assert_eq!(utf16_to_utf8(text, 2), 5);
    }
}
