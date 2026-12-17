mod collection;
mod containers;
mod notebook_share;
mod pdf;

pub use collection::{CollectionArchiveReport, export_collection_archive};
pub(crate) use notebook_share::validate_optional_file;
pub use notebook_share::{NotebookShareOptions, share_notebook};

use crate::{
    Edits, Metadata, Notebook, Session, Speakers, TranscriptRow, invalid, lock_session, matters,
    read_json, read_optional,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use time::{Duration, OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ExportKind {
    #[default]
    Word,
    Pdf,
    Markdown,
    Text,
    Html,
    SessionArchive,
}

impl ExportKind {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Word => "docx",
            Self::Pdf => "pdf",
            Self::Markdown => "md",
            Self::Text => "txt",
            Self::Html => "html",
            Self::SessionArchive => "zip",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Word => "Word",
            Self::Pdf => "PDF",
            Self::Markdown => "Markdown",
            Self::Text => "Plain text",
            Self::Html => "HTML",
            Self::SessionArchive => "Session archive",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TimestampStyle {
    #[default]
    Elapsed,
    Clock,
    Hidden,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PaperSize {
    #[default]
    A4,
    Letter,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExportOptions {
    pub kind: ExportKind,
    pub timestamps: TimestampStyle,
    pub include_markers: bool,
    pub cadence_ms: u64,
    pub include_summary: bool,
    pub paper: PaperSize,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            kind: ExportKind::default(),
            timestamps: TimestampStyle::default(),
            include_markers: true,
            cadence_ms: 0,
            include_summary: false,
            paper: PaperSize::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExcerptRange {
    pub from_ms: u64,
    pub to_ms: u64,
}

/// A selected source-timed moment from one finalized notebook.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MomentSelection {
    pub session: PathBuf,
    pub moment_id: String,
}

/// A prepared transcript line used by the same review and export content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedTranscriptLine {
    elapsed_ms: u64,
    speaker: String,
    text: String,
}

impl PreparedTranscriptLine {
    pub fn elapsed_ms(&self) -> u64 {
        self.elapsed_ms
    }
    pub fn speaker(&self) -> &str {
        &self.speaker
    }
    pub fn text(&self) -> &str {
        &self.text
    }
}

/// An immutable transcript clip prepared once for review and export.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedMomentClip {
    session: PathBuf,
    session_id: String,
    title: String,
    started_at_utc: Option<String>,
    moment_id: String,
    elapsed_ms: u64,
    kind: String,
    text: String,
    from_ms: u64,
    to_ms: u64,
    transcript: Vec<PreparedTranscriptLine>,
}

impl PreparedMomentClip {
    pub fn session_path(&self) -> &Path {
        &self.session
    }
    pub fn session_id(&self) -> &str {
        &self.session_id
    }
    pub fn title(&self) -> &str {
        &self.title
    }
    pub fn started_at_utc(&self) -> Option<&str> {
        self.started_at_utc.as_deref()
    }
    pub fn moment_id(&self) -> &str {
        &self.moment_id
    }
    pub fn elapsed_ms(&self) -> u64 {
        self.elapsed_ms
    }
    pub fn kind(&self) -> &str {
        &self.kind
    }
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn context_bounds(&self) -> (u64, u64) {
        (self.from_ms, self.to_ms)
    }
    pub fn transcript(&self) -> &[PreparedTranscriptLine] {
        &self.transcript
    }
}

/// Prepare the exact transcript context shown during review for selected moments.
/// Each clip contains a 30-second window centered on the source moment where possible.
pub fn prepare_moment_selection(
    selection: &[MomentSelection],
    cancelled: &AtomicBool,
) -> io::Result<Vec<PreparedMomentClip>> {
    check_cancelled(cancelled)?;
    if selection.is_empty() {
        return Err(invalid("Select at least one meeting moment."));
    }
    let mut groups = std::collections::BTreeMap::<PathBuf, Vec<(usize, String)>>::new();
    let mut unique = BTreeSet::new();
    for (index, selected) in selection.iter().enumerate() {
        check_cancelled(cancelled)?;
        let session = selected.session.canonicalize()?;
        if unique.insert((session.clone(), selected.moment_id.clone())) {
            groups
                .entry(session)
                .or_default()
                .push((index, selected.moment_id.clone()));
        }
    }
    let mut prepared = vec![None; selection.len()];
    for (session, group) in groups {
        check_cancelled(cancelled)?;
        let _lock = match crate::lock_session(&session) {
            Ok(lock) => Some(lock),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
                ) =>
            {
                None
            }
            Err(error) => return Err(error),
        };
        let annotations = Notebook::read_annotations(&session)?;
        let notebook = Notebook::open_transcript(&session)?;
        let duration = notebook
            .transcript
            .iter()
            .map(|row| row.end_ms)
            .max()
            .unwrap_or(0)
            .max(notebook.duration_ms);
        for (index, moment_id) in group {
            check_cancelled(cancelled)?;
            let moment = annotations
                .entries
                .iter()
                .find(|moment| moment.id == moment_id)
                .ok_or_else(|| invalid("A selected moment is no longer available."))?;
            let center = moment.elapsed_ms.min(duration);
            let from_ms = center.saturating_sub(15_000);
            let to_ms = center.saturating_add(15_000).min(duration);
            let transcript = notebook
                .transcript
                .iter()
                .filter(|row| !row.marker && row.start_ms < to_ms && row.end_ms > from_ms)
                .map(|row| PreparedTranscriptLine {
                    elapsed_ms: row.start_ms,
                    speaker: row.label.clone(),
                    text: row.text.clone(),
                })
                .collect();
            prepared[index] = Some(PreparedMomentClip {
                session: session.clone(),
                session_id: notebook.id.clone(),
                title: notebook.title.clone(),
                started_at_utc: notebook.started_at_utc.clone(),
                moment_id: moment.id.clone(),
                elapsed_ms: moment.elapsed_ms,
                kind: moment.kind.clone(),
                text: moment.text.clone(),
                from_ms,
                to_ms,
                transcript,
            });
        }
    }
    let clips = prepared.into_iter().flatten().collect::<Vec<_>>();
    if clips.is_empty() {
        return Err(invalid("Select at least one meeting moment."));
    }
    Ok(clips)
}

/// Save the exact prepared selection as Markdown. Audio and private notes are not included.
pub fn export_prepared_moment_clips(
    clips: &[PreparedMomentClip],
    destination: &Path,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    check_cancelled(cancelled)?;
    if clips.is_empty() {
        return Err(invalid("Select at least one meeting moment."));
    }
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .canonicalize()?;
    let filename = destination
        .file_name()
        .ok_or_else(|| invalid("Choose an export filename."))?;
    let destination = parent.join(filename);
    for clip in clips {
        let session = clip.session.canonicalize()?;
        if parent.starts_with(&session) {
            return Err(invalid(
                "Choose an export destination outside the notebook folders.",
            ));
        }
    }
    if destination.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "An export with this name already exists.",
        ));
    }
    let mut temporary = tempfile::NamedTempFile::new_in(&parent)?;
    write_prepared_moment_clips(clips, temporary.as_file_mut(), cancelled)?;
    temporary.as_file().sync_all()?;
    check_cancelled(cancelled)?;
    temporary
        .persist_noclobber(destination)
        .map_err(|error| error.error)?;
    Ok(())
}

/// Write the reviewed Markdown content, for inclusion in another export container.
pub fn write_prepared_moment_clips(
    clips: &[PreparedMomentClip],
    writer: &mut impl Write,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    check_cancelled(cancelled)?;
    if clips.is_empty() {
        return Err(invalid("Select at least one meeting moment."));
    }
    writeln!(writer, "# Selected meeting moments\n")?;
    writeln!(
        writer,
        "Transcript excerpts centered on each selected moment. Private notes are not included.\n"
    )?;
    for clip in clips {
        check_cancelled(cancelled)?;
        writeln!(writer, "## {}\n", clip_markdown_text(&clip.title))?;
        writeln!(
            writer,
            "- Meeting ID: `{}`",
            clip_markdown_text(&clip.session_id)
        )?;
        if let Some(started) = &clip.started_at_utc {
            writeln!(writer, "- Started: {}", clip_markdown_text(started))?;
        }
        writeln!(
            writer,
            "\n### {} · {}\n\n{}\n",
            elapsed_stamp(clip.elapsed_ms),
            clip_markdown_text(&clip.kind),
            clip_markdown_text(&clip.text)
        )?;
        writeln!(
            writer,
            "#### Transcript context · {}–{}\n",
            elapsed_stamp(clip.from_ms),
            elapsed_stamp(clip.to_ms)
        )?;
        if clip.transcript.is_empty() {
            writeln!(
                writer,
                "No transcript lines are available in this time window.\n"
            )?;
        } else {
            for line in &clip.transcript {
                writeln!(
                    writer,
                    "- **{} · {}** {}",
                    elapsed_stamp(line.elapsed_ms),
                    clip_markdown_text(&line.speaker),
                    clip_markdown_text(&line.text)
                )?;
            }
            writeln!(writer)?;
        }
    }
    Ok(())
}

struct ExportDocument {
    title: String,
    running_head: String,
    metadata: Vec<String>,
    banner: Option<String>,
    summary: Vec<String>,
    disclaimer: String,
    lines: Vec<ExportLine>,
    paper: PaperSize,
    paragraphs: Vec<String>,
}

struct ExportLine {
    speaker: Option<String>,
    stamp: Option<String>,
    continued: bool,
    text: String,
}

struct Turn<'a> {
    rows: &'a [TranscriptRow],
    end_ms: u64,
}

impl Turn<'_> {
    fn first(&self) -> &TranscriptRow {
        &self.rows[0]
    }

    fn overlaps(&self, range: ExcerptRange) -> bool {
        let start = self.first().start_ms;
        if self.end_ms > start {
            start < range.to_ms && self.end_ms > range.from_ms
        } else {
            start >= range.from_ms && start < range.to_ms
        }
    }
}

const EXCERPT_NOTICE: &str = "EXCERPT · This document contains part of the transcript.";
const ASR_NOTICE: &str = "This transcript was generated by automated speech recognition and may contain errors. It is not a certified record.";
const EDITED_NOTICE: &str = "This transcript was generated by automated speech recognition and includes human edits. It may contain errors and is not a certified record.";

pub fn export_session(
    session: &Path,
    version: &str,
    destination: &Path,
    options: ExportOptions,
    excerpt: Option<ExcerptRange>,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    check_cancelled(cancelled)?;
    if options.kind == ExportKind::Html {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "HTML is available for reviewed minutes only.",
        ));
    }
    let session = session.canonicalize()?;
    let (parent, destination) = session_export_destination(&session, destination)?;
    let _lock = lock_export_session(&session)?;
    let mut temporary = tempfile::NamedTempFile::new_in(&parent)?;
    if options.kind == ExportKind::SessionArchive {
        if excerpt.is_some() {
            return Err(invalid(
                "An excerpt requires Word, Markdown, or plain text.",
            ));
        }
        let record: Session = read_json(&session.join("session.json"))?;
        if record.id.is_empty() || !(1..=4).contains(&record.schema_version) {
            return Err(invalid("Unsupported session format."));
        }
        containers::write_session_archive(temporary.as_file_mut(), &session, cancelled)?;
    } else {
        let notebook = Notebook::open_version(&session, version)?;
        let document = build_document(&session, &notebook, options, excerpt)?;
        check_cancelled(cancelled)?;
        match options.kind {
            ExportKind::Word => {
                containers::write_docx(temporary.as_file_mut(), &document, cancelled)?
            }
            ExportKind::Pdf => pdf::write_pdf(temporary.as_file_mut(), &document, cancelled)?,
            ExportKind::Markdown | ExportKind::Text => {
                write_reading_copy(temporary.as_file_mut(), &document, options.kind, cancelled)?;
            }
            ExportKind::Html => unreachable!("reviewed HTML requires a minutes selection"),
            ExportKind::SessionArchive => {
                unreachable!("archive is handled before building the document")
            }
        }
    }
    temporary.as_file().sync_all()?;
    check_cancelled(cancelled)?;
    temporary
        .persist_noclobber(destination)
        .map_err(|error| error.error)?;
    Ok(())
}

/// Copy a retained track byte for byte to a new file outside the notebook.
pub fn export_audio_track(
    session: &Path,
    filename: &str,
    destination: &Path,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    check_cancelled(cancelled)?;
    let session = session.canonicalize()?;
    let (parent, destination) = session_export_destination(&session, destination)?;
    let _lock = lock_export_session(&session)?;
    let descriptor = session.join("session.json");
    validate_optional_file(&session, &descriptor, u64::MAX)?;
    let record: Session = read_json(&descriptor)?;
    if record.id.is_empty() || !(1..=4).contains(&record.schema_version) {
        return Err(invalid("Unsupported session format."));
    }
    if record.ended_at_utc.is_none() {
        return Err(invalid("This recording has not finished."));
    }
    let source = record
        .retained_audio_paths(&session)
        .into_iter()
        .find(|path| path.file_name().and_then(|name| name.to_str()) == Some(filename))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Audio track was not retained."))?;
    let mut temporary = tempfile::NamedTempFile::new_in(&parent)?;
    containers::copy_retained_track(temporary.as_file_mut(), &session, &source, cancelled)?;
    temporary.as_file().sync_all()?;
    check_cancelled(cancelled)?;
    temporary
        .persist_noclobber(destination)
        .map_err(|error| error.error)?;
    Ok(())
}

fn session_export_destination(
    session: &Path,
    destination: &Path,
) -> io::Result<(PathBuf, PathBuf)> {
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .canonicalize()?;
    if parent.starts_with(session) {
        return Err(invalid(
            "Choose an export destination outside the notebook folder.",
        ));
    }
    let filename = destination
        .file_name()
        .ok_or_else(|| invalid("Choose an export filename."))?;
    let destination = parent.join(filename);
    if destination.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "An export with this name already exists.",
        ));
    }
    Ok((parent, destination))
}

fn lock_export_session(session: &Path) -> io::Result<Option<File>> {
    match lock_session(session) {
        Ok(lock) => Ok(Some(lock)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Save exactly the reviewed selection, without reopening private notes, audio or AI drafts.
pub fn export_minutes(
    session: &Path,
    minutes: &crate::minutes::Minutes,
    destination: &Path,
    kind: ExportKind,
    paper: PaperSize,
    french: bool,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    check_cancelled(cancelled)?;
    if !minutes.has_content() || kind == ExportKind::SessionArchive {
        return Err(invalid(
            "Choose some meeting content and a document format.",
        ));
    }
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    if parent.starts_with(session.canonicalize()?) {
        return Err(invalid("Choose a destination outside the notebook."));
    }
    let target = parent.join(
        destination
            .file_name()
            .ok_or_else(|| invalid("Choose a filename."))?,
    );
    let text = minutes.text(french);
    let body = text
        .strip_prefix(&minutes.title)
        .unwrap_or(&text)
        .trim_start_matches('\n');
    let mut temporary = tempfile::NamedTempFile::new_in(&parent)?;
    match kind {
        ExportKind::Text => writeln!(temporary, "{text}")?,
        ExportKind::Markdown => writeln!(temporary, "# {text}")?,
        ExportKind::Word | ExportKind::Pdf => {
            let doc = ExportDocument {
                title: minutes.title.clone(),
                running_head: minutes.title.clone(),
                metadata: Vec::new(),
                banner: None,
                summary: Vec::new(),
                disclaimer: String::new(),
                lines: Vec::new(),
                paper,
                paragraphs: body.lines().map(str::to_owned).collect(),
            };
            if kind == ExportKind::Word {
                containers::write_docx(temporary.as_file_mut(), &doc, cancelled)?;
            } else {
                pdf::write_pdf(temporary.as_file_mut(), &doc, cancelled)?;
            }
        }
        ExportKind::Html => write_reviewed_html(temporary.as_file_mut(), minutes, french)?,
        ExportKind::SessionArchive => unreachable!(),
    }
    temporary.as_file().sync_all()?;
    check_cancelled(cancelled)?;
    temporary
        .persist_noclobber(target)
        .map_err(|error| error.error)?;
    Ok(())
}

fn write_reviewed_html(
    output: &mut impl Write,
    minutes: &crate::minutes::Minutes,
    french: bool,
) -> io::Result<()> {
    let lang = if french { "fr" } else { "en" };
    write!(
        output,
        "<!doctype html>\n<html lang=\"{lang}\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'\"><title>{}</title><style>body{{max-width:48rem;margin:2rem auto;padding:0 1rem;color:#202124;background:#fff;font:1rem/1.6 system-ui,sans-serif}}main{{overflow-wrap:anywhere}}section{{margin-block:1.5rem}}figure{{margin:1rem 0;padding:0}}figcaption{{color:#4b5563;font-size:.95rem}}blockquote{{margin:.35rem 0;padding:.2rem 0 .2rem 1rem;border-left:3px solid #6b7280;white-space:pre-wrap}}p{{white-space:pre-wrap}}time{{font-variant-numeric:tabular-nums}}</style></head><body><main><article><header><h1>{}</h1></header>",
        escape_html(&minutes.title),
        escape_html(&minutes.title)
    )?;
    if !minutes.summary.trim().is_empty() {
        writeln!(
            output,
            "<section><h2>{}</h2><p>{}</p></section>",
            if french { "Résumé" } else { "Summary" },
            escape_html(&minutes.summary)
        )?;
    }
    if let Some(recap) = &minutes.recap {
        writeln!(
            output,
            "<section><h2>{}</h2><p>{}</p></section>",
            if french {
                "Extraits de synthèse"
            } else {
                "Recap excerpts"
            },
            escape_html(&recap.text)
        )?;
    }
    if !minutes.selected_notes.trim().is_empty() {
        writeln!(
            output,
            "<section><h2>{}</h2><p>{}</p></section>",
            if french {
                "Notes sélectionnées"
            } else {
                "Selected notes"
            },
            escape_html(&minutes.selected_notes)
        )?;
    }
    if !minutes.transcript_quotes.is_empty() {
        writeln!(
            output,
            "<section><h2>{}</h2>",
            if french {
                "Citations de la transcription"
            } else {
                "Transcript quotes"
            }
        )?;
        for quote in &minutes.transcript_quotes {
            let speaker = if quote.speaker.trim().is_empty() {
                String::new()
            } else {
                format!(" · {}", escape_html(&quote.speaker))
            };
            writeln!(
                output,
                "<figure><figcaption><time datetime=\"{}\">{}</time>{speaker}</figcaption><blockquote><p>{}</p></blockquote></figure>",
                html_duration(quote.elapsed_ms),
                html_elapsed_stamp(quote.elapsed_ms),
                escape_html(&quote.text)
            )?;
        }
        output.write_all(b"</section>")?;
    }
    if !minutes.items.is_empty() {
        writeln!(
            output,
            "<section><h2>{}</h2><ol>",
            if french {
                "Décisions et notes"
            } else {
                "Decisions and notes"
            }
        )?;
        for item in &minutes.items {
            let owner = item
                .owner
                .as_deref()
                .filter(|name| !name.trim().is_empty())
                .map(|name| format!(" · {}", escape_html(name)))
                .unwrap_or_default();
            let done = if item.completed { " ✓" } else { "" };
            writeln!(
                output,
                "<li><time datetime=\"{}\">{}</time> · {}{owner}{done}<p>{}</p></li>",
                html_duration(item.elapsed_ms),
                html_elapsed_stamp(item.elapsed_ms),
                escape_html(&item.kind),
                escape_html(&item.text)
            )?;
        }
        output.write_all(b"</ol></section>")?;
    }
    output.write_all(b"</article></main></body></html>\n")
}

fn escape_html(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            '\n' | '\r' | '\t' => escaped.push(character),
            c if c.is_control() => {}
            c => escaped.push(c),
        }
    }
    escaped
}

fn html_duration(ms: u64) -> String {
    let hours = ms / 3_600_000;
    let minutes = ms / 60_000 % 60;
    let seconds = ms / 1_000 % 60;
    let milliseconds = ms % 1_000;
    format!("PT{hours}H{minutes}M{seconds}.{milliseconds:03}S")
}

fn html_elapsed_stamp(ms: u64) -> String {
    format!("{}.{:03}", elapsed_stamp(ms), ms % 1_000)
}

pub(super) fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Export cancelled.",
        ));
    }
    Ok(())
}

fn build_document(
    session: &Path,
    notebook: &Notebook,
    options: ExportOptions,
    excerpt: Option<ExcerptRange>,
) -> io::Result<ExportDocument> {
    let record: Session = read_json(&session.join("session.json"))?;
    let metadata: Metadata = read_optional(&session.join("meta.json"))?;
    let version_dir = if notebook.active_version == "v1" {
        session.to_owned()
    } else {
        session.join("versions").join(&notebook.active_version)
    };
    let edits: Edits = read_optional(&version_dir.join("edits.json"))?;
    let speakers: Speakers = read_optional(&version_dir.join("speakers.json"))?;
    let edited = !edits.corrections.is_empty()
        || !edits.splits.is_empty()
        || !edits.insertions.is_empty()
        || speakers.pinned.values().any(|pins| !pins.is_empty())
        || speakers
            .names
            .iter()
            .any(|(cluster, name)| is_human_name(cluster, name));

    let mut turns = group_turns(&notebook.transcript);
    let duration = turns
        .iter()
        .map(|turn| turn.end_ms)
        .max()
        .unwrap_or(0)
        .max(record.duration_ms);
    let mode = if excerpt.is_some() && options.timestamps == TimestampStyle::Hidden {
        TimestampStyle::Elapsed
    } else {
        options.timestamps
    };
    if let Some(range) = excerpt {
        if range.from_ms >= range.to_ms || (duration > 0 && range.to_ms > duration) {
            return Err(invalid("Enter a time range within the recording."));
        }
        turns.retain(|turn| turn.overlaps(range));
    }
    if !options.include_markers {
        turns.retain(|turn| !turn.first().marker);
    }
    if excerpt.is_some() && turns.is_empty() {
        return Err(invalid("The time range has no transcript lines to export."));
    }

    let offset = record
        .utc_offset_minutes
        .and_then(|minutes| minutes.checked_mul(60))
        .and_then(|seconds| UtcOffset::from_whole_seconds(seconds).ok())
        .unwrap_or(UtcOffset::UTC);
    let start = record
        .started_at_utc
        .as_deref()
        .and_then(parse_date)
        .map(|date| date.to_offset(offset));
    let end = record
        .ended_at_utc
        .as_deref()
        .and_then(parse_date)
        .map(|date| date.to_offset(offset));
    if mode == TimestampStyle::Clock && start.is_none() {
        return Err(invalid("Time-of-day stamps require a recorded start time."));
    }
    let matters = matter_names(session, &metadata);
    let mut participants = Vec::new();
    for row in turns.iter().map(Turn::first).filter(|row| !row.marker) {
        if !row.label.is_empty() && !participants.contains(&row.label.as_str()) {
            participants.push(row.label.as_str());
        }
    }

    let mut header = vec![
        format!("Date: {}", date_line(start, end, duration)),
        format!(
            "Matter(s): {}",
            if matters.is_empty() {
                "(none)".to_owned()
            } else {
                matters.join(", ")
            }
        ),
    ];
    if !participants.is_empty() {
        header.push(format!("Speakers heard: {}", participants.join(", ")));
    }
    let medium = metadata
        .medium
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or(&record.app);
    if !medium.is_empty() {
        header.push(format!("Medium: {medium}"));
    }
    if let Some(source) = record
        .imported_source
        .filter(|source| !source.file_name.is_empty())
    {
        header.push(format!("Source: {}", source.file_name));
    }
    if let Some(description) = metadata.description.filter(|text| !text.trim().is_empty()) {
        header.push(format!("Description: {description}"));
    }
    if excerpt.is_some() {
        let actual_beginning = turns
            .iter()
            .map(|turn| turn.first().start_ms)
            .min()
            .unwrap_or(0);
        let actual_end = turns.iter().map(|turn| turn.end_ms).max().unwrap_or(0);
        header.push(format!(
            "Excerpt: {}–{} of {}",
            elapsed_stamp(actual_beginning),
            elapsed_stamp(actual_end),
            elapsed_stamp(duration),
        ));
    }
    let title = notebook.title.clone();
    let subject = matters
        .first()
        .unwrap_or(&title)
        .chars()
        .take(55)
        .collect::<String>();
    let running_head = start.map_or_else(
        || subject.clone(),
        |date| format!("{subject} · {}", date.date()),
    );
    let mut lines = Vec::new();
    for turn in turns {
        let first = turn.first();
        if first.marker {
            lines.push(ExportLine {
                speaker: None,
                stamp: stamp(first.start_ms, mode, start),
                continued: false,
                text: first.text.clone(),
            });
        } else {
            let cadence = if mode == TimestampStyle::Hidden {
                0
            } else {
                options.cadence_ms
            };
            append_turn(&mut lines, turn.rows, mode, start, cadence);
        }
    }
    let summary = if options.include_summary {
        latest_summary(session, &notebook.active_version, offset, excerpt.is_some())?
    } else {
        Vec::new()
    };

    Ok(ExportDocument {
        paragraphs: Vec::new(),
        title,
        running_head,
        metadata: header,
        banner: excerpt.map(|_| EXCERPT_NOTICE.to_owned()),
        summary,
        disclaimer: if edited { EDITED_NOTICE } else { ASR_NOTICE }.to_owned(),
        lines,
        paper: options.paper,
    })
}

fn group_turns(rows: &[TranscriptRow]) -> Vec<Turn<'_>> {
    let mut grouped = Vec::new();
    let mut from = 0;
    while let Some(first) = rows.get(from) {
        let mut to = from + 1;
        let mut end_ms = first.end_ms;
        if !first.marker {
            while let Some(next) = rows.get(to).filter(|next| {
                !next.marker
                    && next.label == first.label
                    && next.start_ms.saturating_sub(end_ms) < 5000
            }) {
                end_ms = end_ms.max(next.end_ms);
                to += 1;
            }
        }
        grouped.push(Turn {
            rows: &rows[from..to],
            end_ms,
        });
        from = to;
    }
    grouped
}

fn append_turn(
    lines: &mut Vec<ExportLine>,
    rows: &[TranscriptRow],
    mode: TimestampStyle,
    start: Option<OffsetDateTime>,
    cadence: u64,
) {
    let mut from = 0;
    let mut count = 0;
    for (index, row) in rows.iter().enumerate() {
        let length = row.text.encode_utf16().count();
        let delta = row.start_ms.saturating_sub(rows[from].start_ms);
        if index > from && ((cadence > 0 && delta >= cadence) || count + length > 900) {
            push_chunk(lines, &rows[from..index], mode, start, from != 0);
            from = index;
            count = 0;
        }
        count += length;
    }
    push_chunk(lines, &rows[from..], mode, start, from != 0);
}

fn push_chunk(
    lines: &mut Vec<ExportLine>,
    rows: &[TranscriptRow],
    mode: TimestampStyle,
    start: Option<OffsetDateTime>,
    continued: bool,
) {
    lines.push(ExportLine {
        speaker: Some(rows[0].label.clone()),
        stamp: (!rows[0].timing_unavailable)
            .then(|| stamp(rows[0].start_ms, mode, start))
            .flatten(),
        continued,
        text: rows
            .iter()
            .map(|row| row.text.as_str())
            .collect::<Vec<_>>()
            .join(" "),
    });
}

fn matter_names(session: &Path, metadata: &Metadata) -> Vec<String> {
    let library = session
        .parent()
        .filter(|folder| folder.file_name().is_some_and(|name| name == "sessions"))
        .and_then(Path::parent);
    metadata
        .matter_ids
        .iter()
        .map(|id| {
            library
                .and_then(|root| matters::open(root, id).ok().flatten())
                .map_or_else(|| id.clone(), |matter| matter.name)
        })
        .collect()
}

fn is_human_name(cluster: &str, name: &str) -> bool {
    let Some((source, count)) = cluster.split_once(':') else {
        return false;
    };
    let Ok(count) = count.trim().parse::<i32>() else {
        return false;
    };
    if count < 0 || !matches!(source, "Local" | "Remote") {
        return false;
    }
    !name.trim().is_empty() && name != format!("{source} Speaker {}", i64::from(count) + 1)
}

#[derive(Deserialize)]
struct StoredSummaries {
    #[serde(rename = "schemaVersion")]
    schema: u32,
    versions: Vec<StoredSummary>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredSummary {
    content_markdown: String,
    source_transcript_version: String,
    created_at: Option<String>,
    #[serde(default)]
    stale: bool,
}

fn latest_summary(
    session: &Path,
    version: &str,
    offset: UtcOffset,
    excerpt: bool,
) -> io::Result<Vec<String>> {
    let path = session.join("assistant/summaries.json");
    let file: StoredSummaries = match read_json(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    if file.schema != 1 {
        return Err(invalid("Unsupported assistant summary file."));
    }
    let Some(latest) = file
        .versions
        .last()
        .filter(|summary| !summary.content_markdown.trim().is_empty())
    else {
        return Ok(Vec::new());
    };
    let mut lines = Vec::new();
    if latest.stale {
        lines.push("The transcript changed after this summary was generated.".to_owned());
    }
    if latest.source_transcript_version != version {
        lines.push("This summary was generated from a different transcript version.".to_owned());
    }
    if excerpt {
        lines.push("This summary covers the entire meeting.".to_owned());
    }
    if let Some(date) = latest.created_at.as_deref().and_then(parse_date) {
        let date = date.to_offset(offset);
        lines.push(format!("Generated {} {}", date.date(), hour_minute(date)));
    }
    lines.extend(latest.content_markdown.lines().map(str::to_owned));
    Ok(lines)
}

fn parse_date(value: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(value, &Rfc3339).ok()
}

fn hour_minute(value: OffsetDateTime) -> String {
    format!("{:02}:{:02}", value.hour(), value.minute())
}

fn date_line(start: Option<OffsetDateTime>, end: Option<OffsetDateTime>, duration: u64) -> String {
    let Some(start) = start else {
        return "Unknown".into();
    };
    let start_text = format!("{} {}", start.date(), hour_minute(start));
    let end_text = end.map_or_else(String::new, |date| format!(" – {}", hour_minute(date)));
    format!(
        "{start_text}{end_text} ({} min)",
        duration.saturating_add(30_000) / 60_000
    )
}

fn stamp(ms: u64, mode: TimestampStyle, start: Option<OffsetDateTime>) -> Option<String> {
    match mode {
        TimestampStyle::Hidden => None,
        TimestampStyle::Elapsed => Some(elapsed_stamp(ms)),
        TimestampStyle::Clock => Some(
            start
                .and_then(|date| date.checked_add(Duration::milliseconds(ms.try_into().ok()?)))
                .map_or_else(
                    || elapsed_stamp(ms),
                    |date| {
                        format!(
                            "{:02}:{:02}:{:02}",
                            date.hour(),
                            date.minute(),
                            date.second()
                        )
                    },
                ),
        ),
    }
}

pub fn elapsed_stamp(ms: u64) -> String {
    let seconds = ms / 1_000;
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    )
}

pub fn parse_elapsed(value: &str) -> Option<u64> {
    let mut groups = value.trim().rsplit(':');
    let final_group = groups.next()?;
    let (seconds, fraction) = final_group
        .split_once('.')
        .map_or((final_group, ""), |(seconds, fraction)| (seconds, fraction));
    if seconds.is_empty()
        || !seconds.bytes().all(|c| c.is_ascii_digit())
        || fraction.len() > 3
        || !fraction.bytes().all(|c| c.is_ascii_digit())
        || final_group.ends_with('.')
    {
        return None;
    }
    let seconds = seconds.parse::<u64>().ok()?;
    let minutes = groups
        .next()
        .map(|part| part.parse::<u64>())
        .transpose()
        .ok()?;
    let hours = groups
        .next()
        .map(|part| part.parse::<u64>())
        .transpose()
        .ok()?;
    if groups.next().is_some()
        || (minutes.is_some() && seconds >= 60)
        || (hours.is_some() && minutes.unwrap_or(0) >= 60)
    {
        return None;
    }
    let fraction_ms = if fraction.is_empty() {
        0
    } else {
        fraction.parse::<u64>().ok()? * 10u64.pow(3 - fraction.len() as u32)
    };
    hours
        .unwrap_or(0)
        .checked_mul(3600)?
        .checked_add(minutes.unwrap_or(0).checked_mul(60)?)?
        .checked_add(seconds)?
        .checked_mul(1000)?
        .checked_add(fraction_ms)
}

fn write_reading_copy(
    file: &mut File,
    document: &ExportDocument,
    kind: ExportKind,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    let markdown = kind == ExportKind::Markdown;
    let newline = if markdown { "\n" } else { "\r\n" };
    let mut line = |text: &str| write!(file, "{text}{newline}");
    line(&if markdown {
        format!("# {}", escape_markdown(&document.title))
    } else {
        document.title.clone()
    })?;
    line("")?;
    for metadata in &document.metadata {
        line(&if markdown {
            escape_markdown(metadata)
        } else {
            metadata.clone()
        })?;
    }
    if let Some(banner) = &document.banner {
        line(&if markdown {
            format!("**{banner}**")
        } else {
            banner.clone()
        })?;
    }
    if !document.summary.is_empty() {
        line("")?;
        line(if markdown {
            "## Assistant summary"
        } else {
            "Assistant summary"
        })?;
        for summary_line in &document.summary {
            line(&if markdown {
                escape_markdown(summary_line)
            } else {
                summary_line.clone()
            })?;
        }
    }
    line("")?;
    line(&document.disclaimer)?;
    line("")?;
    for entry in &document.lines {
        check_cancelled(cancelled)?;
        let stamp = entry
            .stamp
            .as_ref()
            .map_or_else(String::new, |value| format!("[{value}] "));
        let suffix = if entry.continued { " (cont'd): " } else { ": " };
        let text = if let Some(speaker) = &entry.speaker {
            if markdown {
                format!(
                    "{stamp}**{}{suffix}** {}",
                    escape_markdown(speaker),
                    escape_markdown(&entry.text)
                )
            } else {
                format!("{stamp}{}{suffix}{}", speaker, entry.text)
            }
        } else if markdown {
            format!("*{stamp}{}*", escape_markdown(&entry.text))
        } else {
            format!("{stamp}{}", entry.text)
        };
        line(&text)?;
        if markdown {
            line("")?;
        }
    }
    Ok(())
}

fn escape_markdown(value: &str) -> String {
    let mut escaped = String::new();
    for character in value.chars() {
        if "\\*_[<]>{}#|!".contains(character) || character == char::from(96) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

fn clip_markdown_text(value: &str) -> String {
    escape_markdown(&value.lines().collect::<Vec<_>>().join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_original_audio_and_respects_retention_and_destination() {
        let directory = tempfile::tempdir().unwrap();
        let session = directory.path().join("notebook");
        std::fs::create_dir(&session).unwrap();
        std::fs::write(
            session.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z","retainedAudioSources":["Local"]}"#,
        )
        .unwrap();
        std::fs::write(session.join("local.flac"), b"original track bytes").unwrap();
        std::fs::write(session.join("remote.wav"), b"stray track").unwrap();
        let dest = directory.path().join("microphone.flac");
        let cancelled = AtomicBool::new(false);
        export_audio_track(&session, "local.flac", &dest, &cancelled).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"original track bytes");
        assert_eq!(
            export_audio_track(&session, "local.flac", &dest, &cancelled)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            export_audio_track(
                &session,
                "remote.wav",
                &directory.path().join("meeting.wav"),
                &cancelled,
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::NotFound
        );
        assert!(
            export_audio_track(
                &session,
                "local.flac",
                &session.join("copy.flac"),
                &cancelled
            )
            .is_err()
        );
        assert!(
            export_audio_track(
                &session,
                "local.flac",
                &directory.path().join("cancelled.flac"),
                &AtomicBool::new(true)
            )
            .is_err()
        );
        assert!(!directory.path().join("cancelled.flac").exists());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_audio_linked_outside_the_notebook() {
        let directory = tempfile::tempdir().unwrap();
        let session = directory.path().join("notebook");
        std::fs::create_dir(&session).unwrap();
        std::fs::write(
            session.join("session.json"),
            r#"{"schemaVersion":4,"id":"meeting","endedAtUtc":"2026-12-01T10:00:00Z"}"#,
        )
        .unwrap();
        let private = directory.path().join("private.wav");
        std::fs::write(&private, b"private bytes").unwrap();
        std::os::unix::fs::symlink(private, session.join("local.wav")).unwrap();
        let dest = directory.path().join("microphone.wav");
        assert!(export_audio_track(&session, "local.wav", &dest, &AtomicBool::new(false)).is_err());
        assert!(!dest.exists());
    }
    use std::{fs, io::Read};

    #[test]
    fn multi_meeting_clip_review_exports_the_exact_prepared_content() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("meeting-a");
        let second = temp.path().join("meeting-b");
        fixture(&first);
        fixture(&second);
        fs::write(
            second.join("session.json"),
            r#"{"schemaVersion":4,"id":"second-meeting","startedAtUtc":"2026-10-11T09:00:00Z","endedAtUtc":"2026-10-11T09:00:20Z","durationMs":20000,"app":"Calendar","activeVersion":"v1"}"#,
        )
        .unwrap();
        Notebook::add_moment(&first, 10_000, crate::MomentKind::Decision, "Choose option").unwrap();
        Notebook::add_moment(&second, 5_000, crate::MomentKind::Question, "Confirm date").unwrap();
        let selection = [first.clone(), second.clone()]
            .into_iter()
            .zip(["Choose option", "Confirm date"])
            .map(|(session, text)| {
                let id = Notebook::read_annotations(&session)
                    .unwrap()
                    .entries
                    .into_iter()
                    .find(|moment| moment.text == text)
                    .unwrap()
                    .id;
                MomentSelection {
                    session,
                    moment_id: id,
                }
            })
            .collect::<Vec<_>>();
        let prepared = prepare_moment_selection(&selection, &AtomicBool::new(false)).unwrap();
        assert_eq!(prepared.len(), 2);
        assert_eq!(prepared[0].title(), "Review & evidence");
        assert_eq!(prepared[0].elapsed_ms(), 10_000);
        assert!(
            prepared[0]
                .transcript()
                .iter()
                .any(|line| line.text() == "A separate turn")
        );

        fs::write(first.join("transcript.jsonl"), "changed after review\n").unwrap();
        let output = temp.path().join("selected-moments.md");
        export_prepared_moment_clips(&prepared, &output, &AtomicBool::new(false)).unwrap();
        let markdown = fs::read_to_string(&output).unwrap();
        assert!(markdown.contains("Choose option"));
        assert!(markdown.contains("Confirm date"));
        assert!(markdown.contains("Meeting ID: `excerpt-fixture`"));
        assert!(markdown.contains("Meeting ID: `second-meeting`"));
        assert!(markdown.contains("A separate turn"));
        assert!(!markdown.contains("changed after review"));
        assert!(markdown.contains("Private notes are not included."));
        assert!(!markdown.contains("pause marker"));
        assert!(!markdown.contains("Private notebook note"));
        assert_eq!(
            Notebook::open(&second).unwrap().notes,
            "Private notebook note"
        );
    }

    #[test]
    fn reading_copies_include_complete_turns_and_report_the_actual_excerpt() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("notebook");
        fixture(&session);
        let output = temp.path().join("excerpt.md");
        let options = ExportOptions {
            kind: ExportKind::Markdown,
            timestamps: TimestampStyle::Hidden,
            include_markers: false,
            include_summary: true,
            cadence_ms: 1000,
            ..Default::default()
        };
        let range = ExcerptRange {
            from_ms: 1400,
            to_ms: 1600,
        };
        export_session(
            &session,
            "v1",
            &output,
            options,
            Some(range),
            &AtomicBool::new(false),
        )
        .unwrap();
        let text = fs::read_to_string(&output).unwrap();
        assert!(text.contains("Excerpt: 00:00:00–00:00:03 of 00:00:20"));
        assert!(text.contains(EXCERPT_NOTICE));
        assert!(text.contains("Bonjour & salut"));
        assert!(text.contains("Fin du premier échange"));
        assert!(text.contains("(cont'd)"));
        assert!(text.contains("00:00:01"));
        assert!(text.contains("This summary covers the entire meeting."));
        assert!(text.contains("The transcript changed after this summary"));
        assert!(!text.contains("pause marker"));
        assert!(!text.contains("A separate turn"));
        assert!(!text.contains("Private notebook note"));
        assert!(text.contains(ASR_NOTICE));
        assert!(
            !text.contains(EDITED_NOTICE),
            "default machine speaker labels do not imply human review"
        );
        assert_eq!(
            export_session(
                &session,
                "v1",
                &output,
                options,
                Some(range),
                &AtomicBool::new(false)
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read_to_string(&output).unwrap(), text);
    }

    #[test]
    fn pdf_export_embeds_unicode_text_and_paginates_on_letter_paper() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("notebook");
        fixture(&session);
        let transcript = (0..180)
            .map(|index| {
                format!(
                    "{{\"seq\":{index},\"kind\":\"segment\",\"source\":\"Local\",\"startMs\":{},\"endMs\":{},\"text\":\"Élodie: déjà vu, the café is open — we’ll review it carefully.\"}}",
                    index * 8_000,
                    index * 8_000 + 1_000,
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(session.join("transcript.jsonl"), transcript).unwrap();

        let output = temp.path().join("transcript.pdf");
        let options = ExportOptions {
            kind: ExportKind::Pdf,
            paper: PaperSize::Letter,
            include_summary: true,
            ..Default::default()
        };
        export_session(
            &session,
            "v1",
            &output,
            options,
            None,
            &AtomicBool::new(false),
        )
        .unwrap();

        fn page_size(pdf: &lopdf::Document) -> (f32, f32) {
            let first_page = pdf.get_pages()[&1];
            let page = pdf.get_dictionary(first_page).unwrap();
            let dimensions = page.get(b"MediaBox").unwrap().as_array().unwrap();
            (
                dimensions[2].as_float().unwrap(),
                dimensions[3].as_float().unwrap(),
            )
        }

        let pdf = lopdf::Document::load(&output).unwrap();
        assert!(
            pdf.get_pages().len() > 1,
            "long transcript should produce multiple pages"
        );
        assert_eq!(page_size(&pdf), (612.0, 792.0));
        assert!(pdf.extract_text(&[1]).unwrap().contains("Élodie: déjà vu"));
        let page = pdf.get_pages()[&1];
        assert!(
            pdf.get_page_fonts(page)
                .unwrap()
                .values()
                .any(|font| font.has(b"ToUnicode")),
            "the export should preserve a Unicode map for text selection"
        );

        let a4_output = temp.path().join("transcript-a4.pdf");
        export_session(
            &session,
            "v1",
            &a4_output,
            ExportOptions {
                paper: PaperSize::A4,
                ..options
            },
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
        let a4_pdf = lopdf::Document::load(&a4_output).unwrap();
        let (width, height) = page_size(&a4_pdf);
        assert!((width - 595.28).abs() < 0.02);
        assert!((height - 841.89).abs() < 0.02);

        let cancelled_output = temp.path().join("cancelled.pdf");
        assert_eq!(
            export_session(
                &session,
                "v1",
                &cancelled_output,
                options,
                None,
                &AtomicBool::new(true),
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::Interrupted
        );
        assert!(!cancelled_output.exists());
    }

    #[test]
    fn reviewed_minutes_export_to_word_and_pdf_without_private_notebook_content() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("notebook");
        fixture(&session);
        let minutes = crate::minutes::Minutes {
            schema_version: 1,
            revision: uuid::Uuid::new_v4(),
            session_id: "excerpt-fixture".into(),
            transcript_digest: String::new(),
            transcript_version: "v1".into(),
            title: "Compte rendu — réunion café".into(),
            summary: "Résumé partagé: the café is open.".into(),
            recap: None,
            selected_notes: "Échéance confirmée".into(),
            transcript_quotes: vec![crate::minutes::TranscriptQuote {
                id: "2:0".into(),
                elapsed_ms: 2_000,
                speaker: "Élodie".into(),
                text: "Le café ouvre vendredi.".into(),
            }],
            items: vec![crate::minutes::MinuteItem {
                id: "decision-1".into(),
                kind: "Decision".into(),
                elapsed_ms: 12_000,
                text: "Review the evidence next week.".into(),
                owner: Some("Élodie".into()),
                completed: false,
            }],
        };

        let word = temp.path().join("reviewed.docx");
        export_minutes(
            &session,
            &minutes,
            &word,
            ExportKind::Word,
            PaperSize::A4,
            true,
            &AtomicBool::new(false),
        )
        .unwrap();
        let mut archive = zip::ZipArchive::new(File::open(word).unwrap()).unwrap();
        let mut xml = String::new();
        archive
            .by_name("word/document.xml")
            .unwrap()
            .read_to_string(&mut xml)
            .unwrap();
        assert!(xml.contains("Compte rendu — réunion café"));
        assert!(xml.contains("Échéance confirmée"));
        assert!(xml.contains("Le café ouvre vendredi."));
        assert!(!xml.contains("Private notebook note"));

        let pdf_path = temp.path().join("reviewed.pdf");
        export_minutes(
            &session,
            &minutes,
            &pdf_path,
            ExportKind::Pdf,
            PaperSize::A4,
            true,
            &AtomicBool::new(false),
        )
        .unwrap();
        let pdf = lopdf::Document::load(&pdf_path).unwrap();
        let text = pdf.extract_text(&[1]).unwrap();
        assert!(text.contains("Compte rendu — réunion café"));
        assert!(text.contains("Échéance confirmée"));
        assert!(text.contains("Le café ouvre vendredi."));
        assert!(!text.contains("Private notebook note"));

        for kind in [ExportKind::Markdown, ExportKind::Text] {
            let output = temp.path().join(format!("reviewed.{}", kind.extension()));
            export_minutes(
                &session,
                &minutes,
                &output,
                kind,
                PaperSize::A4,
                true,
                &AtomicBool::new(false),
            )
            .unwrap();
            let text = fs::read_to_string(output).unwrap();
            assert!(text.contains("Le café ouvre vendredi."));
            assert!(!text.contains("Private notebook note"));
        }

        let packet = crate::minutes::Minutes {
            schema_version: 1,
            revision: uuid::Uuid::new_v4(),
            session_id: "excerpt-fixture".into(),
            transcript_digest: String::new(),
            transcript_version: "v1".into(),
            title: "Planning <script>alert('x')</script>".into(),
            summary: "Summary <img src=x onerror=alert(1)>".into(),
            recap: None,
            selected_notes: "Selected note <strong>text</strong>".into(),
            transcript_quotes: vec![crate::minutes::TranscriptQuote {
                id: "2:0".into(),
                elapsed_ms: 2_250,
                speaker: "Alex <admin> & team".into(),
                text: "<script>run()</script> Keep Friday free.".into(),
            }],
            items: vec![crate::minutes::MinuteItem {
                id: "entry-1".into(),
                kind: "Action <svg>".into(),
                elapsed_ms: 3_000,
                text: "Review </p><script>send()</script>".into(),
                owner: Some("Eve \"admin\"".into()),
                completed: true,
            }],
        };
        let packet_path = temp.path().join("reviewed.html");
        export_minutes(
            &session,
            &packet,
            &packet_path,
            ExportKind::Html,
            PaperSize::A4,
            false,
            &AtomicBool::new(false),
        )
        .unwrap();
        let html = fs::read_to_string(packet_path).unwrap();
        assert!(html.starts_with("<!doctype html>"));
        assert!(html.contains("<time datetime=\"PT0H0M2.250S\">00:00:02.250</time>"));
        assert!(html.contains("&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt;"));
        assert!(html.contains("&lt;img src=x onerror=alert(1)&gt;"));
        assert!(html.contains("Selected note &lt;strong&gt;text&lt;/strong&gt;"));
        assert!(html.contains("Alex &lt;admin&gt; &amp; team"));
        assert!(html.contains("&lt;script&gt;run()&lt;/script&gt; Keep Friday free."));
        assert!(html.contains("Action &lt;svg&gt;"));
        assert!(html.contains("Eve &quot;admin&quot;"));
        assert!(html.contains("Review &lt;/p&gt;&lt;script&gt;send()&lt;/script&gt;"));
        assert!(!html.contains("<script"));
        assert!(!html.contains("<img"));
        assert!(!html.contains("<svg"));
        assert!(!html.contains("<link"));
        assert!(!html.contains(" src=\""));
        assert!(!html.contains("Private notebook note"));
        assert!(!html.contains("Bonjour &amp; salut"));
        assert!(!html.contains("A separate turn"));
        assert!(!html.contains("The meeting finished."));

        let unreviewed_html = temp.path().join("transcript.html");
        assert_eq!(
            export_session(
                &session,
                "v1",
                &unreviewed_html,
                ExportOptions {
                    kind: ExportKind::Html,
                    ..ExportOptions::default()
                },
                None,
                &AtomicBool::new(false),
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(!unreviewed_html.exists());
    }

    #[test]
    fn writes_shareable_containers_and_leaves_no_output_on_cancellation() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("notebook");
        fixture(&session);
        let output = temp.path().join("cancelled.zip");
        let options = ExportOptions {
            kind: ExportKind::SessionArchive,
            ..Default::default()
        };
        assert_eq!(
            export_session(
                &session,
                "v1",
                &output,
                options,
                None,
                &AtomicBool::new(true)
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::Interrupted
        );
        assert!(!output.exists());
        assert!(
            export_session(
                &session,
                "v1",
                &session.join("self.zip"),
                options,
                None,
                &AtomicBool::new(false)
            )
            .is_err()
        );

        let output = temp.path().join("session.zip");
        export_session(
            &session,
            "v1",
            &output,
            options,
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
        let mut archive = zip::ZipArchive::new(File::open(&output).unwrap()).unwrap();
        assert!(archive.by_name("session.json").is_ok());
        assert!(archive.by_name("transcript.jsonl").is_ok());
        assert!(archive.by_name("notebook/notebook.json").is_err());
        assert!(archive.by_name(".sonafolio-session.lock").is_err());

        let word = temp.path().join("excerpt.docx");
        let options = ExportOptions {
            kind: ExportKind::Word,
            ..Default::default()
        };
        let range = ExcerptRange {
            from_ms: 1400,
            to_ms: 1600,
        };
        export_session(
            &session,
            "v1",
            &word,
            options,
            Some(range),
            &AtomicBool::new(false),
        )
        .unwrap();
        let mut archive = zip::ZipArchive::new(File::open(&word).unwrap()).unwrap();
        let mut xml = String::new();
        archive
            .by_name("word/document.xml")
            .unwrap()
            .read_to_string(&mut xml)
            .unwrap();
        assert!(xml.contains("Bonjour &amp; salut"));
        assert!(xml.contains("lnNumType"));
        assert!(!xml.contains("A separate turn"));

        if let Some(keep) = std::env::var_os("SONAFOLIO_TEST_EXPORT_KEEP") {
            let keep = Path::new(&keep);
            fs::create_dir_all(keep).unwrap();
            fs::copy(word, keep.join("excerpt.docx")).unwrap();
            fs::copy(output, keep.join("session.zip")).unwrap();
        }
    }

    #[test]
    fn parses_elapsed_time_with_millisecond_precision() {
        assert_eq!(parse_elapsed("2:03.5"), Some(123_500));
        assert_eq!(parse_elapsed("25:10:09.027"), Some(90_609_027));
        assert_eq!(parse_elapsed("123"), Some(123_000));
        for value in [
            "-3",
            "00:60",
            "00:02:01.1234",
            "1:30.",
            ":::1",
            "2::3",
            "9999999999999999:10:00",
        ] {
            assert_eq!(parse_elapsed(value), None, "{value}");
        }
    }

    fn fixture(session: &Path) {
        fs::create_dir_all(session.join("assistant")).unwrap();
        fs::create_dir_all(session.join("notebook")).unwrap();
        fs::write(session.join("session.json"), r#"{"schemaVersion":4,"id":"excerpt-fixture","startedAtUtc":"2026-10-10T09:00:00Z","endedAtUtc":"2026-10-10T09:00:20Z","utcOffsetMinutes":120,"durationMs":20000,"app":"Manual","activeVersion":"v1"}"#).unwrap();
        fs::write(session.join("meta.json"), r#"{"schemaVersion":2,"title":"Review & evidence","description":"Example French meeting"}"#).unwrap();
        fs::write(
            session.join("transcript.jsonl"),
            concat!(
                "{\"seq\":0,\"kind\":\"segment\",\"source\":\"Local\",\"startMs\":0,\"endMs\":1200,\"text\":\"Bonjour & salut\"}\n",
                "{\"seq\":1,\"kind\":\"segment\",\"source\":\"Local\",\"startMs\":1400,\"endMs\":3000,\"text\":\"Fin du premier échange\"}\n",
                "{\"seq\":2,\"kind\":\"marker\",\"source\":\"System\",\"startMs\":5000,\"endMs\":5000,\"text\":\"pause marker\"}\n",
                "{\"seq\":3,\"kind\":\"segment\",\"source\":\"Remote\",\"startMs\":9000,\"endMs\":12000,\"text\":\"A separate turn\"}\n",
            ),
        ).unwrap();
        fs::write(session.join("speakers.json"), r#"{"schemaVersion":1,"names":{"Local:0":"Local Speaker 1"},"assignments":{"Local":{"0":"Local:0","1":"Local:0"}}}"#).unwrap();
        fs::write(session.join("notebook/notebook.json"), r#"{"schemaVersion":1,"notes":"Private notebook note","entries":[],"slides":[],"drafts":[]}"#).unwrap();
        fs::write(session.join("assistant/summaries.json"), r#"{"schemaVersion":1,"versions":[{"sourceTranscriptVersion":"v1","contentMarkdown":"The meeting finished.","stale":true,"createdAt":"2026-10-10T11:00:00Z"}]}"#).unwrap();
    }
}
