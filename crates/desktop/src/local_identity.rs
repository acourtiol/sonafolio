use super::{Reader, appearance::language, button, text_entry::TextEntry};
use gpui::{Context, Entity, Role, div, prelude::*};
use sonafolio_recorder::LocalIdentity;

pub(super) struct IdentityEditor {
    name: Entity<TextEntry>,
    role: Entity<TextEntry>,
}

impl Reader {
    pub(super) fn render_local_identity(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let title = locale.text("your-identity");
        let mut section = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("local-identity-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .text_size(gpui::px(16.))
                    .line_height(gpui::px(22.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .aria_label(title)
                    .child(title),
            )
            .child(
                div()
                    .text_sm()
                    .child(locale.text("use-your-name-and-role-in-new")),
            );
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
                            locale.text("save-identity").into(),
                            Reader::save_local_identity,
                            cx,
                        ))
                        .child(button(
                            "cancel-local-identity",
                            locale.text("cancel").into(),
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
                identity.push_str(", ");
                identity.push_str(role);
            }
            section = section.child(
                div()
                    .id("local-identity-saved")
                    .role(Role::Status)
                    .aria_label(identity)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(self.local_identity.name.clone()),
                    )
                    .when_some(self.local_identity.role.clone(), |section, role| {
                        section.child(
                            div()
                                .text_sm()
                                .text_color(crate::appearance::colors(cx).muted)
                                .child(role),
                        )
                    }),
            );
        }
        section.child(div().flex().child(button(
            "edit-local-identity",
            locale.text("edit-your-identity").into(),
            Reader::edit_local_identity,
            cx,
        )))
    }

    fn edit_local_identity(&mut self, cx: &mut Context<Self>) {
        let name = cx.new(|cx| {
            TextEntry::localized_with_value(
                cx.focus_handle(),
                "your-name-optional",
                &self.local_identity.name,
            )
        });
        let role = cx.new(|cx| {
            TextEntry::localized_with_value(
                cx.focus_handle(),
                "your-role-optional",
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
                self.status = language(cx).message(
                    "could-not-save-your-app-settings",
                    &[("error", (error).to_string())],
                );
            }
        }
        cx.notify();
    }
}
