//! Model families are the choices presented to users. Artefact choice stays here.
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};

const COMPONENTS: &str = include_str!("../../../build/ModelCatalog.json");
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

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
    Qwen3,
}

impl EmbeddingModel {
    pub const ALL: [Self; 1] = [Self::Qwen3];

    pub const fn label(self) -> &'static str {
        "Qwen3 Embedding"
    }

    pub const fn component_id(self) -> &'static str {
        "assistant-embedding-qwen3"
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
    Gemma12B,
}

impl AssistantModel {
    pub const ALL: [Self; 2] = [Self::Qwen4B, Self::Gemma12B];

    pub fn label(self) -> &'static str {
        match self {
            Self::Qwen4B => "Qwen3 4B",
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
    Cohere,
    Custom,
    AudioOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Family {
    Base,
    Small,
    Turbo,
}

impl Family {
    pub const ALL: [Self; 3] = [Self::Turbo, Self::Small, Self::Base];

    pub fn openvino_name(self) -> Option<&'static str> {
        match self {
            Self::Base => Some("base"),
            Self::Small => Some("small"),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Base => "Whisper Base",
            Self::Small => "Whisper Small",
            Self::Turbo => "Whisper Turbo",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Base => "Lightweight transcription for less powerful computers.",
            Self::Small => "Quick transcription on a CPU.",
            Self::Turbo => "Everyday transcription with accelerated hardware.",
        }
    }

    pub fn supports(self, language: LanguagePreference) -> bool {
        match self {
            Self::Base | Self::Small => language.code() != Some("yue"),
            Self::Turbo => true,
        }
    }

    pub(crate) fn whisper_artifacts(self) -> (&'static Artifact, &'static Artifact) {
        let (weights, encoder) = match self {
            Self::Base => ("whisper-base", "whisper-coreml-base"),
            Self::Small => ("whisper-small", "whisper-coreml-small"),
            Self::Turbo => ("whisper-large-v3-turbo-q8", "whisper-coreml-large-v3-turbo"),
        };
        let lookup = |id: &str| {
            artifacts()
                .iter()
                .find(|a| a.id == id)
                .expect("missing Whisper catalog entry")
        };
        (lookup(weights), lookup(encoder))
    }
}

pub(crate) fn artifacts() -> &'static [Artifact] {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    &CATALOG
        .get_or_init(|| serde_json::from_str(COMPONENTS).expect("embedded model catalog is valid"))
        .components
}

pub fn model_family(path: &Path) -> Option<Family> {
    let filename = path.file_name()?.to_str()?;
    Family::ALL
        .into_iter()
        .find(|family| family.whisper_artifacts().0.file == filename)
}

#[derive(Clone, Debug)]
pub struct ModelCandidate {
    pub family: Family,
    pub path: PathBuf,
    bytes: u64,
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
            artifact: None,
            revision: None,
        })
    }

    pub fn file_bytes(&self) -> u64 {
        self.bytes
    }

    pub fn download_bytes(&self) -> Option<u64> {
        self.artifact.map(|_| self.bytes)
    }

    pub fn estimated_working_memory(&self) -> u64 {
        // Same planning estimate as the Windows setup. Runtime calibration can refine this.
        self.bytes
            .saturating_add(self.bytes / 2)
            .saturating_add(384 * MIB)
    }
}

pub fn catalog_models(directory: &Path) -> Vec<ModelCandidate> {
    Family::ALL
        .into_iter()
        .map(|family| {
            let (weights, _) = family.whisper_artifacts();
            let artifact = Some(weights);
            let path = directory.join(&weights.file);
            let bytes = weights.bytes;
            ModelCandidate {
                family,
                path,
                bytes,
                artifact,
                revision: None,
            }
        })
        .collect()
}

pub fn installed_models(directory: &Path) -> Vec<ModelCandidate> {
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
        if has_file(&model.path, model.bytes) {
            installed.push(model);
        }
    }
    installed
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
            let accelerated = hardware
                .gpu_budget
                .is_some_and(|budget| memory <= budget && ram >= memory.min(GIB));
            if !accelerated && memory > ram {
                return None;
            }
            let rank = recommendation_rank(model.family, preferences, accelerated, hardware);
            Some((
                (
                    rank,
                    !accelerated,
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
    use Family::*;
    let ranking = match (preferences.priority, accelerated, hardware.cpu_threads >= 6) {
        (Priority::Speed, _, _) | (Priority::Balanced, false, false) => [Base, Small, Turbo],
        (Priority::Balanced, false, true) => [Small, Base, Turbo],
        (Priority::Balanced, true, _) | (Priority::Detail, _, _) => [Turbo, Small, Base],
    };
    ranking
        .iter()
        .position(|choice| *choice == family)
        .unwrap_or(ranking.len())
        + 1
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
            Family::Turbo
        );
        assert_eq!(
            choice(LanguagePreference::FRENCH, Priority::Detail, hardware),
            Family::Turbo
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
    fn each_whisper_family_has_one_weight_and_matching_encoder() {
        let models = catalog_models(Path::new(""));
        assert_eq!(models.len(), Family::ALL.len());
        let mut ids = Vec::new();
        for model in models {
            assert_eq!(model_family(&model.path), Some(model.family));
            let (weights, encoder) = model.family.whisper_artifacts();
            assert!(weights.file.ends_with("-q8_0.bin"));
            assert_eq!(
                encoder.file,
                weights.file.replace("-q8_0.bin", "-encoder.mlmodelc.zip")
            );
            ids.extend([&weights.id, &encoder.id]);
        }
        let catalog = artifacts().iter().filter(|a| a.id.starts_with("whisper-"));
        assert_eq!(catalog.clone().count(), ids.len());
        assert!(
            catalog
                .into_iter()
                .all(|artifact| ids.contains(&&artifact.id))
        );
    }
}
