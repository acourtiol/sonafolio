pub(crate) mod overview;

use super::{
    Activate, Reader,
    appearance::{Language, colors, language},
    library_tools::LibraryTools,
};
use gpui::{
    AccessibleAction, App, Context, Div, ElementId, FontWeight, Image, ImageFormat, IntoElement,
    Role, Stateful, div, img, prelude::*, px, rgb, svg,
};
use sonafolio_notebook::Notebook;
use std::{
    borrow::Cow,
    sync::{Arc, OnceLock},
};

fn formatted_notes_view(
    notes: &str,
    formatting: Option<&sonafolio_notebook::RichNotes>,
    cx: &mut Context<Reader>,
) -> impl IntoElement {
    use super::text_entry::multiline::{FormattedNoteKind as Kind, MultilineTextInput};

    let palette = colors(cx);
    let mut content = div().flex().flex_col().gap_1();
    for (index, block) in MultilineTextInput::formatted_note(notes, formatting)
        .into_iter()
        .enumerate()
    {
        if block.kind == Kind::Spacer {
            content = content.child(div().h(px(9.)).id(("note-spacer", index)));
            continue;
        }
        let marker = match block.kind {
            Kind::Bulleted => Some("• ".to_owned()),
            Kind::Numbered(number) => Some(format!("{number}. ")),
            Kind::Checklist => Some("☐ ".to_owned()),
            Kind::Checked => Some("☑ ".to_owned()),
            _ => None,
        };
        let mut line = div().flex().flex_wrap().min_w_0().items_center();
        if let Some(marker) = marker {
            line = line.child(
                div()
                    .text_color(if matches!(block.kind, Kind::Checked) {
                        palette.accent
                    } else {
                        palette.muted
                    })
                    .child(marker),
            );
        }
        for segment in block.segments {
            line = line.child(
                div()
                    .when(segment.bold, |line| line.font_weight(FontWeight::SEMIBOLD))
                    .when(segment.italic, |line| line.italic())
                    .when(segment.underline, |line| line.underline())
                    .when(block.kind == Kind::Title, |line| {
                        line.font_family(DISPLAY).text_size(px(23.))
                    })
                    .when(block.kind == Kind::Heading, |line| {
                        line.font_weight(FontWeight::SEMIBOLD).text_size(px(19.))
                    })
                    .when(block.kind == Kind::Subheading, |line| {
                        line.font_weight(FontWeight::MEDIUM).text_size(px(16.))
                    })
                    .child(segment.text),
            );
        }
        content = content.child(
            line.id(("rich-note-line", index))
                .w_full()
                .text_color(palette.text)
                .when(block.kind == Kind::Title, |line| line.pb_1())
                .when(
                    matches!(block.kind, Kind::Bulleted | Kind::Numbered(_)),
                    |line| line.pl_3(),
                )
                .when(
                    matches!(block.kind, Kind::Checklist | Kind::Checked),
                    |line| line.pl_3(),
                ),
        );
    }
    content
}

pub(super) struct Tooltip(pub(super) String);

impl gpui::Render for Tooltip {
    fn render(&mut self, _: &mut gpui::Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = colors(cx);
        div()
            .max_w(px(372.))
            .px_3()
            .py_2()
            .rounded_md()
            .border_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .text_color(palette.text)
            .text_sm()
            .child(self.0.clone())
    }
}

pub(super) const DISPLAY: &str = "Instrument Serif";
pub(super) const BODY: &str = "Instrument Sans";
const INK: u32 = 0x202d45;
const APRICOT: u32 = 0xf5a27f;

pub(super) fn register_fonts(cx: &App) {
    if let Err(error) = cx.text_system().add_fonts(vec![
        Cow::Borrowed(include_bytes!("../../../assets/brand/InstrumentSans.ttf")),
        Cow::Borrowed(include_bytes!(
            "../../../assets/brand/InstrumentSerif-Regular.ttf"
        )),
    ]) {
        eprintln!("Sonafolio could not load its bundled typefaces: {error}");
    }
}

pub(super) fn mark(size: f32) -> impl IntoElement {
    static MARK: OnceLock<Arc<Image>> = OnceLock::new();
    img(MARK
        .get_or_init(|| {
            Arc::new(Image::from_bytes(
                ImageFormat::Png,
                include_bytes!("../../../assets/brand/mark-128.png").to_vec(),
            ))
        })
        .clone())
    .size(px(size))
    .flex_shrink_0()
}

pub(super) fn glyph(bytes: &'static [u8], size: f32, color: gpui::Rgba) -> impl IntoElement {
    svg()
        .data(bytes)
        .text_color(color)
        .size(px(size))
        .flex_shrink_0()
}
macro_rules! icon {
    ($name:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../assets/brand/icons/",
            $name,
            ".svg"
        ))
    };
}
pub(super) use icon;

pub(super) fn heading(id: &'static str, text: impl Into<String>) -> Stateful<Div> {
    let text = text.into();
    div()
        .id(id)
        .role(Role::Heading)
        .aria_level(2)
        .aria_label(text.clone())
        .font_family(DISPLAY)
        .text_size(px(40.))
        .line_height(px(45.))
        .child(text)
}

pub(super) fn action<F>(
    id: impl Into<ElementId>,
    label: String,
    activate: F,
    cx: &mut Context<Reader>,
) -> Stateful<Div>
where
    F: Fn(&mut Reader, &mut Context<Reader>) + Clone + 'static,
{
    let weak = cx.entity().downgrade();
    let click = activate.clone();
    let keyboard = activate.clone();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .on_click(cx.listener(move |reader, _, _, cx| click(reader, cx)))
        .on_action(cx.listener(move |reader, _: &Activate, _, cx| keyboard(reader, cx)))
        .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
            let _ = weak.update(cx, |reader, cx| activate(reader, cx));
        })
}

pub(super) fn primary<F>(
    id: impl Into<ElementId>,
    label: String,
    activate: F,
    cx: &mut Context<Reader>,
) -> Stateful<Div>
where
    F: Fn(&mut Reader, &mut Context<Reader>) + Clone + 'static,
{
    let p = colors(cx);
    action(id, label.clone(), activate, cx)
        .flex()
        .self_start()
        .max_w_full()
        .items_center()
        .justify_center()
        .gap_2()
        .px_4()
        .py_2()
        .rounded_md()
        .font_weight(FontWeight::SEMIBOLD)
        .bg(p.accent)
        .text_color(p.on_accent)
        .hover(|s| s.bg(p.accent_hover))
        .focus_visible(|s| s.border_2().border_color(p.text))
        .child(label)
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum NotebookTab {
    #[default]
    Notes,
    Transcript,
    Presentations,
    People,
    Details,
}
impl NotebookTab {
    fn label(self, l: Language) -> &'static str {
        match self {
            Self::Notes => l.pick("Notes", "Notes"),
            Self::Transcript => l.pick("Transcript", "Transcription"),
            Self::Presentations => l.pick("Presentations", "Présentations"),
            Self::People => l.pick("People", "Personnes"),
            Self::Details => l.pick("Details", "Détails"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Destination {
    Today,
    Meetings,
    Agenda,
    Record,
    Settings,
}
impl Destination {
    fn title(self, l: Language) -> &'static str {
        match self {
            Self::Today => l.pick("Today", "Aujourd’hui"),
            Self::Meetings => l.pick("Meetings", "Réunions"),
            Self::Agenda => l.pick("Agenda", "Agenda"),
            Self::Record => l.pick("New recording", "Nouvel enregistrement"),
            Self::Settings => l.pick("Settings", "Paramètres"),
        }
    }
    fn icon(self) -> &'static [u8] {
        match self {
            Self::Today => icon!("today"),
            Self::Meetings => icon!("library"),
            Self::Agenda => icon!("calendar"),
            Self::Record => icon!("record"),
            Self::Settings => icon!("settings"),
        }
    }
}

impl Reader {
    fn select_notebook_tab(&mut self, tab: NotebookTab, cx: &mut Context<Self>) {
        if self.notebook_tab == NotebookTab::People && tab != NotebookTab::People {
            self.leave_people();
        }
        self.notebook_tab = tab;
        if tab == NotebookTab::People {
            self.enter_people(cx);
        }
        cx.notify();
    }

    fn navigate(&mut self, to: Destination, cx: &mut Context<Self>) {
        self.nav_menu_open = false;
        self.today_source_open = false;
        if self.settings_open {
            self.close_settings(cx);
            if self.settings_open {
                return;
            }
        }
        if self.recording.visible && to != Destination::Record {
            self.leave_recording_page(cx);
            if self.recording.visible {
                return;
            }
        }
        match to {
            Destination::Today | Destination::Meetings => {
                self.today = to == Destination::Today;
                self.close_library_tools(cx);
                if self.local_recordings_path().is_some() {
                    self.return_to_local_library(cx);
                } else {
                    self.load_open_folder(None, cx);
                }
                cx.notify();
            }
            Destination::Agenda => self.show_agenda(cx),
            Destination::Record if self.recording.live_recording() => {
                self.show_recording_controls(cx)
            }
            Destination::Record => self.show_recording_setup(cx),
            Destination::Settings => self.show_settings(cx),
        }
    }

    pub(super) fn open_meetings(&mut self, cx: &mut Context<Self>) {
        self.navigate(Destination::Meetings, cx);
    }

    fn destination(&self) -> Destination {
        if self.settings_open {
            return Destination::Settings;
        }
        if self.recording.recording_page() {
            return Destination::Record;
        }
        match &self.tools {
            Some(LibraryTools::Agenda) => Destination::Agenda,
            Some(LibraryTools::Drive) => Destination::Settings,
            Some(_) => Destination::Meetings,
            _ if self.today && self.notebook.is_none() && self.library.is_none() => {
                Destination::Today
            }
            _ => Destination::Meetings,
        }
    }

    fn workspace_navigation_available(&self, navigating: bool) -> bool {
        navigating
            || (!self.settings_open
                && self.trash_target.is_none()
                && self.recording.recording_page())
            || (self.settings_open
                && !self.model_library.open
                && !self.recording.visible
                && !self.app_updates.applying())
    }

    pub(super) fn mobile_navigation(
        &self,
        navigating: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let l = language(cx);
        let bright = rgb(0xfff7e9);
        let can_navigate = self.workspace_navigation_available(navigating);
        let header = div()
            .flex()
            .gap_2()
            .items_center()
            .justify_between()
            .child(
                div().flex().gap_2().items_center().child(mark(26.)).child(
                    div()
                        .font_family(DISPLAY)
                        .text_size(px(23.))
                        .child("Sonafolio"),
                ),
            )
            .when(
                can_navigate
                    && !self.nav_menu_open
                    && (!self.recording.busy_with_audio() || self.recording.live_recording()),
                |header| {
                    let label = Destination::Record.title(l);
                    header.child(div().flex_1()).child(
                        action(
                            "mobile-record",
                            label.into(),
                            |r, c| r.navigate(Destination::Record, c),
                            cx,
                        )
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(APRICOT))
                        .text_color(rgb(INK))
                        .text_sm()
                        .focus_visible(|s| s.border_1().border_color(bright))
                        .child(glyph(Destination::Record.icon(), 15., rgb(INK)))
                        .child(label),
                    )
                },
            )
            .when(can_navigate, |s| {
                s.child(
                    action(
                        "mobile-menu",
                        l.pick("Navigation menu", "Menu de navigation").into(),
                        |r, c| {
                            r.nav_menu_open = !r.nav_menu_open;
                            c.notify();
                        },
                        cx,
                    )
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(0x687991))
                    .focus_visible(|s| s.border_color(bright))
                    .text_sm()
                    .child(if self.nav_menu_open {
                        l.pick("Close menu", "Fermer le menu")
                    } else {
                        "Menu"
                    }),
                )
            });
        let mut bar = div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_2()
            .bg(rgb(INK))
            .text_color(bright)
            .px_3()
            .py_2()
            .child(header);
        if can_navigate && self.nav_menu_open {
            let mut menu = div().flex().flex_wrap().gap_2().on_key_down(cx.listener(
                |r, e: &gpui::KeyDownEvent, _, c| {
                    if e.keystroke.key == "escape" {
                        r.nav_menu_open = false;
                        c.notify();
                    }
                },
            ));
            for (i, d) in [
                Destination::Record,
                Destination::Today,
                Destination::Meetings,
                Destination::Agenda,
                Destination::Settings,
            ]
            .into_iter()
            .enumerate()
            {
                let label = d.title(l);
                menu = menu.child(
                    action(
                        ("mobile-destination", i),
                        label.into(),
                        move |r, c| r.navigate(d, c),
                        cx,
                    )
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(rgb(if self.destination() == d {
                        0x455973
                    } else {
                        0x2d3b52
                    }))
                    .focus_visible(|s| s.border_1().border_color(bright))
                    .text_sm()
                    .child(glyph(d.icon(), 16., bright))
                    .child(label),
                );
            }
            bar = bar.child(menu);
        }
        bar
    }

    pub(super) fn workspace_rail(
        &self,
        navigating: bool,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let l = language(cx);
        let bright = rgb(0xfff7e9);
        let quiet = rgb(0xc3cedc);
        let selected = rgb(0x35435b);
        let can_navigate = self.workspace_navigation_available(navigating);
        let active = self.destination();
        let mut rail = div()
            .flex()
            .flex_col()
            .h_full()
            .flex_shrink_0()
            .w(px(if compact { 62. } else { 184. }))
            .px(px(if compact { 8. } else { 13. }))
            .pt_5()
            .pb_4()
            .bg(rgb(INK))
            .text_color(bright)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_1()
                    .mb_6()
                    .child(mark(31.))
                    .when(!compact, |s| {
                        s.child(
                            div()
                                .font_family(DISPLAY)
                                .text_size(px(29.))
                                .child("Sonafolio"),
                        )
                    }),
            );
        for (i, d) in [
            Destination::Record,
            Destination::Today,
            Destination::Meetings,
            Destination::Agenda,
            Destination::Settings,
        ]
        .into_iter()
        .enumerate()
        {
            if d == Destination::Settings {
                rail = rail.child(div().flex_1().min_h(px(10.)));
            }
            let label = d.title(l);
            let is_record = d == Destination::Record;
            let current = active == d && can_navigate;
            let available = can_navigate
                && (d != Destination::Record
                    || !self.recording.busy_with_audio()
                    || self.recording.live_recording());
            let content = div()
                .flex()
                .items_center()
                .gap_3()
                .when(compact, |s| s.justify_center())
                .child(glyph(
                    d.icon(),
                    18.,
                    if is_record && available {
                        rgb(INK)
                    } else if current {
                        bright
                    } else {
                        quiet
                    },
                ))
                .when(!compact, |s| s.child(label));
            if available {
                rail = rail.child(
                    action(
                        ("workspace-nav", i),
                        label.into(),
                        move |r, c| r.navigate(d, c),
                        cx,
                    )
                    .aria_selected(current)
                    .when(compact, |control| {
                        control.tooltip(move |_, cx| cx.new(|_| Tooltip(label.into())).into())
                    })
                    .rounded_md()
                    .py_2()
                    .px_2()
                    .mb(px(if is_record { 18. } else { 3. }))
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .bg(rgb(if is_record {
                        APRICOT
                    } else if current {
                        0x35435b
                    } else {
                        INK
                    }))
                    .text_color(if is_record {
                        rgb(INK)
                    } else if current {
                        bright
                    } else {
                        quiet
                    })
                    .hover(move |s| s.bg(if is_record { rgb(0xffb795) } else { selected }))
                    .focus_visible(|s| s.border_2().border_color(bright))
                    .child(content),
                );
            } else {
                rail = rail.child(
                    div()
                        .py_2()
                        .px_2()
                        .mb_1()
                        .text_sm()
                        .text_color(rgb(0x9caabd))
                        .child(content),
                );
            }
        }
        rail.child(
            div()
                .mt_3()
                .pt_3()
                .border_t_1()
                .border_color(selected)
                .flex()
                .items_center()
                .gap_2()
                .justify_center()
                .text_xs()
                .text_color(quiet)
                .child(glyph(icon!("lock"), 14., quiet))
                .when(!compact, |s| {
                    s.child(l.pick("On this device", "Sur cet appareil"))
                }),
        )
    }

    pub(super) fn notebook_header(
        &self,
        book: &Notebook,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = colors(cx);
        let l = language(cx);
        let mut meta = Vec::new();
        if let Some(date) = book
            .started_at_utc
            .as_deref()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        {
            meta.push(
                date.with_timezone(&chrono::Local)
                    .format(l.pick("%b %d, %Y", "%d/%m/%Y"))
                    .to_string(),
            );
        }
        if book.duration_ms > 0 {
            let seconds = book.duration_ms / 1000;
            meta.push(format!("{}:{:02}", seconds / 60, seconds % 60));
        }
        if !book.app.is_empty() && !book.app.eq_ignore_ascii_case("manual") {
            meta.push(book.app.clone());
        }
        if book.recovered {
            meta.push(
                l.pick("Recovered recording", "Enregistrement récupéré")
                    .into(),
            );
        }
        let mut tabs = div()
            .id("notebook-tabs")
            .role(Role::TabList)
            .aria_label(l.pick("Meeting views", "Vues de la réunion"))
            .flex()
            .flex_wrap()
            .gap_1()
            .border_b_1()
            .border_color(p.border);
        let order = [
            NotebookTab::Notes,
            NotebookTab::Transcript,
            NotebookTab::Presentations,
            NotebookTab::People,
            NotebookTab::Details,
        ];
        for (i, tab) in order.into_iter().enumerate() {
            let label = tab.label(l);
            let selected = self.notebook_tab == tab;
            let mut item = action(
                ("notebook-tab", i),
                label.into(),
                move |reader, cx| reader.select_notebook_tab(tab, cx),
                cx,
            )
            .role(Role::Tab)
            .aria_selected(selected)
            .track_focus(&self.notebook_tab_focus[i])
            .tab_stop(selected)
            .on_key_down(
                cx.listener(move |reader, event: &gpui::KeyDownEvent, window, cx| {
                    let next = match event.keystroke.key.as_str() {
                        "left" => (i + order.len() - 1) % order.len(),
                        "right" => (i + 1) % order.len(),
                        "home" => 0,
                        "end" => order.len() - 1,
                        _ => return,
                    };
                    reader.select_notebook_tab(order[next], cx);
                    window.focus(&reader.notebook_tab_focus[next], cx);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .px(px(if narrow { 6. } else { 12. }))
            .py_2()
            .flex()
            .gap_1()
            .items_center()
            .text_sm()
            .font_weight(if selected {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .text_color(if selected { p.text } else { p.muted })
            .border_b_2()
            .border_color(if selected { p.accent } else { p.background })
            .hover(|s| s.bg(p.surface))
            .focus_visible(|s| s.border_color(p.text))
            .child(label);
            if tab == NotebookTab::Presentations && !book.slides.is_empty() {
                item = item.child(
                    div()
                        .text_xs()
                        .text_color(p.muted)
                        .child(book.slides.len().to_string()),
                );
            }
            tabs = tabs.child(item);
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .flex_shrink_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        heading("notebook-title", book.title.clone())
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .when(narrow, |s| s.text_size(px(27.)).line_height(px(32.))),
                    )
                    .when(
                        !self.editing_notebook()
                            && (!narrow || self.notebook_tab == NotebookTab::Notes),
                        |s| {
                            s.child(primary(
                                "share-minutes",
                                l.pick("Share minutes", "Partager le compte rendu").into(),
                                Self::share_minutes,
                                cx,
                            ))
                        },
                    ),
            )
            .when(
                !meta.is_empty() && (!narrow || self.notebook_tab == NotebookTab::Notes),
                |s| {
                    s.child(
                        div()
                            .text_sm()
                            .text_color(p.muted)
                            .child(meta.join("  ·  ")),
                    )
                },
            )
            .when(!self.editing_notebook(), |s| s.child(tabs))
    }

    pub(super) fn notes_sidebar(
        &self,
        book: &Notebook,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("side-notes")
            .w(px(288.))
            .h_full()
            .flex_shrink_0()
            .overflow_y_scroll()
            .child(self.private_notes(book, cx))
    }

    fn private_notes(&self, book: &Notebook, cx: &mut Context<Self>) -> impl IntoElement {
        let l = language(cx);
        let p = colors(cx);
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .rounded_lg()
            .border_1()
            .border_color(p.border)
            .bg(p.surface)
            .p_5()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .items_center()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(glyph(icon!("notes"), 18., p.accent))
                            .child(l.pick("Private notes", "Notes privées")),
                    )
                    .when(self.local_path.is_some(), |s| {
                        s.child(super::button(
                            "notes-edit",
                            l.pick("Edit notes", "Modifier les notes").into(),
                            Self::open_notes_editor,
                            cx,
                        ))
                    }),
            )
            .child(if book.notes.trim().is_empty() {
                div()
                    .text_color(p.muted)
                    .child(l.pick("No notes yet.", "Aucune note pour le moment."))
            } else {
                div().line_height(px(24.)).child(formatted_notes_view(
                    &book.notes,
                    book.notes_rich.as_ref(),
                    cx,
                ))
            })
    }

    pub(super) fn notebook_overview(
        &self,
        book: &Notebook,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let l = language(cx);
        let p = colors(cx);
        let note = self.private_notes(book, cx).into_any_element();
        let title_suggestion = self.render_title_suggestion(cx);
        let mut overview = div()
            .id("notebook-overview")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_start()
            .gap_4()
            .pt_2()
            .children(title_suggestion)
            .when(book.meeting_cues.names_to_review() > 0, |panel| {
                let count = book.meeting_cues.names_to_review();
                let label = if count == 1 {
                    l.pick("Review 1 speaker name", "Vérifier 1 nom d’intervenant")
                        .to_owned()
                } else {
                    l.pick(
                        format!("Review {count} speaker names"),
                        format!("Vérifier {count} noms d’intervenants"),
                    )
                };
                panel.child(super::button(
                    "review-meeting-names",
                    label,
                    |reader, cx| reader.select_notebook_tab(NotebookTab::People, cx),
                    cx,
                ))
            })
            .children(self.overview_highlights(cx))
            .child(note);
        let mut follow = div().w_full().flex().flex_wrap().gap_2();
        follow = follow.child(super::button(
            "open-questions",
            l.pick("Ask a question", "Poser une question").into(),
            if self.has_chat_return() {
                Self::return_to_chat
            } else {
                Self::show_meeting_chat
            },
            cx,
        ));
        let more_open = self.overview_preview.as_ref().is_some_and(|p| p.more_open);
        follow = follow.child(super::button(
            "overview-more",
            if more_open {
                l.pick("Less", "Moins")
            } else {
                l.pick("More", "Plus")
            }
            .into(),
            |reader, cx| {
                if let Some(preview) = &mut reader.overview_preview {
                    preview.more_open = !preview.more_open;
                }
                cx.notify();
            },
            cx,
        ));
        if more_open {
            follow = follow.child(super::button(
                "overview-summary-details",
                l.pick("Summary options", "Options du résumé").into(),
                Self::show_summary,
                cx,
            ));
        }
        if more_open && self.local_path.is_some() {
            follow = follow
                .child(super::button(
                    "notebook-moments",
                    l.pick("Actions and decisions", "Actions et décisions")
                        .into(),
                    Self::show_notebook_moments,
                    cx,
                ))
                .child(super::button(
                    "notebook-recap",
                    l.pick("Draft a recap", "Rédiger un compte rendu").into(),
                    Self::show_notebook_drafts,
                    cx,
                ));
        }
        overview = overview.child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(l.pick("Work with this meeting", "Exploiter cette réunion")),
                )
                .child(follow),
        );
        if let Some(slide) = book.slides.first() {
            let title = l.pick("Presented in this meeting", "Présenté pendant la réunion");
            let caption = slide
                .ocr_text
                .as_deref()
                .and_then(|s| s.lines().find(|line| !line.trim().is_empty()))
                .unwrap_or(title)
                .to_owned();
            overview = overview.child(
                action(
                    "overview-open-presentation",
                    title.into(),
                    |r, c| {
                        r.notebook_tab = NotebookTab::Presentations;
                        r.slide_index = Some(0);
                        c.notify();
                    },
                    cx,
                )
                .flex()
                .items_center()
                .gap_4()
                .w_full()
                .p_3()
                .bg(p.surface)
                .border_1()
                .border_color(p.border)
                .rounded_lg()
                .hover(|s| s.bg(p.selected))
                .focus_visible(|s| s.border_color(p.accent))
                .child(
                    img(slide.path.clone())
                        .w(px(112.))
                        .h(px(66.))
                        .flex_shrink_0()
                        .object_fit(gpui::ObjectFit::Contain),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_sm()
                                .text_color(p.muted)
                                .child(caption),
                        ),
                )
                .child(glyph(icon!("arrow"), 18., p.muted)),
            );
        }
        if !book.audio.is_empty() {
            let audio = if self
                .playback
                .as_ref()
                .is_some_and(|audio| audio.is_playing())
            {
                l.pick("Pause audio", "Suspendre l’écoute")
            } else {
                l.pick("Listen to the recording", "Écouter l’enregistrement")
            };
            overview = overview.child(super::button(
                "overview-listen",
                audio.into(),
                Self::toggle_playback,
                cx,
            ));
        }
        if book.id == crate::sample_notebook::SAMPLE_ID {
            overview = overview.child(self.sample_setup_footer(cx));
        }
        overview
    }
    pub(super) fn focus_transcript_row(&mut self, index: usize, cx: &mut Context<Self>) {
        self.select_notebook_tab(NotebookTab::Transcript, cx);
        self.select(index, cx);
    }
}
