use super::{LibraryTools, Reader, button, language, preferences_dir};
use gpui::{Context, div, prelude::*};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const MAX_SAVED_SEARCHES: usize = 20;
const MAX_QUERY_BYTES: usize = 2_000;
const MAX_STORE_BYTES: u64 = 128 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct SavedSearch {
    pub(super) text: String,
    pub(super) collection: Option<String>,
    pub(super) app: Option<String>,
    pub(super) from: String,
    pub(super) through: String,
}

fn path(root: &Path) -> io::Result<PathBuf> {
    let root = root.canonicalize()?;
    let key = hex::encode(Sha256::digest(root.as_os_str().as_encoded_bytes()));
    let directory = preferences_dir()?;
    Ok(directory.join(format!("saved-searches-{key}.json")))
}

pub(super) fn load(root: &Path) -> io::Result<Vec<SavedSearch>> {
    load_file(&path(root)?)
}

fn load_file(path: &Path) -> io::Result<Vec<SavedSearch>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut buffer = Vec::new();
    file.take(MAX_STORE_BYTES + 1).read_to_end(&mut buffer)?;
    if buffer.len() as u64 > MAX_STORE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The saved searches file is too large.",
        ));
    }
    let mut entries: Vec<SavedSearch> = serde_json::from_slice(&buffer)?;
    entries.truncate(MAX_SAVED_SEARCHES);
    Ok(entries)
}

fn revise(root: &Path, search: SavedSearch, save: bool) -> io::Result<Vec<SavedSearch>> {
    revise_file(&path(root)?, search, save)
}

fn revise_file(path: &Path, search: SavedSearch, save: bool) -> io::Result<Vec<SavedSearch>> {
    let directory = path.parent().expect("settings path has a parent");
    fs::create_dir_all(directory)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut entries = load_file(path)?;
    entries.retain(|entry| entry != &search);
    if save {
        entries.insert(0, search);
        entries.truncate(MAX_SAVED_SEARCHES);
    }
    let mut temp = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(temp.as_file_mut(), &entries)?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(entries)
}

impl Reader {
    pub(super) fn render_saved_searches(
        &self,
        tool: &super::SearchTool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let mut section = div().flex().flex_wrap().gap_2().items_center();
        let text = tool.query.read(cx).value().trim();
        if !text.is_empty() && text.len() <= MAX_QUERY_BYTES {
            let search = tool.filters.snapshot(text.to_owned(), cx);
            if !tool.saved.contains(&search) {
                section = section.child(button(
                    "save-library-search",
                    locale.text("save-current-search").into(),
                    move |r, cx| r.revise_saved_search(search.clone(), true, cx),
                    cx,
                ));
            }
        }
        if !tool.saved.is_empty() {
            section = section.child(
                button(
                    "toggle-saved-searches",
                    locale.text("saved-searches").into(),
                    |r, cx| {
                        if let Some(LibraryTools::Search(tool)) = &mut r.tools {
                            tool.saved_open = !tool.saved_open;
                            cx.notify();
                        }
                    },
                    cx,
                )
                .aria_expanded(tool.saved_open),
            );
        }
        if !tool.saved_open {
            return section;
        }
        for (index, search) in tool.saved.iter().enumerate() {
            let search = search.clone();
            let remove = search.clone();
            let label: String = search.text.chars().take(80).collect();
            section = section.child(
                div()
                    .flex()
                    .gap_1()
                    .items_center()
                    .child(button(
                        ("run-saved-search", index),
                        label.clone(),
                        move |r, cx| {
                            if let Some(LibraryTools::Search(tool)) = &mut r.tools {
                                if tool.loading {
                                    return;
                                }
                                tool.query
                                    .update(cx, |input, cx| input.set_value(&search.text, cx));
                                tool.filters.restore(&search, cx);
                            }
                            r.run_local_search(cx);
                        },
                        cx,
                    ))
                    .child(
                        button(
                            ("remove-saved-search", index),
                            locale.text("remove-saved-search").into(),
                            move |r, cx| r.revise_saved_search(remove.clone(), false, cx),
                            cx,
                        )
                        .aria_label(locale.message("remove-named-search", &[("name", label)])),
                    ),
            );
        }
        section
    }

    fn revise_saved_search(&mut self, search: SavedSearch, save: bool, cx: &mut Context<Self>) {
        let Some(LibraryTools::Search(tool)) = &mut self.tools else {
            return;
        };
        if save && let Err(message) = tool.filters.query(search.text.clone(), cx) {
            tool.message = message;
            cx.notify();
            return;
        }
        match revise(&tool.root, search, save) {
            Ok(saved) => tool.saved = saved,
            Err(error) => {
                tool.message = language(cx).message(
                    "could-not-update-saved-searches",
                    &[("error", error.to_string())],
                )
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updating_saved_searches_preserves_exact_filters() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("saved-searches.json");
        let entry = SavedSearch {
            text: "prototype".into(),
            collection: Some("review".into()),
            app: Some("Teams".into()),
            from: "2026-12-01".into(),
            through: "2026-12-05".into(),
        };
        revise_file(&file, entry.clone(), true).unwrap();
        revise_file(&file, entry.clone(), true).unwrap();
        assert_eq!(load_file(&file).unwrap(), std::slice::from_ref(&entry));
        revise_file(&file, entry, false).unwrap();
        assert!(load_file(&file).unwrap().is_empty());
    }
}
