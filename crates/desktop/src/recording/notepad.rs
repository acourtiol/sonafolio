use super::*;
use gpui::Subscription;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    sync::{Mutex, atomic::AtomicU64},
};

const LIMIT: u64 = 400_000;

struct DraftFile {
    path: PathBuf,
    previous: String,
}

impl DraftFile {
    fn load(path: PathBuf) -> io::Result<Self> {
        let previous = read_draft(&path)?;
        Ok(Self { path, previous })
    }

    fn save(&mut self, text: &str) -> io::Result<()> {
        if self.previous == text {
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
        if read_draft(&self.path)? != self.previous {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Another window changed the saved notepad. Your text remains in this window.",
            ));
        }
        if text.is_empty() {
            match fs::remove_file(&self.path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                result => result?,
            }
        } else {
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            file.write_all(text.as_bytes())?;
            file.as_file().sync_all()?;
            file.persist(&self.path).map_err(|e| e.error)?;
        }
        self.previous.clear();
        self.previous.push_str(text);
        Ok(())
    }
}

fn read_draft(path: &Path) -> io::Result<String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(error) => return Err(error),
    };
    let mut buffer = String::new();
    file.take(LIMIT + 1).read_to_string(&mut buffer)?;
    if buffer.len() as u64 > LIMIT || buffer.encode_utf16().count() > 100_000 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The saved notepad is too large.",
        ));
    }
    Ok(buffer)
}

pub(super) struct CapturePad {
    input: Entity<MultilineTextInput>,
    text: String,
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
    pub(super) fn render(&self, cx: &Context<Reader>) -> impl IntoElement {
        let l = language(cx);
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_lg()
                    .child(l.pick("Private notepad", "Notes privées")),
            )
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
                .save(&self.text)?;
        }
        Ok(())
    }
}

fn suggested_title(notes: &str) -> Option<String> {
    let first = notes.lines().map(str::trim).find(|line| !line.is_empty())?;
    let first = first.trim_start_matches(['#', '-', '*', ' ']).trim();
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

fn is_untitled_recording(book: &localscribe_notebook::Notebook) -> bool {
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
    let regular = format!("Recording · {}", local.format("%Y-%m-%d %H:%M"));
    let recovered_title = format!(
        "Recording · {} UTC",
        started.with_timezone(&chrono::Utc).format("%Y-%m-%d %H:%M")
    );
    title == regular || (recovered && title == recovered_title)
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
        let label = language(cx).pick(
            format!("Suggested title · {shown}"),
            format!("Titre suggéré · {shown}"),
        );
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
        cx: &mut Context<Self>,
    ) -> bool {
        if self.loading || self.recording.busy_with_audio() || self.editing_notebook() {
            return false;
        }
        self.show_recording_from_link(Some(title), cx);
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
                .pick(
                    "Your notepad is full. The meeting brief is saved in Agenda.",
                    "Votre bloc-notes est plein. La fiche de préparation reste dans l’agenda.",
                )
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
        let placeholder = language(cx).pick(
            "Write an agenda or your own meeting notes…",
            "Saisissez un ordre du jour ou vos notes de réunion…",
        );
        let input = cx.new(|cx| {
            MultilineTextInput::with_value(cx.focus_handle(), placeholder, &initial)
                .with_height(gpui::px(138.))
                .with_limit(100_000)
        });
        let observer = cx.observe(&input, |reader, entity, cx| {
            let text = entity.read(cx).value().to_owned();
            reader.capture_pad_changed(text, cx);
        });
        self.recording.notepad = Some(CapturePad {
            input,
            text: initial,
            saved: saved.map(|s| Arc::new(Mutex::new(s))),
            pending: None,
            generation: Arc::default(),
            status,
            _observer: observer,
        });
    }

    fn capture_pad_changed(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(pad) = self.recording.notepad.as_mut() else {
            return;
        };
        if text == pad.text {
            return;
        }
        pad.text.clone_from(&text);
        let recording_error = self
            .recording
            .active
            .as_ref()
            .and_then(|active| active.set_private_notes(&text).err())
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
                        file.save(&text)?;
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
                        Ok(()) => recording_error.unwrap_or_else(|| {
                            language(cx)
                                .pick("Saved on this computer", "Enregistré sur cet ordinateur")
                                .into()
                        }),
                    };
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn sync_capture_notes(&mut self, cx: &mut Context<Self>) {
        if let (Some(active), Some(pad)) = (&self.recording.active, &self.recording.notepad)
            && let Err(error) = active.set_private_notes(pad.input.read(cx).value())
        {
            self.status = error.to_string();
        }
    }

    pub(super) fn finish_capture_notes(&mut self, stored: &str, cx: &mut Context<Self>) {
        if let Some(pad) = &self.recording.notepad
            && pad.input.read(cx).value() == stored
            && let Some(mut pad) = self.recording.notepad.take()
        {
            pad.generation.fetch_add(1, Ordering::SeqCst);
            pad.pending.take();
            pad.text.clear();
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
        assert!(!is_generated_recording_title(
            id, "Planning", start, 60, false
        ));
        assert!(!is_generated_recording_title(
            "calendar-import",
            "Recording · 2026-12-03 10:00",
            start,
            60,
            false
        ));
        assert!(!is_generated_recording_title(
            id,
            "Recording · 2026-12-03 09:00 UTC",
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
        assert!(!is_generated_recording_title(
            id,
            "Recording · 2026-12-03 10:00",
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
        first.save("Préparer\nNext item").unwrap();
        assert_eq!(
            other.save("Concurrent notes").unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(
            DraftFile::load(path.clone()).unwrap().previous,
            "Préparer\nNext item"
        );
        first.save("").unwrap();
        assert!(!path.exists());
    }
}
