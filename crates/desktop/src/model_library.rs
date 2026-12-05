use super::{
    Reader,
    appearance::{Language, colors, language},
    button,
    model_guide::{default_models, family_description, family_label, size_label},
    runtime_setup::{assistant_memory, model_description, search_model_description},
};
use gpui::{Context, Div, Role, div, prelude::*, px};
use sonafolio_speech::{
    catalog::{AssistantModel, EmbeddingModel, Family, Priority, installed_models},
    model_storage::{CatalogModel, ManagedDownloads, SlideTextModel},
};
use std::path::PathBuf;

#[derive(Default)]
pub(super) struct ModelLibrary {
    pub open: bool,
    task: Task,
    order: Order,
    installed_only: bool,
    scan_id: u64,
    inventory: Option<Inventory>,
    removal: Option<usize>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Task {
    #[default]
    Speech,
    Assistant,
    Search,
    Speakers,
    Slides,
}

impl Task {
    const ALL: [Self; 5] = [
        Self::Speech,
        Self::Assistant,
        Self::Search,
        Self::Speakers,
        Self::Slides,
    ];

    fn label(self, locale: Language) -> &'static str {
        match self {
            Self::Speech => locale.pick("Transcription", "Transcription"),
            Self::Assistant => locale.pick("Assistant", "Assistant"),
            Self::Search => locale.pick("Search", "Recherche"),
            Self::Speakers => locale.pick("Speakers", "Voix"),
            Self::Slides => locale.pick("Slide text", "Texte des diapositives"),
        }
    }

    fn models(self) -> Vec<CatalogModel> {
        match self {
            Self::Speech => Family::ALL.map(CatalogModel::Speech).to_vec(),
            Self::Assistant => AssistantModel::ALL.map(CatalogModel::Assistant).to_vec(),
            Self::Search => EmbeddingModel::ALL.map(CatalogModel::Search).to_vec(),
            Self::Speakers => Vec::new(),
            Self::Slides => SlideTextModel::ALL.map(CatalogModel::SlideText).to_vec(),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Order {
    #[default]
    Recommended,
    Detail,
    Speed,
    Size,
}

impl Order {
    const ALL: [Self; 4] = [Self::Recommended, Self::Detail, Self::Speed, Self::Size];

    fn label(self, locale: Language) -> &'static str {
        match self {
            Self::Recommended => locale.pick("Recommended", "Recommandés"),
            Self::Detail => locale.pick("Most detail", "Les plus détaillés"),
            Self::Speed => locale.pick("Fastest", "Les plus rapides"),
            Self::Size => locale.pick("Smallest download", "Le plus petit téléchargement"),
        }
    }
}

struct Row {
    task: Task,
    model: CatalogModel,
    installed: bool,
    bundled: bool,
    managed_here: bool,
    managed: Option<ManagedDownloads>,
}

struct Inventory {
    rows: Vec<Row>,
    managed_root: Option<PathBuf>,
    speakers: bool,
}

impl Inventory {
    fn scan(speech_folder: Option<PathBuf>, mlx: bool) -> Self {
        let default = default_models().filter(|path| path.is_absolute());
        let bundled = std::env::current_exe()
            .ok()
            .and_then(|path| Some(path.parent()?.join("models")));
        let managed_root = default
            .as_ref()
            .filter(|root| {
                std::env::var_os("SONAFOLIO_MODELS").is_none()
                    && bundled
                        .as_ref()
                        .is_none_or(|bundle| !root.starts_with(bundle) && !bundle.starts_with(root))
            })
            .cloned();
        let mlx_models = speech_folder
            .as_deref()
            .filter(|_| mlx)
            .map_or_else(Vec::new, |root| installed_models(root, true));
        let rows = Task::ALL
            .into_iter()
            .flat_map(|task| task.models().into_iter().map(move |model| (task, model)))
            .map(|(task, model)| {
                let managed = managed_root
                    .as_deref()
                    .and_then(|root| model.inspect_downloads(root).ok())
                    .filter(|download| !download.is_empty());
                let managed_here = managed.is_some()
                    && managed_root
                        .as_deref()
                        .is_some_and(|root| model.installed_in(root));
                let bundled = task != Task::Speech
                    && bundled
                        .as_deref()
                        .is_some_and(|path| model.installed_in(path));
                let active_install = match model {
                    CatalogModel::Speech(family) if mlx => {
                        mlx_models.iter().any(|entry| entry.family == family)
                    }
                    CatalogModel::Speech(_) => speech_folder
                        .as_deref()
                        .is_some_and(|root| model.installed_in(root)),
                    _ => default
                        .as_deref()
                        .is_some_and(|root| model.installed_in(root)),
                };
                Row {
                    task,
                    model,
                    installed: active_install || managed_here || bundled,
                    bundled,
                    managed_here,
                    managed,
                }
            })
            .collect();
        Self {
            managed_root,
            rows,
            speakers: sonafolio_speakers::LocalSpeakers::discover().is_ok(),
        }
    }
}

pub(super) fn slide_model_label(model: SlideTextModel, locale: Language) -> &'static str {
    match model {
        SlideTextModel::FrenchFast => locale.pick(
            "French · Faster recognition",
            "Français · Reconnaissance plus rapide",
        ),
        SlideTextModel::EnglishFast => locale.pick(
            "English · Faster recognition",
            "Anglais · Reconnaissance plus rapide",
        ),
        SlideTextModel::FrenchDetailed => locale.pick(
            "French · More detailed recognition",
            "Français · Reconnaissance plus détaillée",
        ),
        SlideTextModel::EnglishDetailed => locale.pick(
            "English · More detailed recognition",
            "Anglais · Reconnaissance plus détaillée",
        ),
    }
}

fn model_label(model: CatalogModel, locale: Language) -> &'static str {
    match model {
        CatalogModel::Speech(family) => family_label(family, locale),
        CatalogModel::Assistant(model) => model.label(),
        CatalogModel::Search(model) => model.label(),
        CatalogModel::SlideText(model) => slide_model_label(model, locale),
    }
}

fn row_description(model: CatalogModel, locale: Language) -> &'static str {
    match model {
        CatalogModel::Speech(family) => family_description(family, locale),
        CatalogModel::Assistant(model) => model_description(model, locale),
        CatalogModel::Search(model) => search_model_description(model, locale),
        CatalogModel::SlideText(_) => locale.pick(
            "Language data for Tesseract 5.",
            "Données linguistiques pour Tesseract 5.",
        ),
    }
}

impl Reader {
    pub(super) fn open_model_library(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.local_setup.installing() || self.recording.downloading_tools() {
            return;
        }
        self.model_library.open = true;
        self.status.clear();
        self.refresh_model_library(cx);
    }

    fn leave_model_library(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.local_setup.installing() || self.recording.downloading_tools() {
            return;
        }
        self.model_library.open = false;
        self.model_library.removal = None;
        self.status.clear();
        cx.notify();
    }

    pub(super) fn refresh_model_library(&mut self, cx: &mut Context<Self>) {
        if !self.model_library.open {
            return;
        }
        self.model_library.scan_id += 1;
        self.model_library.inventory = None;
        self.model_library.removal = None;
        let scan_id = self.model_library.scan_id;
        let folder = self.speech_model_directory();
        let (mlx, _) = self.recording.model_runtime();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let inventory = cx
                .background_spawn(async move { Inventory::scan(folder, mlx) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                if reader.model_library.scan_id == scan_id {
                    reader.model_library.inventory = Some(inventory);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn can_change_downloads(&self) -> bool {
        self.model_library.open
            && !self.loading
            && !self.recording.busy_with_audio()
            && !self.recording.downloading_tools()
            && !self.recording.model_guide.testing_models()
            && !self.local_setup.installing()
            && !self.local_setup.scanning()
            && !self.assistant_testing()
            && !self.assistant.generating()
            && !self.chat_working()
            && !self.notebook_drafting()
            && !self.slide_recognition.models_busy()
    }

    fn remove_model_downloads(&mut self, cx: &mut Context<Self>) {
        if !self.can_change_downloads() {
            return;
        }
        let Some(index) = self.model_library.removal.take() else {
            return;
        };
        let Some(inventory) = &self.model_library.inventory else {
            return;
        };
        let Some((root, files)) = inventory
            .managed_root
            .clone()
            .zip(inventory.rows[index].managed.clone())
        else {
            return;
        };
        self.loading = true;
        self.status.clear();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let result = cx
                .background_spawn(async move { files.remove(&root) })
                .await;
            _ = reader.update(cx, |reader, cx| {
                reader.loading = false;
                let locale = language(cx);
                reader.status = match result {
                    Ok(None) => locale
                        .pick(
                            "Model downloads removed.",
                            "Téléchargements du modèle supprimés.",
                        )
                        .into(),
                    Ok(Some(directory)) => locale.pick(
                        format!(
                            "Removed from the library. Some files remain in {}.",
                            directory.display()
                        ),
                        format!(
                            "Retiré de la bibliothèque. Des fichiers restent dans {}.",
                            directory.display()
                        ),
                    ),
                    Err(error) => locale.pick(
                        format!("Could not remove the downloads. {error}"),
                        format!("Impossible de supprimer les téléchargements. {error}"),
                    ),
                };
                reader.scan_models(cx);
                reader.refresh_local_setup(cx);
                reader.refresh_model_library(cx);
            });
        })
        .detach();
    }

    fn model_offer_bytes(&self, model: CatalogModel) -> Option<u64> {
        match model {
            CatalogModel::Speech(family) => self
                .recording
                .model_guide
                .library_offer(family)?
                .download_bytes(),
            _ => default_models()
                .filter(|path| path.is_absolute())
                .map(|_| model.download_bytes()),
        }
    }

    fn model_library_rank(&self, model: CatalogModel) -> (bool, bool, u64, usize, u64) {
        let bytes = self
            .model_offer_bytes(model)
            .unwrap_or_else(|| model.download_bytes());
        let order = self.model_library.order;
        let guide = &self.recording.model_guide;
        if order == Order::Size {
            return (false, false, 0, 0, bytes);
        }
        match model {
            CatalogModel::Speech(family) => {
                let preference = match order {
                    Order::Detail => Some(Priority::Detail),
                    Order::Speed => Some(Priority::Speed),
                    _ => None,
                };
                let (language, fit, rank) = guide.library_rank(family, preference);
                let timing = if order == Order::Speed {
                    guide.library_speed(family).unwrap_or(u64::MAX)
                } else {
                    0
                };
                (language, fit, timing, rank, bytes)
            }
            CatalogModel::Assistant(model) => {
                let (timing, rank) = match order {
                    Order::Speed => (
                        self.local_setup
                            .library_assistant_speed(model)
                            .unwrap_or(u64::MAX),
                        0,
                    ),
                    Order::Detail => (
                        0,
                        match model {
                            AssistantModel::Gemma12B => 0,
                            AssistantModel::Qwen35 => 1,
                            AssistantModel::GemmaE4B => 2,
                            AssistantModel::Qwen4B => 3,
                        },
                    ),
                    _ => (0, self.local_setup.library_assistant_rank(model)),
                };
                (false, false, timing, rank, bytes)
            }
            CatalogModel::Search(model) => {
                let rank = if order == Order::Detail {
                    match model {
                        EmbeddingModel::BgeM3 => 0,
                        EmbeddingModel::Qwen3 => 1,
                        EmbeddingModel::Gemma => 2,
                    }
                } else {
                    self.local_setup
                        .library_search_rank(model, order == Order::Speed)
                };
                (false, false, 0, rank, bytes)
            }
            CatalogModel::SlideText(model) => {
                let rank = usize::from(model.detailed() != (order == Order::Detail));
                (false, false, 0, rank, bytes)
            }
        }
    }

    pub(super) fn render_model_library(&self, compact: bool, cx: &mut Context<Self>) -> Div {
        let locale = language(cx);
        let t = |english, french| locale.pick(english, french);
        let state = &self.model_library;
        let mut panel = div().flex_1().min_h_0().flex().flex_col().gap_3().child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(
                    heading(
                        "model-library-title",
                        t("Model library", "Bibliothèque de modèles"),
                        2,
                    )
                    .text_2xl(),
                )
                .child(button(
                    "leave-model-library",
                    t("Back to Settings", "Retour aux paramètres").into(),
                    Reader::leave_model_library,
                    cx,
                )),
        );
        if self.recording.model_guide.downloading() {
            return panel.child(self.recording.model_guide.render_download(cx));
        }
        if self.local_setup.installing() {
            return panel.child(self.local_setup.render_transfer(cx));
        }
        if self.loading {
            return panel.child(status(
                "model-library-working",
                t("Working…", "Traitement en cours…"),
            ));
        }
        let palette = colors(cx);
        let mut tabs = gpui_base::Tabs::new("model-library-categories")
            .flex()
            .flex_wrap()
            .gap_1()
            .p_1()
            .rounded_lg()
            .bg(palette.surface);
        for (index, task) in Task::ALL.into_iter().enumerate() {
            let reader = cx.weak_entity();
            let selected = state.task == task;
            tabs = tabs.child(
                gpui_base::Tab::new(("model-task", index))
                    .selected(selected)
                    .set_position(index + 1, Task::ALL.len())
                    .accessibility_label(task.label(locale))
                    .on_click(move |_, _, app| {
                        let _ = reader.update(app, |reader, cx| {
                            reader.model_library.task = task;
                            reader.model_library.removal = None;
                            cx.notify();
                        });
                    })
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .text_sm()
                    .when(selected, |tab| {
                        tab.bg(palette.selected)
                            .text_color(palette.text)
                            .font_weight(gpui::FontWeight::MEDIUM)
                    })
                    .when(!selected, |tab| {
                        tab.text_color(palette.muted)
                            .hover(|style| style.bg(palette.selected))
                    })
                    .child(task.label(locale)),
            );
        }
        panel = panel.child(tabs);
        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(crate::controls::switch(
                "installed-models-only",
                t("Installed only", "Modèles installés uniquement"),
                state.installed_only,
                |reader, checked, cx| {
                    reader.model_library.installed_only = checked;
                    reader.model_library.removal = None;
                    cx.notify();
                },
                cx,
            ))
            .child(button(
                "refresh-model-library",
                t("Refresh models", "Actualiser les modèles").into(),
                |reader, cx| {
                    reader.refresh_model_library(cx);
                    reader.scan_models(cx);
                    reader.refresh_local_setup(cx);
                },
                cx,
            ));
        if state.task != Task::Speakers {
            actions = actions.child(crate::controls::field(
                t("Sort by", "Trier par"),
                crate::controls::select(
                    "sort-models",
                    t("Sort by", "Trier par"),
                    Some(state.order),
                    Order::ALL
                        .into_iter()
                        .map(|order| (order, order.label(locale).into(), true))
                        .collect(),
                    None,
                    |reader, order, cx| {
                        reader.model_library.order = order;
                        cx.notify();
                    },
                    cx,
                ),
            ));
        }
        panel = panel.child(actions);
        let Some(inventory) = &state.inventory else {
            return panel.child(status(
                "model-library-checking",
                t(
                    "Checking installed models…",
                    "Vérification des modèles installés…",
                ),
            ));
        };
        if let Some(index) = state.removal
            && let Some(files) = &inventory.rows[index].managed
        {
            let name = model_label(inventory.rows[index].model, locale);
            let size = size_label(files.bytes(), locale);
            let text = locale.pick(
                format!("Remove {size} of downloaded files for {name} from this computer?"),
                format!(
                    "Supprimer {size} de fichiers téléchargés pour {name} sur cet ordinateur ?"
                ),
            );
            let mut action = div().flex().flex_wrap().gap_2().child(button(
                "cancel-model-removal",
                t("Cancel", "Annuler").into(),
                |reader, cx| {
                    reader.model_library.removal = None;
                    cx.notify();
                },
                cx,
            ));
            if self.can_change_downloads() {
                action = action.child(button(
                    "confirm-model-removal",
                    t(
                        "Remove downloaded files",
                        "Supprimer les fichiers téléchargés",
                    )
                    .into(),
                    Reader::remove_model_downloads,
                    cx,
                ));
            }
            return panel
                .child(status("model-removal-confirmation", text))
                .child(action);
        }
        let scroll = div()
            .id("model-library-scroll")
            .min_h_0()
            .flex_1()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .gap_2();
        if state.task == Task::Speakers {
            let summary = if inventory.speakers {
                t(
                    "Speaker detection and recognition models are installed.",
                    "Les modèles de détection et de reconnaissance des voix sont installés.",
                )
            } else {
                t(
                    "The speaker runtime is unavailable.",
                    "Le moteur de reconnaissance des voix est indisponible.",
                )
            };
            return panel.child(scroll
                .child(heading("speaker-engine-name", "Sherpa-ONNX", 3))
                .child(div().text_sm().child(t(
                    "Separates speakers in retained audio and supports voice recognition when you approve a voice sample.",
                    "Distingue les intervenants dans l’audio conservé et reconnaît les voix à partir des échantillons que vous approuvez.",
                )))
                .child(status("speaker-runtime-library-status", summary))
                .when(!inventory.speakers && !state.installed_only, |scroll| {
                    scroll.child(button(
                        "download-speaker-runtime",
                        t("Install speaker detection", "Installer la détection des intervenants").into(),
                        Reader::request_speaker_runtime,
                        cx,
                    ))
                }));
        }
        let mut scroll = scroll;
        let mut rows = inventory
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                row.task == state.task
                    && (!state.installed_only || row.installed || row.managed.is_some())
            })
            .collect::<Vec<_>>();
        rows.sort_by_cached_key(|(_, row)| self.model_library_rank(row.model));
        if rows.is_empty() {
            scroll = scroll.child(status(
                "model-library-empty",
                t(
                    "No installed models in this category.",
                    "Aucun modèle installé dans cette catégorie.",
                ),
            ));
        }
        let mut table = div()
            .id("model-library-table")
            .flex()
            .flex_col()
            .gap_2()
            .when(!compact && !rows.is_empty(), |table| {
                table
                    .role(Role::Table)
                    .aria_label(state.task.label(locale))
                    .child(
                        div()
                            .id("model-library-table-heading")
                            .role(Role::Row)
                            .flex()
                            .items_center()
                            .gap_3()
                            .px_3()
                            .py_2()
                            .text_xs()
                            .text_color(palette.muted)
                            .child(
                                div()
                                    .id("column-model")
                                    .role(Role::ColumnHeader)
                                    .w(px(170.))
                                    .flex_shrink_0()
                                    .child(t("Model", "Modèle")),
                            )
                            .child(
                                div()
                                    .id("column-tradeoffs")
                                    .role(Role::ColumnHeader)
                                    .flex_1()
                                    .min_w_0()
                                    .child(t("Strengths & trade-offs", "Atouts et compromis")),
                            )
                            .child(
                                div()
                                    .id("column-size")
                                    .role(Role::ColumnHeader)
                                    .w(px(96.))
                                    .flex_shrink_0()
                                    .child(t("Size", "Taille")),
                            )
                            .child(
                                div()
                                    .id("column-status")
                                    .role(Role::ColumnHeader)
                                    .w(px(152.))
                                    .flex_shrink_0()
                                    .child(t("Availability", "Disponibilité")),
                            ),
                    )
            });
        for (index, row) in rows {
            table = table.child(self.render_model_row(index, row, compact, cx));
        }
        scroll = scroll.child(table);
        if state.task == Task::Speech {
            scroll = scroll.child(self.recording.model_guide.render_calibration(cx));
        } else if matches!(state.task, Task::Assistant | Task::Search) {
            scroll = scroll.child(self.render_assistant_calibration(cx));
        }
        panel.child(scroll)
    }

    fn render_model_row(
        &self,
        index: usize,
        row: &Row,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let model = row.model;
        let name = model_label(model, locale);
        let mut labels = Vec::new();
        if row.managed_here {
            labels.push(locale.pick("Downloaded", "Téléchargé"));
        } else if row.managed.is_some() {
            labels.push(locale.pick("Incomplete download", "Téléchargement incomplet"));
        }
        if row.bundled {
            labels.push(locale.pick("Included with Sonafolio", "Fourni avec Sonafolio"));
        }
        if labels.is_empty() {
            labels.push(if row.installed {
                locale.pick(
                    "Available from a configured folder",
                    "Disponible dans un dossier configuré",
                )
            } else {
                locale.pick("Not installed", "Non installé")
            });
        }
        let palette = colors(cx);
        let mut availability = div()
            .id("model-availability")
            .when(!compact, |cell| {
                cell.role(Role::Cell).w(px(152.)).flex_shrink_0()
            })
            .flex()
            .flex_col()
            .items_start()
            .gap_1()
            .text_sm()
            .child(labels.join(" · "));
        if self.can_change_downloads() {
            if !row.installed && self.model_offer_bytes(model).is_some() {
                let download = locale.pick("Download", "Télécharger");
                availability = availability.child(
                    button(
                        ("download-catalog-model", index),
                        download.into(),
                        move |reader, cx| {
                            if reader.can_change_downloads() {
                                reader.download_library_model(model, cx);
                            }
                        },
                        cx,
                    )
                    .accessibility_label(format!("{download} {name}")),
                );
            } else if !row.installed {
                availability = availability.child(
                    div()
                        .text_xs()
                        .text_color(palette.muted)
                        .child(locale.pick("Download unavailable", "Téléchargement indisponible")),
                );
            }
            if row.managed_here
                && !self.recording.model_runtime().0
                && self.recording.engines.cpu_engine().is_some()
                && let CatalogModel::Speech(family) = model
                && family != Family::Parakeet
            {
                let update = locale.pick("Check for update", "Vérifier les mises à jour");
                availability = availability.child(
                    button(
                        ("check-publisher-model", index),
                        update.into(),
                        move |reader, cx| {
                            if reader.can_change_downloads() {
                                reader.check_whisper_publisher_revision(family, cx);
                            }
                        },
                        cx,
                    )
                    .accessibility_label(format!("{update} · {name}")),
                );
            }
            if row.managed.is_some() {
                let remove = locale.pick("Remove downloads", "Supprimer les téléchargements");
                availability = availability.child(
                    button(
                        ("review-model-removal", index),
                        locale.pick("Remove…", "Supprimer…").into(),
                        move |reader, cx| {
                            if reader.can_change_downloads() {
                                reader.status.clear();
                                reader.model_library.removal = Some(index);
                                cx.notify();
                            }
                        },
                        cx,
                    )
                    .accessibility_label(format!("{remove} · {name}")),
                );
            }
        }
        let bytes = row
            .managed
            .as_ref()
            .map(ManagedDownloads::bytes)
            .or_else(|| self.model_offer_bytes(model))
            .unwrap_or_else(|| model.download_bytes());
        let detail = match model {
            CatalogModel::Assistant(model) => {
                let memory = size_label(assistant_memory(model.bytes()), locale);
                Some(locale.pick(
                    format!("Estimated memory · {memory}"),
                    format!("Mémoire estimée · {memory}"),
                ))
            }
            CatalogModel::Speech(family) => {
                let (language_mismatch, _, _) =
                    self.recording.model_guide.library_rank(family, None);
                language_mismatch.then(|| {
                    locale.pick(
                        "Requires a different transcription language".into(),
                        "Nécessite une autre langue de transcription".into(),
                    )
                })
            }
            _ => None,
        };
        div()
            .id(("model-library-item", index))
            .role(if compact { Role::Group } else { Role::Row })
            .aria_label(name)
            .flex()
            .items_start()
            .gap_3()
            .px_3()
            .py_3()
            .rounded_md()
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border)
            .when(compact, |row| row.flex_col())
            .child(
                div()
                    .id("model-name-cell")
                    .when(!compact, |cell| {
                        cell.role(Role::Cell).w(px(170.)).flex_shrink_0()
                    })
                    .child(heading("model-name", name, 3)),
            )
            .child(
                div()
                    .id("model-tradeoffs")
                    .when(!compact, |cell| cell.role(Role::Cell).flex_1().min_w_0())
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_sm()
                    .child(row_description(model, locale))
                    .when_some(detail, |cell, detail| {
                        cell.child(div().text_xs().text_color(palette.muted).child(detail))
                    }),
            )
            .child(
                div()
                    .id("model-size")
                    .when(!compact, |cell| {
                        cell.role(Role::Cell).w(px(96.)).flex_shrink_0()
                    })
                    .text_sm()
                    .child(size_label(bytes, locale)),
            )
            .child(availability)
    }
}

fn heading(id: &'static str, text: &'static str, level: usize) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .role(Role::Heading)
        .aria_level(level)
        .aria_label(text)
        .child(text)
}

fn status(id: &'static str, text: impl Into<String>) -> impl IntoElement {
    let text = text.into();
    div()
        .id(id)
        .role(Role::Status)
        .aria_label(text.clone())
        .child(text)
}
