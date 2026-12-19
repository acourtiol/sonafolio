pub(crate) mod overview;

use super::{
    Reader,
    appearance::{Language, colors, language},
    library_tools::LibraryTools,
};
use gpui::{
    App, Context, Div, ElementId, FontWeight, Image, ImageFormat, IntoElement, Role, Stateful, div,
    img, prelude::*, px, relative, svg,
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

pub(super) fn register_fonts(cx: &App) {
    if let Err(error) = cx.text_system().add_fonts(vec![
        Cow::Borrowed(include_bytes!("../../../assets/brand/InstrumentSans.ttf")),
        Cow::Borrowed(include_bytes!(
            "../../../assets/brand/InstrumentSans-500.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../../assets/brand/InstrumentSans-600.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../../assets/brand/InstrumentSans-700.ttf"
        )),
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

#[derive(Clone, Copy)]
pub(super) enum MediaIcon {
    Microphone,
    MicrophoneOff,
    Play,
    Pause,
    Stop,
    Speaker,
    SpeakerOff,
    VolumeDown,
    VolumeUp,
}

impl MediaIcon {
    pub(super) fn microphone(muted: bool) -> Self {
        if muted {
            Self::MicrophoneOff
        } else {
            Self::Microphone
        }
    }

    pub(super) fn playback(playing: bool) -> Self {
        if playing { Self::Pause } else { Self::Play }
    }

    pub(super) fn render(
        self,
        button: gpui_base::Button,
        label: String,
        cx: &App,
    ) -> gpui_base::Button {
        let p = colors(cx);
        let bytes: &[u8] = match self {
            Self::Microphone => icon!("mic"),
            Self::MicrophoneOff => icon!("mic-off"),
            Self::Play => crate::companion::ui::icon("resume"),
            Self::Pause => crate::companion::ui::icon("pause"),
            Self::Stop => crate::companion::ui::icon("stop"),
            Self::Speaker => icon!("speaker"),
            Self::SpeakerOff => icon!("speaker-off"),
            Self::VolumeDown => icon!("minus"),
            Self::VolumeUp => icon!("plus"),
        };
        let color = match self {
            Self::MicrophoneOff | Self::SpeakerOff | Self::Stop => p.danger,
            _ => p.text,
        };
        button
            .accessibility_label(label.clone())
            .tooltip(move |_, cx| cx.new(|_| Tooltip(label.clone())).into())
            .flex()
            .items_center()
            .justify_center()
            .size(px(36.))
            .flex_shrink_0()
            .cursor_pointer()
            .rounded_md()
            .border_1()
            .border_color(p.border)
            .bg(p.surface)
            .hover(|style| style.bg(p.selected))
            .focus_visible(|style| style.border_2().border_color(p.text))
            .styles(|styles| {
                styles.disabled(|style| style.opacity(0.55).cursor_default().bg(p.surface))
            })
            .child(glyph(bytes, 19., color))
    }
}

pub(super) fn media_action<F>(
    id: impl Into<ElementId>,
    label: impl Into<String>,
    icon: MediaIcon,
    activate: F,
    cx: &mut Context<Reader>,
) -> gpui_base::Button
where
    F: Fn(&mut Reader, &mut Context<Reader>) + Clone + 'static,
{
    let label = label.into();
    icon.render(action(id, label.clone(), activate, cx), label, cx)
}

pub(super) fn labeled_media_action<F>(
    id: impl Into<ElementId>,
    label: &'static str,
    icon: MediaIcon,
    activate: F,
    cx: &mut Context<Reader>,
) -> gpui_base::Button
where
    F: Fn(&mut Reader, &mut Context<Reader>) + Clone + 'static,
{
    media_action(id, label, icon, activate, cx)
        .w_auto()
        .gap_2()
        .px_3()
        .text_sm()
        .child(label)
}

pub(super) fn heading(id: &'static str, text: impl Into<String>) -> Stateful<Div> {
    let text = text.into();
    div()
        .id(id)
        .role(Role::Heading)
        .aria_level(2)
        .aria_label(text.clone())
        .font_family(DISPLAY)
        .text_size(px(27.))
        .line_height(px(34.))
        .child(text)
}

pub(super) fn action<F>(
    id: impl Into<ElementId>,
    label: String,
    activate: F,
    cx: &mut Context<Reader>,
) -> gpui_base::Button
where
    F: Fn(&mut Reader, &mut Context<Reader>) + Clone + 'static,
{
    let reader = cx.weak_entity();
    gpui_base::Button::new(id)
        .accessibility_label(label)
        .block()
        .justify_start()
        .line_height(relative(1.3))
        .cursor_pointer()
        .on_click(move |_, _, cx| {
            let _ = reader.update(cx, |reader, cx| activate(reader, cx));
        })
}

/// Standard width tiers leave room for localized action labels to wrap.
pub(super) fn action_width(label: &str, secondary: bool) -> gpui::Pixels {
    px(match label.chars().count() {
        0..=6 if secondary => 80.,
        0..=10 => 112.,
        11..=17 => 160.,
        18..=25 => 216.,
        _ => 272.,
    })
}

pub(super) fn primary<F>(
    id: impl Into<ElementId>,
    label: String,
    activate: F,
    cx: &mut Context<Reader>,
) -> gpui_base::Button
where
    F: Fn(&mut Reader, &mut Context<Reader>) + Clone + 'static,
{
    let p = colors(cx);
    action(id, label.clone(), activate, cx)
        .flex()
        .min_h(px(36.))
        .w(action_width(&label, false))
        .min_w_0()
        .flex_shrink_0()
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
        .child(crate::controls::action_label(label))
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
            Self::Notes => l.text("notes"),
            Self::Transcript => l.text("workspace-transcript"),
            Self::Presentations => l.text("presentations"),
            Self::People => l.text("people"),
            Self::Details => l.text("details"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Destination {
    Today,
    Meetings,
    Agenda,
    Record,
    Settings,
}
impl Destination {
    fn title(self, l: Language) -> &'static str {
        match self {
            Self::Today => l.text("today"),
            Self::Meetings => l.text("meetings"),
            Self::Agenda => l.text("agenda"),
            Self::Record => l.text("new-recording"),
            Self::Settings => l.text("settings"),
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
    fn quick_microphone(&self, cx: &mut Context<Self>) -> Option<gpui_base::Button> {
        if self.recording.visible || !self.recording.has_recording_controls() {
            return None;
        }
        let progress = self.recording.active.as_ref()?.progress();
        let label =
            crate::recording_indicator::microphone_button(progress.microphone_muted, language(cx));
        Some(
            media_action(
                "quick-microphone",
                crate::menus::shortcut_label(label, "Shift+M"),
                MediaIcon::microphone(progress.microphone_muted),
                Reader::toggle_recording_microphone,
                cx,
            )
            .disabled(
                progress.microphone_mute_pending || self.recording.microphone_change.is_some(),
            ),
        )
    }

    pub(super) fn select_notebook_tab(&mut self, tab: NotebookTab, cx: &mut Context<Self>) {
        if self.notebook_tab == NotebookTab::People && tab != NotebookTab::People {
            self.leave_people();
        }
        self.exports_open = false;
        self.notebook_tab = tab;
        if tab == NotebookTab::People {
            self.enter_people(cx);
        } else if tab == NotebookTab::Transcript {
            self.load_spelling_hints(cx);
            self.find_saved_voices(cx);
        }
        cx.notify();
    }

    pub(super) fn prepare_navigation(&mut self, to: Destination, cx: &mut Context<Self>) -> bool {
        self.nav_menu_open = false;
        if self.settings_open {
            self.close_settings(cx);
            if self.settings_open {
                return false;
            }
        }
        if self.recording.visible && to != Destination::Record {
            self.leave_recording_page(cx);
            if self.recording.visible {
                return false;
            }
        }
        true
    }
    pub(super) fn navigate(&mut self, to: Destination, cx: &mut Context<Self>) {
        if !self.prepare_navigation(to, cx) {
            return;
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
            || (self.settings_open && !self.model_library.open && !self.recording.visible)
    }

    pub(super) fn mobile_navigation(
        &self,
        navigating: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let l = language(cx);
        let p = colors(cx);
        let bright = p.text;
        let can_navigate = self.workspace_navigation_available(navigating);
        let header = div()
            .flex()
            .flex_wrap()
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
                    let label = if self.recording.live_recording() {
                        l.text("return-to-recording")
                    } else {
                        Destination::Record.title(l)
                    };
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
                        .bg(p.accent)
                        .text_color(p.on_accent)
                        .text_sm()
                        .focus_visible(|s| s.border_1().border_color(bright))
                        .min_h(px(34.))
                        .max_w_full()
                        .child(glyph(Destination::Record.icon(), 15., p.on_accent))
                        .child(crate::controls::action_label(label)),
                    )
                },
            )
            .children(self.quick_microphone(cx))
            .when(can_navigate, |s| {
                s.child(
                    action(
                        "mobile-menu",
                        l.text("navigation-menu").into(),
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
                    .border_color(p.border)
                    .focus_visible(|s| s.border_color(bright))
                    .text_sm()
                    .min_h(px(34.))
                    .child(if self.nav_menu_open {
                        l.text("close-menu")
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
            .bg(p.sidebar)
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
                    .bg(if self.destination() == d {
                        p.selected
                    } else {
                        p.sidebar
                    })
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
        let p = colors(cx);
        let bright = p.text;
        let quiet = p.muted;
        let selected = p.selected;
        let can_navigate = self.workspace_navigation_available(navigating);
        let active = self.destination();
        let mut rail = div()
            .border_r_1()
            .border_color(p.border)
            .flex()
            .flex_col()
            .h_full()
            .flex_shrink_0()
            .w(px(if compact { 62. } else { 232. }))
            .px(px(if compact { 8. } else { 13. }))
            .pt_5()
            .pb_4()
            .bg(p.sidebar)
            .text_color(bright)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_1()
                    .mb_6()
                    .child(
                        action(
                            "toggle-rail",
                            l.text("navigation-menu").into(),
                            |r, c| {
                                r.rail_collapsed = !r.rail_collapsed;
                                c.notify()
                            },
                            cx,
                        )
                        .tooltip(move |_, c| {
                            c.new(|_| {
                                Tooltip(format!(
                                    "{}  {}",
                                    l.text("navigation-menu"),
                                    if cfg!(target_os = "macos") {
                                        "⇧⌘L"
                                    } else {
                                        "Ctrl+Shift+L"
                                    }
                                ))
                            })
                            .into()
                        })
                        .child(mark(28.)),
                    )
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
                let mut recent = div()
                    .id("rail-recent")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pt_4();
                if !compact && let Some(library) = &self.local_library {
                    for (i, (idx, item)) in library.recent().enumerate() {
                        if i == 0 {
                            recent = recent.child(
                                div()
                                    .px_2()
                                    .pb_1()
                                    .text_xs()
                                    .text_color(p.muted)
                                    .child(l.text("recent-meetings")),
                            );
                        }
                        let title = item.title.clone();
                        recent = recent.child(
                            action(
                                ("recent", idx),
                                title.clone(),
                                move |r, c| r.open_recent_session(idx, c),
                                cx,
                            )
                            .disabled(!can_navigate)
                            .w_full()
                            .text_sm()
                            .text_color(p.muted)
                            .px_2()
                            .py_2()
                            .rounded_md()
                            .hover(|s| s.bg(p.selected))
                            .focus_visible(|s| s.border_1().border_color(p.accent))
                            .child(div().truncate().child(title)),
                        );
                    }
                }
                rail = rail.child(recent);
                if !compact && self.app_updates.new_version() {
                    let label = l.text(if self.app_updates.staged() {
                        "app-restart-ready"
                    } else {
                        "app-update-ready"
                    });
                    rail = rail.child(
                        action("rail-app-update", label.into(), Reader::open_downloads, cx)
                            .disabled(!can_navigate)
                            .text_sm()
                            .text_color(p.accent)
                            .font_weight(FontWeight::MEDIUM)
                            .px_2()
                            .py_2()
                            .rounded_md()
                            .hover(|s| s.bg(p.selected))
                            .child(label),
                    );
                }
            }
            let is_record = d == Destination::Record;
            let label = if is_record && self.recording.live_recording() {
                l.text("return-to-recording")
            } else {
                d.title(l)
            };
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
                        p.on_accent
                    } else if current {
                        bright
                    } else {
                        quiet
                    },
                ))
                .when(!compact, |s| s.child(div().flex_1().min_w_0().child(label)));
            if is_record && let Some(mic) = self.quick_microphone(cx) {
                rail = rail.child(div().flex().justify_center().mb_1().child(mic));
            }
            if available {
                rail = rail.child(
                    action(
                        ("workspace-nav", i),
                        label.into(),
                        move |r, c| r.navigate(d, c),
                        cx,
                    )
                    .when(current, |control| {
                        control.aria_description(l.text("current-page"))
                    })
                    .tooltip(move |_, cx| cx.new(|_| Tooltip(label.into())).into())
                    .rounded_md()
                    .py_2()
                    .px_2()
                    .mb(px(if is_record { 18. } else { 3. }))
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .bg(if is_record {
                        p.accent
                    } else if current {
                        p.selected
                    } else {
                        p.sidebar
                    })
                    .text_color(if is_record {
                        p.on_accent
                    } else if current {
                        bright
                    } else {
                        quiet
                    })
                    .hover(move |s| s.bg(if is_record { p.accent_hover } else { selected }))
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
                        .text_color(p.muted)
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
                .when(!compact, |s| s.child(l.text("on-this-device"))),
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
                    .format(l.text("b-d-y"))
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
            meta.push(l.text("recovered-recording").into());
        }
        let recover = self.local_path.is_some()
            && !book.audio.is_empty()
            && !book
                .transcript
                .iter()
                .any(|r| !r.marker && !r.text.trim().is_empty());
        let mut tabs = div()
            .id("notebook-tabs")
            .role(Role::TabList)
            .aria_label(l.text("meeting-views"))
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
            .when(tab == NotebookTab::Transcript, |s| {
                s.tooltip(move |_, c| {
                    c.new(|_| {
                        Tooltip(format!(
                            "{label}  {}",
                            if cfg!(target_os = "macos") {
                                "⇧⌘T"
                            } else {
                                "Ctrl+Shift+T"
                            }
                        ))
                    })
                    .into()
                })
            })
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
            .when(!narrow, |s| {
                s.child(glyph(
                    match tab {
                        NotebookTab::Notes => icon!("notes"),
                        NotebookTab::Transcript => icon!("transcript"),
                        NotebookTab::Presentations => icon!("slides"),
                        NotebookTab::People => icon!("people"),
                        NotebookTab::Details => icon!("details"),
                    },
                    16.,
                    if selected { p.accent } else { p.muted },
                ))
            })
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
                            .when(narrow, |s| s.text_size(px(22.)).line_height(px(32.))),
                    )
                    .when(
                        !self.editing_notebook()
                            && (!narrow || self.notebook_tab == NotebookTab::Notes),
                        |s| {
                            if recover {
                                return s.child(primary(
                                    "recover-audio",
                                    l.text("listen-to-the-recording").into(),
                                    Self::toggle_playback,
                                    cx,
                                ));
                            }
                            s.child(primary(
                                "share-minutes",
                                l.text("share-export-menu").into(),
                                |r, c| {
                                    if r.local_path.is_some() || r.snapshot.is_some() {
                                        r.exports_open = !r.exports_open;
                                        c.notify()
                                    } else {
                                        r.share_minutes(c)
                                    }
                                },
                                cx,
                            ))
                        },
                    ),
            )
            .when(
                !self.editing_notebook()
                    && (self.exports_open || recover)
                    && (self.local_path.is_some() || self.snapshot.is_some()),
                |s| {
                    s.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(crate::button(
                                "notebook-share-notes",
                                l.text("share-minutes").into(),
                                Self::share_minutes,
                                cx,
                            ))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(p.muted)
                                    .child(l.text("file-exports-label")),
                            )
                            .child(crate::button(
                                "notebook-export-transcript",
                                l.text("export-transcript").into(),
                                Self::show_transcript_export,
                                cx,
                            ))
                            .when_else(
                                book.audio.is_empty(),
                                |s| {
                                    s.child(
                                        div()
                                            .text_sm()
                                            .text_color(p.muted)
                                            .child(l.text("no-audio-was-retained")),
                                    )
                                },
                                |s| {
                                    s.child(crate::button(
                                        "notebook-export-audio",
                                        l.text("export-audio").into(),
                                        Self::show_audio_export,
                                        cx,
                                    ))
                                    .child(crate::button(
                                        "playback-outputs",
                                        l.text("playback-outputs").into(),
                                        Self::choose_playback_output,
                                        cx,
                                    ))
                                },
                            )
                            .child(crate::button(
                                "notebook-export-archive",
                                l.text("full-archive-warning").into(),
                                Self::show_archive_export,
                                cx,
                            )),
                    )
                },
            )
            .when(
                self.recap_source.is_some() && self.notebook_tab == NotebookTab::Transcript,
                |s| {
                    s.child(crate::button(
                        "return-recap",
                        l.text("return-recap").into(),
                        |r, c| {
                            r.recap_open = true;
                            if let Some(focus) = r
                                .overview_preview
                                .as_ref()
                                .and_then(|p| p.source_focus.get(r.recap_source?))
                                .cloned()
                            {
                                r.focus_source = Some(focus);
                            }
                            r.select_notebook_tab(NotebookTab::Notes, c);
                        },
                        cx,
                    ))
                },
            )
            .when_some(
                self.playback_outputs
                    .as_ref()
                    .filter(|_| !book.audio.is_empty()),
                |s, outputs| {
                    let label = l.text("playback-outputs");
                    let mut items = vec![(None, l.text("system-default").into(), true)];
                    items.extend(
                        outputs
                            .iter()
                            .map(|(name, id)| (Some(id.clone()), name.clone().into(), true)),
                    );
                    let options = crate::controls::field(
                        label,
                        crate::controls::select(
                            "playback-output",
                            label,
                            Some(
                                self.playback
                                    .as_ref()
                                    .and_then(|playback| playback.output_device()),
                            ),
                            items,
                            None,
                            Reader::select_playback_output,
                            cx,
                        ),
                    );
                    s.child(options)
                },
            )
            .when(
                !meta.is_empty() && (!narrow || self.notebook_tab == NotebookTab::Notes),
                |s| s.child(crate::controls::metadata(meta, cx)),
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
            .max_w(px(720.))
            .line_height(px(24.))
            .text_size(px(15.))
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
                            .child(l.text("private-notes")),
                    )
                    .when(self.local_path.is_some(), |s| {
                        s.child(super::button(
                            "notes-edit",
                            l.text("edit-notes").into(),
                            Self::open_notes_editor,
                            cx,
                        ))
                    }),
            )
            .child(if book.notes.trim().is_empty() {
                div().text_color(p.muted).child(l.text("no-notes-yet"))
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
        wide: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let l = language(cx);
        let p = colors(cx);
        let note = self.private_notes(book, cx).into_any_element();
        let title_suggestion = self.render_title_suggestion(cx);
        let mut overview = div()
            .id("notebook-overview")
            .track_scroll(&self.overview_scroll)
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
                    l.text("review-1-speaker-name").to_owned()
                } else {
                    l.message("review-speaker-names", &[("count", (count).to_string())])
                };
                panel.child(super::button(
                    "review-meeting-names",
                    label,
                    |reader, cx| reader.select_notebook_tab(NotebookTab::People, cx),
                    cx,
                ))
            })
            .children(self.overview_highlights(cx))
            .when(self.shared_revision.is_some(), |panel| {
                panel.child(crate::sharing::render_revision_feedback(self, cx))
            });
        let mut follow = div().w_full().flex().flex_wrap().gap_2();
        follow = follow.child(super::button(
            "open-questions",
            l.text("ask-a-question").into(),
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
                l.text("less")
            } else {
                l.text("more")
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
                l.text("summary-options").into(),
                Self::show_summary,
                cx,
            ));
        }
        if more_open && self.local_path.is_some() {
            follow = follow
                .child(super::button(
                    "notebook-moments",
                    l.text("actions-and-decisions").into(),
                    Self::show_notebook_moments,
                    cx,
                ))
                .child(super::button(
                    "notebook-recap",
                    l.text("draft-a-recap").into(),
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
                        .child(l.text("work-with-this-meeting")),
                )
                .child(follow),
        );
        if let Some(slide) = book.slides.first() {
            let title = l.text("presented-in-this-meeting");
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
            let playing = self
                .playback
                .as_ref()
                .is_some_and(|audio| audio.is_playing());
            let audio = if playing {
                l.text("pause-audio")
            } else {
                l.text("listen-to-the-recording")
            };
            overview = overview.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(labeled_media_action(
                        "overview-listen",
                        audio,
                        MediaIcon::playback(playing),
                        Self::toggle_playback,
                        cx,
                    ))
                    .child(crate::secondary_button(
                        "overview-output",
                        l.text("playback-outputs").into(),
                        Self::choose_playback_output,
                        cx,
                    )),
            );
        }
        let notes = div()
            .id("original-notes")
            .track_scroll(&self.original_scroll)
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .pt_2()
            .child(note);
        let mut layout = div().flex().flex_1().min_h_0().gap_4();
        if wide {
            layout = layout
                .child(notes)
                .child(div().w(px(1.)).bg(p.border))
                .child(overview.min_w_0());
        } else {
            layout = layout.flex_col().child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        super::button(
                            "show-original",
                            l.text("private-notes").into(),
                            |r, c| {
                                r.recap_open = false;
                                c.notify()
                            },
                            cx,
                        )
                        .aria_selected(!self.recap_open)
                        .when(!self.recap_open, |s| s.bg(p.selected)),
                    )
                    .child(
                        super::button(
                            "show-recap",
                            l.text("companion-summary").into(),
                            |r, c| {
                                r.recap_open = true;
                                c.notify()
                            },
                            cx,
                        )
                        .aria_selected(self.recap_open)
                        .when(self.recap_open, |s| s.bg(p.selected)),
                    ),
            );
            layout = if self.recap_open {
                layout.child(overview)
            } else {
                layout.child(notes)
            };
        }
        layout
    }
    pub(super) fn focus_transcript_row(&mut self, index: usize, cx: &mut Context<Self>) {
        self.select_notebook_tab(NotebookTab::Transcript, cx);
        self.select(index, cx);
    }
}
