use super::{Reader, appearance::language, button, text_entry::TextEntry};
use gpui::{Context, Entity, Role, div, prelude::*};
use localscribe_recorder::LocalIdentity;

pub(super) struct IdentityEditor {
    name: Entity<TextEntry>,
    role: Entity<TextEntry>,
}

impl Reader {
    pub(super) fn render_local_identity(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let title = locale.pick("Your identity", "Votre identité");
        let mut section = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("local-identity-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .aria_label(title)
                    .child(title),
            )
            .child(div().text_sm().child(locale.pick(
                "Use your name and role in new recordings and imports.",
                "Utilisez votre nom et votre rôle dans les nouveaux enregistrements et imports.",
            )));
        if let Some(editor) = &self.local_identity_editor {
            return section
                .child(editor.name.clone())
                .child(editor.role.clone())
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(button(
                            "save-local-identity",
                            locale
                                .pick("Save identity", "Enregistrer l’identité")
                                .into(),
                            Reader::save_local_identity,
                            cx,
                        ))
                        .child(button(
                            "cancel-local-identity",
                            locale.pick("Cancel", "Annuler").into(),
                            |reader, cx| {
                                reader.local_identity_editor = None;
                                cx.notify();
                            },
                            cx,
                        )),
                );
        }
        if !self.local_identity.name.trim().is_empty() {
            let mut identity = self.local_identity.name.clone();
            if let Some(role) = &self.local_identity.role {
                identity.push_str(" · ");
                identity.push_str(role);
            }
            section = section.child(
                div()
                    .id("local-identity-saved")
                    .role(Role::Status)
                    .aria_label(identity.clone())
                    .child(identity),
            );
        }
        section.child(
            div().flex().child(button(
                "edit-local-identity",
                locale
                    .pick("Edit your identity…", "Modifier votre identité…")
                    .into(),
                Reader::edit_local_identity,
                cx,
            )),
        )
    }

    fn edit_local_identity(&mut self, cx: &mut Context<Self>) {
        let name = cx.new(|cx| {
            TextEntry::localized_with_value(
                cx.focus_handle(),
                "Your name (optional)",
                "Votre nom (facultatif)",
                &self.local_identity.name,
            )
        });
        let role = cx.new(|cx| {
            TextEntry::localized_with_value(
                cx.focus_handle(),
                "Your role (optional)",
                "Votre rôle (facultatif)",
                self.local_identity.role.as_deref().unwrap_or_default(),
            )
        });
        self.local_identity_editor = Some(IdentityEditor { name, role });
        self.status.clear();
        cx.notify();
    }

    fn save_local_identity(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.local_identity_editor else {
            return;
        };
        let name = editor.name.read(cx).value().trim().to_owned();
        let role = editor.role.read(cx).value().trim();
        let identity = LocalIdentity {
            name,
            role: (!role.is_empty()).then(|| role.to_owned()),
        };
        let previous = std::mem::replace(&mut self.local_identity, identity);
        match self.try_save_preferences() {
            Ok(()) => {
                self.local_identity_editor = None;
                self.status.clear();
                self.refresh_today_commitments(cx);
            }
            Err(error) => {
                self.local_identity = previous;
                self.status = language(cx).pick(
                    format!("Could not save your app settings. {error}"),
                    format!("Impossible d’enregistrer les paramètres de l’application. {error}"),
                );
            }
        }
        cx.notify();
    }
}
