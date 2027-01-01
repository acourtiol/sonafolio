use super::*;
use gpui::{Menu, MenuItem as Item, OsAction};
use workspace::Destination;
#[derive(Clone, Copy, Debug, PartialEq, gpui::Action)]
#[action(no_json)]
pub(super) enum Command {
    #[cfg(windows)]
    ApplicationMenu,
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
pub(super) type MenuState = (
    appearance::Language,
    Option<sonafolio_recorder::Phase>,
    Option<bool>,
    bool,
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
    #[cfg(windows)]
    if !mac {
        keys.push(KeyBinding::new("f10", ApplicationMenu, Some("Notebook")));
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

#[cfg(any(test, windows))]
fn native_label(name: &str, action: &dyn gpui::Action, keys: &[KeyBinding]) -> String {
    // Win32 treats '&' as a mnemonic marker and a tab as a shortcut column.
    let mut label = name.replace('&', "&&");
    if let Some(binding) = keys
        .iter()
        .find(|binding| binding.action().partial_eq(action))
    {
        label.push('\t');
        label.push_str(&shortcut(binding));
    }
    label
}

fn shortcut(binding: &KeyBinding) -> String {
    let mut label = String::new();
    for (index, key) in binding.keystrokes().iter().enumerate() {
        if index != 0 {
            label.push(' ');
        }
        let m = key.modifiers();
        for (active, prefix) in [
            (m.control, "Ctrl+"),
            (m.alt, "Alt+"),
            (m.shift, "Shift+"),
            (m.platform, "Win+"),
        ] {
            if active {
                label.push_str(prefix);
            }
        }
        label.push_str(&key.key().to_uppercase());
    }
    label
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
            #[cfg(windows)]
            ApplicationMenu => self.open_application_menu(gpui::point(px(16.), px(50.)), w, c),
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
        let file = vec![
            item("new-recording", Record),
            item("menu-import", Import).disabled(blocked || self.recording.busy_with_audio()),
            item("menu-export", Export).disabled(blocked || self.notebook.is_none()),
        ];
        #[cfg(target_os = "macos")]
        let mut app = vec![item("menu-about", About), item("settings", Settings)];
        #[cfg(not(target_os = "macos"))]
        let mut app = {
            let mut entries = file;
            entries.extend([Item::separator(), item("settings", Settings)]);
            entries
        };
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
        #[cfg(not(target_os = "macos"))]
        let file = app;
        let help = vec![
            #[cfg(not(target_os = "macos"))]
            item("menu-about", About),
            item("menu-guide", Guide),
            item("menu-diagnostics", Diagnostics),
        ];
        vec![
            #[cfg(target_os = "macos")]
            Menu::new("Sonafolio").items(app),
            Menu::new(t("menu-file")).items(file),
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
            Menu::new(t("menu-help")).items(help),
        ]
    }

    pub(super) fn sync_menus(&mut self, c: &mut Context<Self>) {
        let key = (
            language(c),
            self.recording.active.as_ref().map(|r| r.progress().phase),
            self.recording.microphone_for_meeting_reminder(),
            self.recording.busy_with_audio(),
            self.notebook.is_some(),
            self.chrome_owns_recording(),
            self.menu_blocked(),
            self.quit_after_saving,
        );
        if self.menu_state != Some(key) {
            #[cfg(windows)]
            if self.native_menu_failure == Some(key) {
                return;
            }
            #[cfg(target_os = "macos")]
            {
                c.set_menus(self.menus(c));
                self.menu_state = Some(key);
            }
            #[cfg(windows)]
            {
                let menus = self.menus(c);
                let result = if let Some(menu) = &mut self.native_menu {
                    menu.update(menus, self.quit_after_saving)
                } else {
                    NativeMenu::new(menus, self.quit_after_saving, c.focus_handle())
                        .map(|menu| self.native_menu = Some(menu))
                };
                match result {
                    Ok(()) => {
                        self.menu_state = Some(key);
                        self.native_menu_failure = None;
                    }
                    Err(error) => {
                        self.native_menu_failure = Some(key);
                        eprintln!("Could not create the native application menu: {error}");
                    }
                }
            }
            #[cfg(not(any(target_os = "macos", windows)))]
            {
                self.menu_state = Some(key);
            }
        }
    }
    pub(super) fn application_menu_button(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        #[cfg(not(windows))]
        {
            let _ = cx;
            None
        }
        #[cfg(windows)]
        {
            let menu = self.native_menu.as_ref()?;
            let label = language(cx).text("application-menu");
            let p = colors(cx);
            let mut dots = div().flex().gap(px(3.)).items_center();
            for _ in 0..3 {
                dots = dots.child(div().size(px(3.)).rounded_full().bg(p.text));
            }
            Some(
                gpui_base::Button::new("application-menu")
                    .track_focus(&menu.trigger)
                    .accessibility_label(label)
                    .tooltip(move |_, cx| cx.new(|_| workspace::Tooltip(label.into())).into())
                    .size(px(30.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .hover(|s| s.bg(p.selected))
                    .focus_visible(|s| s.border_1().border_color(p.text))
                    .child(dots)
                    .on_click(cx.listener(|reader, event: &gpui::ClickEvent, window, cx| {
                        reader.open_application_menu(event.position(), window, cx);
                    }))
                    .into_any_element(),
            )
        }
    }

    #[cfg(windows)]
    fn open_application_menu(
        &self,
        point: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use tray_icon::menu::ContextMenu;
        let Some(menu) = self.native_menu.as_ref() else {
            return;
        };
        let popup = menu.popup.clone();
        let handle = window.window_handle();
        if menu.trigger.is_focused(window)
            && let Some(previous) = menu.previous.as_ref().and_then(|handle| handle.upgrade())
        {
            window.focus(&previous, cx);
        }
        let position = tray_icon::dpi::LogicalPosition::new(f32::from(point.x), f32::from(point.y));
        // TrackPopupMenu pumps messages, including GPUI foreground tasks.
        // Release the App borrow before entering that nested event loop.
        cx.spawn(async move |_, cx| {
            let Ok(Ok(hwnd)) = cx.update_window(handle, |_, window, _| NativeMenu::hwnd(window))
            else {
                return;
            };
            // SAFETY: the foreground task just resolved this live HWND
            // and does not yield before passing it to the native menu.
            unsafe { popup.show_context_menu_for_hwnd(hwnd, Some(position.into())) };
        })
        .detach();
    }

    pub(super) fn menu_bar(
        &self,
        window: &Window,
        c: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        #[cfg(windows)]
        if self.native_menu.is_some() {
            return None;
        }
        if cfg!(target_os = "macos") || self.onboarding.is_some() {
            return None;
        }
        let p = colors(c);
        let mut bar = gpui_base::Toolbar::new("app-menu")
            .aria_label(language(c).text("application-menu"))
            .flex_shrink_0()
            .px_2()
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
                        .map(|binding| shortcut(&binding)),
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

#[cfg(windows)]
pub(super) struct NativeMenu {
    trigger: gpui::FocusHandle,
    previous: Option<gpui::WeakFocusHandle>,
    popup: tray_icon::menu::Menu,
    submenus: Vec<tray_icon::menu::Submenu>,
    entries: Vec<Vec<Option<tray_icon::menu::MenuItem>>>,
    actions: Vec<Box<dyn gpui::Action>>,
}

#[cfg(windows)]
impl NativeMenu {
    pub(super) fn remember_focus(&mut self, window: &Window, cx: &App) {
        if !self.trigger.is_focused(window) {
            self.previous = window.focused(cx).map(|handle| handle.downgrade());
        }
    }

    fn new(menus: Vec<Menu>, quitting: bool, trigger: gpui::FocusHandle) -> Result<Self, String> {
        use tray_icon::menu::{Menu as Native, MenuItem, Submenu};
        let native = Native::new();
        let keys = bindings(false);
        let mut submenus = Vec::new();
        let mut entries = Vec::new();
        let mut actions = Vec::new();
        for configured in menus {
            let submenu = Submenu::new(configured.name, true);
            let mut submenu_entries = Vec::new();
            for entry in configured.items {
                match entry {
                    Item::Action {
                        name,
                        action,
                        disabled,
                        ..
                    } => {
                        let id = native_menu_id(actions.len());
                        let label = native_label(&name, action.as_ref(), &keys);
                        let item = MenuItem::with_id(&id, label, !disabled && !quitting, None);
                        submenu.append(&item).map_err(|error| error.to_string())?;
                        submenu_entries.push(Some(item));
                        actions.push(action);
                    }
                    Item::Separator => {
                        let separator = tray_icon::menu::PredefinedMenuItem::separator();
                        submenu
                            .append(&separator)
                            .map_err(|error| error.to_string())?;
                        submenu_entries.push(None);
                    }
                    _ => {}
                }
            }
            native.append(&submenu).map_err(|error| error.to_string())?;
            submenus.push(submenu);
            entries.push(submenu_entries);
        }
        Ok(Self {
            trigger,
            previous: None,
            popup: native,
            submenus,
            entries,
            actions,
        })
    }

    fn hwnd(window: &Window) -> Result<isize, String> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let raw = HasWindowHandle::window_handle(window).map_err(|error| error.to_string())?;
        match raw.as_raw() {
            RawWindowHandle::Win32(handle) => Ok(handle.hwnd.get() as isize),
            _ => Err("GPUI did not provide a Win32 window handle".into()),
        }
    }

    fn update(&mut self, menus: Vec<Menu>, quitting: bool) -> Result<(), String> {
        if menus.len() != self.submenus.len() || menus.len() != self.entries.len() {
            return Err("native menu structure changed".into());
        }
        for (configured, native_entries) in menus.iter().zip(&self.entries) {
            if configured.items.len() != native_entries.len()
                || configured
                    .items
                    .iter()
                    .zip(native_entries)
                    .any(|(entry, native_entry)| {
                        !matches!(
                            (entry, native_entry),
                            (Item::Action { .. }, Some(_)) | (Item::Separator, None)
                        )
                    })
            {
                return Err("native menu item structure changed".into());
            }
        }
        let keys = bindings(false);
        let mut action_index = 0;
        for (index, configured) in menus.into_iter().enumerate() {
            let submenu = &self.submenus[index];
            let configured_entries = configured.items;
            submenu.set_text(configured.name);
            for (entry, native_entry) in configured_entries.into_iter().zip(&self.entries[index]) {
                match (entry, native_entry) {
                    (
                        Item::Action {
                            name,
                            action,
                            disabled,
                            ..
                        },
                        Some(native_item),
                    ) => {
                        let label = native_label(&name, action.as_ref(), &keys);
                        native_item.set_text(label);
                        native_item.set_enabled(!disabled && !quitting);
                        self.actions[action_index] = action;
                        action_index += 1;
                    }
                    (Item::Separator, None) => {}
                    _ => unreachable!("native menu shape was checked before updating"),
                }
            }
        }
        if action_index != self.actions.len() {
            return Err("native menu action count changed".into());
        }
        Ok(())
    }

    pub(super) fn action(&self, index: usize) -> Option<Box<dyn gpui::Action>> {
        self.actions.get(index).map(|action| action.boxed_clone())
    }
}

#[cfg(windows)]
fn native_menu_id(index: usize) -> String {
    format!("sonafolio.native.{index}")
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

#[test]
fn native_shortcut_labels_use_bindings_even_without_active_key_context() {
    let keys = bindings(false);
    assert_eq!(native_label("Record", &Record, &keys), "Record\tCtrl+N");
    assert_eq!(
        native_label("Import", &Import, &keys),
        "Import\tCtrl+Shift+I"
    );
    assert_eq!(native_label("Stop", &Stop, &keys), "Stop\tCtrl+Shift+R");
    assert_eq!(native_label("A & B", &About, &keys), "A && B");
}
