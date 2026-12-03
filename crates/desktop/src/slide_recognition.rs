use super::{Reader, appearance::language, button, model_guide::default_models, settings::option};
use gpui::{AnyElement, Context, PathPromptOptions, Role, div, prelude::*};
use localscribe_notebook::{Notebook, Slide};
use localscribe_slide_ocr::{
    Availability, Backend, Engine, Languages, ModelData, Runtime, Settings,
};
use std::{
    collections::{HashSet, VecDeque},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

const SLIDES_PER_BATCH: usize = 32;

struct ActiveBatch {
    path: PathBuf,
    cancelled: Arc<AtomicBool>,
    ids: Vec<String>,
}

pub(super) struct SlideRecognition {
    pub settings: Settings,
    runtime: Arc<Runtime>,
    pending: VecDeque<Batch>,
    active: Option<ActiveBatch>,
    notice: Option<(PathBuf, String)>,
    diagnostics: Option<String>,
    checking: Option<Arc<AtomicBool>>,
    model_download: Option<Arc<AtomicBool>>,
    download_notice: Option<String>,
    show_tesseract: bool,
}

impl SlideRecognition {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            runtime: Arc::new(Runtime::default()),
            pending: VecDeque::new(),
            active: None,
            notice: None,
            diagnostics: None,
            checking: None,
            model_download: None,
            download_notice: None,
            show_tesseract: false,
        }
    }

    fn enqueue_missing(&mut self, path: &Path, slides: &[Slide]) {
        let mut queued = HashSet::new();
        if let Some(active) = &self.active
            && active.path == path
        {
            queued.extend(active.ids.iter().map(String::as_str));
        }
        queued.extend(
            self.pending
                .iter()
                .filter(|batch| batch.path == path)
                .flat_map(|batch| batch.slides.iter().map(|slide| slide.id.as_str())),
        );
        let remaining: Vec<_> = slides
            .iter()
            .filter(|slide| {
                slide.ocr_text.as_deref().is_none_or(str::is_empty)
                    && !slide.sha256.is_empty()
                    && queued.insert(slide.id.as_str())
            })
            .collect();
        for slides in remaining.chunks(SLIDES_PER_BATCH) {
            self.pending.push_back(Batch {
                path: path.to_owned(),
                slides: slides.iter().map(|slide| (*slide).clone()).collect(),
                replace: false,
            });
        }
    }

    pub(super) fn models_busy(&self) -> bool {
        self.model_download.is_some() || self.checking.is_some() || self.active.is_some()
    }
}

struct Batch {
    path: PathBuf,
    slides: Vec<Slide>,
    replace: bool,
}

#[derive(Default)]
struct Outcome {
    saved: Vec<(Slide, String)>,
    last_error: Option<io::Error>,
    blank: usize,
    limited_language_support: bool,
    read_text: bool,
}

fn recognize_batch(
    batch: Batch,
    service: &Runtime,
    settings: Settings,
    roots: &[PathBuf],
    cancelled: &AtomicBool,
) -> Outcome {
    let mut result = Outcome::default();
    let runtime = match service.recognizer(&settings, roots, cancelled) {
        Ok(runtime) => runtime,
        Err(error) => {
            return Outcome {
                last_error: Some(error),
                ..result
            };
        }
    };
    for slide in batch.slides {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        let recognized = runtime
            .recognize(&slide.path, &slide.sha256, cancelled)
            .and_then(|recognition| {
                result.limited_language_support |= !recognition.availability.covers_languages;
                let text = recognition.text;
                if text.is_empty() {
                    return Ok((None, true));
                }
                if cancelled.load(Ordering::Relaxed) {
                    return Ok((None, false));
                }
                let saved = Notebook::save_slide_text(&batch.path, &slide, &text, batch.replace)?;
                result.read_text = true;
                Ok((saved.then_some(text), false))
            });
        match recognized {
            Ok((Some(text), _)) => result.saved.push((slide, text)),
            Ok((None, blank)) => result.blank += usize::from(blank),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => break,
            Err(error) => result.last_error = Some(error),
        }
    }
    result
}

impl Reader {
    pub(super) fn queue_new_slide_recognition(
        &mut self,
        path: &Path,
        book: &Notebook,
        cx: &mut Context<Self>,
    ) {
        self.slide_recognition.enqueue_missing(path, &book.slides);
        self.advance_slide_recognition(cx);
    }

    fn advance_slide_recognition(&mut self, cx: &mut Context<Self>) {
        if self.slide_recognition.active.is_some() {
            return;
        }
        let Some(batch) = self.slide_recognition.pending.pop_front() else {
            return;
        };
        let settings = self.slide_recognition.settings.clone();
        let runtime = Arc::clone(&self.slide_recognition.runtime);
        let roots = model_roots();
        let path = batch.path.clone();
        let manual = batch.replace;
        let cancelled = Arc::new(AtomicBool::new(false));
        self.slide_recognition.active = Some(ActiveBatch {
            path: path.clone(),
            cancelled: Arc::clone(&cancelled),
            ids: batch.slides.iter().map(|slide| slide.id.clone()).collect(),
        });
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let stop = Arc::clone(&cancelled);
            let result = cx.background_spawn(async move {
                recognize_batch(batch, &runtime, settings, &roots, &stop)
            }).await;
            _ = reader.update(cx, |reader, cx| {
                reader.slide_recognition.active = None;
                if reader.local_path.as_ref() == Some(&path) {
                    let locale = language(cx);
                    if let Some(book) = &mut reader.notebook {
                        for (source, text) in &result.saved {
                            if let Some(slide) = book.slides.iter_mut().find(|slide| {
                                slide.id == source.id && slide.sha256 == source.sha256
                            }) {
                                slide.ocr_text = Some(text.clone());
                            }
                        }
                    }
                    let message = if cancelled.load(Ordering::Relaxed) {
                        Some(locale.pick("Text recognition stopped.", "Reconnaissance du texte arrêtée.").to_owned())
                    } else if let Some(error) = &result.last_error {
                        Some(locale.pick(
                            format!("Slide text recognition needs attention. {error}"),
                            format!("La reconnaissance du texte des diapositives a rencontré un problème. {error}"),
                        ))
                    } else if result.blank > 0 && result.saved.is_empty() {
                        Some(locale.pick("No readable text was found.", "Aucun texte lisible n’a été trouvé.").to_owned())
                    } else if result.limited_language_support {
                        Some(locale.pick(
                            "Slide text was recognized with one of the selected languages. Check slide text settings to use both.",
                            "Le texte a été reconnu avec une seule des langues sélectionnées. Vérifiez les paramètres pour utiliser les deux.",
                        ).to_owned())
                    } else if manual && result.read_text {
                        Some(locale.pick("Slide text is ready.", "Le texte de la diapositive est prêt.").to_owned())
                    } else {
                        None
                    };
                    if let Some(message) = message {
                        reader.slide_recognition.notice = Some((path, message));
                    }
                }
                reader.advance_slide_recognition(cx);
                cx.notify();
            });
        }).detach();
    }

    pub(super) fn slide_text_action(&self, slide: &Slide, cx: &mut Context<Self>) -> AnyElement {
        let locale = language(cx);
        if self
            .slide_recognition
            .active
            .as_ref()
            .is_some_and(|batch| Some(&batch.path) == self.local_path.as_ref())
        {
            return button(
                "cancel-slide-text",
                locale
                    .pick(
                        "Stop text recognition",
                        "Arrêter la reconnaissance du texte",
                    )
                    .into(),
                |reader, cx| {
                    if let Some(active) = &reader.slide_recognition.active {
                        active.cancelled.store(true, Ordering::Relaxed);
                        reader
                            .slide_recognition
                            .pending
                            .retain(|batch| batch.path != active.path);
                    }
                    cx.notify();
                },
                cx,
            )
            .into_any_element();
        }
        let already_has_text = slide
            .ocr_text
            .as_deref()
            .is_some_and(|text| !text.is_empty());
        let label = if already_has_text {
            locale.pick(
                "Retry text recognition",
                "Relancer la reconnaissance du texte",
            )
        } else {
            locale.pick(
                "Recognize slide text",
                "Reconnaître le texte de la diapositive",
            )
        };
        let slide = slide.clone();
        button(
            "recognize-slide",
            label.to_owned(),
            move |reader, cx| {
                let Some(path) = reader.local_path.clone() else {
                    return;
                };
                reader.slide_recognition.notice = None;
                // A manual retry takes priority over future background batches.
                reader.slide_recognition.pending.retain(|batch| {
                    !batch.replace
                        || batch.path != path
                        || batch
                            .slides
                            .first()
                            .is_none_or(|pending| pending.id != slide.id)
                });
                reader.slide_recognition.pending.push_front(Batch {
                    path,
                    slides: vec![slide.clone()],
                    replace: true,
                });
                reader.advance_slide_recognition(cx);
                cx.notify();
            },
            cx,
        )
        .into_any_element()
    }

    pub(super) fn slide_text_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let path = self.local_path.as_ref()?;
        let notice = if self
            .slide_recognition
            .active
            .as_ref()
            .is_some_and(|active| &active.path == path)
        {
            language(cx)
                .pick(
                    "Recognizing slide text…",
                    "Reconnaissance du texte de la diapositive…",
                )
                .to_owned()
        } else if self
            .slide_recognition
            .pending
            .iter()
            .any(|batch| &batch.path == path)
        {
            language(cx)
                .pick(
                    "Text recognition queued…",
                    "Reconnaissance du texte en attente…",
                )
                .to_owned()
        } else {
            self.slide_recognition
                .notice
                .as_ref()
                .filter(|(active, _)| active == path)?
                .1
                .clone()
        };
        Some(
            div()
                .id("slide-text-status")
                .role(Role::Status)
                .aria_label(notice.clone())
                .child(notice)
                .into_any_element(),
        )
    }

    pub(super) fn render_slide_text_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let settings = &self.slide_recognition.settings;
        let heading = locale.pick(
            "Slide text recognition",
            "Reconnaissance du texte des diapositives",
        );
        let system = if cfg!(target_os = "macos") {
            "Apple Vision"
        } else {
            "Windows OCR"
        };
        let mut engines = div().flex().flex_wrap().gap_2();
        for (index, (choice, label)) in [
            (Engine::Automatic, locale.pick("Automatic", "Automatique")),
            (Engine::System, system),
            (Engine::Tesseract, "Tesseract 5"),
        ]
        .into_iter()
        .enumerate()
        {
            engines = engines.child(option(
                ("ocr-engine", index),
                label,
                settings.engine == choice,
                move |reader, cx| {
                    reader.slide_recognition.settings.engine = choice;
                    reader.slide_settings_changed(cx);
                },
                cx,
            ));
        }
        let mut languages = div().flex().flex_wrap().gap_2();
        for (index, (choice, label)) in [
            (
                Languages::FrenchAndEnglish,
                locale.pick("French and English", "Français et anglais"),
            ),
            (
                Languages::French,
                locale.pick("French slides", "Diapositives en français"),
            ),
            (
                Languages::English,
                locale.pick("English slides", "Diapositives en anglais"),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            languages = languages.child(option(
                ("ocr-language", index),
                label,
                settings.languages == choice,
                move |reader, cx| {
                    reader.slide_recognition.settings.languages = choice;
                    reader.slide_settings_changed(cx);
                },
                cx,
            ));
        }
        let mut panel = div()
            .id("slide-text-settings")
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("slide-text-settings-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .aria_label(heading)
                    .child(heading),
            )
            .child(engines)
            .child(languages);
        if self.slide_recognition.checking.is_some() {
            let message = locale.pick(
                "Checking slide text recognition…",
                "Vérification de la reconnaissance du texte des diapositives…",
            );
            panel = panel.child(
                div()
                    .id("slide-text-diagnostics-progress")
                    .role(Role::Status)
                    .aria_label(message)
                    .child(message),
            );
        } else {
            panel = panel.child(
                div().flex().child(button(
                    "check-slide-text",
                    locale
                        .pick(
                            "Check slide text recognition",
                            "Vérifier la reconnaissance du texte des diapositives",
                        )
                        .into(),
                    Reader::check_slide_text,
                    cx,
                )),
            );
        }
        if let Some(diagnostics) = &self.slide_recognition.diagnostics {
            panel = panel.child(
                div()
                    .id("slide-text-diagnostics")
                    .role(Role::Status)
                    .aria_label(diagnostics.clone())
                    .child(diagnostics.clone()),
            );
        }
        let tesseract =
            settings.engine == Engine::Tesseract || self.slide_recognition.show_tesseract;
        if settings.engine != Engine::Tesseract && settings.engine != Engine::System {
            let label = if tesseract {
                locale.pick("Hide Tesseract options", "Masquer les options Tesseract")
            } else {
                locale.pick("Tesseract options", "Options Tesseract")
            };
            panel = panel.child(div().flex().child(button(
                "show-tesseract-options",
                label.into(),
                |reader, cx| {
                    reader.slide_recognition.show_tesseract =
                        !reader.slide_recognition.show_tesseract;
                    cx.notify();
                },
                cx,
            )));
        }
        if settings.engine != Engine::System && tesseract {
            panel = panel.child(self.render_tesseract_options(cx));
        }
        if self.slide_recognition.model_download.is_some() {
            let label = locale.pick(
                "Downloading slide language data…",
                "Téléchargement des données linguistiques des diapositives…",
            );
            panel = panel
                .child(
                    div()
                        .id("ocr-download-status")
                        .role(Role::Status)
                        .aria_label(label)
                        .child(label),
                )
                .child(
                    div().flex().child(button(
                        "cancel-ocr-model-download",
                        locale
                            .pick(
                                "Cancel slide model download",
                                "Annuler le téléchargement des modèles de diapositives",
                            )
                            .into(),
                        |reader, cx| {
                            if let Some(cancelled) = &reader.slide_recognition.model_download {
                                cancelled.store(true, Ordering::Relaxed);
                            }
                            cx.notify();
                        },
                        cx,
                    )),
                );
        }
        if let Some(notice) = &self.slide_recognition.download_notice {
            panel = panel.child(
                div()
                    .id("ocr-download-result")
                    .role(Role::Status)
                    .aria_label(notice.clone())
                    .child(notice.clone()),
            );
        }
        panel
    }

    fn render_tesseract_options(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let settings = &self.slide_recognition.settings;
        let mut panel = div().flex().gap_2().flex_col().child(
            div().flex().flex_wrap().gap_2().child(button(
                "choose-tesseract",
                locale
                    .pick(
                        "Choose Tesseract 5 executable",
                        "Choisir l’exécutable de Tesseract 5",
                    )
                    .into(),
                Reader::choose_tesseract,
                cx,
            )),
        );
        if let Some(path) = &settings.executable {
            panel = panel
                .child(div().text_sm().child(path.display().to_string()))
                .child(
                    div().flex().child(button(
                        "reset-tesseract",
                        locale
                            .pick("Use installed Tesseract", "Utiliser Tesseract installé")
                            .into(),
                        |reader, cx| {
                            reader.slide_recognition.settings.executable = None;
                            reader.slide_settings_changed(cx);
                        },
                        cx,
                    )),
                );
        }
        let mut choices = div().flex().flex_wrap().gap_2();
        for (index, (choice, label)) in [
            (
                ModelData::Automatic,
                locale.pick(
                    "Automatic language data",
                    "Données linguistiques automatiques",
                ),
            ),
            (
                ModelData::EngineDefault,
                locale.pick(
                    "Installed language data",
                    "Données linguistiques installées",
                ),
            ),
            (
                ModelData::Fast,
                locale.pick("Faster recognition", "Reconnaissance plus rapide"),
            ),
            (
                ModelData::Best,
                locale.pick("More detailed recognition", "Reconnaissance plus détaillée"),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            choices = choices.child(option(
                ("ocr-data", index),
                label,
                settings.model_data == choice,
                move |reader, cx| {
                    reader.slide_recognition.settings.model_data = choice;
                    reader.slide_settings_changed(cx);
                },
                cx,
            ));
        }
        panel = panel.child(choices);
        if self.slide_recognition.model_download.is_none()
            && matches!(settings.model_data, ModelData::Fast | ModelData::Best)
        {
            panel = panel.child(
                div().flex().child(button(
                    "download-slide-languages",
                    locale
                        .pick(
                            "Download slide language data",
                            "Télécharger les données linguistiques des diapositives",
                        )
                        .into(),
                    Reader::download_slide_languages,
                    cx,
                )),
            );
        }
        panel
    }

    fn download_slide_languages(&mut self, cx: &mut Context<Self>) {
        let family = match self.slide_recognition.settings.model_data {
            ModelData::Fast => "fast",
            ModelData::Best => "best",
            _ => return,
        };
        if self.slide_recognition.model_download.is_some() {
            return;
        }
        let Some(directory) = default_models() else {
            self.slide_recognition.download_notice = Some(
                language(cx)
                    .pick(
                        "Sonafolio could not find a folder for the slide models.",
                        "Sonafolio n’a pas trouvé de dossier pour les modèles de diapositives.",
                    )
                    .to_owned(),
            );
            cx.notify();
            return;
        };
        let languages = self.slide_recognition.settings.languages.tesseract_codes();
        let cancel = Arc::new(AtomicBool::new(false));
        self.slide_recognition.model_download = Some(Arc::clone(&cancel));
        self.slide_recognition.download_notice = None;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx.background_spawn(async move {
                let bytes = AtomicU64::new(0);
                languages.iter().try_for_each(|language| {
                    localscribe_speech::download_catalog_component(
                        &format!("ocr-{family}-{language}"), &directory, &cancel, &bytes,
                    ).map(|_| ())
                })
            }).await;
            _ = reader.update(cx, |reader, cx| {
                let locale = language(cx);
                reader.slide_recognition.model_download = None;
                reader.slide_recognition.download_notice = Some(match result {
                    Ok(()) => locale.pick("Slide language data is installed.", "Les données linguistiques des diapositives sont installées.").to_owned(),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => locale.pick(
                        "Slide model download cancelled.", "Téléchargement des modèles de diapositives annulé.",
                    ).to_owned(),
                    Err(error) => locale.pick(format!("Could not download the slide language data. {error}"), format!("Impossible de télécharger les données linguistiques des diapositives. {error}")),
                });
                cx.notify();
            });
        }).detach();
    }

    fn slide_settings_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(checking) = self.slide_recognition.checking.take() {
            checking.store(true, Ordering::Relaxed);
        }
        self.slide_recognition.diagnostics = None;
        self.save_preferences();
        cx.notify();
    }

    fn check_slide_text(&mut self, cx: &mut Context<Self>) {
        if self.slide_recognition.checking.is_some() {
            return;
        }
        let settings = self.slide_recognition.settings.clone();
        let runtime = Arc::clone(&self.slide_recognition.runtime);
        let cancelled = Arc::new(AtomicBool::new(false));
        self.slide_recognition.checking = Some(Arc::clone(&cancelled));
        self.slide_recognition.diagnostics = None;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let stop = Arc::clone(&cancelled);
            let result = cx
                .background_spawn(async move { runtime.check(&settings, &model_roots(), &stop) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                let state = &mut reader.slide_recognition;
                if !state
                    .checking
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &cancelled))
                {
                    return;
                }
                state.checking = None;
                let locale = language(cx);
                state.diagnostics = Some(match result {
                    Ok(availability) => recognition_status(availability, locale),
                    Err(error) => locale.pick(
                        format!("Slide text recognition is unavailable. {error}"),
                        format!(
                            "La reconnaissance du texte des diapositives est indisponible. {error}"
                        ),
                    ),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_tesseract(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |reader, cx| {
            let Some(path) = picked
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|paths| paths.into_iter().next())
            else {
                return;
            };
            _ = reader.update(cx, |reader, cx| {
                reader.slide_recognition.settings.executable = Some(path);
                reader.slide_settings_changed(cx);
            });
        })
        .detach();
    }
}

fn model_roots() -> Vec<PathBuf> {
    let mut roots = default_models().into_iter().collect::<Vec<_>>();
    if let Some(bundled) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|directory| directory.join("models")))
        && bundled.is_dir()
        && !roots.contains(&bundled)
    {
        roots.push(bundled);
    }
    roots
}

fn recognition_status(availability: Availability, locale: super::appearance::Language) -> String {
    let engine = match availability.backend {
        Backend::Windows => "Windows OCR",
        Backend::Vision => "Apple Vision",
        Backend::Tesseract => "Tesseract 5",
    };
    if availability.covers_languages {
        return locale.pick(format!("{engine} is ready."), format!("{engine} est prêt."));
    }
    locale.pick(
        format!("{engine} is ready for one of the selected languages. Install the other language or use Tesseract 5 for both."),
        format!("{engine} est prêt pour l’une des langues sélectionnées. Installez l’autre langue ou utilisez Tesseract 5 pour les deux."),
    )
}

#[cfg(test)]
mod presentation_queue_tests {
    use super::*;

    #[test]
    fn long_decks_are_queued_once_and_recognized_pages_are_skipped() {
        let slides: Vec<_> = (0..100)
            .map(|i| Slide {
                id: i.to_string(),
                path: PathBuf::from(format!("{i}.jpg")),
                sha256: "captured".into(),
                elapsed_ms: i * 1_000,
                provider: "test".into(),
                pinned: false,
                ocr_text: if i == 22 {
                    Some("already saved".into())
                } else {
                    None
                },
            })
            .collect();
        let mut recognition = SlideRecognition::new(Settings::default());
        let path = Path::new("notebook");
        recognition.enqueue_missing(path, &slides);
        recognition.enqueue_missing(path, &slides);
        assert!(
            recognition
                .pending
                .iter()
                .all(|batch| batch.slides.len() <= SLIDES_PER_BATCH)
        );
        let queued: Vec<_> = recognition
            .pending
            .iter()
            .flat_map(|batch| batch.slides.iter())
            .collect();
        assert_eq!(queued.len(), 99);
        assert_eq!(queued.last().unwrap().id, "99");
        assert!(queued.iter().all(|frame| frame.id != "22"));
    }
}
