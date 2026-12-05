//! Catalog model inventory and removal from the app's managed download directory.

use crate::catalog::{AssistantModel, EmbeddingModel, Family, artifacts, parakeet_artifacts};
use std::{
    fs::{self, Metadata, OpenOptions},
    io,
    path::{Component, Path, PathBuf},
    time::SystemTime,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CatalogModel {
    Speech(Family),
    Assistant(AssistantModel),
    Search(EmbeddingModel),
    SlideText(SlideTextModel),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SlideTextModel {
    FrenchFast,
    EnglishFast,
    FrenchDetailed,
    EnglishDetailed,
}

impl SlideTextModel {
    pub const ALL: [Self; 4] = [
        Self::FrenchFast,
        Self::EnglishFast,
        Self::FrenchDetailed,
        Self::EnglishDetailed,
    ];

    pub const fn component_id(self) -> &'static str {
        match self {
            Self::FrenchFast => "ocr-fast-fra",
            Self::EnglishFast => "ocr-fast-eng",
            Self::FrenchDetailed => "ocr-best-fra",
            Self::EnglishDetailed => "ocr-best-eng",
        }
    }

    pub fn detailed(self) -> bool {
        matches!(self, Self::FrenchDetailed | Self::EnglishDetailed)
    }
}

impl CatalogModel {
    fn artifacts(self) -> Vec<(&'static str, u64)> {
        let files = match self {
            Self::Speech(Family::Parakeet) => parakeet_artifacts().collect(),
            Self::Speech(family) => {
                let mut files: Vec<_> = family
                    .artifact_ids()
                    .iter()
                    .filter_map(|id| artifacts().iter().find(|artifact| artifact.id == *id))
                    .collect();
                let accelerator_ids: &[&str] = match family {
                    Family::TinyEnglish => &["whisper-coreml-tiny.en"],
                    Family::Base => &["whisper-coreml-base"],
                    Family::BaseEnglish => &["whisper-coreml-base.en"],
                    Family::Small => &["whisper-coreml-small"],
                    Family::SmallEnglish => &["whisper-coreml-small.en"],
                    Family::MediumEnglish => &["whisper-coreml-medium.en"],
                    Family::Turbo => &["whisper-coreml-large-v3-turbo"],
                    _ => &[],
                };
                files.extend(
                    accelerator_ids
                        .iter()
                        .filter_map(|id| artifacts().iter().find(|artifact| artifact.id == *id)),
                );
                files
            }
            Self::Assistant(model) => vec![model.artifact()],
            Self::Search(model) => vec![model.artifact()],
            Self::SlideText(model) => vec![
                artifacts()
                    .iter()
                    .find(|artifact| artifact.id == model.component_id())
                    .expect("slide language data is included in the catalog"),
            ],
        };
        files
            .into_iter()
            .map(|artifact| (artifact.file.as_str(), artifact.bytes))
            .collect()
    }

    fn complete(self, matches: impl IntoIterator<Item = bool>) -> bool {
        let mut matches = matches.into_iter();
        if self == Self::Speech(Family::Parakeet) {
            matches.all(|matches| matches)
        } else {
            matches.any(|matches| matches)
        }
    }

    /// External and bundled models can be used from their existing locations.
    pub fn installed_in(self, directory: &Path) -> bool {
        self.complete(self.artifacts().into_iter().map(|(filename, bytes)| {
            directory
                .join(filename)
                .metadata()
                .is_ok_and(|info| info.is_file() && info.len() == bytes)
        }))
    }

    pub fn download_bytes(self) -> u64 {
        let files = self
            .artifacts()
            .into_iter()
            .filter(|(filename, _)| !filename.contains("-encoder"))
            .map(|(_, size)| size);
        if self == Self::Speech(Family::Parakeet) {
            files.sum()
        } else {
            files.min().unwrap_or_default()
        }
    }

    /// Read only the pinned paths in the dedicated download directory.
    pub fn inspect_downloads(self, root: &Path) -> io::Result<ManagedDownloads> {
        if !root.is_absolute() || root.parent().is_none() {
            return Err(io::Error::other(
                "The managed model directory is unavailable.",
            ));
        }
        let mut paths = Vec::new();
        for (filename, _) in self.artifacts() {
            let relative = Path::new(filename);
            if !relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            {
                return Err(io::Error::other(
                    "The model catalog contains an invalid path.",
                ));
            }
            // Older versions can leave a resumable partial beside the pinned file.
            paths.push(root.join(relative));
            paths.push(root.join(relative.with_added_extension("partial")));
            if matches!(self, Self::Speech(family) if family != Family::Parakeet)
                && let Some(artifact) = artifacts()
                    .iter()
                    .find(|artifact| artifact.file == filename)
            {
                paths.extend(crate::publisher_models::installed_paths(root, artifact)?);
            }
        }
        let mut entries = Vec::new();
        for full in paths {
            guard_links(&full)?;
            match fs::symlink_metadata(&full) {
                Ok(metadata) if regular(&metadata) => entries.push(ManagedFile {
                    relative: full
                        .strip_prefix(root)
                        .map_err(io::Error::other)?
                        .to_owned(),
                    bytes: metadata.len(),
                    modified: metadata.modified().ok(),
                    created: metadata.created().ok(),
                }),
                Ok(_) => return Err(protected_path()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(ManagedDownloads {
            model: self,
            entries,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ManagedFile {
    relative: PathBuf,
    bytes: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManagedDownloads {
    model: CatalogModel,
    entries: Vec<ManagedFile>,
}

impl ManagedDownloads {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn bytes(&self) -> u64 {
        self.entries
            .iter()
            .fold(0, |bytes, file| bytes.saturating_add(file.bytes))
    }

    /// Stage every file before deleting anything. A failed move restores earlier
    /// moves, or retains them and the restore map if rollback is blocked.
    pub fn remove(&self, root: &Path) -> io::Result<Option<PathBuf>> {
        if self.is_empty() || self.model.inspect_downloads(root)? != *self {
            return Err(io::Error::other(
                "The model files changed. Refresh the model library and review them again.",
            ));
        }
        for entry in &self.entries {
            let mut options = OpenOptions::new();
            options.read(true).write(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                options.share_mode(0);
            }
            options.open(root.join(&entry.relative)).map_err(|error| {
                io::Error::other(format!(
                    "The model is open or its files are protected. {error}"
                ))
            })?;
        }
        let stage = tempfile::Builder::new()
            .prefix(".sonafolio-remove-")
            .tempdir_in(root)?;
        let mut moves = Vec::new();
        for (index, file) in self.entries.iter().enumerate() {
            moves.push((&file.relative, format!("{index}.model")));
        }
        serde_json::to_writer(fs::File::create(stage.path().join("restore.json"))?, &moves)
            .map_err(io::Error::other)?;
        let stage = stage.keep();
        for (index, (file, pending)) in moves.iter().enumerate() {
            let path = root.join(file);
            if let Err(error) =
                guard_links(&path).and_then(|()| fs::rename(&path, stage.join(pending)))
            {
                let mut restored = true;
                for (file, pending) in moves[..index].iter().rev() {
                    let path = root.join(file);
                    let restore = || {
                        guard_links(&path)?;
                        // Never overwrite a model installed while removing another.
                        fs::hard_link(stage.join(pending), path)
                    };
                    restored &= restore().is_ok();
                }
                if restored {
                    _ = fs::remove_dir_all(&stage);
                    return Err(error);
                }
                return Err(io::Error::other(format!(
                    "Removal was interrupted. Recoverable files and restore.json are in {}. {error}",
                    stage.display()
                )));
            }
        }
        Ok(fs::remove_dir_all(&stage).err().map(|_| stage))
    }
}

fn regular(metadata: &Metadata) -> bool {
    metadata.is_file() && !linked(metadata)
}

pub(crate) fn guard_links(path: &Path) -> io::Result<()> {
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(info) if linked(&info) => return Err(protected_path()),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn linked(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

fn protected_path() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Linked model paths are protected.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::catalog_models;

    #[test]
    fn speech_model_inventory_includes_downloaded_accelerator_sidecars() {
        let model = CatalogModel::Speech(Family::Base);
        let files = model.artifacts();
        assert!(
            files
                .iter()
                .any(|(filename, _)| *filename == "ggml-base-encoder.mlmodelc.zip")
        );
        let model_bytes = catalog_models(Path::new("/models"))
            .into_iter()
            .find(|candidate| candidate.family == Family::Base)
            .unwrap()
            .download_bytes()
            .unwrap();
        assert_eq!(model.download_bytes(), model_bytes);
    }

    #[test]
    fn reviewed_removal_keeps_unknown_files_and_declines_changed_downloads() {
        // macOS may alias its temporary directory through /var.
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let model = CatalogModel::Speech(Family::Parakeet);
        let files = model.artifacts();
        let encoder = root.join(files[0].0);
        let partial = root.join(files[1].0).with_added_extension("partial");
        let unrelated = root.join("custom-model.gguf");
        fs::create_dir_all(encoder.parent().unwrap()).unwrap();
        fs::write(&encoder, b"encoder").unwrap();
        fs::write(&partial, b"partial file").unwrap();
        fs::write(&unrelated, b"custom").unwrap();
        let reviewed = model.inspect_downloads(&root).unwrap();
        assert_eq!(reviewed.bytes(), 19);
        fs::write(&partial, b"longer partial data").unwrap();
        assert!(reviewed.remove(&root).is_err());
        assert!(encoder.exists());
        assert!(partial.exists());
        let current = model.inspect_downloads(&root).unwrap();
        assert!(current.remove(&root).unwrap().is_none());
        assert!(!encoder.exists() && !partial.exists());
        assert_eq!(fs::read(unrelated).unwrap(), b"custom");
    }

    #[cfg(unix)]
    #[test]
    fn a_model_symlink_cannot_target_an_external_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let original = root.join("personal-weights");
        fs::write(&original, b"outside the catalog").unwrap();
        let model = CatalogModel::Assistant(AssistantModel::Gemma12B);
        let link = root.join(model.artifacts()[0].0);
        std::os::unix::fs::symlink(&original, &link).unwrap();
        assert_eq!(
            model.inspect_downloads(&root).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(fs::read(original).unwrap(), b"outside the catalog");
    }
}
