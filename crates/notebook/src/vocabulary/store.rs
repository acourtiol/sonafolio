//! Cross-platform per-user global vocabulary storage.
use crate::matters::MatterVocabulary;
use crate::{invalid, projections::read_if_present, stage_json};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io,
    path::{Path, PathBuf},
};

const SCHEMA_VERSION: u64 = 1;

pub fn user_settings_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        env_path("LOCALAPPDATA").map(|path| path.join("SonafolioPreview"))
    }
    #[cfg(target_os = "macos")]
    {
        env_path("HOME").map(|path| path.join("Library/Application Support/Sonafolio Preview"))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(path) = env_path("XDG_CONFIG_HOME").filter(|path| path.is_absolute()) {
            return Some(path.join("sonafolio-preview"));
        }
        env_path("HOME").map(|path| path.join(".config/sonafolio-preview"))
    }
}

pub struct VocabularyStore {
    path: PathBuf,
}

impl VocabularyStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn local() -> io::Result<Self> {
        let directory = user_settings_dir().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Could not locate the per-user settings directory.",
            )
        })?;
        Ok(Self::new(directory.join("vocabulary.json")))
    }

    pub fn load(&self) -> io::Result<MatterVocabulary> {
        self.read_current_value()
            .map(|(_, _, vocabulary)| vocabulary)
    }

    /// Apply an edit to the latest file state under the stable lock. Only vocabulary
    /// fields are changed, preserving unknown schema fields for forward compatibility.
    pub fn update(
        &self,
        edit: impl FnOnce(&MatterVocabulary) -> io::Result<MatterVocabulary>,
    ) -> io::Result<MatterVocabulary> {
        self.update_with_hint(edit, None)
    }

    /// Keep confirmed alternatives separate from unconditional replacement rules.
    pub fn remember(
        &self,
        request: &super::learning::LearningRequest,
    ) -> io::Result<MatterVocabulary> {
        self.update_with_hint(
            |v| super::learning::merge(v, std::slice::from_ref(request)),
            request
                .prompt_only
                .then_some((request.heard.trim(), request.correct.trim())),
        )
    }

    pub fn spelling_hints(&self) -> io::Result<Vec<super::SpellingHint>> {
        let (_, document, vocabulary) = self.read_current_value()?;
        Ok(document
            .get("spellingHints")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(heard, value)| {
                let correct = value.as_str()?;
                if !vocabulary
                    .preferred_terms
                    .iter()
                    .any(|term| term == correct)
                    || super::learning::correction_for(&vocabulary, heard).is_some()
                {
                    return None;
                }
                super::SpellingHint::new(heard, correct)
            })
            .take(256)
            .collect())
    }

    fn update_with_hint(
        &self,
        edit: impl FnOnce(&MatterVocabulary) -> io::Result<MatterVocabulary>,
        hint: Option<(&str, &str)>,
    ) -> io::Result<MatterVocabulary> {
        let _lock = self.lock()?;
        let (previous, mut value, current) = self.read_current_value()?;
        let edited = edit(&current)?;
        if edited == current && hint.is_none() {
            return Ok(current);
        }
        if let Some((heard, correct)) = hint
            && !heard.eq_ignore_ascii_case(correct)
        {
            if value.get("spellingHints").is_none() {
                value["spellingHints"] = json!({});
            }
            let hints = value["spellingHints"]
                .as_object_mut()
                .ok_or_else(|| invalid("Invalid spelling hints."))?;
            hints.insert(heard.to_owned(), json!(correct));
        }
        if let Some(hints) = value
            .get_mut("spellingHints")
            .and_then(Value::as_object_mut)
        {
            hints.retain(|_, word| {
                edited
                    .preferred_terms
                    .iter()
                    .any(|term| Some(term.as_str()) == word.as_str())
            });
        }
        write_vocabulary(&mut value, &edited)?;
        let parent = self.parent_dir();
        fs::create_dir_all(parent)?;
        let staged = stage_json(&self.path, &value)?;
        if read_if_present(&self.path)? != previous {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Vocabulary changed while saving.",
            ));
        }
        staged.persist(&self.path).map_err(|error| error.error)?;
        Ok(edited)
    }

    fn lock(&self) -> io::Result<std::fs::File> {
        let parent = self.parent_dir();
        fs::create_dir_all(parent)?;
        let filename = self
            .path
            .file_name()
            .ok_or_else(|| invalid("Missing vocabulary file name."))?;
        let lock_path = parent.join(format!(".{}.lock", filename.to_string_lossy()));
        let mut options = OpenOptions::new();
        options.create(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let guard = options.open(lock_path)?;
        guard.lock()?;
        Ok(guard)
    }

    fn read_current_value(&self) -> io::Result<(Option<Vec<u8>>, Value, MatterVocabulary)> {
        let previous = read_if_present(&self.path)?;
        let mut value = if let Some(bytes) = &previous {
            let value: Value = serde_json::from_slice(bytes).map_err(io::Error::other)?;
            if !value.is_object() {
                return Err(invalid("Invalid vocabulary file format."));
            }
            value
        } else {
            json!({
                "schemaVersion": SCHEMA_VERSION,
                "terms": [],
                "corrections": {},
                "preferredTerms": []
            })
        };
        check_schema(&value)?;
        // Old/partial sidecars may omit any known list; MatterVocabulary's serde defaults
        // make that compatible with the .NET vocabulary object.
        let vocabulary = serde_json::from_value(value.clone()).map_err(io::Error::other)?;
        if value.get("schemaVersion").is_none() {
            value["schemaVersion"] = json!(SCHEMA_VERSION);
        }
        Ok((previous, value, vocabulary))
    }

    fn parent_dir(&self) -> &Path {
        self.path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
    }
}

fn write_vocabulary(value: &mut Value, vocabulary: &MatterVocabulary) -> io::Result<()> {
    let object = value
        .as_object_mut()
        .ok_or_else(|| invalid("Invalid vocabulary file format."))?;
    object.insert("schemaVersion".to_owned(), json!(SCHEMA_VERSION));
    object.insert("terms".to_owned(), json!(vocabulary.terms));
    object.insert("corrections".to_owned(), json!(vocabulary.corrections));
    object.insert(
        "preferredTerms".to_owned(),
        json!(vocabulary.preferred_terms),
    );
    Ok(())
}

fn check_schema(value: &Value) -> io::Result<()> {
    if let Some(version) = value.get("schemaVersion") {
        let version = version
            .as_u64()
            .ok_or_else(|| invalid("Invalid vocabulary schema version."))?;
        if version > SCHEMA_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Vocabulary file uses a newer unsupported schema.",
            ));
        }
    }
    Ok(())
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::fs;

    #[test]
    fn update_is_atomic_idempotent_and_preserves_unknown_fields() {
        let temp = tempfile::tempdir().unwrap();
        let nested = temp.path().join("nested");
        let path = nested.join("vocabulary.json");
        let store = VocabularyStore::new(path.clone());
        assert!(store.load().unwrap().terms.is_empty());
        assert!(
            !nested.exists(),
            "projection-time load must not create settings directories"
        );
        fs::create_dir_all(&nested).unwrap();
        fs::write(
            &path,
            r#"{"schemaVersion":1,"terms":["existing"],"corrections":{},"preferredTerms":[],"unknownRoot":{"future":true}}"#,
        )
        .unwrap();
        let updated = store
            .update(|current| {
                let mut next = current.clone();
                next.terms.insert(0, "Borealys".to_owned());
                Ok(next)
            })
            .unwrap();
        assert_eq!(updated.terms[0], "Borealys");
        let raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["unknownRoot"]["future"], true);
        let before = fs::read(&path).unwrap();
        store.update(|current| Ok(current.clone())).unwrap();
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn contextual_hints_do_not_replace_words_and_expire_with_the_preference() {
        let dir = tempfile::tempdir().unwrap();
        let store = VocabularyStore::new(dir.path().join("vocabulary.json"));
        let v = store
            .remember(&super::super::learning::LearningRequest {
                heard: "Solide".into(),
                correct: "SOLEAD".into(),
                prompt_only: true,
                replace_existing: false,
            })
            .unwrap();
        assert!(v.corrections.is_empty());
        let hints = store.spelling_hints().unwrap();
        assert!(hints[0].supported_by("Le client travaille chez solide."));
        assert!(hints[0].supported_by("L’équipe Solide confirme."));
        assert!(!hints[0].supported_by("Une base solide et des produits solides."));
        assert!(!hints[0].supported_by("Solide, cette base."));
        assert!(!hints[0].supported_by("Une équipe solide."));
        let both = "Une base solide chez Solide.";
        assert_eq!(&both[hints[0].suggestion(both).unwrap()], "Solide");
        store.update(|_| Ok(Default::default())).unwrap();
        assert!(store.spelling_hints().unwrap().is_empty());
    }

    #[test]
    fn concurrent_updates_reload_under_the_vocabulary_lock() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("nested/vocabulary.json");
        let workers = (0..8)
            .map(|index| {
                let path = path.clone();
                std::thread::spawn(move || {
                    VocabularyStore::new(path)
                        .update(|current| {
                            let mut next = current.clone();
                            next.terms.push(format!("term-{index}"));
                            Ok(next)
                        })
                        .unwrap();
                })
            })
            .collect::<Vec<_>>();
        for worker in workers {
            worker.join().unwrap();
        }
        let store = VocabularyStore::new(path);
        let terms = store.load().unwrap().terms;
        assert_eq!(terms.len(), 8);
        assert!(terms.contains(&"term-7".to_owned()));
    }

    #[test]
    fn newer_schema_is_rejected_without_overwriting_it() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("vocabulary.json");
        fs::write(&path, r#"{"schemaVersion":2,"future":true}"#).unwrap();
        let store = VocabularyStore::new(path.clone());
        assert_eq!(store.load().unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            r#"{"schemaVersion":2,"future":true}"#
        );
    }

    #[test]
    fn linux_settings_path_prefers_absolute_xdg_config_home() {
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            let xdg = user_settings_dir();
            if let Some(path) = xdg {
                assert!(
                    path.file_name()
                        .is_some_and(|name| name == "sonafolio-preview")
                );
            }
        }
    }
}
