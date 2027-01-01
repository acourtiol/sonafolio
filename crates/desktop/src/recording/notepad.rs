use super::*;
use gpui::Subscription;
use serde::{Deserialize, Serialize};
use sonafolio_notebook::RichNotes;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Read, Write},
    sync::{Mutex, atomic::AtomicU64},
};

const MAX_NOTE_UNITS: usize = 100_000;
const MAX_DRAFT_BYTES: u64 = 32 * 1024 * 1024;
// Legacy drafts are UTF-8 text. This prefix distinguishes the envelope from any literal note.
const RICH_DRAFT_HEADER: &[u8] = b"\x89SonafolioNotes\n";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct DraftDocument<Text, Formatting> {
    schema_version: u8,
    notes: Text,
    notes_rich: Formatting,
}

fn check_note_length(text: &str) -> io::Result<()> {
    if text.encode_utf16().count() > MAX_NOTE_UNITS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The saved notepad is too large.",
        ));
    }
    Ok(())
}

struct DraftFile {
    path: PathBuf,
    previous: String,
    previous_formatting: sonafolio_notebook::RichNotes,
}

impl DraftFile {
    fn load(path: PathBuf) -> io::Result<Self> {
        let (previous, previous_formatting) = read_draft(&path)?;
        Ok(Self {
            path,
            previous,
            previous_formatting,
        })
    }

    fn save(&mut self, text: &str, formatting: &sonafolio_notebook::RichNotes) -> io::Result<()> {
        check_note_length(text)?;
        formatting.validate(text)?;
        if self.previous == text && self.previous_formatting == *formatting {
            return Ok(());
        }
        let dir = self
            .path
            .parent()
            .ok_or_else(|| io::Error::other("Missing settings directory"))?;
        fs::create_dir_all(dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.path.with_extension("lock"))?;
        lock.lock()?;
        if read_draft(&self.path)? != (self.previous.clone(), self.previous_formatting.clone()) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Another window changed the saved notepad. Your text remains in this window.",
            ));
        }
        if text.is_empty() && formatting.spans.is_empty() && formatting.blocks.is_empty() {
            match fs::remove_file(&self.path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                result => result?,
            }
        } else {
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            {
                let mut writer = BufWriter::new(file.as_file_mut());
                writer.write_all(RICH_DRAFT_HEADER)?;
                serde_json::to_writer(
                    &mut writer,
                    &DraftDocument {
                        schema_version: 1,
                        notes: text,
                        notes_rich: formatting,
                    },
                )?;
                writer.flush()?;
            }
            if file.as_file().metadata()?.len() > MAX_DRAFT_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "The saved notepad is too large.",
                ));
            }
            file.as_file().sync_all()?;
            file.persist(&self.path).map_err(|e| e.error)?;
        }
        self.previous.clear();
        self.previous.push_str(text);
        self.previous_formatting = formatting.clone();
        Ok(())
    }
}

fn read_draft(path: &Path) -> io::Result<(String, sonafolio_notebook::RichNotes)> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok((String::new(), Default::default()));
        }
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(MAX_DRAFT_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_DRAFT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The saved notepad is too large.",
        ));
    }
    let (text, formatting) = match bytes.strip_prefix(RICH_DRAFT_HEADER) {
        Some(json) => {
            let saved: DraftDocument<String, RichNotes> = serde_json::from_slice(json)?;
            if saved.schema_version != 1 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Unsupported saved notepad version.",
                ));
            }
            (saved.notes, saved.notes_rich)
        }
        None => (
            String::from_utf8(bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
            RichNotes::default(),
        ),
    };
    check_note_length(&text)?;
    formatting.validate(&text)?;
    Ok((text, formatting))
}

pub(super) struct CapturePad {
    input: Entity<MultilineTextInput>,
    text: String,
    formatting: sonafolio_notebook::RichNotes,
    saved: Option<Arc<Mutex<DraftFile>>>,
    pending: Option<Task<()>>,
    generation: Arc<AtomicU64>,
    status: String,
    _observer: Subscription,
}

impl CapturePad {
    pub(super) fn text_to_mark<'a>(&self, cx: &'a Context<Reader>) -> &'a str {
        self.input.read(cx).selected_text_or_line()
    }

    pub(super) fn suggested_title(&self) -> Option<String> {
        suggested_title(&self.text)
    }
    pub(super) fn set_recording_layout(&self, live: bool, cx: &mut Context<Reader>) {
        self.input.update(cx, |input, cx| {
            input.set_fill_editor(live, cx);
        });
    }

    pub(super) fn render(
        &self,
        actions: Option<AnyElement>,
        marker_editor: Option<AnyElement>,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let l = language(cx);
        div()
            .flex_grow(1.)
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .id("capture-pad-heading")
                            .role(Role::Heading)
                            .aria_level(3)
                            .map(crate::typography::section)
                            .child(l.text("private-notepad")),
                    )
                    .children(actions),
            )
            .children(marker_editor)
            .child(super::super::notebook_actions::note_formatting_toolbar(
                self.input.clone(),
                cx,
            ))
            .child(self.input.clone())
            .when(!self.status.is_empty(), |p| {
                p.child(
                    div()
                        .id("capture-pad-status")
                        .role(Role::Status)
                        .text_sm()
                        .child(self.status.clone()),
                )
            })
    }

    // On a normal close, finish any debounced edit before the process exits.
    fn persist(&self) -> io::Result<()> {
        if let Some(saved) = &self.saved {
            saved
                .lock()
                .map_err(|_| io::Error::other("Could not save the notepad."))?
                .save(&self.text, &self.formatting)?;
        }
        Ok(())
    }
}

fn suggested_title(notes: &str) -> Option<String> {
    let first = notes.lines().map(str::trim).find(|line| !line.is_empty())?;
    let first = first
        .strip_prefix("- [ ] ")
        .or_else(|| first.strip_prefix("- [x] "))
        .or_else(|| first.strip_prefix("- "))
        .or_else(|| first.strip_prefix("* "))
        .or_else(|| first.strip_prefix("1. "))
        .unwrap_or_else(|| first.trim_start_matches(['#', ' ']))
        .trim();
    let first = first
        .strip_prefix("**")
        .and_then(|text| text.strip_suffix("**"))
        .unwrap_or(first)
        .trim();
    if !first.chars().any(char::is_alphanumeric) {
        return None;
    }
    let printable: String = first
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let normalized = printable.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(
        normalized
            .chars()
            .take(120)
            .collect::<String>()
            .trim_end()
            .to_owned(),
    )
}

pub(super) fn abbreviated_title(title: &str) -> String {
    let mut chars = title.chars();
    let prefix: String = chars.by_ref().take(48).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

fn is_untitled_recording(book: &sonafolio_notebook::Notebook) -> bool {
    is_generated_recording_title(
        &book.id,
        &book.title,
        book.started_at_utc.as_deref(),
        book.utc_offset_minutes,
        book.recovered,
    )
}

fn is_generated_recording_title(
    id: &str,
    title: &str,
    started_at: Option<&str>,
    offset_minutes: i32,
    recovered: bool,
) -> bool {
    use chrono::{DateTime, FixedOffset};
    if !id.contains("_Manual_recording-") {
        return false;
    }
    let Some(started) = started_at.and_then(|value| DateTime::parse_from_rfc3339(value).ok())
    else {
        return false;
    };
    let Some(offset) = offset_minutes
        .checked_mul(60)
        .and_then(FixedOffset::east_opt)
    else {
        return false;
    };
    let local = started.with_timezone(&offset);
    // Older versions separated the date with a middle dot. Check the original
    // spelling without modifying a title the user may have chosen.
    let Some(date) = title
        .strip_prefix("Recording · ")
        .or_else(|| title.strip_prefix("Recording "))
    else {
        return false;
    };
    let regular = local.format("%Y-%m-%d %H:%M").to_string();
    let recovered_title = format!(
        "{} UTC",
        started.with_timezone(&chrono::Utc).format("%Y-%m-%d %H:%M")
    );
    date == regular || (recovered && date == recovered_title)
}

impl Drop for CapturePad {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.pending.take();
        let _ = self.persist();
    }
}

impl Reader {
    pub(crate) fn render_title_suggestion(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        use gpui::prelude::*;
        let book = self.notebook.as_ref()?;
        let path = self.local_path.as_ref()?;
        if !is_untitled_recording(book) {
            return None;
        }
        let preview = self.overview_preview.as_ref()?;
        if !preview.loaded
            || preview.load_error
            || &preview.path != path
            || preview.version != book.active_version
        {
            return None;
        }
        let title = ["Decision", "Action"]
            .into_iter()
            .find_map(|kind| {
                preview
                    .moments
                    .iter()
                    .filter(|moment| moment.kind == kind)
                    .find_map(|moment| suggested_title(&moment.text))
            })
            .or_else(|| {
                book.transcript
                    .iter()
                    .filter(|row| !row.marker)
                    .find_map(|row| suggested_title(&row.text))
            })
            .or_else(|| suggested_title(&book.notes))?;
        let shown = abbreviated_title(&title);
        let label = language(cx).message("suggested-title", &[("shown", (shown).to_string())]);
        let original = book.title.clone();
        Some(
            super::super::button(
                "review-title-suggestion",
                label,
                move |reader, cx| {
                    reader.open_details_editor_with_suggestion(
                        Some((original.clone(), title.clone())),
                        cx,
                    );
                },
                cx,
            )
            .into_any_element(),
        )
    }

    pub(crate) fn open_calendar_recording(
        &mut self,
        title: &str,
        notes: &str,
        series_id: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.loading || self.recording.busy_with_audio() || self.editing_notebook() {
            return false;
        }
        self.show_recording_from_link(Some(title), cx);
        self.recording.pending_calendar_series_id = series_id.map(str::to_owned);
        if !self.recording.visible
            || !self.recording.is_configuring()
            || !matches!(self.recording.setup, super::AudioSetup::Record)
        {
            return false;
        }
        self.prepare_capture_pad(cx);
        if let Some(pad) = &self.recording.notepad
            && !pad
                .input
                .update(cx, |input, c| input.append_paragraph(notes, c))
        {
            self.status = language(cx)
                .text("your-notepad-is-full-the-meeting-brief")
                .into();
            cx.notify();
            return false;
        }
        cx.notify();
        true
    }

    pub(super) fn prepare_capture_pad(&mut self, cx: &mut Context<Self>) {
        if self.recording.notepad.is_some() {
            return;
        }
        let local = super::super::preferences::preference_file()
            .and_then(|path| Some(path.parent()?.join("meeting-draft.txt")));
        let mut status = String::new();
        let saved = local.and_then(|path| match DraftFile::load(path) {
            Ok(file) => Some(file),
            Err(error) => {
                status = error.to_string();
                None
            }
        });
        let initial = saved
            .as_ref()
            .map(|s| s.previous.clone())
            .unwrap_or_default();
        let initial_formatting = saved
            .as_ref()
            .map(|s| s.previous_formatting.clone())
            .unwrap_or_default();
        let placeholder = language(cx).text("write-an-agenda-or-your-own-meeting");
        let input = cx.new(|cx| {
            MultilineTextInput::with_rich_value(
                cx.focus_handle(),
                placeholder,
                &initial,
                initial_formatting.clone(),
            )
            .with_height(gpui::px(138.))
            .with_limit(MAX_NOTE_UNITS)
        });
        let observer = cx.observe(&input, |reader, entity, cx| {
            let text = entity.read(cx).value().to_owned();
            let formatting = entity.read(cx).formatting().clone();
            reader.capture_pad_changed(text, formatting, cx);
        });
        self.recording.notepad = Some(CapturePad {
            input,
            text: initial,
            formatting: initial_formatting,
            saved: saved.map(|s| Arc::new(Mutex::new(s))),
            pending: None,
            generation: Arc::default(),
            status,
            _observer: observer,
        });
    }

    fn capture_pad_changed(
        &mut self,
        text: String,
        formatting: sonafolio_notebook::RichNotes,
        cx: &mut Context<Self>,
    ) {
        let Some(pad) = self.recording.notepad.as_mut() else {
            return;
        };
        if text == pad.text && formatting == pad.formatting {
            return;
        }
        pad.text.clone_from(&text);
        pad.formatting = formatting.clone();
        let recording_error = self
            .recording
            .active
            .as_ref()
            .and_then(|active| active.set_private_rich_notes(&text, &formatting).err())
            .map(|error| error.to_string());
        if let Some(message) = &recording_error {
            pad.status.clone_from(message);
        }
        let Some(saved) = pad.saved.clone() else {
            cx.notify();
            return;
        };
        let generation = Arc::clone(&pad.generation);
        let id = generation.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        pad.pending = Some(cx.spawn(async move |reader, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(350))
                .await;
            let current = Arc::clone(&generation);
            let result = cx
                .background_spawn(async move {
                    let mut file = saved
                        .lock()
                        .map_err(|_| io::Error::other("Could not save the notepad."))?;
                    if current.load(Ordering::SeqCst) == id {
                        file.save(&text, &formatting)?;
                    }
                    Ok::<_, io::Error>(())
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                if let Some(pad) = reader.recording.notepad.as_mut()
                    && Arc::ptr_eq(&generation, &pad.generation)
                    && generation.load(Ordering::SeqCst) == id
                {
                    pad.status = match result {
                        Err(error) => error.to_string(),
                        Ok(()) => recording_error
                            .unwrap_or_else(|| language(cx).text("saved-on-this-computer").into()),
                    };
                    cx.notify();
                }
            });
        }));
    }

    pub(crate) fn prepare_companion_notes(&mut self, cx: &mut Context<Self>) {
        self.prepare_capture_pad(cx);
    }

    pub(crate) fn companion_note_input(&self) -> Option<Entity<MultilineTextInput>> {
        self.recording.notepad.as_ref().map(|pad| pad.input.clone())
    }

    pub(crate) fn apply_companion_note(
        &mut self,
        before: &str,
        after: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(input) = self.companion_note_input() else {
            return false;
        };
        let result = input.update(cx, |input, cx| input.apply_external_edit(before, after, cx));
        if result {
            let input = input.read(cx);
            self.capture_pad_changed(input.value().to_owned(), input.formatting().clone(), cx);
        }
        result
    }

    pub(super) fn sync_capture_notes(&mut self, cx: &mut Context<Self>) {
        if let (Some(active), Some(pad)) = (&self.recording.active, &self.recording.notepad)
            && let Err(error) = active
                .set_private_rich_notes(pad.input.read(cx).value(), pad.input.read(cx).formatting())
        {
            self.status = error.to_string();
        }
    }

    pub(super) fn preserve_capture_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(pad) = &mut self.recording.notepad {
            pad.generation.fetch_add(1, Ordering::SeqCst);
            pad.pending.take();
            if let Err(error) = pad.persist() {
                pad.status = error.to_string();
                self.status.clone_from(&pad.status);
                self.recording.visible = true;
            }
            cx.notify();
        }
    }

    pub(super) fn finish_capture_notes(
        &mut self,
        stored: &str,
        stored_formatting: Option<&sonafolio_notebook::RichNotes>,
        cx: &mut Context<Self>,
    ) {
        if let Some(pad) = &self.recording.notepad
            && pad.input.read(cx).value() == stored
            && sonafolio_notebook::RichNotes::option_eq(
                Some(pad.input.read(cx).formatting()),
                stored_formatting,
            )
            && let Some(mut pad) = self.recording.notepad.take()
        {
            pad.generation.fetch_add(1, Ordering::SeqCst);
            pad.pending.take();
            pad.text.clear();
            pad.formatting = sonafolio_notebook::RichNotes::default();
            // Removing the draft is safe only once the completed notebook contains the same text.
            if let Err(error) = pad.persist() {
                self.status = error.to_string();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn note_title_suggestion_uses_only_meaningful_first_line() {
        assert_eq!(
            suggested_title("\n# Product sync\nPrivate details"),
            Some("Product sync".into())
        );
        assert_eq!(suggested_title("\n --- \nActual notes"), None);
        assert_eq!(suggested_title("   \n"), None);
        assert_eq!(
            suggested_title("Plan\tfor\0Friday"),
            Some("Plan for Friday".into())
        );
        assert_eq!(suggested_title(&"a".repeat(130)).unwrap().len(), 120);
    }

    #[test]
    fn suggestions_only_target_the_generated_ad_hoc_title() {
        let id = "2026-12-03_0900_Manual_recording-abc";
        let start = Some("2026-12-03T09:00:00Z");
        assert!(is_generated_recording_title(
            id,
            "Recording · 2026-12-03 10:00",
            start,
            60,
            false
        ));
        assert!(is_generated_recording_title(
            id,
            "Recording · 2026-12-03 09:00 UTC",
            start,
            60,
            true
        ));
        assert!(is_generated_recording_title(
            id,
            "Recording 2026-12-03 10:00",
            start,
            60,
            false
        ));
        assert!(!is_generated_recording_title(
            id, "Planning", start, 60, false
        ));
        assert!(!is_generated_recording_title(
            "calendar-import",
            "Recording 2026-12-03 10:00",
            start,
            60,
            false
        ));
        assert!(!is_generated_recording_title(
            id,
            "Recording 2026-12-03 09:00 UTC",
            start,
            60,
            false
        ));
        assert!(is_generated_recording_title(
            id,
            "Recording 2026-12-03 09:00 UTC",
            start,
            60,
            true
        ));
        assert!(!is_generated_recording_title(
            id,
            "Recording 2026-12-03 10:00",
            None,
            60,
            false
        ));
    }
    #[test]
    fn private_draft_survives_reopen_and_never_overwrites_a_concurrent_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("draft.txt");
        let mut first = DraftFile::load(path.clone()).unwrap();
        let mut other = DraftFile::load(path.clone()).unwrap();
        first
            .save("Préparer\nNext item", &Default::default())
            .unwrap();
        assert_eq!(
            other
                .save("Concurrent notes", &Default::default())
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(
            DraftFile::load(path.clone()).unwrap().previous,
            "Préparer\nNext item"
        );
        first.save("", &Default::default()).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn versioned_draft_round_trips_formatting_and_legacy_markers_as_plain_text() {
        use sonafolio_notebook::{NoteInlineStyle, NoteSpan, RichNotes};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("draft.txt");
        std::fs::write(&path, "# literal **markers**").unwrap();
        let mut draft = DraftFile::load(path.clone()).unwrap();
        assert_eq!(draft.previous, "# literal **markers**");
        assert!(draft.previous_formatting.spans.is_empty());
        let text = "**literal**";
        let formatting = RichNotes {
            spans: vec![NoteSpan {
                start: 0,
                end: text.len(),
                style: NoteInlineStyle::Bold,
            }],
            ..RichNotes::default()
        };
        draft.save(text, &formatting).unwrap();
        let reopened = DraftFile::load(path).unwrap();
        assert_eq!(reopened.previous, text);
        assert_eq!(reopened.previous_formatting, formatting);
        let mut reopened = DraftFile::load(dir.path().join("draft.txt")).unwrap();
        reopened.save("", &RichNotes::default()).unwrap();
        assert!(!dir.path().join("draft.txt").exists());
    }
    #[test]
    fn legacy_json_text_is_literal_and_large_formatted_drafts_reopen() {
        use sonafolio_notebook::{NoteBlock, NoteBlockStyle};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("draft.txt");
        let literal = r#"{"schemaVersion":1,"notes":"user JSON","notesRich":{}}"#;
        fs::write(&path, literal).unwrap();
        let mut draft = DraftFile::load(path.clone()).unwrap();
        assert_eq!(draft.previous, literal);
        let text = "a\n".repeat(12_000);
        let formatting = RichNotes {
            blocks: (0..text.len())
                .step_by(2)
                .map(|start| NoteBlock {
                    start,
                    end: start + 1,
                    style: NoteBlockStyle::Checklist { checked: false },
                })
                .collect(),
            ..RichNotes::default()
        };
        draft.save(&text, &formatting).unwrap();
        assert!(fs::metadata(&path).unwrap().len() > 400_000);
        let recovered = DraftFile::load(path.clone()).unwrap();
        assert_eq!(
            (recovered.previous, recovered.previous_formatting),
            (text, formatting)
        );
        let future = [
            RICH_DRAFT_HEADER,
            br#"{"schemaVersion":2,"notes":"","notesRich":{}}"#,
        ]
        .concat();
        fs::write(&path, future).unwrap();
        assert_eq!(
            read_draft(&path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
