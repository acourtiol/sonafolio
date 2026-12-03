use super::{Reader, TextEntry, button};
use crate::appearance::{Language, language};
use gpui::{Context, Entity, Focusable, Role, Window, div, prelude::*};
use localscribe_notebook::{
    Participant, SessionSpeakers, SpeakerSource,
    matters::{self, MatterRosterMember},
};
use std::{collections::BTreeSet, io, path::Path};

pub(super) struct SpeakerEditor {
    initial: SessionSpeakers,
    draft: SessionSpeakers,
    name: Option<NameEdit>,
    roster: Vec<RosterPick>,
    show_roster: Option<SpeakerSource>,
    focus_pending: bool,
}

pub(super) struct RosterPick {
    collection: String,
    person: MatterRosterMember,
}

enum NameTarget {
    Add(SpeakerSource),
    Rename(String),
}

struct NameEdit {
    target: NameTarget,
    input: Entity<TextEntry>,
}

pub(super) fn roster_picks(library: Option<&Path>, collections: &[String]) -> Vec<RosterPick> {
    let Some(library) = library else {
        return Vec::new();
    };
    let mut ids = BTreeSet::new();
    let mut choices = Vec::new();
    for collection in collections
        .iter()
        .filter_map(|id| matters::open(library, id).ok().flatten())
    {
        for person in collection.roster {
            if !person.id.is_empty()
                && !person.name.trim().is_empty()
                && ids.insert(person.id.clone())
            {
                choices.push(RosterPick {
                    collection: collection.name.clone(),
                    person,
                });
            }
        }
    }
    choices
}

impl SpeakerEditor {
    pub fn new(saved: &SessionSpeakers, roster: Vec<RosterPick>) -> io::Result<Self> {
        let initial = saved.working_copy()?;
        Ok(Self {
            draft: initial.clone(),
            initial,
            name: None,
            roster,
            show_roster: None,
            focus_pending: false,
        })
    }

    pub fn pending(&mut self, saved: &SessionSpeakers, cx: &Context<Reader>) -> SessionSpeakers {
        self.apply_name(cx);
        if self.initial == self.draft {
            saved.clone()
        } else {
            self.draft.clone()
        }
    }

    fn apply_name(&mut self, cx: &Context<Reader>) {
        let Some(edit) = self.name.take() else { return };
        let name = edit.input.read(cx).value().trim();
        match edit.target {
            NameTarget::Add(source) if !name.is_empty() => {
                self.draft.add(source, None, name, None);
            }
            NameTarget::Rename(id) => self.draft.rename(&id, name),
            NameTarget::Add(_) => {}
        }
    }

    pub fn render(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let title = locale.pick("Speakers", "Intervenants");
        let mut panel = div().flex().flex_col().gap_3().child(
            div()
                .id("notebook-speakers-heading")
                .role(Role::Heading)
                .aria_level(3)
                .aria_label(title)
                .child(title),
        );
        if let Some(edit) = &self.name {
            panel = panel.child(edit.input.clone()).child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button(
                        "apply-speaker-name",
                        locale.pick("Apply name", "Appliquer le nom").into(),
                        |reader, cx| {
                            reader.edit_speakers(cx, |speakers, cx| speakers.apply_name(cx));
                        },
                        cx,
                    ))
                    .child(button(
                        "cancel-speaker-name",
                        locale
                            .pick("Cancel name edit", "Annuler la modification du nom")
                            .into(),
                        |reader, cx| {
                            reader.edit_speakers(cx, |speakers, _| speakers.name = None);
                        },
                        cx,
                    )),
            );
        }
        for (index, source) in [SpeakerSource::Local, SpeakerSource::Remote]
            .into_iter()
            .enumerate()
        {
            panel = panel.child(self.render_side(index, source, cx));
        }
        panel
    }

    fn render_side(
        &self,
        index: usize,
        source: SpeakerSource,
        cx: &mut Context<Reader>,
    ) -> impl IntoElement {
        let locale = language(cx);
        let title = match source {
            SpeakerSource::Local => locale.pick("Microphone speakers", "Intervenants côté micro"),
            SpeakerSource::Remote => locale.pick("Remote speakers", "Intervenants à distance"),
        };
        let mut people = div()
            .id(("notebook-speakers-side", index))
            .role(Role::List)
            .aria_label(title)
            .flex()
            .flex_col()
            .gap_2();
        let mut unnamed = 0;
        for (index, person) in self.draft.slots(source).enumerate() {
            if person.name.is_empty() {
                unnamed += 1;
            }
            let label = participant_label(person, unnamed, locale);
            let rename_id = person.id.clone();
            let current_name = person.name.clone();
            let remove_id = person.id.clone();
            let mut row = div()
                .id(("notebook-speaker", index))
                .role(Role::ListItem)
                .aria_label(label.clone())
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(label);
            if self.name.is_none() {
                row = row
                    .child(button(
                        "rename-notebook-speaker",
                        locale.pick("Rename", "Renommer").into(),
                        move |reader, cx| {
                            reader.edit_speakers(cx, |speakers, cx| {
                                speakers.start_name(
                                    NameTarget::Rename(rename_id.clone()),
                                    &current_name,
                                    cx,
                                )
                            });
                        },
                        cx,
                    ))
                    .child(button(
                        "remove-notebook-speaker",
                        locale.pick("Remove", "Retirer").into(),
                        move |reader, cx| {
                            reader
                                .edit_speakers(cx, |speakers, _| speakers.draft.remove(&remove_id));
                        },
                        cx,
                    ));
            }
            people = people.child(row);
        }
        let mut side = div().flex().flex_col().gap_2().child(title).child(people);
        if self.name.is_some() {
            return side;
        }
        let mut actions = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(button(
                ("add-name-side", index),
                locale
                    .pick("Add named speaker", "Ajouter un intervenant nommé")
                    .into(),
                move |reader, cx| {
                    reader.edit_speakers(cx, |speakers, cx| {
                        speakers.start_name(NameTarget::Add(source), "", cx)
                    });
                },
                cx,
            ))
            .child(button(
                ("add-unnamed-side", index),
                locale
                    .pick("Add unnamed speaker", "Ajouter un intervenant sans nom")
                    .into(),
                move |reader, cx| {
                    reader.edit_speakers(cx, |speakers, _| {
                        speakers.draft.add(source, None, "", None);
                    });
                },
                cx,
            ));
        let available: Vec<_> = self
            .roster
            .iter()
            .filter(|pick| !self.draft.contains_id(&pick.person.id))
            .collect();
        if !available.is_empty() {
            actions = actions.child(button(
                ("show-collection-speakers", index),
                if self.show_roster == Some(source) {
                    locale.pick(
                        "Hide collection roster",
                        "Masquer la liste de la collection",
                    )
                } else {
                    locale.pick(
                        "Add from collection roster",
                        "Ajouter depuis la liste de la collection",
                    )
                }
                .into(),
                move |reader, cx| {
                    reader.edit_speakers(cx, |speakers, _| {
                        speakers.show_roster =
                            (speakers.show_roster != Some(source)).then_some(source);
                    });
                },
                cx,
            ));
        }
        side = side.child(actions);
        if self.show_roster == Some(source) {
            let mut choices = div().flex().flex_wrap().gap_2();
            for (index, pick) in available.into_iter().enumerate() {
                let person = pick.person.clone();
                let label = format!("{} · {}", person.name, pick.collection);
                choices = choices.child(button(
                    ("add-notebook-roster", index),
                    label,
                    move |reader, cx| {
                        reader.edit_speakers(cx, |speakers, _| {
                            speakers.draft.add(
                                source,
                                Some(&person.id),
                                &person.name,
                                person.role.as_deref(),
                            );
                            speakers.show_roster = None;
                        });
                    },
                    cx,
                ));
            }
            side = side.child(choices);
        }
        side
    }

    fn start_name(&mut self, target: NameTarget, current: &str, cx: &mut Context<Reader>) {
        let input = cx.new(|cx| {
            TextEntry::localized_with_value(
                cx.focus_handle(),
                "Speaker name",
                "Nom de l’intervenant",
                current,
            )
        });
        self.name = Some(NameEdit { target, input });
        self.show_roster = None;
        self.focus_pending = true;
    }

    pub fn focus_name(&mut self, window: &mut Window, cx: &mut Context<Reader>) {
        if !std::mem::take(&mut self.focus_pending) {
            return;
        }
        if let Some(edit) = &self.name {
            window.focus(&edit.input.focus_handle(cx), cx);
        }
    }
}

fn participant_label(person: &Participant, unnamed: usize, locale: Language) -> String {
    let mut label = if person.name.is_empty() {
        locale.pick(
            format!("Speaker {unnamed}"),
            format!("Intervenant {unnamed}"),
        )
    } else {
        person.name.clone()
    };
    if let Some(role) = person.role.as_deref().filter(|role| !role.is_empty()) {
        label.push_str(" · ");
        label.push_str(role);
    }
    if person.is_self {
        label.push_str(locale.pick(" · You", " · Vous"));
    }
    label
}

impl Reader {
    fn edit_speakers(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut SpeakerEditor, &mut Context<Self>),
    ) {
        if !self.loading
            && let Some(speakers) = self
                .details_editor
                .as_mut()
                .and_then(|editor| editor.speakers.as_mut())
        {
            edit(speakers, cx);
            cx.notify();
        }
    }
}
