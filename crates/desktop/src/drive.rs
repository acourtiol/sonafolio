use crate::{Reader, appearance::language, button};
use gpui::{Context, Div, div, prelude::*};
use sha2::{Digest, Sha256};
use sonafolio_google::{DriveDocument, Error, GoogleClient, Scope};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub(super) type Links = BTreeMap<String, Vec<DriveDocument>>;
#[derive(Default)]
pub(super) struct Drive {
    pub links: Links,
    active: Option<Arc<AtomicBool>>,
}
impl Drop for Drive {
    fn drop(&mut self) {
        if let Some(flag) = &self.active {
            flag.store(true, Ordering::Release)
        }
    }
}
pub(super) fn key(root: &Path, kind: &str, id: &str) -> String {
    let mut sha = Sha256::new();
    sha.update(root.as_os_str().as_encoded_bytes());
    sha.update([0]);
    sha.update(kind);
    sha.update([0]);
    sha.update(id);
    hex::encode(sha.finalize())
}
enum Action {
    Attach(String, Option<String>),
    Export(String, String),
}
enum Done {
    Linked(String, DriveDocument),
    Created(String),
}
fn perform(action: Action, cancel: &AtomicBool) -> Result<Done, Error> {
    let client = GoogleClient::from_build_env()?;
    let pending = client.begin_authorization(Scope::Documents, Duration::from_secs(180))?;
    open::that_detached(pending.authorization_url()).map_err(|_| Error::Io)?;
    let tokens = pending.wait(cancel)?;
    if cancel.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    match action {
        Action::Export(title, text) => client
            .create_document(&tokens, &title, &text)
            .map(Done::Created),
        Action::Attach(key, id) => {
            let id = match id {
                Some(id) => id,
                None => {
                    let picker = client.picker(&tokens)?;
                    open::that_detached(&picker.url).map_err(|_| Error::Io)?;
                    picker.wait(cancel)?
                }
            };
            client
                .read_document(&tokens, &id)
                .map(|d| Done::Linked(key, d))
        }
    }
}

impl Reader {
    fn run_document_action(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.drive.active.is_some() {
            return;
        }
        let flag = Arc::new(AtomicBool::new(false));
        self.drive.active = Some(flag.clone());
        self.status = language(cx)
            .text("finish-signing-in-in-your-browser")
            .into();
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let cancel = flag.clone();
            let result = cx
                .background_spawn(async move { perform(action, &cancel) })
                .await;
            _ = reader.update(cx, |r, c| {
                if !r
                    .drive
                    .active
                    .as_ref()
                    .is_some_and(|job| Arc::ptr_eq(&flag, job))
                {
                    return;
                }
                r.drive.active = None;
                r.status.clear();
                match result {
                    Ok(Done::Created(url)) => c.open_url(&url),
                    Ok(Done::Linked(key, doc)) => {
                        let docs = r.drive.links.entry(key).or_default();
                        docs.retain(|d| d.id != doc.id);
                        docs.push(doc);
                        r.save_preferences();
                    }
                    Err(Error::Cancelled) => {}
                    Err(e) => r.status = e.to_string(),
                }
                c.notify();
            });
        })
        .detach();
    }

    pub(super) fn create_doc(&mut self, title: String, text: String, cx: &mut Context<Self>) {
        self.run_document_action(Action::Export(title, text), cx)
    }
}

impl Drive {
    pub fn from_links(links: Links) -> Self {
        Self {
            links,
            active: None,
        }
    }
    pub fn panel(
        &self,
        key: String,
        summary: bool,
        can_add: bool,
        cx: &mut Context<Reader>,
    ) -> Div {
        let l = language(cx);
        let mut panel = div().flex().flex_col().gap_1();
        let docs = self.links.get(&key).map(Vec::as_slice).unwrap_or_default();
        for (i, d) in docs.iter().enumerate() {
            let Some(url) = d.url() else { continue };
            let mut row = crate::controls::action_row();
            let link = format!("{} · {url}", d.name);
            row = row.child(button(
                ("drive-open", i),
                l.text("drive-open").into(),
                move |_, c| c.open_url(&url),
                cx,
            ));
            if can_add {
                row = row.child(button(
                    ("drive-link", i),
                    l.text("drive-add-link").into(),
                    move |r, c| r.append_reference(&link, c),
                    cx,
                ));
            }
            let target = key.clone();
            let id = d.id.clone();
            if self.active.is_none() {
                row = row.child(button(
                    ("drive-read", i),
                    l.text("drive-refresh").into(),
                    move |r, c| {
                        r.run_document_action(Action::Attach(target.clone(), Some(id.clone())), c)
                    },
                    cx,
                ));
                let target = key.clone();
                let id = d.id.clone();
                row = row.child(button(
                    ("drive-unlink", i),
                    l.text("drive-remove").into(),
                    move |r, c| {
                        if let Some(files) = r.drive.links.get_mut(&target) {
                            files.retain(|f| f.id != id);
                            if files.is_empty() {
                                r.drive.links.remove(&target);
                            }
                            r.save_preferences();
                            c.notify()
                        }
                    },
                    cx,
                ));
            }
            panel = panel
                .child(div().text_sm().child(d.name.clone()))
                .child(row);
            if d.text.is_empty() {
                panel = panel.child(div().text_sm().child(l.text("drive-link-only")))
            } else if summary {
                let excerpt = d.text.chars().take(360).collect::<String>();
                panel = panel.child(div().text_sm().child(excerpt.clone()));
                let citation = format!("{} · {}\n{excerpt}", d.name, d.url().unwrap_or_default());
                let reference = citation.clone();
                panel = panel.child(button(
                    ("drive-reference", i),
                    l.text("summary-context").into(),
                    move |r, c| r.run_summary(false, Some(reference.clone()), c),
                    cx,
                ));
                if can_add {
                    panel = panel.child(button(
                        ("drive-excerpt", i),
                        l.text("drive-add-excerpt").into(),
                        move |r, c| r.append_reference(&citation, c),
                        cx,
                    ));
                }
            }
        }
        if self.active.is_some() {
            panel = panel.child(button(
                "cancel-drive",
                l.text("drive-cancel").into(),
                |r, c| {
                    if let Some(flag) = r.drive.active.take() {
                        flag.store(true, Ordering::Release)
                    }
                    r.status.clear();
                    c.notify()
                },
                cx,
            ));
        } else if docs.len() < 3 {
            let target = key.clone();
            let mut row = crate::controls::action_row().child(button(
                "paste-drive",
                l.text("drive-paste").into(),
                move |r, c| {
                    if let Some(doc) = c
                        .read_from_clipboard()
                        .and_then(|i| i.text())
                        .and_then(|t| DriveDocument::from_link(&t))
                    {
                        let files = r.drive.links.entry(target.clone()).or_default();
                        if !files.iter().any(|d| d.id == doc.id) {
                            files.push(doc);
                            r.save_preferences();
                        }
                    } else {
                        r.status = language(c).text("drive-invalid").into()
                    }
                    c.notify()
                },
                cx,
            ));
            if GoogleClient::picker_available() {
                row = row.child(button(
                    "attach-drive",
                    l.text("drive-attach").into(),
                    move |r, c| r.run_document_action(Action::Attach(key.clone(), None), c),
                    cx,
                ));
            }
            panel = panel.child(row);
        }
        panel
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn meeting_links_preserve_identity_but_forget_text_after_restart() {
        let event = key(Path::new("one"), "event", "id");
        assert_ne!(event, key(Path::new("two"), "event", "id"));
        assert_ne!(event, key(Path::new("one"), "session", "id"));
        let doc = DriveDocument {
            id: "deck".into(),
            name: "Sales".into(),
            text: "sensitive".into(),
        };
        let prefs = crate::preferences::Preferences {
            drive_links: Links::from([(event.clone(), vec![doc])]),
            ..Default::default()
        };
        let saved = serde_json::to_string(&prefs).unwrap();
        assert!(!saved.contains("sensitive"));
        let loaded: crate::preferences::Preferences = serde_json::from_str(&saved).unwrap();
        let file = &loaded.drive_links[&event][0];
        assert_eq!(file.id, "deck");
        assert!(file.text.is_empty());
    }
}
