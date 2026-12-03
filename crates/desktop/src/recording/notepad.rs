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

impl Drop for CapturePad {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.pending.take();
        let _ = self.persist();
    }
}

impl Reader {
    pub(crate) fn open_calendar_recording(
        &mut self,
        title: &str,
        notes: &str,
        cx: &mut Context<Self>,
    ) {
        if self.recording.busy_with_audio() || self.editing_notebook() {
            return;
        }
        self.show_recording_from_link(Some(title), cx);
        if !self.recording.visible
            || !self.recording.is_configuring()
            || !matches!(self.recording.setup, super::AudioSetup::Record)
        {
            return;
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
        }
        cx.notify();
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
