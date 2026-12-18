use super::*;
use gpui::{Menu, MenuItem as Item, OsAction};
use workspace::Destination;
#[derive(Clone, Copy, Debug, PartialEq, gpui::Action)]
#[action(no_json)]
pub(super) enum Command {
    About,
    Settings,
    Updates,
    Record,
    Import,
    Export,
    Today,
    Library,
    Agenda,
    Stop,
    Companion,
    Minimize,
    Fullscreen,
    Guide,
    Diagnostics,
    #[cfg(target_os = "macos")]
    HideOthers,
    #[cfg(target_os = "macos")]
    ShowAll,
}
use Command::*;
#[cfg(target_os = "macos")]
pub(super) type MenuState = (
    appearance::Language,
    Option<sonafolio_recorder::Phase>,
    Option<bool>,
    bool,
    bool,
    bool,
    bool,
);
actions!(sonafolio, [QuitApp]);
pub(super) fn shortcut_label(label: &str, keys: &str) -> String {
    let modifier = if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl"
    };
    format!("{label}  ({modifier}+{keys})")
}

pub(super) fn bind(cx: &mut App) {
    cx.bind_keys(bindings(cfg!(target_os = "macos")));
}

fn bindings(mac: bool) -> Vec<KeyBinding> {
    let digits = if mac {
        ["cmd-1", "cmd-2", "cmd-3", "cmd-4", "cmd-5"]
    } else {
        ["ctrl-1", "ctrl-2", "ctrl-3", "ctrl-4", "ctrl-5"]
    };
    let mut keys = Vec::new();
    for (key, cmd) in digits.into_iter().zip([Today, Agenda, Library]) {
        keys.push(KeyBinding::new(key, cmd, Some("Notebook")));
    }
    for (i, key) in digits.into_iter().enumerate() {
        keys.push(KeyBinding::new(
            key,
            companion::SelectTab(i),
            Some("MeetingCompanion"),
        ));
    }
    let recording = Some("RecordingControls || MeetingCompanion");
    keys.extend([
        KeyBinding::new(
            if mac { "cmd-shift-p" } else { "ctrl-shift-p" },
            PauseCapture,
            recording,
        ),
        KeyBinding::new("f1", Guide, None),
        KeyBinding::new(
            if mac { "cmd-shift-i" } else { "ctrl-shift-i" },
            Import,
            Some("Notebook"),
        ),
        KeyBinding::new(
            if mac { "cmd-shift-e" } else { "ctrl-shift-e" },
            Export,
            Some("Notebook"),
        ),
        KeyBinding::new(
            if mac { "cmd-shift-k" } else { "ctrl-shift-k" },
            Companion,
            Some("Notebook"),
        ),
        KeyBinding::new(
            if mac { "cmd-shift-r" } else { "ctrl-shift-r" },
            Stop,
            recording,
        ),
        KeyBinding::new(
            if mac { "cmd-shift-a" } else { "alt-a" },
            ToggleRecordingMicrophone,
            recording,
        ),
        KeyBinding::new(
            if mac { "cmd-d" } else { "ctrl-d" },
            ToggleRecordingMicrophone,
            Some("(RecordingControls || MeetingCompanion) && !TextInput && !MultilineTextInput"),
        ),
        KeyBinding::new(
            if mac { "cmd-shift-m" } else { "ctrl-shift-m" },
            ToggleRecordingMicrophone,
            recording,
        ),
        KeyBinding::new(if mac { "cmd-," } else { "ctrl-," }, Settings, None),
        KeyBinding::new(if mac { "cmd-q" } else { "ctrl-q" }, QuitApp, None),
        KeyBinding::new(
            if mac { "cmd-n" } else { "ctrl-n" },
            Record,
            Some("Notebook"),
        ),
        KeyBinding::new(if mac { "cmd-m" } else { "ctrl-m" }, Minimize, None),
        KeyBinding::new(if mac { "ctrl-cmd-f" } else { "f11" }, Fullscreen, None),
    ]);
    keys
}
impl Reader {
    fn menu_blocked(&self) -> bool {
        self.onboarding.is_some()
            || self.loading
            || self.trash_target.is_some()
            || self.editing_notebook()
            || self.editing_collection()
            || self.export_dialog.is_some()
    }
    pub(super) fn menu_command(&mut self, cmd: &Command, w: &mut Window, c: &mut Context<Self>) {
        match cmd {
            About => {
                drop(w.prompt(
                    gpui::PromptLevel::Info,
                    "Sonafolio",
                    Some(env!("CARGO_PKG_VERSION")),
                    &["OK"],
                    c,
                ));
            }
            #[cfg(target_os = "macos")]
            HideOthers => c.hide_other_apps(),
            #[cfg(target_os = "macos")]
            ShowAll => c.unhide_other_apps(),
            Guide => c.open_url("https://sonafolio.acourtiol.com/docs/user-guide/"),
            Minimize => w.minimize_window(),
            Fullscreen => w.toggle_fullscreen(),
            Stop => {
                if self.recording.has_recording_controls() {
                    self.stop_recording(c)
                }
            }
            Companion if !self.chrome_owns_recording() => self.open_companion(c),
            Companion => {}
            _ if self.menu_blocked() => {}
            Settings => {
                if !self.settings_open {
                    self.navigate(Destination::Settings, c)
                }
            }
            Updates => {
                self.open_downloads(c);
                self.check_official_release(c);
            }
            Today => self.navigate(Destination::Today, c),
            Agenda => self.navigate(Destination::Agenda, c),
            Library => self.open_meetings(c),
            Record => self.navigate(Destination::Record, c),
            Import if self.recording.busy_with_audio() => {}
            Export if self.notebook.is_none() => {}
            Import => self.show_import_setup(c),
            Export => self.show_export(c),
            Diagnostics => {
                if !self.settings_open {
                    self.navigate(Destination::Settings, c)
                }
                self.select_settings_section(settings::Section::Library, c);
            }
        }
    }
    fn menus(&self, c: &App) -> Vec<Menu> {
        use text_entry::multiline as edit;
        let l = language(c);
        let t = |k| l.text(k);
        let blocked = self.menu_blocked();
        let item = |k, cmd: Command| {
            Item::action(t(k), cmd).disabled(
                blocked
                    && matches!(
                        cmd,
                        Settings
                            | Updates
                            | Today
                            | Agenda
                            | Library
                            | Diagnostics
                            | Record
                            | Import
                            | Export
                    ),
            )
        };
        let active = self.recording.has_recording_controls();
        let muted = self.recording.microphone_for_meeting_reminder();
        let paused = self
            .recording
            .active
            .as_ref()
            .is_some_and(|r| r.progress().phase == sonafolio_recorder::Phase::Paused);
        let mut app = vec![item("menu-about", About), item("settings", Settings)];
        if sonafolio_app_updates::official_release_supported() {
            app.push(item("app-updates", Updates))
        }
        #[cfg(target_os = "macos")]
        app.extend([
            Item::os_submenu(t("menu-services"), gpui::SystemMenuType::Services),
            Item::action(t("menu-hide"), HideSonafolio),
            item("menu-others", HideOthers),
            item("menu-show", ShowAll),
        ]);
        app.push(Item::action(t("tray-quit-sonafolio"), QuitApp));
        vec![
            Menu::new("Sonafolio").items(app),
            Menu::new(t("menu-file")).items([
                item("new-recording", Record),
                item("menu-import", Import).disabled(blocked || self.recording.busy_with_audio()),
                item("menu-export", Export).disabled(blocked || self.notebook.is_none()),
            ]),
            Menu::new(t("menu-edit")).items([
                Item::os_action(t("menu-undo"), edit::Undo, OsAction::Undo),
                Item::os_action(t("menu-redo"), edit::Redo, OsAction::Redo),
                Item::os_action(t("menu-cut"), text_entry::Cut, OsAction::Cut),
                Item::os_action(t("menu-copy"), text_entry::Copy, OsAction::Copy),
                Item::os_action(t("menu-paste"), text_entry::Paste, OsAction::Paste),
                Item::os_action(t("menu-all"), text_entry::SelectAll, OsAction::SelectAll),
                Item::action(t("find"), OpenTranscriptFind),
            ]),
            Menu::new(t("menu-view")).items([
                item("today", Today),
                item("agenda", Agenda),
                item("meetings", Library),
                Item::action(t("menu-sidebar"), ToggleRail),
                Item::action(t("menu-transcript"), ToggleTranscript),
            ]),
            Menu::new(t("menu-recording")).items([
                item("tray-start-recording", Record)
                    .disabled(blocked || self.recording.busy_with_audio()),
                Item::action(
                    t(if paused {
                        "tray-resume-recording"
                    } else {
                        "tray-pause-recording"
                    }),
                    PauseCapture,
                )
                .disabled(!active),
                Item::action(
                    recording_indicator::microphone_button(muted.unwrap_or(false), l),
                    ToggleRecordingMicrophone,
                )
                .disabled(muted.is_none()),
                item("tray-stop-recording", Stop).disabled(!active),
            ]),
            Menu::new(t("menu-window")).items([
                item("companion-title", Companion).disabled(self.chrome_owns_recording()),
                item("menu-minimize", Minimize),
                item("menu-fullscreen", Fullscreen),
            ]),
            Menu::new(t("menu-help")).items([
                item("menu-guide", Guide),
                item("menu-diagnostics", Diagnostics),
            ]),
        ]
    }

    #[cfg(target_os = "macos")]
    pub(super) fn sync_menus(&mut self, c: &mut Context<Self>) {
        let key = (
            language(c),
            self.recording.active.as_ref().map(|r| r.progress().phase),
            self.recording.microphone_for_meeting_reminder(),
            self.recording.busy_with_audio(),
            self.notebook.is_some(),
            self.chrome_owns_recording(),
            self.menu_blocked(),
        );
        if self.menu_state != Some(key) {
            self.menu_state = Some(key);
            c.set_menus(self.menus(c));
        }
    }
    pub(super) fn menu_bar(
        &self,
        window: &Window,
        c: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        if cfg!(target_os = "macos") {
            return None;
        }
        let p = colors(c);
        let mut bar = gpui_base::Toolbar::new("app-menu")
            .flex()
            .flex_wrap()
            .border_b_1()
            .border_color(p.border);
        for (i, menu) in self.menus(c).into_iter().enumerate() {
            let focus = window.focused(c);
            // Resolve shortcuts while focus is still in the underlying workspace.
            let shortcuts: Vec<_> = menu
                .items
                .iter()
                .map(|item| match item {
                    Item::Action { action, .. } => window
                        .highest_precedence_binding_for_action(action.as_ref())
                        .map(|binding| {
                            binding
                                .keystrokes()
                                .iter()
                                .map(|key| key.display(c.platform_info().os).to_string())
                                .collect::<Vec<_>>()
                                .join(" ")
                        }),
                    _ => None,
                })
                .collect();
            bar = bar.child(
                gpui_base::Popover::new(("menu", i))
                    .trigger_with(move |_, _, _| {
                        gpui_base::Button::new(("menu-title", i))
                            .accessibility_label(menu.name.clone())
                            .px_2()
                            .py_1()
                            .text_sm()
                            .hover(|s| s.bg(p.selected))
                            .child(menu.name)
                            .into_any_element()
                    })
                    .content(move |_, _, cx| {
                        let mut panel = div()
                            .flex()
                            .flex_col()
                            .p_1()
                            .min_w(px(185.))
                            .bg(p.surface)
                            .border_1()
                            .border_color(p.border)
                            .rounded_md()
                            .shadow_md();
                        for (j, entry) in menu.items.into_iter().enumerate() {
                            if let Item::Action {
                                name,
                                action,
                                disabled,
                                ..
                            } = entry
                            {
                                let target = focus.clone();
                                panel = panel.child(
                                    gpui_base::Button::new(("command", j))
                                        .accessibility_label(name.clone())
                                        .disabled(disabled)
                                        .px_3()
                                        .py_2()
                                        .text_sm()
                                        .text_color(if disabled { p.muted } else { p.text })
                                        .hover(|s| s.bg(p.selected))
                                        .focus_visible(|s| s.bg(p.selected))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_3()
                                        .child(name)
                                        .when_some(shortcuts[j].clone(), |b, shortcut| {
                                            b.child(
                                                div().text_xs().text_color(p.muted).child(shortcut),
                                            )
                                        })
                                        .on_click(cx.listener(move |state, _, w, c| {
                                            state.dismiss(w, c);
                                            if let Some(handle) = &target {
                                                w.focus(handle, c);
                                            }
                                            w.dispatch_action(action.boxed_clone(), c);
                                        })),
                                );
                            }
                        }
                        panel
                    }),
            );
        }
        Some(bar.into_any_element())
    }
}

#[test]
fn shortcuts_resolve_in_the_intended_windows() {
    for mac in [true, false] {
        let keys = bindings(mac);
        let matches = |context: &str| {
            let contexts = [gpui::KeyContext::parse(context).unwrap()];
            keys.iter()
                .filter(|key| key.predicate().is_none_or(|p| p.eval(&contexts)))
                .filter(|key| key.action().as_any().is::<ToggleRecordingMicrophone>())
                .count()
        };
        assert_eq!(matches("Notebook"), 0);
        assert_eq!(matches("Notebook RecordingControls"), 3);
        assert_eq!(matches("MeetingCompanion"), 3);
    }
}
