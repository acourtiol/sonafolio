use super::{Reader, Scope, access::access, language};
use crate::{button, library_tools::LibraryTools, workspace};
use gpui::{Context, div, prelude::*};
use localscribe_google::DriveBackup;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Seek, Write},
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};

fn digest(file: &mut File, cancel: &AtomicBool) -> io::Result<String> {
    file.rewind()?;
    let mut sha = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(io::Error::other("Drive operation cancelled."));
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        sha.update(&buf[..n]);
    }
    file.rewind()?;
    Ok(hex::encode(sha.finalize()))
}

enum DriveAction {
    List,
    Upload(PathBuf, String),
    Restore(DriveBackup, PathBuf),
}

impl Reader {
    pub(super) fn open_drive_backups(&mut self, cx: &mut Context<Self>) {
        if self.settings_open {
            self.close_settings(cx);
        }
        self.agenda.upload = None;
        self.tools = Some(LibraryTools::Drive);
        if self.agenda.cache.drive.is_some() {
            self.refresh_drive(cx);
        }
        cx.notify();
    }

    pub(crate) fn drive_export(&mut self, cx: &mut Context<Self>) {
        let Some((path, title)) = self
            .local_path
            .clone()
            .zip(self.notebook.as_ref().map(|b| b.title.clone()))
        else {
            self.status = language(cx)
                .pick(
                    "Open a local meeting to back it up.",
                    "Ouvrez une réunion locale à sauvegarder.",
                )
                .into();
            cx.notify();
            return;
        };
        self.export_dialog = None;
        self.open_drive_backups(cx);
        self.agenda.upload = Some((path, title));
        cx.notify();
    }

    pub(super) fn refresh_drive(&mut self, cx: &mut Context<Self>) {
        self.run_drive(DriveAction::List, cx);
    }

    fn run_drive(&mut self, action: DriveAction, cx: &mut Context<Self>) {
        let Some(grant) = self.agenda.cache.drive else {
            return;
        };
        let Ok(path) = self.agenda.path() else {
            return;
        };
        let l = language(cx);
        let label = match &action {
            DriveAction::List => l.pick("Reading backups…", "Lecture des sauvegardes…"),
            DriveAction::Upload(..) => {
                l.pick("Backing up this notebook…", "Sauvegarde de ce carnet…")
            }
            DriveAction::Restore(..) => l.pick(
                "Restoring a new local copy…",
                "Restauration d’une nouvelle copie locale…",
            ),
        };
        let Some(flag) = self.agenda.begin(Scope::Drive, label) else {
            return;
        };
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let cancel = flag.clone();
            let result = cx
                .background_spawn(async move {
                    let (client, token) = access(&path, Scope::Drive, grant, &cancel)?;
                    let token = &token.access_token;
                    let fail = io::Error::other;
                    let message = match action {
                        DriveAction::Upload(source, title) => {
                            let dir = tempfile::tempdir()?;
                            let archive = dir.path().join("notebook.zip");
                            localscribe_notebook::backup::export_backup(&source, &archive)?;
                            let mut file = File::open(archive)?;
                            let size = file.metadata()?.len();
                            let id = digest(&mut file, &cancel)?;
                            let name = format!(
                                "{}.sonafolio.zip",
                                title
                                    .chars()
                                    .filter(|c| !c.is_control())
                                    .take(120)
                                    .collect::<String>()
                            );
                            client
                                .upload_drive_backup(token, &id, &name, &mut file, size, &cancel)
                                .map_err(fail)?;
                            l.pick(
                                "Notebook backed up to Google Drive.",
                                "Carnet sauvegardé sur Google Drive.",
                            )
                            .to_owned()
                        }
                        DriveAction::Restore(backup, root) => {
                            let mut file = tempfile::NamedTempFile::new()?;
                            let n = client
                                .download_drive_backup(
                                    token,
                                    &backup.id,
                                    file.as_file_mut(),
                                    &cancel,
                                )
                                .map_err(fail)?;
                            file.flush()?;
                            let hash = digest(file.as_file_mut(), &cancel)?;
                            if n != backup.size || hash != backup.backup_id {
                                return Err(io::Error::other(
                                    "The downloaded notebook did not pass its integrity check.",
                                ));
                            }
                            let local = crate::local_library::restore_into(file.path(), &root)?;
                            l.pick(
                                format!("Restored a new local copy at {}.", local.display()),
                                format!(
                                    "Nouvelle copie locale restaurée dans {}.",
                                    local.display()
                                ),
                            )
                        }
                        DriveAction::List => String::new(),
                    };
                    let list = client.list_drive_backups(token, &cancel);
                    Ok::<_, io::Error>((list, message))
                })
                .await;
            _ = reader.update(cx, |r, c| {
                if !r.agenda.finish(Scope::Drive, &flag) || r.agenda.cache.drive != Some(grant) {
                    return;
                }
                match result {
                    Ok((list, mut message)) => {
                        if !message.is_empty() {
                            r.agenda.upload = None;
                        }
                        match list {
                            Ok(mut entries) => {
                                entries.sort_by(|a, b| b.created_time.cmp(&a.created_time));
                                r.agenda.backups = entries;
                            }
                            Err(e) => {
                                if !message.is_empty() {
                                    message.push(' ');
                                }
                                message.push_str(&e.to_string());
                            }
                        }
                        r.agenda.drive_message = message;
                    }
                    Err(e) => r.agenda.drive_message = e.to_string(),
                }
                c.notify();
            });
        })
        .detach();
    }

    pub(crate) fn render_drive(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let l = language(cx);
        let p = crate::appearance::colors(cx);
        let mut page = div()
            .id("google-drive-page")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(workspace::heading(
                "drive-heading",
                l.pick("Google Drive backups", "Sauvegardes Google Drive"),
            ));
        let mut body = div().flex().flex_col().items_start().gap_3().py_4();
        if let Some((_, title)) = &self.agenda.upload {
            let detail = l.pick(
                "This backup includes the private notes, transcript, slides and saved audio from this meeting. The compressed backup can be up to 2 GiB.",
                "Cette sauvegarde comprend les notes privées, la transcription, les diapositives et l’audio enregistré de cette réunion. La taille maximale de l’archive est de 2 Gio.",
            );
            body = body
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(title.clone()),
                )
                .child(detail);
        }
        if let Some(op) = &self.agenda.drive_op {
            body = body.child(op.label.clone()).child(button(
                "drive-cancel",
                l.pick("Cancel", "Annuler").into(),
                |r, c| r.cancel_google(Scope::Drive, c),
                cx,
            ));
        } else if self.agenda.cache.drive.is_none() {
            body=body.child(l.pick("Connect Drive to keep and restore copies in Sonafolio’s private app folder.","Connectez Drive pour conserver et restaurer des copies dans le dossier privé de Sonafolio."))
                .child(self.google_signin_button(Scope::Drive,cx));
        } else {
            if self.agenda.upload.is_some() {
                body = body.child(workspace::primary(
                    "drive-upload",
                    l.pick("Upload this notebook", "Envoyer ce carnet").into(),
                    |r, c| {
                        if let Some((source, title)) = r.agenda.upload.clone() {
                            r.run_drive(DriveAction::Upload(source, title), c);
                        }
                    },
                    cx,
                ));
            }
            body = body.child(button(
                "drive-refresh",
                l.pick("Refresh backups", "Actualiser les sauvegardes")
                    .into(),
                Reader::refresh_drive,
                cx,
            ));
            if self.agenda.backups.is_empty() {
                body = body.child(div().text_sm().text_color(p.muted).child(l.pick(
                    "To back up a meeting, open its Export menu.",
                    "Pour sauvegarder une réunion, ouvrez son menu Exporter.",
                )));
            }
            for (i, b) in self.agenda.backups.iter().enumerate() {
                let backup = b.clone();
                let mut row = div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .items_center()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(p.border)
                    .bg(p.surface)
                    .child(div().min_w_0().flex_1().child(b.name.clone()).child(
                        div().text_sm().text_color(p.muted).child(format!(
                            "{} · {:.1} MiB",
                            b.created_time.get(..10).unwrap_or(&b.created_time),
                            b.size as f64 / 1048576.0
                        )),
                    ));
                if self.local_recordings_path().is_some() {
                    row = row.child(button(
                        ("drive-restore", i),
                        l.pick("Restore to library", "Restaurer dans la bibliothèque")
                            .into(),
                        move |r, c| {
                            if let Some(root) = r.local_recordings_path() {
                                r.run_drive(DriveAction::Restore(backup.clone(), root), c);
                            }
                        },
                        cx,
                    ));
                }
                body = body.child(row);
            }
        }
        if !self.agenda.drive_message.is_empty() {
            body = body.child(
                div()
                    .id("drive-notice")
                    .role(gpui::Role::Status)
                    .child(self.agenda.drive_message.clone()),
            );
        }
        page = page.child(body);
        page
    }
}
