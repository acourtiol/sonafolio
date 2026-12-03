use crate::{
    Reader,
    appearance::{Language, colors, language},
    button,
    meeting_mute::MeetingMuteReminder,
    recording_indicator_native, timestamp,
};
use gpui::{
    AccessibleAction, App, Bounds, Context, DisplayId, MouseButton, Pixels, Point, Role, Size,
    WeakEntity, Window, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, point,
    prelude::*, px, relative, rgb, size,
};
use localscribe_recorder::{Caption, CaptionSource, CaptionStatus, Phase, Progress, Recording};
use serde::{Deserialize, Serialize};
use std::io;

const WIDTH: f32 = 404.;
const COMPACT_WIDTH: f32 = 444.;
const MARGIN: f32 = 18.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Floating,
    Compact,
}

pub(super) fn supports_compact_console() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct IndicatorSettings {
    pub enabled: bool,
    pub show_level_meter: bool,
    pub show_session_name: bool,
    pub exclude_from_capture: bool,
    pub compact_on_start: bool,
    position: Option<IndicatorPosition>,
    compact_position: Option<IndicatorPosition>,
}

impl Default for IndicatorSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            show_level_meter: true,
            show_session_name: false,
            exclude_from_capture: true,
            compact_on_start: false,
            position: None,
            compact_position: None,
        }
    }
}

impl IndicatorSettings {
    fn window_size(self, mode: Mode) -> Size<Pixels> {
        let height = match mode {
            Mode::Floating => 87. + if self.show_level_meter { 30. } else { 0. },
            Mode::Compact => 108.,
        } + if self.show_session_name { 24. } else { 0. };
        let width = if mode == Mode::Compact {
            COMPACT_WIDTH
        } else {
            WIDTH
        };
        size(px(width), px(height))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
struct IndicatorPosition {
    x: f32,
    y: f32,
}

impl IndicatorPosition {
    fn from_origin(origin: Point<Pixels>) -> Self {
        Self {
            x: origin.x.into(),
            y: origin.y.into(),
        }
    }

    fn origin(self) -> Option<Point<Pixels>> {
        (self.x.is_finite() && self.y.is_finite()).then(|| point(px(self.x), px(self.y)))
    }
}

pub(super) struct IndicatorHost {
    pub settings: IndicatorSettings,
    pub microphone_change_failed: bool,
    compact: bool,
    open: Option<(Mode, WindowHandle<RecordingIndicator>)>,
    unavailable: bool,
}

impl IndicatorHost {
    pub fn new(settings: IndicatorSettings) -> Self {
        Self {
            settings,
            microphone_change_failed: false,
            compact: false,
            open: None,
            unavailable: false,
        }
    }

    pub fn begin(&mut self) {
        self.microphone_change_failed = false;
        self.unavailable = false;
        self.set_compact(self.settings.compact_on_start);
    }

    pub fn set_compact(&mut self, compact: bool) {
        let compact = compact && supports_compact_console();
        if self.compact != compact {
            self.compact = compact;
            self.unavailable = false;
        }
    }

    pub fn compact_is_open(&self) -> bool {
        self.open.is_some_and(|(mode, _)| mode == Mode::Compact)
    }

    pub fn apply_app_capture_exclusion(&self, exclude: bool, cx: &mut App) -> io::Result<()> {
        self.apply_mode_capture_exclusion(Mode::Compact, exclude, cx)
    }

    fn apply_mode_capture_exclusion(
        &self,
        mode: Mode,
        exclude: bool,
        cx: &mut App,
    ) -> io::Result<()> {
        self.open
            .filter(|(current, _)| *current == mode)
            .map_or(Ok(()), |(_, handle)| {
                handle
                    .update(cx, |indicator, window, _| {
                        indicator.apply_capture_exclusion(window, exclude)
                    })
                    .unwrap_or(Ok(()))
            })
    }

    /// Synchronize with the main recorder and return whether the remembered position changed.
    pub fn sync(
        &mut self,
        recording: Option<&Recording>,
        meeting_mute: &MeetingMuteReminder,
        exclude_app_windows_from_capture: bool,
        cx: &mut Context<Reader>,
    ) -> io::Result<bool> {
        let active = recording
            .map(|recording| (recording, recording.progress()))
            .filter(|(_, progress)| matches!(progress.phase, Phase::Recording | Phase::Paused));
        let Some((recording, progress)) = active else {
            self.set_compact(false);
            return Ok(self.close(cx));
        };
        let mode = if self.compact {
            Mode::Compact
        } else if self.settings.enabled {
            Mode::Floating
        } else {
            return Ok(self.close(cx));
        };
        let show_meter = self.settings.show_level_meter && mode == Mode::Floating;
        let locale = language(cx);
        let meeting_mute_hint = (progress.phase == Phase::Recording
            && !progress.microphone_mute_pending
            && !progress.microphone_device_muted)
            .then(|| meeting_mute.message(progress.microphone_muted, locale))
            .flatten();
        let mut state = IndicatorState::from_progress(
            &progress,
            show_meter,
            self.microphone_change_failed,
            meeting_mute_hint,
        );
        if mode == Mode::Compact {
            state.caption = Some(compact_caption(recording.latest_live_caption(), locale));
        }
        let moved = self.open.is_some_and(|(existing, _)| existing != mode) && self.close(cx);
        let exclude = crate::window_privacy::available()
            && match mode {
                Mode::Floating => self.settings.exclude_from_capture,
                Mode::Compact => exclude_app_windows_from_capture,
            };
        let title = self.settings.show_session_name.then(|| recording.title());
        if let Some((_, handle)) = self.open {
            if let Ok(result) = handle.update(cx, |indicator, window, cx| {
                indicator.apply_capture_exclusion(window, exclude)?;
                indicator.refresh(
                    &state,
                    show_meter,
                    title,
                    self.settings.window_size(mode),
                    window,
                    cx,
                );
                Ok::<_, io::Error>(())
            }) {
                result?;
                return Ok(moved);
            }
            self.open = None;
        }
        if !self.unavailable {
            self.unavailable = true;
            let handle = open_indicator(
                self.settings,
                mode,
                state,
                title.map(str::to_owned),
                exclude,
                cx,
            )?;
            self.open = Some((mode, handle));
            self.unavailable = false;
        }
        Ok(moved)
    }

    fn close(&mut self, cx: &mut App) -> bool {
        let Some((mode, handle)) = self.open.take() else {
            return false;
        };
        let Ok(position) = handle.update(cx, |indicator, window, _| {
            // Reuse the placement coordinates accepted by WindowOptions on the next open.
            let origin = window.window_bounds().get_bounds().origin;
            window.remove_window();
            (origin != indicator.initial_position).then(|| IndicatorPosition::from_origin(origin))
        }) else {
            return false;
        };
        let saved = match mode {
            Mode::Floating => &mut self.settings.position,
            Mode::Compact => &mut self.settings.compact_position,
        };
        if let Some(position) = position.filter(|position| position.origin().is_some())
            && *saved != Some(position)
        {
            *saved = Some(position);
            return true;
        }
        false
    }
}

fn open_indicator(
    settings: IndicatorSettings,
    mode: Mode,
    state: IndicatorState,
    recording_name: Option<String>,
    exclude_from_capture: bool,
    cx: &mut Context<Reader>,
) -> io::Result<WindowHandle<RecordingIndicator>> {
    let (bounds, display_id) = indicator_bounds(settings, mode, cx);
    let reader = cx.weak_entity();
    let locale = language(cx);
    let title = match mode {
        Mode::Floating => locale.pick(
            "LocalScribe Recording Controls",
            "Commandes d’enregistrement LocalScribe",
        ),
        Mode::Compact => locale.pick(
            "LocalScribe Compact Console",
            "Console compacte LocalScribe",
        ),
    };
    let mut native_error = None;
    let handle = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                kind: WindowKind::PopUp,
                titlebar: None,
                focus: false,
                show: true,
                is_minimizable: false,
                is_resizable: false,
                app_owns_titlebar_drag: true,
                display_id,
                ..WindowOptions::default()
            },
            |window, cx| {
                native_error = recording_indicator_native::configure(
                    window,
                    cfg!(windows) && exclude_from_capture,
                )
                .err();
                let configured = native_error.is_none();
                if configured {
                    window.set_window_title(title);
                }
                window.on_window_should_close(cx, |_, _| false);
                cx.new(|_| RecordingIndicator {
                    reader,
                    mode,
                    state,
                    show_level_meter: settings.show_level_meter && mode == Mode::Floating,
                    recording_name,
                    capture_excluded: exclude_from_capture,
                    initial_position: window.window_bounds().get_bounds().origin,
                    configured,
                })
            },
        )
        .map_err(io::Error::other)?;
    if let Some(error) = native_error {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
        return Err(error);
    }
    Ok(handle)
}

fn indicator_bounds(
    settings: IndicatorSettings,
    mode: Mode,
    cx: &App,
) -> (Bounds<Pixels>, Option<DisplayId>) {
    let position = match mode {
        Mode::Floating => settings.position,
        Mode::Compact => settings.compact_position.or(settings.position),
    };
    let saved = position.and_then(IndicatorPosition::origin);
    let display = saved
        .and_then(|origin| {
            cx.displays()
                .into_iter()
                .find(|display| display.bounds().contains(&origin))
        })
        .or_else(|| cx.primary_display());
    let window_size = settings.window_size(mode);
    let Some(display) = display else {
        return (
            Bounds::new(point(px(MARGIN), px(MARGIN)), window_size),
            None,
        );
    };
    let visible = display.visible_bounds();
    let origin = place_in_work_area(saved, visible, window_size);
    (Bounds::new(origin, window_size), Some(display.id()))
}

fn place_in_work_area(
    saved: Option<Point<Pixels>>,
    work_area: Bounds<Pixels>,
    window_size: Size<Pixels>,
) -> Point<Pixels> {
    let max_x =
        (work_area.origin.x + work_area.size.width - window_size.width).max(work_area.origin.x);
    let max_y =
        (work_area.origin.y + work_area.size.height - window_size.height).max(work_area.origin.y);
    let origin =
        saved.unwrap_or_else(|| point(max_x - px(MARGIN), work_area.origin.y + px(MARGIN)));
    point(
        origin.x.clamp(work_area.origin.x, max_x),
        origin.y.clamp(work_area.origin.y, max_y),
    )
}

#[derive(Clone, PartialEq, Eq)]
struct IndicatorState {
    phase: Phase,
    elapsed_secs: u64,
    microphone_muted: bool,
    microphone_device_muted: bool,
    microphone_mute_pending: bool,
    microphone_change_failed: bool,
    meeting_mute_hint: Option<String>,
    microphone_level: u8,
    meeting_level: Option<u8>,
    low_disk_space: bool,
    caption: Option<String>,
}

fn compact_caption(latest: Option<(CaptionStatus, Option<Caption>)>, locale: Language) -> String {
    match latest {
        Some((_, Some(caption))) => {
            let source = match caption.source {
                CaptionSource::Microphone => "Microphone",
                CaptionSource::Meeting => locale.pick("Meeting audio", "Audio de la réunion"),
            };
            let text = caption
                .text
                .split(['\n', '\r', '\u{0085}', '\u{2028}', '\u{2029}'])
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            format!("{source} · {text}")
        }
        Some((CaptionStatus::Paused, None)) => locale
            .pick("Captions paused.", "Sous-titres en pause.")
            .into(),
        Some((CaptionStatus::Degraded, None)) => locale
            .pick(
                "Live captions are delayed or unavailable.",
                "Les sous-titres en direct sont retardés ou indisponibles.",
            )
            .into(),
        Some(_) => locale
            .pick("Waiting for speech…", "En attente de paroles…")
            .into(),
        None => locale
            .pick(
                "Live captions are off.",
                "Les sous-titres en direct sont désactivés.",
            )
            .into(),
    }
}

impl IndicatorState {
    fn from_progress(
        progress: &Progress,
        meters: bool,
        microphone_change_failed: bool,
        meeting_mute_hint: Option<String>,
    ) -> Self {
        Self {
            phase: progress.phase,
            elapsed_secs: progress.elapsed.as_secs(),
            microphone_muted: progress.microphone_muted,
            microphone_device_muted: progress.phase == Phase::Recording
                && !progress.microphone_muted
                && progress.microphone_device_muted,
            microphone_mute_pending: progress.microphone_mute_pending,
            microphone_change_failed,
            meeting_mute_hint,
            microphone_level: if meters {
                progress.levels.microphone
            } else {
                0
            },
            meeting_level: meters.then_some(progress.levels.meeting).flatten(),
            low_disk_space: progress.low_disk_space,
            caption: None,
        }
    }
}

struct RecordingIndicator {
    reader: WeakEntity<Reader>,
    mode: Mode,
    state: IndicatorState,
    show_level_meter: bool,
    recording_name: Option<String>,
    capture_excluded: bool,
    initial_position: Point<Pixels>,
    configured: bool,
}

impl RecordingIndicator {
    fn apply_capture_exclusion(&mut self, window: &Window, exclude: bool) -> io::Result<()> {
        if self.capture_excluded != exclude {
            crate::window_privacy::apply(window, exclude)?;
            self.capture_excluded = exclude;
        }
        Ok(())
    }

    fn refresh(
        &mut self,
        state: &IndicatorState,
        show_meter: bool,
        title: Option<&str>,
        size: Size<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let layout_changed =
            self.show_level_meter != show_meter || self.recording_name.as_deref() != title;
        if layout_changed {
            self.show_level_meter = show_meter;
            self.recording_name = title.map(str::to_owned);
            window.resize(size);
        }
        if layout_changed || self.state != *state {
            self.state = state.clone();
            cx.notify();
        }
    }
}

impl Render for RecordingIndicator {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.configured {
            return div().into_any_element();
        }
        let locale = language(cx);
        let palette = colors(cx);
        let paused = self.state.phase == Phase::Paused;
        let phase = if paused {
            locale.pick("Paused", "En pause")
        } else {
            locale.pick("Recording", "Enregistrement")
        };
        let time = timestamp(self.state.elapsed_secs.saturating_mul(1_000));
        let mut header = format!("{phase} · {time}");
        let error = locale.pick("Microphone error", "Erreur du micro");
        let mute_differs = locale.pick("Check mic mute", "Vérifier le micro");
        let device_muted = locale.pick("Device mic muted", "Micro système coupé");
        let low_disk = locale.pick("Low disk space", "Espace disque faible");
        let level_label = if self.state.microphone_muted {
            let muted = locale.pick("Mic muted", "Micro coupé");
            header.push_str(&format!(" · {muted}"));
            muted
        } else {
            "Microphone"
        };
        if self.state.microphone_device_muted {
            header.push_str(&format!(" · {device_muted}"));
        }
        if self.state.microphone_change_failed {
            header.push_str(&format!(" · {error}"));
        }
        if self.state.low_disk_space {
            header.push_str(&format!(" · {low_disk}"));
        }
        if let Some(hint) = &self.state.meeting_mute_hint {
            header.push_str(&format!(" · {hint}"));
        }
        let warning = if self.state.low_disk_space {
            Some(low_disk)
        } else if self.state.microphone_change_failed {
            Some(error)
        } else if self.state.microphone_device_muted {
            Some(device_muted)
        } else if self.state.meeting_mute_hint.is_some() {
            Some(mute_differs)
        } else {
            None
        };
        let status = div()
            .id("indicator-status")
            .role(Role::Status)
            .aria_label(header.clone())
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_2()
            .cursor_move()
            .on_mouse_down(MouseButton::Left, |_, window, _| {
                let _ = recording_indicator_native::begin_move(window);
            })
            .child(div().size(px(9.)).rounded_full().bg(if paused {
                palette.warning
            } else {
                rgb(0xe35658)
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(phase),
            )
            .when_some(warning, |status, warning| {
                status.child(
                    div()
                        .id("indicator-warning")
                        .text_sm()
                        .text_color(palette.warning)
                        .tooltip(move |_, cx| cx.new(|_| IndicatorTooltip(header.clone())).into())
                        .child(warning),
                )
            })
            .child(div().text_sm().child(time));
        div()
            .id("recording-indicator")
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py_2()
            .border_1()
            .border_color(palette.border)
            .bg(palette.background)
            .text_color(palette.text)
            .child(div().flex().items_center().gap_2().child(status).when(
                self.mode == Mode::Compact,
                |row| {
                    row.child(indicator_button(
                        "indicator-expand",
                        locale.pick("Expand console", "Agrandir la console"),
                        Some(Reader::expand_recording_console),
                        &self.reader,
                        cx,
                    ))
                },
            ))
            .when_some(self.recording_name.clone(), |root, name| {
                root.child(
                    div()
                        .id("indicator-recording-name")
                        .role(Role::Heading)
                        .aria_level(2)
                        .aria_label(name.clone())
                        .truncate()
                        .text_sm()
                        .text_color(palette.muted)
                        .child(name),
                )
            })
            .when_some(self.state.caption.clone(), |root, caption| {
                let full = caption.clone();
                root.child(
                    div()
                        .id("indicator-latest-caption")
                        .role(Role::Status)
                        .aria_label(caption.clone())
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .tooltip(move |_, cx| cx.new(|_| IndicatorTooltip(full.clone())).into())
                        .child(caption),
                )
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(indicator_button(
                        "indicator-microphone",
                        if self.state.microphone_mute_pending {
                            if self.state.microphone_muted {
                                locale.pick("Opening mic…", "Ouverture du micro…")
                            } else {
                                locale.pick("Muting mic…", "Coupure du micro…")
                            }
                        } else {
                            microphone_button(self.state.microphone_muted, locale)
                        },
                        (!self.state.microphone_mute_pending)
                            .then_some(Reader::toggle_recording_microphone as RecordingAction),
                        &self.reader,
                        cx,
                    ))
                    .child(indicator_button(
                        "indicator-pause",
                        if paused {
                            locale.pick("Resume", "Reprendre")
                        } else {
                            locale.pick("Pause", "Pause")
                        },
                        Some(Reader::pause_or_resume),
                        &self.reader,
                        cx,
                    ))
                    .child(indicator_button(
                        "indicator-stop",
                        locale.pick("Stop and save", "Arrêter et enregistrer"),
                        Some(Reader::stop_recording),
                        &self.reader,
                        cx,
                    )),
            )
            .when(self.show_level_meter, |root| {
                root.child(
                    div()
                        .flex()
                        .w_full()
                        .gap_4()
                        .items_center()
                        .child(indicator_meter(
                            "indicator-mic-level",
                            level_label,
                            if paused {
                                0
                            } else {
                                self.state.microphone_level
                            },
                            cx,
                        ))
                        .when_some(self.state.meeting_level, |meters, level| {
                            meters.child(indicator_meter(
                                "indicator-meeting-level",
                                locale.pick("Meeting audio", "Audio de la réunion"),
                                if paused { 0 } else { level },
                                cx,
                            ))
                        }),
                )
            })
            .into_any_element()
    }
}

struct IndicatorTooltip(String);

impl Render for IndicatorTooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = colors(cx);
        div()
            .max_w(px(WIDTH - 32.))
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

pub(super) fn microphone_button(muted: bool, locale: Language) -> &'static str {
    if muted {
        locale.pick("Unmute microphone", "Réactiver le micro")
    } else {
        locale.pick("Mute microphone", "Couper le micro")
    }
}

type RecordingAction = fn(&mut Reader, &mut Context<Reader>);

fn indicator_button(
    id: &'static str,
    label: &'static str,
    action: Option<RecordingAction>,
    reader: &WeakEntity<Reader>,
    cx: &App,
) -> impl IntoElement {
    let palette = colors(cx);
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .rounded_md()
        .px_2()
        .py_1()
        .text_sm()
        .bg(if action.is_some() {
            palette.accent
        } else {
            palette.surface
        })
        .text_color(if action.is_some() {
            palette.on_accent
        } else {
            palette.muted
        })
        .when_some(action, |button, action| {
            let mouse = reader.clone();
            let accessibility = reader.clone();
            button
                .cursor_pointer()
                .hover(|style| style.bg(palette.accent_hover))
                .on_click(move |_, _, cx| {
                    _ = mouse.update(cx, action);
                })
                .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                    _ = accessibility.update(cx, action);
                })
        })
        .child(label)
}

fn indicator_meter(id: &'static str, label: &'static str, level: u8, cx: &App) -> impl IntoElement {
    let palette = colors(cx);
    div()
        .id(id)
        .role(Role::Meter)
        .aria_label(format!("{label} {level}%"))
        .flex()
        .flex_1()
        .items_center()
        .gap_2()
        .text_xs()
        .text_color(palette.muted)
        .child(label)
        .child(
            div()
                .flex_1()
                .h_1()
                .rounded_full()
                .bg(palette.selected)
                .child(
                    div()
                        .w(relative(f32::from(level) / 100.))
                        .h_full()
                        .rounded_full()
                        .bg(palette.accent),
                ),
        )
}

impl Reader {
    pub(super) fn render_indicator_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = language(cx);
        let heading = locale.pick(
            "Floating recording controls",
            "Commandes d’enregistrement flottantes",
        );
        let settings = self.recording_indicator.settings;
        let state = |enabled| {
            if enabled {
                locale.pick("On", "Activé")
            } else {
                locale.pick("Off", "Désactivé")
            }
        };
        let setting = |label, enabled| format!("{label} · {}", state(enabled));
        let mut controls = div().flex().flex_wrap().gap_2().child(button(
            "indicator-enabled",
            setting(
                locale.pick("Show while recording", "Afficher pendant l’enregistrement"),
                settings.enabled,
            ),
            |reader, cx| {
                reader.change_indicator(|settings| settings.enabled = !settings.enabled, cx)
            },
            cx,
        ));
        if supports_compact_console() {
            controls = controls.child(button(
                "compact-console-on-start",
                setting(
                    locale.pick("Start in compact mode", "Ouvrir en mode compact"),
                    settings.compact_on_start,
                ),
                |reader, cx| {
                    reader.change_indicator(
                        |settings| settings.compact_on_start = !settings.compact_on_start,
                        cx,
                    )
                },
                cx,
            ));
        }
        if settings.enabled {
            controls = controls
                .child(button(
                    "indicator-levels",
                    setting(
                        locale.pick("Audio levels", "Niveaux audio"),
                        settings.show_level_meter,
                    ),
                    |reader, cx| {
                        reader.change_indicator(
                            |settings| settings.show_level_meter = !settings.show_level_meter,
                            cx,
                        )
                    },
                    cx,
                ))
                .child(button(
                    "indicator-name",
                    setting(
                        locale.pick("Recording name", "Nom de l’enregistrement"),
                        settings.show_session_name,
                    ),
                    |reader, cx| {
                        reader.change_indicator(
                            |settings| settings.show_session_name = !settings.show_session_name,
                            cx,
                        )
                    },
                    cx,
                ));
            if cfg!(windows) {
                controls = controls.child(button(
                    "indicator-hide-in-share",
                    setting(
                        locale.pick("Hide in screen capture", "Masquer dans la capture d’écran"),
                        settings.exclude_from_capture,
                    ),
                    |reader, cx| {
                        reader.change_indicator(
                            |settings| {
                                settings.exclude_from_capture = !settings.exclude_from_capture
                            },
                            cx,
                        )
                    },
                    cx,
                ));
            }
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("indicator-settings")
                    .role(Role::Heading)
                    .aria_level(3)
                    .aria_label(heading)
                    .child(heading),
            )
            .child(controls)
    }

    fn change_indicator(
        &mut self,
        change: impl FnOnce(&mut IndicatorSettings),
        cx: &mut Context<Self>,
    ) {
        let previous = self.recording_indicator.settings;
        change(&mut self.recording_indicator.settings);
        let exclude = self.recording_indicator.settings.exclude_from_capture;
        if crate::window_privacy::available()
            && exclude != previous.exclude_from_capture
            && let Err(error) =
                self.recording_indicator
                    .apply_mode_capture_exclusion(Mode::Floating, exclude, cx)
        {
            self.recording_indicator.settings = previous;
            self.status = language(cx).pick(
                format!("Could not change protection for the floating controls. {error}"),
                format!("Impossible de modifier la protection des commandes flottantes. {error}"),
            );
            cx.notify();
            return;
        }
        self.save_preferences();
        self.sync_recording_indicator(cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_captions_keep_the_latest_words_while_paused_and_localize_the_source() {
        let latest = Caption {
            source: CaptionSource::Meeting,
            start_ms: 100,
            end_ms: 200,
            text: "Première ligne\r\nSeconde ligne".into(),
            language: Some("fr".into()),
        };
        assert_eq!(
            compact_caption(
                Some((CaptionStatus::Paused, Some(latest))),
                Language::French
            ),
            "Audio de la réunion · Première ligne Seconde ligne"
        );
        assert_eq!(
            compact_caption(None, Language::English),
            "Live captions are off."
        );
        assert_eq!(
            compact_caption(Some((CaptionStatus::Listening, None)), Language::English),
            "Waiting for speech…"
        );
    }

    #[test]
    fn existing_indicator_preferences_keep_compact_start_off() {
        let settings: IndicatorSettings =
            serde_json::from_str(r#"{"enabled":false,"showLevelMeter":false}"#).unwrap();
        assert!(!settings.enabled);
        assert!(!settings.compact_on_start);
        assert_eq!(settings.window_size(Mode::Floating).width, px(WIDTH));
        assert_eq!(settings.window_size(Mode::Compact).width, px(COMPACT_WIDTH));
    }

    #[test]
    fn remembered_indicator_placement_stays_inside_the_work_area() {
        let area = Bounds::new(point(px(-900.), px(20.)), size(px(880.), px(640.)));
        let window = size(px(400.), px(100.));
        assert_eq!(
            place_in_work_area(None, area, window),
            point(px(-438.), px(38.))
        );
        assert_eq!(
            place_in_work_area(Some(point(px(-60.), px(640.))), area, window),
            point(px(-420.), px(560.))
        );
        assert_eq!(
            place_in_work_area(Some(point(px(-700.), px(200.))), area, window),
            point(px(-700.), px(200.))
        );
    }
}
