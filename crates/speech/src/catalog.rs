//! Model families are the choices presented to users. Artefact choice stays here.
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};

const COMPONENTS: &str = include_str!("../../../build/ModelCatalog.json");
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
const PARAKEET_DIRECTORY: &str = "sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8";

#[derive(Deserialize)]
struct Catalog {
    components: Vec<Artifact>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Artifact {
    pub id: String,
    pub file: String,
    pub bytes: u64,
    pub url: String,
    pub sha256: String,
    dimensions: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum EmbeddingModel {
    Gemma,
    Qwen3,
    BgeM3,
}

impl EmbeddingModel {
    pub const ALL: [Self; 3] = [Self::Gemma, Self::Qwen3, Self::BgeM3];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Gemma => "EmbeddingGemma",
            Self::Qwen3 => "Qwen3 Embedding",
            Self::BgeM3 => "BGE-M3",
        }
    }

    pub const fn component_id(self) -> &'static str {
        match self {
            Self::Gemma => "assistant-embedding",
            Self::Qwen3 => "assistant-embedding-qwen3",
            Self::BgeM3 => "assistant-embedding-bge-m3",
        }
    }

    pub fn path(self, directory: &Path) -> PathBuf {
        directory.join(&self.artifact().file)
    }

    pub fn bytes(self) -> u64 {
        self.artifact().bytes
    }

    pub fn sha256(self) -> &'static str {
        &self.artifact().sha256
    }

    pub fn dimensions(self) -> usize {
        self.artifact()
            .dimensions
            .expect("embedding models in the catalog specify their dimensions")
    }

    pub(crate) fn artifact(self) -> &'static Artifact {
        artifacts()
            .iter()
            .find(|artifact| artifact.id == self.component_id())
            .expect("the embedded catalog includes every search model")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AssistantModel {
    Qwen4B,
    GemmaE4B,
    Qwen35,
    Gemma12B,
}

impl AssistantModel {
    pub const ALL: [Self; 4] = [Self::Qwen4B, Self::GemmaE4B, Self::Qwen35, Self::Gemma12B];

    pub fn label(self) -> &'static str {
        match self {
            Self::Qwen4B => "Qwen3 4B",
            Self::GemmaE4B => "Gemma 4 E4B",
            Self::Qwen35 => "Qwen3.5 9B",
            Self::Gemma12B => "Gemma 4 12B",
        }
    }

    pub fn path(self, directory: &Path) -> PathBuf {
        directory.join(&self.artifact().file)
    }

    pub fn bytes(self) -> u64 {
        self.artifact().bytes
    }

    pub fn sha256(self) -> &'static str {
        &self.artifact().sha256
    }

    pub(crate) fn artifact(self) -> &'static Artifact {
        let id = match self {
            Self::Qwen4B => "assistant-chat",
            Self::GemmaE4B => "assistant-chat-gemma4",
            Self::Qwen35 => "assistant-chat-qwen35",
            Self::Gemma12B => "assistant-chat-gemma4-12b",
        };
        artifacts()
            .iter()
            .find(|artifact| artifact.id == id)
            .expect("the embedded catalog includes every assistant model")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LanguagePreference {
    #[default]
    Detect,
    Fixed(sonafolio_languages::Language),
}

impl LanguagePreference {
    pub const ENGLISH: Self = Self::Fixed(sonafolio_languages::Language::ENGLISH);
    pub const FRENCH: Self = Self::Fixed(sonafolio_languages::Language::FRENCH);

    pub fn code(self) -> Option<&'static str> {
        match self {
            Self::Detect => None,
            Self::Fixed(language) => Some(language.code),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Detect => "Detect language",
            Self::Fixed(language) => language.name,
        }
    }
}

impl Serialize for LanguagePreference {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match *self {
            Self::ENGLISH => "english",
            Self::FRENCH => "french",
            other => other.code().unwrap_or("detect"),
        })
    }
}

impl<'de> Deserialize<'de> for LanguagePreference {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Option::<String>::deserialize(deserializer)?;
        Ok(value
            .as_deref()
            .and_then(sonafolio_languages::Language::from_code_or_name)
            .map_or(Self::Detect, Self::Fixed))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Priority {
    #[default]
    Balanced,
    Speed,
    Detail,
}

impl Priority {
    pub fn label(self) -> &'static str {
        match self {
            Self::Balanced => "Balanced",
            Self::Speed => "Faster",
            Self::Detail => "More detail",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ModelChoice {
    #[default]
    Automatic,
    Family(Family),
    Custom,
    AudioOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Family {
    Base,
    Small,
    Turbo,
    Large,
    TheWhisper,
    TinyEnglish,
    BaseEnglish,
    SmallEnglish,
    MediumEnglish,
    DistilEnglish,
    Parakeet,
}

impl Family {
    pub const ALL: [Self; 11] = [
        Self::Turbo,
        Self::Small,
        Self::Parakeet,
        Self::Large,
        Self::Base,
        Self::TheWhisper,
        Self::DistilEnglish,
        Self::MediumEnglish,
        Self::SmallEnglish,
        Self::BaseEnglish,
        Self::TinyEnglish,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Base => "Whisper Base",
            Self::Small => "Whisper Small",
            Self::Turbo => "Whisper Turbo",
            Self::Large => "Whisper Large",
            Self::TheWhisper => "TheWhisper Turbo",
            Self::TinyEnglish => "Whisper Tiny English",
            Self::BaseEnglish => "Whisper Base English",
            Self::SmallEnglish => "Whisper Small English",
            Self::MediumEnglish => "Whisper Medium English",
            Self::DistilEnglish => "Distil-Whisper English",
            Self::Parakeet => "Parakeet v3",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Base | Self::BaseEnglish => {
                "Lightweight transcription for less powerful computers."
            }
            Self::Small | Self::SmallEnglish => "Quick transcription on a CPU.",
            Self::Turbo => "Everyday transcription with accelerated hardware.",
            Self::Large => "More detailed transcription for difficult recordings.",
            Self::TheWhisper => {
                "An alternative for multilingual recordings. Try it if Whisper Turbo struggles with your audio."
            }
            Self::TinyEnglish => {
                "The smallest and fastest Whisper model. Works with English audio."
            }
            Self::MediumEnglish => "A more detailed English model.",
            Self::DistilEnglish => "Fast, detailed English transcription with acceleration.",
            Self::Parakeet => {
                "Fast CPU transcription for 25 European languages, including French and English. Detects languages automatically."
            }
        }
    }

    pub fn supports(self, language: LanguagePreference) -> bool {
        let code = language.code();
        match self {
            Self::Parakeet => code.is_none(),
            Self::Base | Self::Small => code != Some("yue"),
            Self::TheWhisper => code.is_none_or(|code| {
                // Published language coverage of the pinned TheWhisper GGML weights.
                const SUPPORTED: &[&str] = &[
                    "en", "ar", "bg", "bn", "cs", "da", "de", "el", "es", "et", "fi", "fr", "hi",
                    "hu", "id", "it", "lt", "lv", "nl", "pl", "pt", "ro", "ru", "sk", "sl", "sv",
                    "uk", "vi",
                ];
                SUPPORTED.contains(&code)
            }),
            _ if self.english_only() => language == LanguagePreference::ENGLISH,
            _ => true,
        }
    }

    fn english_only(self) -> bool {
        matches!(
            self,
            Self::TinyEnglish
                | Self::BaseEnglish
                | Self::SmallEnglish
                | Self::MediumEnglish
                | Self::DistilEnglish
        )
    }

    // Artefacts are in balanced preference order within each family.
    pub(crate) fn artifact_ids(self) -> &'static [&'static str] {
        match self {
            Self::Base => &["whisper-base"],
            Self::Small => &["whisper-small"],
            Self::Turbo => &[
                "whisper-large-v3-turbo-q8",
                "whisper-large-v3-turbo-q5",
                "whisper-large-v3-turbo",
            ],
            Self::Large => &["whisper-large-v3-q5", "whisper-large-v3"],
            Self::TheWhisper => &["whisper-thewhisper-turbo"],
            Self::TinyEnglish => &["whisper-tiny-en-q8", "whisper-tiny-en"],
            Self::BaseEnglish => &["whisper-base-en-q8", "whisper-base-en"],
            Self::SmallEnglish => &["whisper-small-en-q8", "whisper-small-en"],
            Self::MediumEnglish => &["whisper-medium-en-q5", "whisper-medium-en"],
            Self::DistilEnglish => &["whisper-distil-large-v35"],
            Self::Parakeet => &[],
        }
    }

    fn mlx_slug(self) -> Option<&'static str> {
        Some(match self {
            Self::Base => "whisper-base",
            Self::Small => "whisper-small",
            Self::Turbo => "whisper-large-v3-turbo",
            Self::Large => "whisper-large-v3",
            Self::TheWhisper => "thewhisper-large-v3-turbo",
            Self::TinyEnglish => "whisper-tiny.en",
            Self::BaseEnglish => "whisper-base.en",
            Self::SmallEnglish => "whisper-small.en",
            Self::MediumEnglish => "whisper-medium.en",
            Self::DistilEnglish => "distil-whisper-large-v3.5",
            Self::Parakeet => return None,
        })
    }
}

pub(crate) fn artifacts() -> &'static [Artifact] {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    &CATALOG
        .get_or_init(|| serde_json::from_str(COMPONENTS).expect("embedded model catalog is valid"))
        .components
}

pub(crate) fn parakeet_artifacts() -> impl Iterator<Item = &'static Artifact> {
    [
        "parakeet-v3-encoder",
        "parakeet-v3-decoder",
        "parakeet-v3-joiner",
        "parakeet-v3-tokens",
    ]
    .into_iter()
    .map(|id| {
        artifacts()
            .iter()
            .find(|artifact| artifact.id == id)
            .expect("the embedded catalog includes every Parakeet component")
    })
}

pub fn model_family(path: &Path) -> Option<Family> {
    let filename = path.file_name()?.to_str()?;
    if filename == PARAKEET_DIRECTORY {
        return Some(Family::Parakeet);
    }
    Family::ALL.into_iter().find(|family| {
        artifacts().iter().any(|artifact| {
            artifact.file == filename && family.artifact_ids().contains(&artifact.id.as_str())
        }) || mlx_family(filename) == Some(*family)
    })
}

#[derive(Clone, Debug)]
pub struct ModelCandidate {
    pub family: Family,
    pub path: PathBuf,
    bytes: u64,
    variant_order: usize,
    pub(crate) artifact: Option<&'static Artifact>,
    pub(crate) revision: Option<crate::publisher_models::ModelRevision>,
}

impl ModelCandidate {
    pub fn fastflowlm(directory: &Path) -> Option<Self> {
        let weights = directory.join("model.q4nx").metadata().ok()?;
        (weights.is_file() && weights.len() > 0).then(|| Self {
            family: Family::Turbo,
            path: directory.to_owned(),
            bytes: weights.len(),
            variant_order: 0,
            artifact: None,
            revision: None,
        })
    }

    pub fn file_bytes(&self) -> u64 {
        self.bytes
    }

    pub fn download_bytes(&self) -> Option<u64> {
        (self.artifact.is_some() || self.family == Family::Parakeet).then_some(self.bytes)
    }

    pub fn estimated_working_memory(&self) -> u64 {
        // Same planning estimate as the Windows setup. Runtime calibration can refine this.
        self.bytes
            .saturating_add(self.bytes / 2)
            .saturating_add(384 * MIB)
    }
}

pub fn catalog_models(directory: &Path) -> Vec<ModelCandidate> {
    let mut models: Vec<_> = Family::ALL
        .into_iter()
        .flat_map(|family| {
            family
                .artifact_ids()
                .iter()
                .enumerate()
                .filter_map(move |(variant_order, id)| {
                    let artifact = artifacts().iter().find(|artifact| artifact.id == *id)?;
                    Some(ModelCandidate {
                        family,
                        path: directory.join(&artifact.file),
                        bytes: artifact.bytes,
                        variant_order,
                        artifact: Some(artifact),
                        revision: None,
                    })
                })
        })
        .collect();
    models.push(ModelCandidate {
        family: Family::Parakeet,
        path: directory.join(PARAKEET_DIRECTORY),
        bytes: parakeet_artifacts().map(|artifact| artifact.bytes).sum(),
        variant_order: 0,
        artifact: None,
        revision: None,
    });
    models
}

pub fn installed_models(directory: &Path, mlx: bool) -> Vec<ModelCandidate> {
    if mlx {
        return installed_mlx_models(directory);
    }
    let mut installed = Vec::new();
    let has_file = |path: &Path, bytes: u64| {
        path.metadata()
            .is_ok_and(|file| file.is_file() && file.len() == bytes)
    };
    for model in catalog_models(directory) {
        if let Some((path, revision)) = model
            .artifact
            .and_then(|artifact| crate::publisher_models::installed(directory, artifact))
        {
            installed.push(ModelCandidate {
                path,
                bytes: revision.bytes,
                revision: Some(revision),
                ..model.clone()
            });
        }
        let present = if model.family == Family::Parakeet {
            parakeet_artifacts()
                .all(|artifact| has_file(&directory.join(&artifact.file), artifact.bytes))
        } else {
            has_file(&model.path, model.bytes)
        };
        if present {
            installed.push(model);
        }
    }
    installed
}

fn mlx_family(name: &str) -> Option<Family> {
    // Test the longest slug first: large-v3 and large-v3-turbo share a prefix.
    Family::ALL
        .into_iter()
        .filter_map(|family| {
            let slug = family.mlx_slug()?;
            let matches = name == slug
                || name.strip_prefix(slug).is_some_and(|suffix| {
                    suffix.starts_with("-mlx")
                        || suffix.starts_with("-q")
                        || suffix.starts_with("-4bit")
                        || suffix.starts_with("-8bit")
                        || suffix.starts_with("-fp")
                });
            matches.then_some((family, slug.len()))
        })
        .max_by_key(|(_, length)| *length)
        .map(|(family, _)| family)
}

fn installed_mlx_models(directory: &Path) -> Vec<ModelCandidate> {
    fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            let family = mlx_family(entry.file_name().to_str()?)?;
            if !path.join("config.json").is_file() {
                return None;
            }
            let mut files = ["model.safetensors", "weights.safetensors", "weights.npz"]
                .into_iter()
                .filter_map(|name| {
                    fs::metadata(path.join(name))
                        .ok()
                        .filter(|file| file.is_file())
                });
            let bytes = files.next()?.len();
            (bytes > 0 && files.next().is_none()).then_some(ModelCandidate {
                family,
                path,
                bytes,
                variant_order: 0,
                artifact: None,
                revision: None,
            })
        })
        .collect()
}

#[derive(Clone, Copy, Debug)]
pub struct HardwareBudget {
    pub available_ram: u64,
    pub gpu_budget: Option<u64>,
    pub cpu_threads: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct ModelPreferences {
    pub language: LanguagePreference,
    pub priority: Priority,
}

/// Pick a fitting installed model. With an explicit family selection, rank only its artefacts.
pub fn choose_model<'a>(
    models: impl IntoIterator<Item = &'a ModelCandidate>,
    family: Option<Family>,
    preferences: ModelPreferences,
    hardware: HardwareBudget,
) -> Option<&'a ModelCandidate> {
    models
        .into_iter()
        .filter_map(|model| {
            if family.is_some_and(|family| model.family != family)
                || !model.family.supports(preferences.language)
            {
                return None;
            }
            let memory = model.estimated_working_memory();
            // Leave memory for the OS, capture and document review alongside the model.
            let ram = match hardware.available_ram {
                0 => GIB,
                measured => measured.saturating_sub(512 * MIB),
            };
            let parakeet = model.family == Family::Parakeet;
            let accelerated = !parakeet
                && hardware
                    .gpu_budget
                    .is_some_and(|budget| memory <= budget && ram >= memory.min(GIB));
            if !accelerated && memory > ram {
                return None;
            }
            let rank = recommendation_rank(model.family, preferences, accelerated, hardware);
            let variant = match preferences.priority {
                Priority::Speed => model.bytes,
                Priority::Balanced => model.variant_order as u64,
                // Within one model family all of our catalog entries use the same architecture.
                Priority::Detail => u64::MAX - model.bytes,
            };
            Some((
                (
                    rank,
                    !accelerated,
                    variant,
                    model.revision.is_none(),
                    model.bytes,
                    &model.path,
                ),
                model,
            ))
        })
        .min_by_key(|(score, _)| *score)
        .map(|(_, model)| model)
}

/// Rank families once the runtime and memory fit have been established.
pub fn recommendation_rank(
    family: Family,
    preferences: ModelPreferences,
    accelerated: bool,
    hardware: HardwareBudget,
) -> usize {
    if family == Family::Parakeet {
        // Prefer the broader coverage of Whisper when the language is unknown.
        return Family::ALL.len();
    }
    1 + family_rank(
        family,
        preferences.priority,
        accelerated,
        hardware.cpu_threads,
    )
}

fn family_rank(family: Family, priority: Priority, gpu: bool, cpu_threads: usize) -> usize {
    use Family::*;
    if family == TinyEnglish {
        return if priority == Priority::Speed {
            0
        } else {
            Family::ALL.len() - 2
        };
    }
    let ranking = match (priority, gpu, cpu_threads >= 6) {
        (Priority::Speed, _, _) | (Priority::Balanced, false, false) => [
            BaseEnglish,
            Base,
            SmallEnglish,
            Small,
            Turbo,
            DistilEnglish,
            MediumEnglish,
            TheWhisper,
            Large,
        ],
        (Priority::Balanced, false, true) => [
            SmallEnglish,
            Small,
            BaseEnglish,
            Base,
            Turbo,
            MediumEnglish,
            DistilEnglish,
            TheWhisper,
            Large,
        ],
        (Priority::Balanced, true, _) => [
            DistilEnglish,
            Turbo,
            SmallEnglish,
            Small,
            MediumEnglish,
            Large,
            BaseEnglish,
            Base,
            TheWhisper,
        ],
        (Priority::Detail, _, _) => [
            Large,
            DistilEnglish,
            Turbo,
            MediumEnglish,
            SmallEnglish,
            Small,
            BaseEnglish,
            Base,
            TheWhisper,
        ],
    };
    ranking
        .iter()
        .position(|choice| *choice == family)
        .expect("every family appears")
        + usize::from(priority == Priority::Speed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_languages_respect_model_coverage_and_legacy_settings() {
        let parse = |value: &str| serde_json::from_str::<LanguagePreference>(value).unwrap();
        assert_eq!(parse(r#""english""#), LanguagePreference::ENGLISH);
        assert_eq!(parse(r#""french""#), LanguagePreference::FRENCH);
        assert_eq!(parse(r#""unknown""#), LanguagePreference::Detect);
        let cantonese = parse(r#""yue""#);
        assert_eq!(serde_json::to_string(&cantonese).unwrap(), r#""yue""#);
        assert!(Family::Turbo.supports(cantonese));
        assert!(!Family::Small.supports(cantonese));
        assert!(!Family::TheWhisper.supports(parse(r#""ja""#)));
        assert!(!Family::SmallEnglish.supports(parse(r#""es""#)));
        assert!(!Family::Parakeet.supports(LanguagePreference::FRENCH));
        assert!(Family::Parakeet.supports(LanguagePreference::Detect));
    }

    #[test]
    fn chooses_distinct_families_for_language_compute_and_priority() {
        let models = catalog_models(Path::new(""));
        let hardware = HardwareBudget {
            available_ram: 12 * GIB,
            gpu_budget: Some(12 * GIB),
            cpu_threads: 12,
        };
        let choice = |language, priority, hardware| {
            choose_model(
                &models,
                None,
                ModelPreferences { language, priority },
                hardware,
            )
            .unwrap()
            .family
        };
        assert_eq!(
            choice(LanguagePreference::Detect, Priority::Balanced, hardware),
            Family::Turbo
        );
        assert_eq!(
            choice(LanguagePreference::ENGLISH, Priority::Balanced, hardware),
            Family::DistilEnglish
        );
        assert_eq!(
            choice(LanguagePreference::FRENCH, Priority::Detail, hardware),
            Family::Large
        );
        let cpu = HardwareBudget {
            gpu_budget: None,
            ..hardware
        };
        assert_eq!(
            choice(LanguagePreference::FRENCH, Priority::Balanced, cpu),
            Family::Small
        );
        assert_eq!(
            choice(LanguagePreference::Detect, Priority::Balanced, cpu),
            Family::Small
        );
        let limited = HardwareBudget {
            available_ram: 1200 * MIB,
            gpu_budget: None,
            cpu_threads: 2,
        };
        assert_eq!(
            choice(LanguagePreference::Detect, Priority::Balanced, limited),
            Family::Base
        );
    }

    #[test]
    fn manual_family_chooses_a_fitting_hidden_variant() {
        let models = catalog_models(Path::new(""));
        let preferences = ModelPreferences {
            language: LanguagePreference::Detect,
            priority: Priority::Detail,
        };
        let hardware = HardwareBudget {
            available_ram: 1900 * MIB,
            gpu_budget: None,
            cpu_threads: 8,
        };
        let chosen = choose_model(&models, Some(Family::Turbo), preferences, hardware).unwrap();
        assert_eq!(chosen.family, Family::Turbo);
        assert_ne!(chosen.path, Path::new("ggml-large-v3-turbo.bin"));
        assert!(
            choose_model(&models, Some(Family::DistilEnglish), preferences, hardware).is_none()
        );
    }

    #[test]
    fn parakeet_has_one_download_and_waits_for_the_complete_pack() {
        let directory = tempfile::tempdir().unwrap();
        let catalog = catalog_models(directory.path());
        let mut parakeet = catalog
            .iter()
            .filter(|model| model.family == Family::Parakeet);
        let model = parakeet.next().unwrap();
        assert!(parakeet.next().is_none());
        assert_eq!(model_family(&model.path), Some(Family::Parakeet));
        assert_eq!(
            model.download_bytes(),
            Some(parakeet_artifacts().map(|file| file.bytes).sum())
        );
        fs::create_dir(&model.path).unwrap();
        for artifact in parakeet_artifacts() {
            let path = directory.path().join(&artifact.file);
            assert_eq!(path.parent(), Some(model.path.as_path()));
            // A partial download may already have published the small vocabulary file.
            if artifact.id == "parakeet-v3-tokens" {
                fs::File::create(path)
                    .unwrap()
                    .set_len(artifact.bytes)
                    .unwrap();
            }
        }
        assert!(installed_models(directory.path(), false).is_empty());
        let permitted = choose_model(
            std::slice::from_ref(model),
            None,
            ModelPreferences {
                language: LanguagePreference::Detect,
                priority: Priority::Balanced,
            },
            HardwareBudget {
                available_ram: 8 * GIB,
                gpu_budget: Some(4 * GIB),
                cpu_threads: 8,
            },
        )
        .is_some();
        assert!(permitted);
    }
}
