//! .NET-compatible CRUD and browsing for the `matters/` documents.
use crate::{
    Notebook, NotebookListing, lock_session, projections::read_if_present, refresh_seals,
    stage_json,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const CURRENT_SCHEMA: u32 = 2;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct MatterRosterMember {
    pub id: String,
    pub name: String,
    pub role: Option<String>,
    pub person_id: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct MatterVocabulary {
    pub terms: Vec<String>,
    pub corrections: std::collections::BTreeMap<String, String>,
    pub preferred_terms: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Matter {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub reference: Option<String>,
    pub description: Option<String>,
    pub date_created_utc: Option<String>,
    pub roster: Vec<MatterRosterMember>,
    pub vocabulary: MatterVocabulary,
    pub archived: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MatterIndex {
    pub schema_version: u32,
    pub matters: Vec<MatterIndexEntry>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MatterIndexEntry {
    pub id: String,
    pub name: String,
    pub reference: Option<String>,
    pub session_count: u32,
    pub archived: bool,
}

#[derive(Debug)]
pub struct MatterWithSessions {
    pub matter: Matter,
    pub sessions: Vec<NotebookListing>,
}

#[derive(Clone, Debug, Default)]
pub struct MatterDetails {
    pub name: String,
    pub reference: Option<String>,
    pub description: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RosterChange<'a> {
    Add {
        name: &'a str,
        role: Option<&'a str>,
    },
    Edit {
        id: &'a str,
        name: &'a str,
        role: Option<&'a str>,
    },
    Remove {
        id: &'a str,
    },
}

/// Reads `matters/matters.json`. A missing index is an empty library, matching .NET.
pub fn list(root: &Path) -> io::Result<MatterIndex> {
    let path = root.join("matters").join("matters.json");
    let index: MatterIndex = read_optional(&path)?;
    check_schema(index.schema_version, "matters.json")?;
    Ok(index)
}

/// Rebuild the derived collection index from each collection and its current links.
pub fn rebuild_index(root: &Path) -> io::Result<MatterIndex> {
    let root = root.canonicalize()?;
    let folder = root.join("matters");
    if let Err(error) = fs::symlink_metadata(&folder)
        && error.kind() == io::ErrorKind::NotFound
    {
        return Ok(MatterIndex::default());
    }
    let folder = crate::trash::owned_directory(&root, &folder)?;
    let _guard = lock_session(&folder)?;
    let index_file = folder.join("matters.json");
    let previous = read_if_present(&index_file)?;
    let prior = previous
        .as_deref()
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok());
    if let Some(prior) = &prior {
        check_schema(schema_version(prior), "matters.json")?;
    }
    let mut counts = std::collections::BTreeMap::<String, u32>::new();
    for session in Notebook::discover(&root)? {
        let distinct = session
            .matter_ids
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>();
        for id in distinct {
            let count = counts.entry(id).or_default();
            *count = count.saturating_add(1);
        }
    }
    let mut entries = Vec::new();
    for directory in fs::read_dir(&folder)? {
        let directory = directory?;
        if !directory.file_type()?.is_dir() {
            continue;
        }
        let name = directory.file_name();
        let Some(id) = name.to_str().filter(|id| portable_id(id)) else {
            continue;
        };
        crate::trash::owned_directory(&folder, &directory.path())?;
        let Some(matter) = open(&root, id)? else {
            continue;
        };
        entries.push(json!({
            "id": matter.id,
            "name": matter.name,
            "reference": matter.reference,
            "sessionCount": counts.remove(id).unwrap_or_default(),
            "archived": matter.archived,
        }));
    }
    entries.sort_by(|left, right| left["id"].as_str().cmp(&right["id"].as_str()));
    let mut index = prior.filter(Value::is_object).unwrap_or_else(|| json!({}));
    index["schemaVersion"] = json!(CURRENT_SCHEMA);
    index["matters"] = json!(entries);
    let staged = stage_json(&index_file, &index)?;
    if read_if_present(&index_file)? != previous {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "The collection index changed while rebuilding it.",
        ));
    }
    staged.persist(&index_file).map_err(|error| error.error)?;
    serde_json::from_value(index).map_err(io::Error::other)
}

/// Reads one canonical `matter.json`; does not write-migrate older schema 1 files.
pub fn open(root: &Path, matter_id: &str) -> io::Result<Option<Matter>> {
    if !portable_id(matter_id) {
        return Err(invalid("Invalid matter ID."));
    }
    let path = root.join("matters").join(matter_id).join("matter.json");
    let matter: Option<Matter> = read_optional(&path)?;
    if let Some(matter) = &matter {
        check_schema(matter.schema_version, "matter.json")?;
        if matter.id != matter_id {
            return Err(invalid("Matter document ID does not match its folder."));
        }
    }
    Ok(matter)
}

/// Opens a matter and finds completed sessions whose root `meta.json` links it.
/// Each returned path can be passed directly to `Notebook::open`; association
/// scanning does not depend on the potentially stale session count in matters.json.
pub fn open_with_sessions(root: &Path, matter_id: &str) -> io::Result<Option<MatterWithSessions>> {
    let Some(matter) = open(root, matter_id)? else {
        return Ok(None);
    };
    let sessions = Notebook::discover(root)?
        .into_iter()
        .filter(|listing| listing.matter_ids.iter().any(|id| id == matter_id))
        .collect();
    Ok(Some(MatterWithSessions { matter, sessions }))
}

/// Create a Matter and its library index entry.
pub fn create(root: &Path, details: &MatterDetails) -> io::Result<Matter> {
    validate_details(details)?;
    let matters_dir = root.join("matters");
    fs::create_dir_all(&matters_dir)?;
    let _guard = lock_session(&matters_dir)?;
    let mut index = read_index(&matters_dir)?;
    let now = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(io::Error::other)?;
    let id = next_id(&matters_dir, &index)?;
    let value = json!({
        "schemaVersion": CURRENT_SCHEMA,
        "id": id,
        "name": details.name.trim(),
        "reference": details.reference,
        "description": details.description,
        "dateCreatedUtc": now,
        "roster": [],
        "vocabulary": {"terms": [], "corrections": {}, "preferredTerms": []},
        "archived": false
    });
    let path = matter_path(&matters_dir, &id);
    fs::create_dir_all(path.parent().expect("Matter file has a parent"))?;
    let staged = stage_json(&path, &value)?;
    index["schemaVersion"] = json!(CURRENT_SCHEMA);
    let entries = index["matters"]
        .as_array_mut()
        .ok_or_else(|| invalid("Invalid matters index"))?;
    entries.push(json!({
        "id": id,
        "name": details.name.trim(),
        "reference": details.reference,
        "sessionCount": 0,
        "archived": false
    }));
    staged.persist(&path).map_err(|error| error.error)?;
    write_index(&matters_dir, &index)?;
    serde_json::from_value(value).map_err(io::Error::other)
}

/// Save Matter details after verifying that the visible fields still match disk.
/// Unknown fields, roster members, and vocabulary are retained verbatim.
pub fn update_details(
    root: &Path,
    expected: &Matter,
    details: &MatterDetails,
) -> io::Result<Matter> {
    validate_details(details)?;
    if !portable_id(&expected.id) {
        return Err(invalid("Invalid matter ID."));
    }
    let matters_dir = root.join("matters");
    let _guard = lock_session(&matters_dir)?;
    let path = matter_path(&matters_dir, &expected.id);
    let previous = fs::read(&path)?;
    let mut value: Value = serde_json::from_slice(&previous).map_err(io::Error::other)?;
    check_schema(schema_version(&value), "matter.json")?;
    let current: Matter = serde_json::from_value(value.clone()).map_err(io::Error::other)?;
    if current.id != expected.id
        || current.name != expected.name
        || current.reference != expected.reference
        || current.description != expected.description
    {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Matter details changed while editing.",
        ));
    }
    value["schemaVersion"] = json!(CURRENT_SCHEMA);
    value["name"] = json!(details.name.trim());
    value["reference"] = json!(details.reference);
    value["description"] = json!(details.description);
    let staged = stage_json(&path, &value)?;
    let mut index = read_index(&matters_dir)?;
    index["schemaVersion"] = json!(CURRENT_SCHEMA);
    let entries = index["matters"]
        .as_array_mut()
        .ok_or_else(|| invalid("Invalid matters index"))?;
    let entry = entries
        .iter_mut()
        .find(|entry| entry["id"] == expected.id)
        .ok_or_else(|| invalid("Matter is missing from the index."))?;
    entry["name"] = json!(details.name.trim());
    entry["reference"] = json!(details.reference);
    if fs::read(&path)? != previous {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Matter changed while saving.",
        ));
    }
    staged.persist(&path).map_err(|error| error.error)?;
    write_index(&matters_dir, &index)?;
    serde_json::from_value(value).map_err(io::Error::other)
}

/// Update one roster member while preserving unknown matter and member fields.
/// A stale roster snapshot cannot overwrite another roster edit; unrelated Matter
/// fields are read fresh and retained from the current document.
pub fn update_roster_member(
    root: &Path,
    expected: &Matter,
    change: RosterChange<'_>,
) -> io::Result<Matter> {
    if !portable_id(&expected.id) {
        return Err(invalid("Invalid matter ID."));
    }
    let matters_dir = root.join("matters");
    let _guard = lock_session(&matters_dir)?;
    let path = matter_path(&matters_dir, &expected.id);
    let previous = fs::read(&path)?;
    let mut value: Value = serde_json::from_slice(&previous).map_err(io::Error::other)?;
    check_schema(schema_version(&value), "matter.json")?;
    let current: Matter = serde_json::from_value(value.clone()).map_err(io::Error::other)?;
    if current.id != expected.id {
        return Err(invalid("Matter document ID does not match its folder."));
    }
    if current.roster != expected.roster {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Matter roster changed while editing.",
        ));
    }

    let roster = value
        .get_mut("roster")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid("Invalid Matter roster."))?;
    match change {
        RosterChange::Add { name, role } => {
            let name = validate_roster_name(name)?;
            let role = clean_role(role);
            let id = mint_roster_id(&name, roster);
            roster.push(json!({"id": id, "name": name, "role": role}));
        }
        RosterChange::Edit { id, name, role } => {
            let name = validate_roster_name(name)?;
            let role = clean_role(role);
            let matches = roster
                .iter_mut()
                .filter(|member| member.get("id").and_then(Value::as_str) == Some(id))
                .collect::<Vec<_>>();
            if matches.len() > 1 {
                return Err(invalid("Matter roster contains duplicate member IDs."));
            }
            if let Some(member) = matches.into_iter().next() {
                let object = member
                    .as_object_mut()
                    .ok_or_else(|| invalid("Invalid Matter roster member."))?;
                if object.get("name").and_then(Value::as_str) == Some(name.as_str())
                    && object.get("role").and_then(Value::as_str) == role.as_deref()
                {
                    return Ok(current);
                }
                object.insert("name".into(), json!(name));
                object.insert("role".into(), json!(role));
            } else {
                return Ok(current);
            }
        }
        RosterChange::Remove { id } => {
            let previous_count = roster.len();
            roster.retain(|member| member.get("id").and_then(Value::as_str) != Some(id));
            if roster.len() == previous_count {
                return Ok(current);
            }
        }
    }

    persist_matter_section(&path, &previous, value)
}

/// Replace the three vocabulary collections as one optimistic, atomic edit. Unknown
/// keys beside or inside the vocabulary object remain unchanged.
pub fn update_vocabulary(
    root: &Path,
    expected: &Matter,
    replacement: &MatterVocabulary,
) -> io::Result<Matter> {
    if !portable_id(&expected.id) {
        return Err(invalid("Invalid matter ID."));
    }
    let matters_dir = root.join("matters");
    let _guard = lock_session(&matters_dir)?;
    let path = matter_path(&matters_dir, &expected.id);
    let previous = fs::read(&path)?;
    let mut value: Value = serde_json::from_slice(&previous).map_err(io::Error::other)?;
    check_schema(schema_version(&value), "matter.json")?;
    let current: Matter = serde_json::from_value(value.clone()).map_err(io::Error::other)?;
    if current.id != expected.id {
        return Err(invalid("Matter document ID does not match its folder."));
    }
    if current.vocabulary != expected.vocabulary {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Matter vocabulary changed while editing.",
        ));
    }
    let vocabulary = value
        .get_mut("vocabulary")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| invalid("Invalid Matter vocabulary."))?;
    vocabulary.insert("terms".into(), json!(&replacement.terms));
    vocabulary.insert("preferredTerms".into(), json!(&replacement.preferred_terms));
    vocabulary.insert("corrections".into(), json!(&replacement.corrections));
    persist_matter_section(&path, &previous, value)
}

/// Edit collection vocabulary while holding the same stable library lock as other
/// matter writers. The closure receives fresh state from disk and only the vocabulary
/// object is changed, so concurrent detail/roster edits and unknown keys survive.
pub fn edit_vocabulary(
    library: &Path,
    id: &str,
    edit: impl FnOnce(&MatterVocabulary) -> io::Result<MatterVocabulary>,
) -> io::Result<Matter> {
    if !portable_id(id) {
        return Err(invalid("Invalid matter ID."));
    }
    let matters_dir = library.join("matters");
    let _guard = lock_session(&matters_dir)?;
    let path = matter_path(&matters_dir, id);
    let previous = fs::read(&path)?;
    let mut value: Value = serde_json::from_slice(&previous).map_err(io::Error::other)?;
    check_schema(schema_version(&value), "matter.json")?;
    let current: Matter = serde_json::from_value(value.clone()).map_err(io::Error::other)?;
    if current.id != id {
        return Err(invalid("Matter document ID does not match its folder."));
    }
    let replacement = edit(&current.vocabulary)?;
    if replacement == current.vocabulary {
        return Ok(current);
    }
    if value.get("vocabulary").is_none() {
        value["vocabulary"] = json!({});
    }
    let vocabulary = value
        .get_mut("vocabulary")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| invalid("Invalid Matter vocabulary."))?;
    vocabulary.insert("terms".into(), json!(&replacement.terms));
    vocabulary.insert("preferredTerms".into(), json!(&replacement.preferred_terms));
    vocabulary.insert("corrections".into(), json!(&replacement.corrections));
    persist_matter_section(&path, &previous, value)
}

/// Build the transcription bias prompt with the .NET provider's precedence and
/// 200-token UTF-8/word estimate: matter preferred, global preferred, global terms,
/// then matter terms. Duplicate terms are removed case-insensitively.
pub fn build_initial_prompt(global: Option<&MatterVocabulary>, matters: &[Matter]) -> String {
    let mut selected = Vec::new();
    let mut seen = HashSet::new();
    let mut bytes = 0usize;
    let mut words = 0usize;
    let mut add = |terms: &[String]| {
        for term in terms {
            if term.is_empty() || !seen.insert(term.to_lowercase()) {
                continue;
            }
            let next_bytes = bytes + term.len() + if selected.is_empty() { 0 } else { 2 };
            let next_words = words + term.split(' ').filter(|word| !word.is_empty()).count();
            if next_words.max(next_bytes.div_ceil(4)) > 200 {
                continue;
            }
            selected.push(term.clone());
            bytes = next_bytes;
            words = next_words;
        }
    };
    for matter in matters {
        add(&matter.vocabulary.preferred_terms);
    }
    if let Some(global) = global {
        add(&global.preferred_terms);
        add(&global.terms);
    }
    for matter in matters {
        add(&matter.vocabulary.terms);
    }
    selected.join(", ")
}

fn validate_roster_name(name: &str) -> io::Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Roster member name is required and cannot contain control characters.",
        ));
    }
    Ok(name.to_owned())
}

fn clean_role(role: Option<&str>) -> Option<String> {
    role.map(str::trim)
        .filter(|role| !role.is_empty())
        .map(str::to_owned)
}

fn mint_roster_id(name: &str, roster: &[Value]) -> String {
    let mut slug = String::new();
    let mut pending_dash = false;
    for character in name.trim().chars().flat_map(char::to_lowercase) {
        if character.is_ascii_alphanumeric() {
            if pending_dash && !slug.is_empty() {
                slug.push('-');
            }
            slug.push(character);
            pending_dash = false;
        } else if character == '\'' {
            // Match ParticipantId.Mint: apostrophes inside names are elided.
        } else if !slug.is_empty() {
            pending_dash = true;
        }
    }
    if slug.is_empty() {
        slug.push_str("person");
    }
    let base = format!("p-{slug}");
    let exists = |id: &str| {
        id == "p-self"
            || roster
                .iter()
                .any(|member| member["id"].as_str() == Some(id))
    };
    if !exists(&base) {
        return base;
    }
    (2u32..)
        .map(|index| format!("{base}-{index}"))
        .find(|candidate| !exists(candidate))
        .unwrap_or_else(|| format!("{base}-overflow"))
}

fn persist_matter_section(path: &Path, previous: &[u8], mut value: Value) -> io::Result<Matter> {
    value["schemaVersion"] = json!(CURRENT_SCHEMA);
    let updated = serde_json::from_value(value.clone()).map_err(io::Error::other)?;
    let staged = stage_json(path, &value)?;
    if fs::read(path)? != previous {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Matter changed while saving.",
        ));
    }
    staged.persist(path).map_err(|error| error.error)?;
    Ok(updated)
}

/// Toggle archive state using fresh metadata, preserving unrelated Matter fields.
pub fn set_archived(root: &Path, id: &str, archived: bool) -> io::Result<Matter> {
    if !portable_id(id) {
        return Err(invalid("Invalid matter ID."));
    }
    let matters_dir = root.join("matters");
    let _guard = lock_session(&matters_dir)?;
    let path = matter_path(&matters_dir, id);
    let previous = fs::read(&path)?;
    let mut value: Value = serde_json::from_slice(&previous).map_err(io::Error::other)?;
    check_schema(schema_version(&value), "matter.json")?;
    let matter: Matter = serde_json::from_value(value.clone()).map_err(io::Error::other)?;
    if matter.id != id {
        return Err(invalid("Matter document ID does not match its folder."));
    }
    if matter.archived == archived {
        return Ok(matter);
    }
    value["schemaVersion"] = json!(CURRENT_SCHEMA);
    value["archived"] = json!(archived);
    let staged = stage_json(&path, &value)?;
    let mut index = read_index(&matters_dir)?;
    index["schemaVersion"] = json!(CURRENT_SCHEMA);
    let entries = index["matters"]
        .as_array_mut()
        .ok_or_else(|| invalid("Invalid matters index"))?;
    let entry = entries
        .iter_mut()
        .find(|entry| entry["id"] == id)
        .ok_or_else(|| invalid("Matter is missing from the index."))?;
    entry["archived"] = json!(archived);
    if fs::read(&path)? != previous {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Matter changed while saving.",
        ));
    }
    staged.persist(&path).map_err(|error| error.error)?;
    write_index(&matters_dir, &index)?;
    serde_json::from_value(value).map_err(io::Error::other)
}

/// Link or unlink a completed local session and keep the Matter's index count current.
/// A warning is returned after a committed metadata edit if a seal or index needs repair.
pub fn set_session_membership(
    root: &Path,
    session: &Path,
    matter_id: &str,
    linked: bool,
) -> io::Result<Option<String>> {
    if !portable_id(matter_id) {
        return Err(invalid("Matter could not be found."));
    }
    let root = root.canonicalize()?;
    let sessions_root = root
        .join("sessions")
        .canonicalize()
        .map_err(|_| invalid("This library has no completed session folder."))?;
    let session = session.canonicalize()?;
    if session.parent() != Some(sessions_root.as_path()) {
        return Err(invalid("Choose a completed session inside this library."));
    }
    let _matter_guard = lock_session(&root.join("matters"))?;
    if open(&root, matter_id)?.is_none() {
        return Err(invalid("Matter could not be found."));
    }
    let _session_guard = lock_session(&session)?;
    let notebook = Notebook::open(&session)?;
    let path = session.join("meta.json");
    let previous = read_if_present(&path)?;
    let mut metadata: Value = match &previous {
        Some(bytes) => serde_json::from_slice(bytes).map_err(io::Error::other)?,
        None => json!({}),
    };
    check_schema(schema_version(&metadata), "meta.json")?;
    if metadata["matterIds"].is_null() {
        metadata["matterIds"] = json!([]);
    }
    let ids = metadata
        .get_mut("matterIds")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid("Invalid session Matter list."))?;
    let present = ids.iter().any(|id| id.as_str() == Some(matter_id));
    if present == linked {
        return Ok(refresh_matter_count(&root, matter_id)
            .err()
            .map(|error| format!("The Matter session count needs repair. {error}")));
    }
    if linked {
        ids.push(json!(matter_id));
    } else {
        ids.retain(|id| id.as_str() != Some(matter_id));
    }
    metadata["schemaVersion"] = json!(2);
    let staged = stage_json(&path, &metadata)?;
    if read_if_present(&path)? != previous {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Session metadata changed while saving.",
        ));
    }
    staged.persist(&path).map_err(|error| error.error)?;
    let mut warnings = Vec::new();
    if let Err(error) = refresh_seals(
        &session,
        &notebook.versions,
        Path::new("meta.json"),
        previous.as_deref(),
    ) {
        warnings.push(format!(
            "Could not refresh the session integrity seal. {error}"
        ));
    }
    if let Err(error) = refresh_matter_count(&root, matter_id) {
        warnings.push(format!("The Matter session count needs repair. {error}"));
    }
    Ok((!warnings.is_empty()).then(|| warnings.join(" ")))
}

/// Move an unused collection to the platform's Trash and publish the new index.
/// Sessions, including ones pending recovery with saved metadata, are only read.
pub fn trash_unassigned(
    root: &Path,
    matter_id: &str,
    move_to_trash: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<Option<String>> {
    if !portable_id(matter_id) {
        return Err(invalid("Invalid Matter ID."));
    }
    let root = root.canonicalize()?;
    let folder = crate::trash::owned_directory(&root, &root.join("matters"))?;
    let _guard = lock_session(&folder)?;
    let matter_folder = crate::trash::owned_directory(&folder, &folder.join(matter_id))?;
    if open(&root, matter_id)?.is_none() {
        return Err(invalid("This collection is missing."));
    }
    for location in ["sessions", "recording-staging"] {
        let directory = root.join(location);
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        crate::trash::owned_directory(&root, &directory)?;
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() || entry.file_name().to_string_lossy().starts_with('.')
            {
                continue;
            }
            let meta: Value = read_optional(&entry.path().join("meta.json"))?;
            if meta["matterIds"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(matter_id)))
            {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Recordings still use this collection. Archive it or remove its links before moving it to Trash.",
                ));
            }
        }
    }
    let mut index = read_index(&folder)?;
    let entries = index["matters"]
        .as_array_mut()
        .ok_or_else(|| invalid("Invalid matters index."))?;
    entries.retain(|entry| entry["id"] != matter_id);
    let staged = stage_json(&folder.join("matters.json"), &index)?;
    move_to_trash(&matter_folder)?;
    let warning = staged
        .persist(folder.join("matters.json"))
        .err()
        .map(|error| error.error.to_string());
    Ok(warning)
}

fn validate_details(details: &MatterDetails) -> io::Result<()> {
    let name = details.name.trim();
    if name.is_empty() || name.chars().count() > 200 || name.chars().any(char::is_control) {
        return Err(invalid(
            "Matter name must contain 1 to 200 printable characters.",
        ));
    }
    if details
        .reference
        .as_deref()
        .is_some_and(|value| value.chars().count() > 10_000 || value.chars().any(char::is_control))
    {
        return Err(invalid(
            "Matter reference is too long or contains control characters.",
        ));
    }
    if details.description.as_deref().is_some_and(|value| {
        value.chars().count() > 10_000
            || value
                .chars()
                .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    }) {
        return Err(invalid(
            "Matter description is too long or contains invalid control characters.",
        ));
    }
    Ok(())
}

fn matter_path(matters_dir: &Path, id: &str) -> PathBuf {
    matters_dir.join(id).join("matter.json")
}

fn next_id(matters_dir: &Path, index: &Value) -> io::Result<String> {
    let date = OffsetDateTime::now_utc().date();
    let prefix = format!(
        "M-{:04}{:02}{:02}-",
        date.year(),
        u8::from(date.month()),
        date.day()
    );
    let entries = index["matters"]
        .as_array()
        .ok_or_else(|| invalid("Invalid matters index"))?;
    let mut max = 0u32;
    for entry in entries {
        if let Some(number) = entry["id"].as_str().and_then(|id| id.strip_prefix(&prefix))
            && let Ok(number) = number.parse::<u32>()
        {
            max = max.max(number);
        }
    }
    let mut number = max.saturating_add(1);
    loop {
        let candidate = format!("{prefix}{number:03}");
        let indexed = entries.iter().any(|entry| entry["id"] == candidate);
        if !indexed && !matters_dir.join(&candidate).exists() {
            return Ok(candidate);
        }
        number = number
            .checked_add(1)
            .ok_or_else(|| invalid("No Matter IDs are available for today."))?;
    }
}

fn read_index(matters_dir: &Path) -> io::Result<Value> {
    let path = matters_dir.join("matters.json");
    let mut index = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            json!({"schemaVersion":CURRENT_SCHEMA,"matters":[]})
        }
        Err(error) => return Err(error),
    };
    check_schema(schema_version(&index), "matters.json")?;
    if index["matters"].is_null() {
        index["matters"] = json!([]);
    }
    if !index["matters"].is_array() {
        return Err(invalid("Invalid matters index."));
    }
    Ok(index)
}

fn write_index(matters_dir: &Path, index: &Value) -> io::Result<()> {
    let path = matters_dir.join("matters.json");
    stage_json(&path, index)?
        .persist(path)
        .map_err(|error| error.error)?;
    Ok(())
}

/// Refresh the index after a completed recording publishes its collection links.
pub fn refresh_session_counts(root: &Path, matter_ids: &[String]) -> io::Result<()> {
    if matter_ids.is_empty() {
        return Ok(());
    }
    let _guard = lock_session(&root.join("matters"))?;
    for matter_id in matter_ids {
        refresh_matter_count(root, matter_id)?;
    }
    Ok(())
}

fn refresh_matter_count(root: &Path, matter_id: &str) -> io::Result<()> {
    let matters_dir = root.join("matters");
    let mut count = 0u32;
    for listing in Notebook::discover(root)? {
        if listing.matter_ids.iter().any(|id| id == matter_id) {
            count = count.saturating_add(1);
        }
    }
    let mut index = read_index(&matters_dir)?;
    let entries = index["matters"]
        .as_array_mut()
        .ok_or_else(|| invalid("Invalid matters index."))?;
    let entry = entries
        .iter_mut()
        .find(|entry| entry["id"] == matter_id)
        .ok_or_else(|| invalid("Matter is missing from the index."))?;
    if entry["sessionCount"] == count {
        return Ok(());
    }
    entry["sessionCount"] = json!(count);
    index["schemaVersion"] = json!(CURRENT_SCHEMA);
    write_index(&matters_dir, &index)
}

fn read_optional<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> io::Result<T> {
    match std::fs::File::open(path) {
        Ok(file) => serde_json::from_reader(file)
            .map_err(|error| invalid(&format!("{}: {error}", path.display()))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error),
    }
}

fn check_schema(version: u32, kind: &str) -> io::Result<()> {
    if version > CURRENT_SCHEMA {
        Err(invalid(&format!(
            "{kind} uses newer schema version {version}; this app supports up to {CURRENT_SCHEMA}."
        )))
    } else {
        Ok(())
    }
}

fn schema_version(value: &Value) -> u32 {
    value["schemaVersion"]
        .as_u64()
        .and_then(|version| u32::try_from(version).ok())
        .unwrap_or_else(|| {
            if value.get("schemaVersion").is_none() {
                1
            } else {
                u32::MAX
            }
        })
}

fn portable_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_trash_preserves_links_for_completed_and_pending_recordings() {
        let root = tempfile::tempdir().unwrap();
        let collection = create(
            root.path(),
            &MatterDetails {
                name: "Project A".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let path = root.path().join("recording-staging/active");
        fs::create_dir_all(&path).unwrap();
        fs::write(
            path.join("meta.json"),
            serde_json::to_vec(&json!({"matterIds":[collection.id]})).unwrap(),
        )
        .unwrap();
        let mover = |_: &Path| panic!("the collection is still in use");
        assert_eq!(
            trash_unassigned(root.path(), &collection.id, mover)
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        fs::write(path.join("meta.json"), br#"{"matterIds":[]}"#).unwrap();
        let trash = root.path().join("mock-trash");
        assert!(
            trash_unassigned(root.path(), &collection.id, |path| fs::rename(path, &trash))
                .unwrap()
                .is_none()
        );
        assert!(trash.join("matter.json").is_file());
        assert!(
            root.path()
                .join("recording-staging/active/meta.json")
                .is_file()
        );
        assert!(list(root.path()).unwrap().matters.is_empty());
    }

    fn session(root: &Path) -> PathBuf {
        let path = root.join("sessions").join("call-1");
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("session.json"), r#"{"schemaVersion":4,"id":"call-1","endedAtUtc":"2026-12-01T10:00:00Z","activeVersion":"v1","versions":[]}"#).unwrap();
        fs::write(
            path.join("meta.json"),
            r#"{"schemaVersion":1,"title":"Client call","external":{"keep":true}}"#,
        )
        .unwrap();
        fs::write(
            path.join("transcript.jsonl"),
            r#"{"seq":1,"source":"Local","startMs":1000,"text":"Budget approved."}"#,
        )
        .unwrap();
        path
    }

    #[test]
    fn create_and_update_keep_dotnet_ids_and_existing_matter_data() {
        let root = tempfile::tempdir().unwrap();
        let details = MatterDetails {
            name: "Project North".into(),
            reference: Some("PN-12".into()),
            description: Some("Planning".into()),
        };
        let created = create(root.path(), &details).unwrap();
        assert!(created.id.starts_with("M-"));
        assert_eq!(list(root.path()).unwrap().matters[0].session_count, 0);

        let path = matter_path(&root.path().join("matters"), &created.id);
        let mut raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        raw["customField"] = json!({"preserved": true});
        raw["roster"] =
            json!([{"id":"member-1","name":"Alex","role":"Counsel","personId":"person-7"}]);
        raw["vocabulary"] = json!({"terms":["Northstar"],"corrections":{"Nothstar":"Northstar"},"preferredTerms":["Northstar"]});
        fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();

        let loaded = open(root.path(), &created.id).unwrap().unwrap();
        let updated = update_details(
            root.path(),
            &loaded,
            &MatterDetails {
                name: "Project North expansion".into(),
                reference: details.reference.clone(),
                description: Some("Updated planning".into()),
            },
        )
        .unwrap();
        assert_eq!(updated.roster[0].person_id.as_deref(), Some("person-7"));
        assert_eq!(updated.vocabulary.terms, ["Northstar"]);
        let raw: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(raw["customField"]["preserved"], true);
        assert_eq!(raw["vocabulary"]["corrections"]["Nothstar"], "Northstar");
        assert_eq!(
            list(root.path()).unwrap().matters[0].name,
            "Project North expansion"
        );
    }

    #[test]
    fn matter_detail_edit_rejects_stale_values_and_archive_uses_fresh_data() {
        let root = tempfile::tempdir().unwrap();
        let created = create(
            root.path(),
            &MatterDetails {
                name: "Case A".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let stale = created.clone();
        let path = matter_path(&root.path().join("matters"), &created.id);
        let mut raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        raw["name"] = json!("Concurrent rename");
        fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
        let error = update_details(
            root.path(),
            &stale,
            &MatterDetails {
                name: "Stale overwrite".into(),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        let archived = set_archived(root.path(), &created.id, true).unwrap();
        assert_eq!(archived.name, "Concurrent rename");
        assert!(archived.archived);
        assert!(list(root.path()).unwrap().matters[0].archived);
    }

    #[test]
    fn roster_updates_preserve_ids_linked_people_unknown_fields_and_concurrent_details() {
        let root = tempfile::tempdir().unwrap();
        let created = create(
            root.path(),
            &MatterDetails {
                name: "Case roster".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let path = matter_path(&root.path().join("matters"), &created.id);
        let mut raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        raw["custom"] = json!({"preserve": true});
        raw["roster"] = json!([{
            "id":"p-alex",
            "name":"Alex",
            "role":"Counsel",
            "personId":"person-7",
            "futureMember":{"keep":true}
        }]);
        fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
        let expected = open(root.path(), &created.id).unwrap().unwrap();

        let edited = update_roster_member(
            root.path(),
            &expected,
            RosterChange::Edit {
                id: "p-alex",
                name: "Alex Smith",
                role: Some("Lead counsel"),
            },
        )
        .unwrap();
        assert_eq!(edited.roster[0].id, "p-alex");
        assert_eq!(edited.roster[0].person_id.as_deref(), Some("person-7"));
        let raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["custom"]["preserve"], true);
        assert_eq!(raw["roster"][0]["futureMember"]["keep"], true);
        assert_eq!(raw["roster"][0]["personId"], "person-7");

        let added = update_roster_member(
            root.path(),
            &edited,
            RosterChange::Add {
                name: "Alex",
                role: None,
            },
        )
        .unwrap();
        assert_eq!(added.roster[1].id, "p-alex-2");
        assert_eq!(added.roster[1].role, None);
        let stale =
            update_roster_member(root.path(), &edited, RosterChange::Remove { id: "p-alex" })
                .unwrap_err();
        assert_eq!(stale.kind(), io::ErrorKind::WouldBlock);

        let removed =
            update_roster_member(root.path(), &added, RosterChange::Remove { id: "p-alex" })
                .unwrap();
        assert_eq!(removed.roster.len(), 1);
        let raw: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(raw["roster"][0]["id"], "p-alex-2");
        assert_eq!(raw["custom"]["preserve"], true);
    }

    #[test]
    fn vocabulary_update_replaces_only_requested_lists_and_rejects_stale_vocabulary() {
        let root = tempfile::tempdir().unwrap();
        let created = create(
            root.path(),
            &MatterDetails {
                name: "Case vocabulary".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let path = matter_path(&root.path().join("matters"), &created.id);
        let mut raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        raw["custom"] = json!("preserve");
        raw["vocabulary"]["future"] = json!({"keep":true});
        fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
        let expected = open(root.path(), &created.id).unwrap().unwrap();

        // An unrelated Matter edit made while the editor was open is preserved.
        raw["external"] = json!({"concurrent":true});
        fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
        let replacement = MatterVocabulary {
            terms: vec!["Northstar".into()],
            preferred_terms: vec!["Northstar".into()],
            corrections: [("Nothstar".into(), "Northstar".into())]
                .into_iter()
                .collect(),
        };
        let updated = update_vocabulary(root.path(), &expected, &replacement).unwrap();
        assert_eq!(updated.vocabulary.terms, ["Northstar"]);
        let raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["vocabulary"]["future"]["keep"], true);
        assert_eq!(raw["vocabulary"]["corrections"]["Nothstar"], "Northstar");
        assert_eq!(raw["external"]["concurrent"], true);
        assert_eq!(raw["custom"], "preserve");

        let stale =
            update_vocabulary(root.path(), &expected, &MatterVocabulary::default()).unwrap_err();
        assert_eq!(stale.kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn initial_vocabulary_prompt_matches_dotnet_precedence_dedupe_and_token_budget() {
        let global = MatterVocabulary {
            preferred_terms: vec!["Shared".into(), "Global preferred".into()],
            terms: vec!["Global term".into(), "Matter preferred".into()],
            ..Default::default()
        };
        let matter = Matter {
            id: "M1".into(),
            vocabulary: MatterVocabulary {
                preferred_terms: vec!["Matter preferred".into(), "Shared".into()],
                terms: vec!["Collection term".into(), "global TERM".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            build_initial_prompt(Some(&global), &[matter]),
            "Matter preferred, Shared, Global preferred, Global term, Collection term"
        );

        let oversized = MatterVocabulary {
            terms: vec!["x".repeat(900), "valid".into()],
            ..Default::default()
        };
        assert_eq!(build_initial_prompt(Some(&oversized), &[]), "valid");
        assert_eq!(build_initial_prompt(None, &[]), "");
    }

    #[test]
    fn membership_updates_meta_seal_and_index_count_without_touching_transcript() {
        let root = tempfile::tempdir().unwrap();
        let session = session(root.path());
        let transcript = fs::read(session.join("transcript.jsonl")).unwrap();
        let matter = create(
            root.path(),
            &MatterDetails {
                name: "Case B".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            set_session_membership(root.path(), &session, &matter.id, true)
                .unwrap()
                .is_none()
        );
        let metadata: Value =
            serde_json::from_slice(&fs::read(session.join("meta.json")).unwrap()).unwrap();
        assert_eq!(metadata["matterIds"][0], matter.id);
        assert_eq!(metadata["external"]["keep"], true);
        assert_eq!(list(root.path()).unwrap().matters[0].session_count, 1);
        assert!(
            set_session_membership(root.path(), &session, &matter.id, true)
                .unwrap()
                .is_none()
        );
        assert!(
            set_session_membership(root.path(), &session, &matter.id, false)
                .unwrap()
                .is_none()
        );
        assert_eq!(list(root.path()).unwrap().matters[0].session_count, 0);
        assert_eq!(
            fs::read(session.join("transcript.jsonl")).unwrap(),
            transcript
        );
    }

    #[test]
    fn membership_can_create_legacy_metadata_and_repair_a_stale_count_on_retry() {
        let root = tempfile::tempdir().unwrap();
        let session = session(root.path());
        fs::remove_file(session.join("meta.json")).unwrap();
        let matter = create(
            root.path(),
            &MatterDetails {
                name: "Legacy meeting".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            set_session_membership(root.path(), &session, &matter.id, true)
                .unwrap()
                .is_none()
        );
        let metadata: Value =
            serde_json::from_slice(&fs::read(session.join("meta.json")).unwrap()).unwrap();
        assert_eq!(metadata["matterIds"], json!([matter.id]));

        let matters = root.path().join("matters");
        let mut index = read_index(&matters).unwrap();
        index["matters"][0]["sessionCount"] = json!(0);
        write_index(&matters, &index).unwrap();
        assert!(
            set_session_membership(root.path(), &session, &matter.id, true)
                .unwrap()
                .is_none()
        );
        assert_eq!(list(root.path()).unwrap().matters[0].session_count, 1);
    }

    #[test]
    fn membership_rejects_sessions_outside_the_library() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let session = session(other.path());
        let matter = create(
            root.path(),
            &MatterDetails {
                name: "Case C".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let error = set_session_membership(root.path(), &session, &matter.id, true).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
