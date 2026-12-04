mod qualification;
mod review;

pub(super) use qualification::evaluate_voices;
pub(super) use review::profile_path;

use super::{
    Reader,
    appearance::{Language, colors, language},
    button,
    playback::Playback,
    text_entry::TextEntry,
};
use gpui::{Context, Entity, FontWeight, Role, div, prelude::*, px};
use sonafolio_assistant::SummaryStore;
use sonafolio_notebook::{
    Notebook, SpeakerAnalysis, SpeakerAnalysisTrack, SpeakerSource, SpeakerSpan, TextChange,
    TranscriptRow,
};
use sonafolio_speakers::{LocalSpeakers, qualification::Report};
use std::{
    collections::{BTreeMap, VecDeque},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::Duration,
};

const SPEAKER_SAMPLE_MS: u64 = 8_000;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct SpeakerNotebook {
    path: PathBuf,
    version: String,
}

#[derive(Clone)]
struct DetectionRequest {
    notebook: SpeakerNotebook,
    source: Option<SpeakerSource>,
    count: Option<u32>,
    automatic: bool,
    qualification: Option<Arc<Report>>,
}

struct RunningDetection {
    request: DetectionRequest,
    cancelled: Arc<AtomicBool>,
    progress: Arc<AtomicU8>,
}

struct DetectedSpeakers {
    change: TextChange,
    names: Option<qualification::Outcome>,
}

enum DetectionNotice {
    Done(Option<String>),
    NoVoices,
    Cancelled,
    Failed(String),
}

pub(super) struct SpeakerPanel {
    pub automatic: bool,
    open: bool,
    options: bool,
    source: Option<SpeakerSource>,
    count: Option<Entity<TextEntry>>,
    pending: VecDeque<DetectionRequest>,
    running: Option<RunningDetection>,
    notices: BTreeMap<SpeakerNotebook, DetectionNotice>,
    review: review::VoiceReview,
    qualification: qualification::Panel,
}

impl SpeakerPanel {
    pub fn new(automatic: bool) -> Self {
        Self {
            automatic,
            open: false,
            options: false,
            source: None,
            count: None,
            pending: VecDeque::new(),
            running: None,
            notices: BTreeMap::new(),
            review: review::VoiceReview::default(),
            qualification: qualification::Panel::default(),
        }
    }

    pub fn reset_view(&mut self) {
        self.open = false;
        self.options = false;
        self.source = None;
        self.count = None;
        self.review.reset_notebook();
        self.qualification.reset_review();
    }
}

impl Drop for SpeakerPanel {
    fn drop(&mut self) {
        if let Some(run) = &self.running {
            run.cancelled.store(true, Ordering::Release);
        }
    }
}

impl Reader {
    fn speaker_notebook(&self) -> Option<SpeakerNotebook> {
        Some(SpeakerNotebook {
            path: self.local_path.clone()?,
            version: self.notebook.as_ref()?.active_version.clone(),
        })
    }

    pub(super) fn render_speakers(
        &self,
        book: &Notebook,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let mut panel = div().flex().flex_col().gap_2();
        let Some(notebook) = self.speaker_notebook() else {
            return panel;
        };
        let speakers = displayed_speakers(book);
        let sources = speech_tracks(book);
        if !book.participants.is_empty() {
            let names = book
                .participants
                .iter()
                .filter(|p| !p.name.trim().is_empty())
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            if !names.is_empty() {
                panel = panel.child(div().text_sm().text_color(colors(cx).muted).child(
                    locale.pick(
                        format!("Meeting participants · {names}"),
                        format!("Participants de la réunion · {names}"),
                    ),
                ));
            }
        }
        if speakers.is_empty() && sources.is_empty() {
            return panel.child(div().text_color(colors(cx).muted).child(locale.pick(
                "People appear here after speaker detection on a meeting with retained audio.",
                "Les intervenants apparaissent ici après la détection sur une réunion dont l’audio a été conservé.",
            )));
        }
        let running = self
            .speakers
            .running
            .as_ref()
            .filter(|run| run.request.notebook == notebook);
        let queued = self
            .speakers
            .pending
            .iter()
            .any(|request| request.notebook == notebook);
        let notice = if let Some(running) = running {
            let progress = running.progress.load(Ordering::Acquire);
            Some(if running.cancelled.load(Ordering::Acquire) {
                locale
                    .pick(
                        "Stopping speaker detection…",
                        "Arrêt de la détection des intervenants…",
                    )
                    .into()
            } else {
                locale.pick(
                    format!("Detecting speakers · {progress}%"),
                    format!("Détection des intervenants · {progress} %"),
                )
            })
        } else if queued {
            Some(
                locale
                    .pick(
                        "Speaker detection queued",
                        "Détection des intervenants en attente",
                    )
                    .into(),
            )
        } else {
            self.speakers
                .notices
                .get(&notebook)
                .map(|notice| notice.label(locale))
        };
        let title = if speakers.is_empty() {
            locale
                .pick("People in this meeting", "Intervenants de cette réunion")
                .to_owned()
        } else {
            locale.pick(
                format!("Speakers · {}", speakers.len()),
                format!("Intervenants · {}", speakers.len()),
            )
        };
        panel = panel.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(div().text_lg().child(title))
                .when_some(notice, |row, notice| {
                    row.child(
                        div()
                            .id("speaker-analysis-status")
                            .role(Role::Status)
                            .aria_label(notice.clone())
                            .text_sm()
                            .text_color(colors(cx).muted)
                            .child(notice),
                    )
                }),
        );
        if running.is_some() || queued {
            panel = panel.child(
                div().flex().child(button(
                    "speaker-detection-cancel",
                    locale
                        .pick(
                            "Cancel speaker detection",
                            "Annuler la détection des intervenants",
                        )
                        .into(),
                    Reader::cancel_speaker_detection,
                    cx,
                )),
            );
        } else if !sources.is_empty() {
            let runtime_missing = sonafolio_speakers::LocalSpeakers::discover().is_err();
            panel = panel
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .when(speakers.is_empty() || self.speakers.options, |actions| {
                            actions.child(button(
                                "speaker-detect",
                                if runtime_missing {
                                    locale.pick(
                                        "Install speaker detection",
                                        "Installer la détection des intervenants",
                                    )
                                } else if speakers.is_empty() {
                                    locale.pick("Detect speakers", "Détecter les intervenants")
                                } else {
                                    locale.pick(
                                        "Detect speakers again",
                                        "Relancer la détection des intervenants",
                                    )
                                }
                                .into(),
                                if runtime_missing {
                                    Reader::request_speaker_runtime
                                } else {
                                    Reader::detect_speakers
                                },
                                cx,
                            ))
                        })
                        .child(button(
                            "speaker-detection-options",
                            locale
                                .pick("Detection options", "Options de détection")
                                .into(),
                            |reader, cx| {
                                reader.speakers.options = !reader.speakers.options;
                                if reader.speakers.options && reader.speakers.count.is_none() {
                                    reader.speakers.count = Some(cx.new(|cx| {
                                        TextEntry::localized(
                                            cx.focus_handle(),
                                            "Expected speaker count (optional)",
                                            "Nombre d’intervenants attendu (facultatif)",
                                        )
                                    }));
                                }
                                cx.notify();
                            },
                            cx,
                        )),
                )
                .when(self.speakers.options, |panel| {
                    let mut options = div().flex().flex_wrap().gap_2();
                    if sources.len() > 1 {
                        for (id, source, label) in [
                            (
                                "speaker-option-both",
                                None,
                                locale.pick("Both tracks", "Les deux pistes"),
                            ),
                            (
                                "speaker-option-mic",
                                Some(SpeakerSource::Local),
                                locale.pick("Microphone only", "Microphone uniquement"),
                            ),
                            (
                                "speaker-option-meeting",
                                Some(SpeakerSource::Remote),
                                locale.pick("Meeting audio only", "Audio de la réunion uniquement"),
                            ),
                        ] {
                            let label = if self.speakers.source == source {
                                format!("✓ {label}")
                            } else {
                                label.to_owned()
                            };
                            options = options.child(button(
                                id,
                                label,
                                move |reader, cx| {
                                    reader.speakers.source = source;
                                    cx.notify();
                                },
                                cx,
                            ));
                        }
                    }
                    if let Some(count) = &self.speakers.count {
                        options = options.child(count.clone());
                    }
                    panel.child(options)
                })
                .when(self.speakers.options, |panel| {
                    panel.child(self.render_qualified_option(cx))
                });
        }
        panel = panel.child(self.render_qualified_review(cx));
        if speakers.is_empty() {
            return panel;
        }
        if speakers
            .values()
            .any(|row| anonymous_speaker(row).is_some())
        {
            panel = panel.child(self.render_voice_search(cx));
        }
        let p = colors(cx);
        let mut list = div().id("speaker-review-list").flex().flex_col().gap_2();
        for (index, (key, line)) in speakers.into_iter().enumerate() {
            let label = speaker_label(line, locale);
            let example = line.text.chars().take(105).collect::<String>();
            let seq = line.seq;
            let part = line.part_index;
            let open_label = locale.pick(
                format!("Open {label} in transcript"),
                format!("Afficher {label} dans la transcription"),
            );
            let source = crate::workspace::action(
                ("speaker-review-cluster", index),
                open_label,
                move |reader, cx| {
                    if let Some(index) = reader.notebook.as_ref().and_then(|book| {
                        book.transcript
                            .iter()
                            .position(|row| row.seq == seq && row.part_index == part)
                    }) {
                        reader.focus_transcript_row(index, cx);
                    }
                },
                cx,
            )
            .min_w_0()
            .flex_1()
            .rounded_sm()
            .px_1()
            .hover(|style| style.bg(p.selected))
            .focus_visible(|style| style.border_1().border_color(p.accent))
            .child(div().font_weight(FontWeight::SEMIBOLD).child(label.clone()))
            .child(div().text_sm().text_color(p.muted).child(example));
            let mut identity = div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .size(px(34.))
                        .rounded_full()
                        .bg(p.selected)
                        .child(crate::workspace::glyph(
                            crate::workspace::icon!("mic"),
                            16.,
                            p.accent,
                        )),
                )
                .child(source);
            if !self.recording.busy_with_audio()
                && line.end_ms > line.start_ms
                && review::voice_track(book, &line.source).is_some()
            {
                let active = self.playback.as_ref().and_then(Playback::speaker_sample) == Some(key);
                let cluster = key.to_owned();
                let sample = if active {
                    locale.pick("Stop sample", "Arrêter l’extrait")
                } else {
                    locale.pick("Listen", "Écouter")
                };
                identity = identity.child(
                    button(
                        ("speaker-sample", index),
                        sample.to_owned(),
                        move |reader, cx| reader.toggle_speaker_sample(seq, part, &cluster, cx),
                        cx,
                    )
                    .aria_label(format!("{sample} · {label}")),
                );
            }
            let item = div()
                .w_full()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_lg()
                .border_1()
                .border_color(p.border)
                .bg(p.surface)
                .child(identity);
            list = list.child(if self.editing_voice(key) {
                item.child(self.render_voice_editor(cx))
            } else {
                item.child(self.render_voice_review_action(index, key, line, cx))
            });
        }
        panel.child(list)
    }

    fn toggle_speaker_sample(
        &mut self,
        seq: u64,
        part: u32,
        cluster: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.speakers.open || self.recording.busy_with_audio() {
            return;
        }
        if self.playback.as_ref().and_then(Playback::speaker_sample) == Some(cluster)
            && let Some(playback) = &mut self.playback
        {
            playback.stop_speaker_sample();
            cx.notify();
            return;
        }
        let Some((book, directory)) = self.notebook.as_ref().zip(self.local_path.as_deref()) else {
            return;
        };
        let Some(line) = book.transcript.iter().find(|line| {
            line.seq == seq
                && line.part_index == part
                && line.cluster_key.as_deref() == Some(cluster)
                && line.end_ms > line.start_ms
        }) else {
            return;
        };
        let Some(file) = review::voice_track(book, &line.source) else {
            return;
        };
        let start = Duration::from_millis(line.start_ms);
        let end = Duration::from_millis(line.start_ms + speaker_sample_ms(line));
        let result = (|| {
            let path = review::confined_audio(directory, file)?;
            if self.playback.is_none() {
                let position = book
                    .transcript
                    .get(self.selected)
                    .map_or(0, |row| row.start_ms);
                self.playback = Some(Playback::open(
                    &book.audio,
                    Duration::from_millis(book.duration_ms),
                    Duration::from_millis(position),
                    false,
                    self.playback_settings,
                )?);
            }
            self.playback
                .as_mut()
                .expect("the playback sink is open")
                .play_speaker_sample(
                    cluster.to_owned(),
                    &path,
                    start,
                    end,
                    self.playback_settings,
                )
        })();
        match result {
            Ok(()) => {
                self.status.clear();
                self.start_playback_clock(cx);
            }
            Err(error) => {
                self.status = language(cx).pick(
                    format!("Could not play the speaker sample. {error}"),
                    format!("Impossible de lire l’extrait de voix. {error}"),
                );
            }
        }
        cx.notify();
    }

    pub(super) fn toggle_automatic_speakers(&mut self, cx: &mut Context<Self>) {
        self.speakers.automatic = !self.speakers.automatic;
        if !self.speakers.automatic {
            self.speakers.pending.retain(|request| !request.automatic);
            if let Some(run) = &self.speakers.running
                && run.request.automatic
            {
                run.cancelled.store(true, Ordering::Release);
            }
        }
        self.save_preferences();
        cx.notify();
    }

    pub(super) fn queue_automatic_speakers(&mut self, cx: &mut Context<Self>) {
        let target = self.speaker_notebook().filter(|_| {
            self.notebook
                .as_ref()
                .is_some_and(|book| !speech_tracks(book).is_empty())
        });
        self.enqueue_automatic_speakers(target, cx);
    }

    pub(super) fn queue_recording_speakers(
        &mut self,
        path: &Path,
        book: &Notebook,
        cx: &mut Context<Self>,
    ) {
        let target = (!speech_tracks(book).is_empty()).then(|| SpeakerNotebook {
            path: path.to_owned(),
            version: book.active_version.clone(),
        });
        self.enqueue_automatic_speakers(target, cx);
    }

    fn enqueue_automatic_speakers(
        &mut self,
        target: Option<SpeakerNotebook>,
        cx: &mut Context<Self>,
    ) {
        if self.speakers.automatic
            && let Some(notebook) = target
            && !self
                .speakers
                .pending
                .iter()
                .any(|request| request.notebook == notebook)
            && self
                .speakers
                .running
                .as_ref()
                .is_none_or(|run| run.request.notebook != notebook)
        {
            self.speakers.pending.push_back(DetectionRequest {
                notebook,
                source: None,
                count: None,
                automatic: true,
                qualification: None,
            });
        }
        self.continue_speaker_detection(cx);
    }

    fn detect_speakers(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.editing_notebook() {
            return;
        }
        let Some(notebook) = self.speaker_notebook() else {
            return;
        };
        let count = self
            .speakers
            .options
            .then(|| {
                self.speakers
                    .count
                    .as_ref()
                    .map(|count| count.read(cx).value().trim())
                    .unwrap_or_default()
            })
            .filter(|count| !count.is_empty());
        let count = match count.map(str::parse::<u32>).transpose() {
            Ok(count) if count.is_none_or(|count| (1..=32).contains(&count)) => count,
            _ => {
                self.status = language(cx).pick(
                    "Enter a speaker count from 1 to 32, or leave it blank for automatic detection.",
                    "Saisissez un nombre d’intervenants de 1 à 32 ou laissez le champ vide pour la détection automatique.",
                ).into();
                cx.notify();
                return;
            }
        };
        self.status.clear();
        if let Some(playback) = &mut self.playback {
            playback.stop_speaker_sample();
        }
        self.speakers.review.reset_notebook();
        let qualification = self.speakers.qualification.take_request();
        self.speakers
            .pending
            .retain(|request| request.notebook != notebook);
        self.speakers.pending.push_front(DetectionRequest {
            notebook,
            source: self
                .speakers
                .options
                .then_some(self.speakers.source)
                .flatten(),
            count,
            automatic: false,
            qualification,
        });
        self.continue_speaker_detection(cx);
    }

    fn cancel_speaker_detection(&mut self, cx: &mut Context<Self>) {
        let Some(notebook) = self.speaker_notebook() else {
            return;
        };
        self.speakers
            .pending
            .retain(|request| request.notebook != notebook);
        if let Some(run) = &self.speakers.running
            && run.request.notebook == notebook
        {
            run.cancelled.store(true, Ordering::Release);
        }
        self.speakers
            .notices
            .insert(notebook, DetectionNotice::Cancelled);
        cx.notify();
    }

    pub(super) fn preempt_speaker_detection(&mut self) {
        self.speakers.review.cancel_suggestions();
        self.speakers.review.cancel_enrollment();
        if let Some(run) = &self.speakers.running
            && !run.cancelled.swap(true, Ordering::AcqRel)
            && run.request.automatic
            && self.speakers.automatic
        {
            self.speakers.pending.push_front(run.request.clone());
        }
    }

    pub(super) fn continue_speaker_detection(&mut self, cx: &mut Context<Self>) {
        if self.speaker_detection_running()
            || self.speakers.review.enrolling()
            || self.recording.busy_with_audio()
            || self.assistant_queue.has_work()
        {
            cx.notify();
            return;
        }
        let Some(request) = self.speakers.pending.pop_front() else {
            return;
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(AtomicU8::new(0));
        self.speakers.running = Some(RunningDetection {
            request: request.clone(),
            cancelled: Arc::clone(&cancelled),
            progress: Arc::clone(&progress),
        });
        cx.notify();
        let observe = Arc::clone(&progress);
        cx.spawn(async move |reader, cx| {
            let mut last = 0;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(180))
                    .await;
                let active = reader.update(cx, |reader, cx| {
                    if reader
                        .speakers
                        .running
                        .as_ref()
                        .is_none_or(|run| !Arc::ptr_eq(&run.progress, &observe))
                    {
                        return false;
                    }
                    let value = observe.load(Ordering::Acquire);
                    if value != last {
                        last = value;
                        cx.notify();
                    }
                    true
                });
                if !matches!(active, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
        let completed = request.notebook.clone();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { analyze_notebook(&request, &cancelled, &progress) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.speakers.running = None;
                let notice = match result {
                    Ok(Some(DetectedSpeakers { change, names })) if change.changed => {
                        let warning = change.warning.clone();
                        if reader.speaker_notebook().as_ref() == Some(&completed)
                            && !reader.editing_notebook()
                            && !reader.loading
                        {
                            reader.notebook = Some(change.notebook);
                            if let Some(playback) = &mut reader.playback {
                                playback.stop_speaker_sample();
                            }
                            reader.speakers.review.reset_notebook();
                            reader.speakers.qualification.outcome =
                                if reader.speakers.open { names } else { None };
                            if !matches!(
                                reader.speakers.qualification.outcome,
                                Some(qualification::Outcome::Review(_))
                            ) {
                                reader.find_saved_voices(cx);
                            }
                        }
                        DetectionNotice::Done(warning)
                    }
                    Ok(_) => DetectionNotice::NoVoices,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                        DetectionNotice::Cancelled
                    }
                    Err(error) => DetectionNotice::Failed(error.to_string()),
                };
                reader.speakers.notices.insert(completed, notice);
                reader.continue_speaker_detection(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn speaker_detection_running(&self) -> bool {
        self.speakers.running.is_some()
    }
}

fn analyze_notebook(
    request: &DetectionRequest,
    cancelled: &AtomicBool,
    progress: &AtomicU8,
) -> io::Result<Option<DetectedSpeakers>> {
    let path = &request.notebook.path;
    let version = &request.notebook.version;
    let notebook = SpeakerAnalysis::open(path, version)?;
    let paths = notebook
        .audio()
        .filter(|(source, _)| {
            request.source.is_none_or(|chosen| chosen == *source)
                && (!request.automatic
                    || !notebook
                        .overview()
                        .iter()
                        .any(|entry| entry.source == *source && entry.has_identity))
        })
        .collect::<Vec<_>>();
    if paths.is_empty() {
        return Ok(None);
    }
    let local = LocalSpeakers::discover()?;
    let mut qualification = request.qualification.as_ref().map(|report| {
        qualification::CandidateSearch::start(&local, Arc::clone(report)).map_err(|error| {
            if error.kind() == io::ErrorKind::WouldBlock {
                qualification::Outcome::Changed
            } else {
                qualification::Outcome::Unavailable
            }
        })
    });
    let mut tracks = Vec::new();
    let mut failed = None;
    let count = paths.len();
    for (index, (source, path)) in paths.into_iter().enumerate() {
        match local.analyze(path, request.count, cancelled, |percent| {
            let percent = usize::from(percent);
            let factor = if request.qualification.is_some() {
                90
            } else {
                100
            };
            let percent = (index * 100 + percent * factor / 100) / count;
            progress.fetch_max(percent as u8, Ordering::AcqRel);
        }) {
            Ok(analysis) if !analysis.spans.is_empty() => {
                if let Some(Ok(search)) = &mut qualification
                    && let Err(error) = search.add_track(&local, source, path, &analysis, cancelled)
                {
                    if error.kind() == io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                    qualification = Some(Err(qualification::Outcome::Unavailable));
                }
                tracks.push(SpeakerAnalysisTrack {
                    source,
                    spans: analysis
                        .spans
                        .into_iter()
                        .map(|span| SpeakerSpan {
                            start_ms: span.start_ms,
                            end_ms: span.end_ms,
                            cluster: span.cluster,
                        })
                        .collect(),
                });
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
            Err(error) => {
                failed.get_or_insert(error);
            }
        }
        progress.fetch_max(((index + 1) * 100 / count) as u8, Ordering::AcqRel);
    }
    if cancelled.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Speaker detection was cancelled.",
        ));
    }
    if tracks.is_empty() {
        return failed.map_or(Ok(None), Err);
    }
    let (mut result, names) = match qualification {
        Some(Ok(search)) => {
            let (change, snapshot) = notebook.commit_for_voice_review(&tracks)?;
            (change, Some(search.finish(&local, snapshot)))
        }
        Some(Err(outcome)) => (notebook.commit(&tracks, false)?, Some(outcome)),
        None => (notebook.commit(&tracks, request.automatic)?, None),
    };
    if !result.changed
        && let Some(error) = failed
    {
        return Err(error);
    }
    if let Some(error) = failed {
        add_warning(
            &mut result,
            format!("One audio track could not be analyzed. {error}"),
        );
    }
    update_summary(&mut result, path, version);
    Ok(Some(DetectedSpeakers {
        change: result,
        names,
    }))
}

fn update_summary(change: &mut TextChange, path: &Path, version: &str) {
    if change.changed
        && let Err(error) = SummaryStore::mark_transcript_stale(path, version)
    {
        add_warning(change, error.to_string());
    }
}

fn add_warning(change: &mut TextChange, text: String) {
    if let Some(warning) = &mut change.warning {
        warning.push(' ');
        warning.push_str(&text);
    } else {
        change.warning = Some(text);
    }
}

fn displayed_speakers(book: &Notebook) -> BTreeMap<&str, &TranscriptRow> {
    let mut speakers: BTreeMap<&str, &TranscriptRow> = BTreeMap::new();
    for row in &book.transcript {
        if !row.marker
            && row.speaker_participant_id.is_none()
            && let Some(key) = &row.cluster_key
        {
            speakers
                .entry(key.as_str())
                .and_modify(|previous| {
                    if speaker_sample_ms(row) > speaker_sample_ms(previous) {
                        *previous = row;
                    }
                })
                .or_insert(row);
        }
    }
    speakers
}

fn speaker_sample_ms(row: &TranscriptRow) -> u64 {
    row.end_ms
        .saturating_sub(row.start_ms)
        .min(SPEAKER_SAMPLE_MS)
}

fn speech_tracks(book: &Notebook) -> Vec<SpeakerSource> {
    [
        (SpeakerSource::Local, "Local", "local"),
        (SpeakerSource::Remote, "Remote", "remote"),
    ]
    .into_iter()
    .filter_map(|(source, name, stem)| {
        (book
            .audio
            .iter()
            .any(|file| file.file_stem().is_some_and(|value| value == stem))
            && book
                .transcript
                .iter()
                .any(|row| row.source == name && !row.marker && row.end_ms > row.start_ms))
        .then_some(source)
    })
    .collect()
}

pub(super) fn speaker_label(row: &TranscriptRow, language: Language) -> String {
    if let Some((source, number)) = anonymous_speaker(row) {
        match source {
            "Local" => {
                return language.pick(
                    format!("Microphone speaker {number}"),
                    format!("Voix micro {number}"),
                );
            }
            "Remote" => {
                return language.pick(
                    format!("Meeting speaker {number}"),
                    format!("Voix réunion {number}"),
                );
            }
            _ => {}
        }
    }
    match (row.source.as_str(), row.label.as_str()) {
        ("Local", "Me") => language.pick("Me", "Moi").into(),
        ("Remote", "Them") => language.pick("Them", "Autres").into(),
        ("System", "Recording event") => language
            .pick("Recording event", "Événement d’enregistrement")
            .into(),
        ("System", "Unattributed") => language.pick("Unattributed", "Sans intervenant").into(),
        _ => row.label.clone(),
    }
}

pub(super) fn transcript_cue(
    cue: sonafolio_notebook::speaker_hints::LineCue<'_>,
    language: Language,
) -> String {
    use sonafolio_notebook::speaker_hints::{LineCue, TileKind};
    match cue {
        LineCue::SavedVoice(name) => language.pick(
            format!("Possible saved voice · {name}"),
            format!("Voix mémorisée possible · {name}"),
        ),
        LineCue::MeetingTile(tile) if tile.kind == TileKind::Individual => language.pick(
            format!("Meeting tile · {}", tile.name),
            format!("Vignette de réunion · {}", tile.name),
        ),
        LineCue::MeetingTile(tile) => language.pick(
            format!("Shared device · {}", tile.name),
            format!("Appareil partagé · {}", tile.name),
        ),
    }
}

pub(super) fn meeting_speaker_cue(name: &str, language: Language) -> String {
    if sonafolio_notebook::speaker_hints::room_tile(name) {
        language.pick(
            format!("Shared device · {name}"),
            format!("Appareil partagé · {name}"),
        )
    } else {
        language.pick(
            format!("Possible speaker · {name}"),
            format!("Intervenant possible · {name}"),
        )
    }
}

pub(super) fn anonymous_speaker(row: &TranscriptRow) -> Option<(&str, u64)> {
    row.anonymous_speaker()
}

impl DetectionNotice {
    fn label(&self, locale: Language) -> String {
        match self {
            Self::Done(Some(warning)) => locale.pick(
                format!("Speakers updated. {warning}"),
                format!("Intervenants mis à jour. {warning}"),
            ),
            Self::Done(None) => locale
                .pick("Speakers updated", "Intervenants mis à jour")
                .into(),
            Self::NoVoices => locale
                .pick(
                    "No new speakers were assigned.",
                    "Aucun nouvel intervenant n’a été attribué.",
                )
                .into(),
            Self::Cancelled => locale
                .pick(
                    "Speaker detection cancelled",
                    "Détection des intervenants annulée",
                )
                .into(),
            Self::Failed(error) => locale.pick(
                format!("Speaker detection failed. {error}"),
                format!("La détection des intervenants a échoué. {error}"),
            ),
        }
    }
}
