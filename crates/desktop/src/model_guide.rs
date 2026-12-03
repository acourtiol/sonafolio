mod calibration;

pub(super) use calibration::{parakeet_configuration, whisper_configuration};

use super::{
    Reader, button,
    preferences::Preferences,
    speech_engines::{Engine, graphics_memory},
};
use crate::appearance::{Language, colors, language};
use gpui::{Context, PathPromptOptions, Role, div, prelude::*};
use localscribe_speech::{
    Configuration,
    catalog::{
        Family, HardwareBudget, LanguagePreference, ModelCandidate, ModelChoice, ModelPreferences,
        Priority, catalog_models, choose_model, installed_models, model_family,
        recommendation_rank,
    },
    download_model, has_vitisai_encoder,
    managed_runtime::Compute,
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

struct Scan {
    hardware: HardwareBudget,
    models: Vec<ModelCandidate>,
    downloads: Vec<ModelCandidate>,
    parakeet_runtime: Option<(PathBuf, PathBuf)>,
    benchmarks: calibration::Benchmarks,
}

struct Download {
    family: Family,
    bytes: u64,
    received: AtomicU64,
    cancelled: AtomicBool,
}

#[derive(Default)]
pub(super) struct ModelGuide {
    pub choice: ModelChoice,
    language: LanguagePreference,
    priority: Priority,
    directory: Option<PathBuf>,
    scan: Option<Scan>,
    scan_id: u64,
    manual: bool,
    download: Option<Arc<Download>>,
    calibration: calibration::CalibrationUi,
}

impl Scan {
    fn directory(
        directory: Option<&Path>,
        compute: Compute,
        allow_parakeet: bool,
        calibration_inputs: calibration::Inputs,
        language: LanguagePreference,
    ) -> Self {
        let mlx = calibration_inputs.mlx;
        let mut system = sysinfo::System::new();
        system.refresh_memory();
        let available_ram = system.available_memory();
        let mut models = directory.map_or_else(Vec::new, |path| installed_models(path, mlx));
        if compute == Compute::Npu {
            models.retain(|model| has_vitisai_encoder(&model.path));
        }
        let parakeet_runtime = if allow_parakeet {
            localscribe_speakers::local_helper_paths().ok()
        } else {
            None
        };
        let mut downloads = directory
            .filter(|path| !mlx && compute != Compute::Npu && path.is_absolute())
            .map_or_else(Vec::new, catalog_models);
        if parakeet_runtime.is_none() {
            models.retain(|model| model.family != Family::Parakeet);
            downloads.retain(|model| model.family != Family::Parakeet);
        }
        let hardware = HardwareBudget {
            available_ram,
            gpu_budget: graphics_memory(available_ram, compute),
            cpu_threads: std::thread::available_parallelism().map_or(1, usize::from),
        };
        let device = calibration::device_identity(
            &mut system,
            hardware.cpu_threads,
            &calibration_inputs.drivers,
        );
        let benchmarks = calibration::Benchmarks::discover(
            &models,
            calibration_inputs,
            parakeet_runtime.as_ref(),
            device,
            hardware,
            language,
        );
        Self {
            hardware,
            models,
            downloads,
            parakeet_runtime,
            benchmarks,
        }
    }
}

impl ModelGuide {
    pub fn from_preferences(preferences: &Preferences, model: Option<&Path>) -> Self {
        let choice = preferences.speech_choice.unwrap_or_else(|| {
            model.map_or(ModelChoice::Automatic, |path| {
                model_family(path).map_or(ModelChoice::Custom, ModelChoice::Family)
            })
        });
        let choice = match choice {
            ModelChoice::Family(family) if !family.supports(preferences.speech_language) => {
                if preferences.speech_choice.is_none() {
                    ModelChoice::Family(family)
                } else {
                    ModelChoice::Automatic
                }
            }
            _ => choice,
        };
        let language = match choice {
            ModelChoice::Family(family) if !family.supports(preferences.speech_language) => {
                LanguagePreference::English
            }
            _ => preferences.speech_language,
        };
        Self {
            choice,
            language,
            priority: preferences.speech_priority,
            directory: preferences.speech_models_dir.clone(),
            ..Self::default()
        }
    }

    pub fn save_to(&self, preferences: &mut Preferences) {
        preferences.speech_choice = Some(self.choice);
        preferences.speech_language = self.language;
        preferences.speech_priority = self.priority;
        preferences.speech_models_dir = self.directory.clone();
    }

    pub fn language_code(&self) -> Option<String> {
        self.language.code().map(str::to_owned)
    }

    pub(super) fn set_initial_preferences(
        &mut self,
        language: LanguagePreference,
        priority: Priority,
    ) {
        self.language = language;
        self.priority = priority;
    }

    fn selected_by_estimate(&self, family: Option<Family>) -> Option<&ModelCandidate> {
        let scan = self.scan.as_ref()?;
        choose_model(
            &scan.models,
            family,
            self.model_preferences(),
            scan.hardware,
        )
    }

    fn measured(&self, family: Option<Family>, live: bool) -> Option<&calibration::Target> {
        let scan = self.scan.as_ref()?;
        scan.benchmarks
            .best(family, self.model_preferences(), scan.hardware, live)
    }

    fn selected(&self, family: Option<Family>, live: bool) -> Option<&ModelCandidate> {
        self.measured(family, live)
            .map(|target| &target.model)
            .or_else(|| self.selected_by_estimate(family))
    }

    fn measured_choice(&self, live: bool) -> Option<&calibration::Target> {
        let family = match self.choice {
            ModelChoice::Automatic => None,
            ModelChoice::Family(family) => Some(family),
            ModelChoice::Custom | ModelChoice::AudioOnly => return None,
        };
        self.measured(family, live)
    }

    pub fn calibrated_configuration(&self, live: bool) -> Option<(Configuration, Option<Engine>)> {
        let target = self.measured_choice(live)?;
        let device = &self.scan.as_ref()?.benchmarks.device;
        target
            .is_current(self.language, device)
            .then(|| (target.configuration.clone(), target.engine.clone()))
    }

    pub fn calibrated_backend(&self, live: bool) -> Option<&str> {
        self.measured_choice(live)?.measured_backend()
    }

    fn suggested_download(&self, family: Option<Family>) -> Option<&ModelCandidate> {
        let scan = self.scan.as_ref()?;
        let model = choose_model(
            &scan.downloads,
            family,
            self.model_preferences(),
            scan.hardware,
        )?;
        (!scan
            .models
            .iter()
            .any(|existing| existing.path == model.path))
        .then_some(model)
    }

    fn model_preferences(&self) -> ModelPreferences {
        ModelPreferences {
            language: self.language,
            priority: self.priority,
        }
    }

    pub(super) fn library_offer(&self, family: Family) -> Option<&ModelCandidate> {
        let scan = self.scan.as_ref()?;
        let mut preference = self.model_preferences();
        if !family.supports(preference.language) {
            preference.language = LanguagePreference::English;
        }
        choose_model(&scan.downloads, Some(family), preference, scan.hardware)
    }

    pub(super) fn library_rank(
        &self,
        family: Family,
        priority: Option<Priority>,
    ) -> (bool, bool, usize) {
        let Some(scan) = &self.scan else {
            return (
                false,
                false,
                Family::ALL
                    .iter()
                    .position(|choice| *choice == family)
                    .unwrap_or_default(),
            );
        };
        let mut preference = self.model_preferences();
        let fits =
            self.library_offer(family).is_some() || self.selected(Some(family), false).is_some();
        let language_mismatch = !family.supports(preference.language);
        if let Some(priority) = priority {
            preference.priority = priority;
        }
        (
            priority.is_none() && language_mismatch,
            priority.is_none() && !fits,
            recommendation_rank(
                family,
                preference,
                scan.hardware.gpu_budget.is_some(),
                scan.hardware,
            ),
        )
    }

    pub(super) fn library_speed(&self, family: Family) -> Option<u64> {
        self.scan.as_ref()?.benchmarks.library_speed(family)
    }

    pub fn preparing_parakeet(&self, live: bool) -> bool {
        match self.choice {
            ModelChoice::Family(Family::Parakeet) => true,
            ModelChoice::Automatic => self
                .selected(None, live)
                .or_else(|| self.suggested_download(None))
                .is_some_and(|model| model.family == Family::Parakeet),
            _ => false,
        }
    }

    pub fn parakeet_runtime(&self) -> Option<&(PathBuf, PathBuf)> {
        self.scan.as_ref()?.parakeet_runtime.as_ref()
    }

    fn catalog_model(&self, locale: Language) -> Result<Option<&ModelCandidate>, String> {
        let family = match self.choice {
            ModelChoice::Automatic => None,
            ModelChoice::Family(family) => Some(family),
            _ => return Ok(None),
        };
        let Some(model) = self.selected_by_estimate(family) else {
            return Err(self.model_status(locale).to_owned());
        };
        Ok(Some(model))
    }

    pub fn model_file(
        &self,
        custom: Option<&Path>,
        mlx: bool,
        locale: Language,
    ) -> Result<(PathBuf, Option<Family>), String> {
        let (model, family) = if self.choice == ModelChoice::Custom {
            (custom, None)
        } else {
            self.catalog_model(locale)?
                .map_or((None, None), |candidate| {
                    (Some(candidate.path.as_path()), Some(candidate.family))
                })
        };
        model
            .filter(|path| {
                if mlx || family == Some(Family::Parakeet) {
                    path.is_dir()
                } else {
                    path.is_file()
                }
            })
            .map(|path| (path.to_owned(), family))
            .ok_or_else(|| {
                locale
                    .pick(
                        "Choose an available model before transcribing.",
                        "Choisissez un modèle disponible avant la transcription.",
                    )
                    .to_owned()
            })
    }

    fn model_status(&self, locale: Language) -> &'static str {
        match &self.scan {
            None => locale.pick(
                "Checking installed models…",
                "Vérification des modèles installés…",
            ),
            Some(scan)
                if self.choice == ModelChoice::Family(Family::Parakeet)
                    && scan.parakeet_runtime.is_none() =>
            {
                locale.pick(
                    "Parakeet requires the bundled CPU engine and Automatic or CPU compute.",
                    "Parakeet nécessite le moteur fourni et le mode de calcul Automatique ou CPU.",
                )
            }
            Some(scan) if scan.models.is_empty() => locale.pick(
                "Find the folder containing your models.",
                "Choisissez le dossier contenant vos modèles.",
            ),
            Some(_) => locale.pick(
                "No installed model fits this language and the available memory.",
                "Aucun modèle installé ne convient à cette langue et à la mémoire disponible.",
            ),
        }
    }

    pub fn downloading(&self) -> bool {
        self.download.is_some()
    }

    pub fn render_download(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let download = self.download.as_ref().expect("download screen is active");
        let received = download.received.load(Ordering::Relaxed);
        let message = if download.cancelled.load(Ordering::Relaxed) {
            locale
                .pick("Cancelling download…", "Annulation du téléchargement…")
                .to_owned()
        } else if received >= download.bytes {
            format!(
                "{} {}…",
                locale.pick("Verifying", "Vérification de"),
                family_label(download.family, locale)
            )
        } else {
            format!(
                "{} {} · {} / {}",
                locale.pick("Downloading", "Téléchargement de"),
                family_label(download.family, locale),
                size_label(received, locale),
                size_label(download.bytes, locale)
            )
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .id("speech-download-status")
                    .role(Role::Status)
                    .child(message),
            )
            .child(button(
                "speech-stop-download",
                locale
                    .pick("Cancel download", "Annuler le téléchargement")
                    .into(),
                Reader::cancel_model_download,
                cx,
            ))
    }

    pub fn render(
        &self,
        allow_audio_only: bool,
        live: bool,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let summary = match self.choice {
            ModelChoice::Automatic => self.selected(None, live).map_or_else(
                || {
                    self.suggested_download(None).map_or_else(
                        || self.model_status(locale).to_owned(),
                        |model| {
                            format!(
                                "{} · {}",
                                locale.pick("Recommended", "Recommandé"),
                                family_label(model.family, locale)
                            )
                        },
                    )
                },
                |model| {
                    format!(
                        "{} · {}",
                        if self.measured(None, live).is_some() {
                            locale.pick(
                                "Selected using a local test",
                                "Sélection d’après un test local",
                            )
                        } else {
                            locale.pick("Selected automatically", "Sélection automatique")
                        },
                        family_label(model.family, locale)
                    )
                },
            ),
            ModelChoice::Family(family) if self.selected(Some(family), live).is_some() => {
                family_label(family, locale).to_owned()
            }
            ModelChoice::Family(family) => format!(
                "{} · {}",
                family_label(family, locale),
                if self.scan.is_none() {
                    locale.pick("Checking availability", "Vérification de la disponibilité")
                } else {
                    locale.pick("Unavailable", "Indisponible")
                }
            ),
            ModelChoice::Custom => locale
                .pick("Custom local model", "Modèle local personnalisé")
                .to_owned(),
            ModelChoice::AudioOnly => locale.pick("Audio only", "Audio uniquement").to_owned(),
        };
        let mut view = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("speech-model-choice-status")
                    .role(Role::Status)
                    .aria_label(summary.clone())
                    .text_sm()
                    .child(summary),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button(
                        "speech-automatic",
                        locale.pick("Automatic", "Automatique").into(),
                        |reader, cx| reader.set_model_choice(ModelChoice::Automatic, cx),
                        cx,
                    ))
                    .child(button(
                        "speech-manual",
                        if self.manual {
                            locale.pick("Hide models", "Masquer les modèles")
                        } else {
                            locale.pick("Choose model", "Choisir un modèle")
                        }
                        .into(),
                        |reader, cx| {
                            reader.recording.model_guide.manual =
                                !reader.recording.model_guide.manual;
                            cx.notify();
                        },
                        cx,
                    ))
                    .when(allow_audio_only, |row| {
                        row.child(button(
                            "speech-audio-only",
                            locale.pick("Audio only", "Audio uniquement").into(),
                            |reader, cx| reader.set_model_choice(ModelChoice::AudioOnly, cx),
                            cx,
                        ))
                    }),
            );
        if self.choice == ModelChoice::AudioOnly && !self.manual {
            return view;
        }
        let mut languages = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(locale.pick("Language", "Langue"));
        for (index, language) in [
            LanguagePreference::Detect,
            LanguagePreference::English,
            LanguagePreference::French,
        ]
        .into_iter()
        .enumerate()
        {
            languages = if self.language == language {
                languages.child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(colors(cx).selected)
                        .child(speech_language_label(language, locale)),
                )
            } else {
                languages.child(button(
                    ("speech-language", index),
                    speech_language_label(language, locale).into(),
                    move |reader, cx| reader.set_speech_language(language, cx),
                    cx,
                ))
            };
        }
        view = view.child(languages);
        if matches!(self.choice, ModelChoice::Automatic | ModelChoice::Family(_)) {
            let mut priorities = div()
                .flex()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(locale.pick("Preference", "Préférence"));
            for (index, priority) in [Priority::Balanced, Priority::Speed, Priority::Detail]
                .into_iter()
                .enumerate()
            {
                priorities = if self.priority == priority {
                    priorities.child(
                        div()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(colors(cx).selected)
                            .child(priority_label(priority, locale)),
                    )
                } else {
                    priorities.child(button(
                        ("speech-priority", index),
                        priority_label(priority, locale).into(),
                        move |reader, cx| {
                            reader.recording.model_guide.priority = priority;
                            reader.status.clear();
                            reader.save_preferences();
                            cx.notify();
                        },
                        cx,
                    ))
                };
            }
            view = view.child(priorities);
        }
        let visible = self.manual;
        view = view.child(button(
            "speech-model-folder",
            locale
                .pick("Find installed models", "Rechercher les modèles installés")
                .into(),
            Reader::choose_model_directory,
            cx,
        ));
        let candidate_family = match self.choice {
            ModelChoice::Automatic => Some(None),
            ModelChoice::Family(family) => Some(Some(family)),
            _ => None,
        };
        if !visible
            && let Some(family) = candidate_family
            && let Some(model) = self.suggested_download(family)
            && let Some(bytes) = model.download_bytes()
        {
            view = view.child(button(
                "speech-recommended-download",
                format!(
                    "{} {} · {}",
                    locale.pick("Download", "Télécharger"),
                    family_label(model.family, locale),
                    size_label(bytes, locale)
                ),
                move |reader, cx| reader.start_model_download(family, cx),
                cx,
            ));
        }
        if !visible {
            return view;
        }
        for (index, family) in Family::ALL.into_iter().enumerate() {
            if !family.supports(self.language) {
                continue;
            }
            let available = self.selected(Some(family), live).is_some();
            let status = if self.scan.is_none() {
                locale.pick("Checking availability", "Vérification de la disponibilité")
            } else if family == Family::Parakeet && self.parakeet_runtime().is_none() {
                locale.pick("CPU engine unavailable", "Moteur CPU indisponible")
            } else if available {
                locale.pick("Ready", "Prêt")
            } else if self
                .scan
                .as_ref()
                .is_some_and(|scan| scan.models.iter().any(|model| model.family == family))
            {
                locale.pick("Memory needed", "Mémoire insuffisante")
            } else {
                locale.pick("Model files needed", "Fichiers du modèle requis")
            };
            let heading = format!("{} · {status}", family_label(family, locale));
            let description = family_description(family, locale);
            let mut item = div()
                .id(("speech-family-status", index))
                .role(Role::Group)
                .aria_label(format!("{heading}. {description}"))
                .p_2()
                .rounded_md()
                .bg(colors(cx).surface)
                .child(heading)
                .child(div().text_sm().child(description));
            if available && self.choice != ModelChoice::Family(family) {
                item = item.child(button(
                    ("speech-family", index),
                    format!(
                        "{} {}",
                        locale.pick("Use", "Utiliser"),
                        family_label(family, locale)
                    ),
                    move |reader, cx| reader.set_model_choice(ModelChoice::Family(family), cx),
                    cx,
                ));
            } else if !available
                && let Some(bytes) = self
                    .suggested_download(Some(family))
                    .and_then(ModelCandidate::download_bytes)
            {
                item = item.child(button(
                    ("speech-download-family", index),
                    format!(
                        "{} · {}",
                        locale.pick("Download", "Télécharger"),
                        size_label(bytes, locale)
                    ),
                    move |reader, cx| reader.start_model_download(Some(family), cx),
                    cx,
                ));
            }
            view = view.child(item);
        }
        view.child(button(
            "speech-custom",
            locale
                .pick(
                    "Choose a custom local model",
                    "Choisir un modèle local personnalisé",
                )
                .into(),
            Reader::pick_custom_model,
            cx,
        ))
    }
}

pub(super) fn family_label(family: Family, locale: Language) -> &'static str {
    match family {
        Family::TinyEnglish => locale.pick("Whisper Tiny English", "Whisper Tiny anglais"),
        Family::BaseEnglish => locale.pick("Whisper Base English", "Whisper Base anglais"),
        Family::SmallEnglish => locale.pick("Whisper Small English", "Whisper Small anglais"),
        Family::MediumEnglish => locale.pick("Whisper Medium English", "Whisper Medium anglais"),
        Family::DistilEnglish => locale.pick("Distil-Whisper English", "Distil-Whisper anglais"),
        _ => family.label(),
    }
}

fn speech_language_label(choice: LanguagePreference, locale: Language) -> &'static str {
    match choice {
        LanguagePreference::Detect => locale.pick("Detect language", "Détecter la langue"),
        LanguagePreference::English => locale.pick("English", "Anglais"),
        LanguagePreference::French => locale.pick("French", "Français"),
    }
}

pub(super) fn priority_label(choice: Priority, locale: Language) -> &'static str {
    match choice {
        Priority::Balanced => locale.pick("Balanced", "Équilibré"),
        Priority::Speed => locale.pick("Faster", "Plus rapide"),
        Priority::Detail => locale.pick("More detail", "Plus détaillé"),
    }
}

pub(super) fn family_description(family: Family, locale: Language) -> &'static str {
    match family {
        Family::TinyEnglish => locale.pick(
            family.description(),
            "Le modèle Whisper le plus léger et le plus rapide. Pour les enregistrements en anglais.",
        ),
        Family::Base | Family::BaseEnglish => locale.pick(
            "Lightweight transcription for less powerful computers.",
            "Transcription légère pour les ordinateurs moins puissants.",
        ),
        Family::Small | Family::SmallEnglish => locale.pick(
            "Quick transcription on a CPU.",
            "Transcription rapide avec le processeur.",
        ),
        Family::Turbo => locale.pick(
            "Everyday transcription with accelerated hardware.",
            "Transcription courante avec accélération matérielle.",
        ),
        Family::Large => locale.pick(
            "More detailed transcription for difficult recordings.",
            "Transcription plus détaillée pour les enregistrements difficiles.",
        ),
        Family::TheWhisper => locale.pick(
            family.description(),
            "Une autre option pour les enregistrements multilingues. Essayez-la si Whisper Turbo peine à transcrire votre audio.",
        ),
        Family::MediumEnglish => locale.pick(
            "A more detailed English model.",
            "Un modèle anglais plus détaillé.",
        ),
        Family::DistilEnglish => locale.pick(
            "Fast, detailed English transcription with acceleration.",
            "Transcription anglaise rapide et détaillée avec accélération.",
        ),
        Family::Parakeet => locale.pick(
            family.description(),
            "Transcription rapide avec le processeur dans 25 langues européennes, dont le français et l’anglais. Détecte automatiquement les langues.",
        ),
    }
}

pub(super) fn size_label(bytes: u64, locale: Language) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} {}", bytes as f64 / 1e9, locale.pick("GB", "Go"))
    } else if bytes >= 1_000_000 {
        format!("{:.0} {}", bytes as f64 / 1e6, locale.pick("MB", "Mo"))
    } else if bytes >= 1_000 {
        format!("{:.0} {}", bytes as f64 / 1e3, locale.pick("KB", "Ko"))
    } else {
        format!("{bytes} {}", locale.pick("B", "o"))
    }
}

pub(super) fn default_models() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("LOCALSCRIBE_MODELS") {
        return Some(path.into());
    }
    if cfg!(windows) {
        return std::env::var_os("LOCALAPPDATA")
            .map(|path| PathBuf::from(path).join("LocalScribeModels"));
    }
    super::preferences::preference_file()?
        .parent()
        .map(|path| path.join("Models"))
}

impl Reader {
    fn start_model_download(&mut self, family: Option<Family>, cx: &mut Context<Self>) {
        if !self.recording.is_configuring() || self.local_setup.installing() {
            return;
        }
        let Some(model) = self
            .recording
            .model_guide
            .suggested_download(family)
            .cloned()
        else {
            return;
        };
        self.download_speech_model(
            model,
            Some(family.map_or(ModelChoice::Automatic, ModelChoice::Family)),
            cx,
        );
    }

    pub(super) fn download_library_speech(&mut self, family: Family, cx: &mut Context<Self>) {
        if let Some(model) = self.recording.model_guide.library_offer(family).cloned() {
            self.download_speech_model(model, None, cx);
        }
    }

    fn download_speech_model(
        &mut self,
        model: ModelCandidate,
        select: Option<ModelChoice>,
        cx: &mut Context<Self>,
    ) {
        let Some(bytes) = model.download_bytes() else {
            return;
        };
        let download = Arc::new(Download {
            family: model.family,
            bytes,
            received: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
        });
        self.recording.model_guide.download = Some(Arc::clone(&download));
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move {
                    download_model(&model, &download.cancelled, &download.received)
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.recording.model_guide.download = None;
                match result {
                    Ok(()) => {
                        if let Some(choice) = select {
                            reader.set_model_choice(choice, cx);
                        } else {
                            reader.status = language(cx)
                                .pick(
                                    "Transcription model ready.",
                                    "Le modèle de transcription est prêt.",
                                )
                                .into();
                        }
                        reader.scan_models(cx);
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                        reader.status = language(cx)
                            .pick(
                                "Model download cancelled.",
                                "Téléchargement du modèle annulé.",
                            )
                            .into();
                    }
                    Err(error) => {
                        reader.status = format!(
                            "{} {error}",
                            language(cx).pick(
                                "Could not install this model.",
                                "Impossible d’installer ce modèle."
                            )
                        );
                    }
                }
                reader.refresh_model_library(cx);
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                if !reader
                    .update(cx, |reader, cx| {
                        cx.notify();
                        reader.recording.model_guide.downloading()
                    })
                    .unwrap_or(false)
                {
                    return;
                }
            }
        })
        .detach();
    }

    fn cancel_model_download(&mut self, cx: &mut Context<Self>) {
        if let Some(download) = &self.recording.model_guide.download {
            download.cancelled.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }

    pub(super) fn set_model_choice(&mut self, choice: ModelChoice, cx: &mut Context<Self>) {
        self.recording.model_guide.choice = choice;
        self.recording.model_guide.manual = false;
        self.status.clear();
        self.save_preferences();
        cx.notify();
    }

    fn set_speech_language(&mut self, selection: LanguagePreference, cx: &mut Context<Self>) {
        let guide = &mut self.recording.model_guide;
        guide.language = selection;
        self.status.clear();
        if let ModelChoice::Family(family) = guide.choice
            && !family.supports(selection)
        {
            guide.choice = ModelChoice::Automatic;
            self.status = format!(
                "{} {} {}",
                language(cx).pick(
                    "Automatic is now on.",
                    "La sélection automatique est activée."
                ),
                family.label(),
                language(cx).pick(
                    "uses English audio.",
                    "utilise des enregistrements en anglais."
                )
            );
        }
        self.save_preferences();
        self.scan_models(cx);
        cx.notify();
    }

    fn choose_model_directory(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(
                language(cx)
                    .pick(
                        "Choose the folder containing your transcription models",
                        "Choisissez le dossier contenant vos modèles de transcription",
                    )
                    .into(),
            ),
        });
        cx.spawn(async move |reader, cx| {
            let result = picked.await;
            _ = reader.update(cx, |reader, cx| {
                if !reader.recording.is_configuring() {
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            reader.recording.model_guide.directory = Some(path);
                            reader.status.clear();
                            reader.save_preferences();
                            reader.scan_models(cx);
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => {
                        reader.status = language(cx)
                            .pick(
                                "The system folder picker could not be opened.",
                                "Impossible d’ouvrir le sélecteur de dossiers système.",
                            )
                            .into()
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn speech_model_directory(&self) -> Option<PathBuf> {
        self.recording
            .model_guide
            .directory
            .clone()
            .or_else(|| {
                self.recording
                    .model
                    .as_deref()
                    .and_then(Path::parent)
                    .map(Path::to_owned)
            })
            .or_else(default_models)
    }

    pub(super) fn scan_models(&mut self, cx: &mut Context<Self>) {
        let (mlx, compute) = self.recording.model_runtime();
        let allow_parakeet = !mlx
            && matches!(
                self.recording.engines.preference,
                Compute::Automatic | Compute::Cpu
            );
        let calibration_inputs = calibration::Inputs {
            mlx,
            engines: self.recording.calibration_engines(),
            drivers: self.recording.engines.calibration_device(),
        };
        let directory = self.speech_model_directory();
        let guide = &mut self.recording.model_guide;
        // A runtime change or newer folder selection can finish while this scan is in flight.
        guide.scan_id += 1;
        guide.scan = None;
        let scan_id = guide.scan_id;
        let speech_language = guide.language;
        cx.spawn(async move |reader, cx| {
            let scan = cx
                .background_spawn(async move {
                    Scan::directory(
                        directory.as_deref(),
                        compute,
                        allow_parakeet,
                        calibration_inputs,
                        speech_language,
                    )
                })
                .await;
            _ = reader.update(cx, |reader, cx| {
                let guide = &mut reader.recording.model_guide;
                if guide.scan_id == scan_id {
                    guide.scan = Some(scan);
                    reader.start_prepared_recording_link(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_known_english_weights_and_keeps_custom_models() {
        let legacy = Preferences::default();
        let guide =
            ModelGuide::from_preferences(&legacy, Some(Path::new("ggml-small.en-q8_0.bin")));
        assert_eq!(guide.choice, ModelChoice::Family(Family::SmallEnglish));
        assert_eq!(guide.language_code().as_deref(), Some("en"));
        let custom = ModelGuide::from_preferences(&legacy, Some(Path::new("other-model.bin")));
        assert_eq!(custom.choice, ModelChoice::Custom);
    }
}
