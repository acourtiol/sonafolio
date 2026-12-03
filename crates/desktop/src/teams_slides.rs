use super::{
    Reader,
    appearance::{colors, language},
    button,
    text_entry::TextEntry,
};
use gpui::{
    Bounds, Context, Entity, MouseButton, ObjectFit, Pixels, Point, RenderImage, Role, div, img,
    prelude::*, px, relative,
};
use localscribe_recorder::{
    CaptureWindow, Phase, SlideRegion, TeamsSlidePreview, TeamsSlides, TeamsSlidesPhase,
    presentation_windows,
};
use std::{cell::Cell, rc::Rc, sync::Arc};

#[derive(Default)]
pub(super) struct TeamsSlidesPanel {
    picker: Picker,
    request: u64,
    notice: Option<String>,
}

#[derive(Default)]
enum Picker {
    #[default]
    Closed,
    Scanning,
    Windows(Vec<CaptureWindow>),
    Prepared {
        target: CaptureWindow,
        title: String,
    },
    Selected(Box<SelectedWindow>),
}

struct SelectedWindow {
    title: String,
    capture: TeamsSlides,
    preview: Option<PreviewImage>,
    crop: Option<CropForm>,
}

struct PreviewImage {
    frame: Arc<TeamsSlidePreview>,
    image: Arc<RenderImage>,
}

struct CropForm {
    fields: [Entity<TextEntry>; 4],
    drag: Option<Drag>,
}

#[derive(Clone, Copy)]
struct Drag {
    start: (f64, f64),
    end: (f64, f64),
}

impl Drag {
    fn edges(self) -> [f64; 4] {
        [
            self.start.0.min(self.end.0),
            self.start.1.min(self.end.1),
            self.start.0.max(self.end.0),
            self.start.1.max(self.end.1),
        ]
    }
}

impl CropForm {
    fn new(cx: &mut Context<Reader>) -> Self {
        let fields = [
            ("Left edge %", "Bord gauche %"),
            ("Top edge %", "Bord supérieur %"),
            ("Right edge %", "Bord droit %"),
            ("Bottom edge %", "Bord inférieur %"),
        ]
        .map(|(english, french)| {
            cx.new(|cx| TextEntry::localized(cx.focus_handle(), english, french))
        });
        Self { fields, drag: None }
    }

    fn entered_region(&self, cx: &Context<Reader>) -> Option<SlideRegion> {
        let [left, top, right, bottom] = self
            .fields
            .each_ref()
            .map(|field| percent(field.read(cx).value()));
        SlideRegion::new(left?, top?, right?, bottom?).ok()
    }

    fn finish_drag(&mut self, end: (f64, f64), cx: &mut Context<Reader>) {
        let Some(mut drag) = self.drag.take() else {
            return;
        };
        drag.end = end;
        let french = language(cx).pick(false, true);
        for (index, (field, edge)) in self.fields.iter().zip(drag.edges()).enumerate() {
            let units = edge * 1000.0;
            let inward = if index < 2 {
                units.ceil()
            } else {
                units.floor()
            };
            let value = format!("{:.1}", inward / 10.0);
            let value = if french {
                value.replace('.', ",")
            } else {
                value
            };
            field.update(cx, |input, cx| input.set_value(&value, cx));
        }
    }
}

fn percent(text: &str) -> Option<f64> {
    let value = text
        .trim()
        .trim_end_matches('%')
        .trim()
        .replace(',', ".")
        .parse::<f64>()
        .ok()?;
    (0.0..=100.0).contains(&value).then_some(value / 100.0)
}

fn release_image(preview: Option<PreviewImage>, cx: &mut Context<Reader>) {
    if let Some(preview) = preview {
        cx.defer(move |cx| cx.drop_image(preview.image, None));
    }
}

impl TeamsSlidesPanel {
    pub fn reset(&mut self, cx: &mut Context<Reader>) {
        if let Picker::Selected(mut window) = std::mem::take(&mut self.picker) {
            release_image(window.preview.take(), cx);
        }
        self.request = self.request.wrapping_add(1);
        self.notice = None;
    }

    pub fn poll_preview(&mut self, cx: &mut Context<Reader>) {
        let Picker::Selected(window) = &mut self.picker else {
            return;
        };
        let snapshot = window.capture.snapshot();
        let Some(frame) = snapshot.preview.filter(|_| window.crop.is_some()) else {
            release_image(window.preview.take(), cx);
            return;
        };
        if window
            .preview
            .as_ref()
            .is_some_and(|prior| Arc::ptr_eq(&prior.frame, &frame))
        {
            return;
        }
        if let Some(data) =
            image::RgbaImage::from_raw(frame.width, frame.height, frame.bgra.clone())
        {
            let image = Arc::new(RenderImage::new(vec![image::Frame::new(data)]));
            let old = window.preview.replace(PreviewImage { frame, image });
            release_image(old, cx);
        }
    }

    pub fn render(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let heading = locale.pick("Presentation capture", "Capture de la présentation");
        let mut panel = div()
            .id("teams-slide-capture")
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("teams-slides-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .aria_label(heading)
                    .child(heading),
            );
        match &self.picker {
            Picker::Closed => {
                panel = panel.child(
                    div().flex().child(button(
                        "teams-find-window",
                        locale
                            .pick("Choose what’s on screen", "Choisir le contenu affiché")
                            .into(),
                        Reader::find_presentation_windows,
                        cx,
                    )),
                );
            }
            Picker::Scanning => {
                panel = panel
                    .child(status(
                        locale
                            .pick(
                                "Looking for available windows…",
                                "Recherche des fenêtres disponibles…",
                            )
                            .into(),
                    ))
                    .child(div().flex().child(close_button(cx)));
            }
            Picker::Windows(windows) => {
                let mut choices = div()
                    .id("teams-window-list")
                    .flex()
                    .flex_col()
                    .gap_2()
                    .max_h(px(180.))
                    .overflow_y_scroll();
                for (index, window) in windows.iter().enumerate() {
                    let window = window.clone();
                    choices = choices.child(button(
                        ("teams-window", index),
                        format!("{} · {}", window.application(), window.title()),
                        move |reader, cx| {
                            reader.select_presentation_window(window.clone(), cx);
                        },
                        cx,
                    ));
                }
                let hint = if windows.is_empty() {
                    locale.pick(
                        "Open your meeting or presentation, then choose its window here.",
                        "Ouvrez la réunion ou la présentation, puis choisissez sa fenêtre ici.",
                    )
                } else {
                    locale.pick(
                        "Select the window that shows the presentation.",
                        "Sélectionnez la fenêtre qui affiche la présentation.",
                    )
                };
                panel = panel
                    .child(div().text_sm().child(hint))
                    .child(choices)
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(button(
                                "teams-refresh",
                                locale
                                    .pick(
                                        "Refresh available windows",
                                        "Actualiser les fenêtres disponibles",
                                    )
                                    .into(),
                                Reader::find_presentation_windows,
                                cx,
                            ))
                            .child(close_button(cx)),
                    );
            }
            Picker::Prepared { title, .. } => {
                panel = panel
                    .child(div().child(format!("{} · {}", locale.pick("Selected window", "Fenêtre sélectionnée"), title)))
                    .child(div().text_sm().child(locale.pick(
                        "When recording starts, a preview of this window will open. Choose the full window or a smaller area to start saving slides.",
                        "Au début de l’enregistrement, un aperçu de cette fenêtre s’ouvrira. Choisissez toute la fenêtre ou une zone pour commencer à enregistrer les diapositives.",
                    )))
                    .child(div().flex().gap_2().child(button(
                        "presentation-change-preselection",
                        locale.pick("Choose another window", "Choisir une autre fenêtre").into(),
                        Reader::find_presentation_windows,
                        cx,
                    )).child(close_button(cx)));
            }
            Picker::Selected(window) => {
                panel = panel.child(window.render(cx));
            }
        }
        if let Some(notice) = &self.notice {
            panel = panel.child(
                div()
                    .id("teams-user-notice")
                    .role(Role::Alert)
                    .aria_label(notice.clone())
                    .child(notice.clone()),
            );
        }
        panel
    }
}

impl SelectedWindow {
    fn render(&self, cx: &mut Context<Reader>) -> impl IntoElement {
        let locale = language(cx);
        let snapshot = self.capture.snapshot();
        let mut panel = div().flex().flex_col().gap_2().child(self.title.clone());
        let actions = div().flex().flex_wrap().gap_2().child(close_button(cx));
        match snapshot.phase {
            TeamsSlidesPhase::Opening => {
                panel = panel.child(status(
                    locale
                        .pick("Opening the window preview…", "Ouverture de l’aperçu…")
                        .into(),
                ));
            }
            TeamsSlidesPhase::SelectingRegion => {
                if let (Some(preview), Some(crop)) = (&self.preview, &self.crop) {
                    panel = panel.child(div().text_sm().child(locale.pick(
                        "Drag around the presentation or enter its edges as percentages.",
                        "Tracez un rectangle autour de la présentation ou saisissez ses bords en pourcentage.",
                    ))).child(preview_panel(preview, crop, cx));
                    panel = panel.child(
                        div().flex().flex_wrap().gap_2().children(
                            crop.fields
                                .iter()
                                .cloned()
                                .map(|field| div().w(px(144.)).child(field)),
                        ),
                    );
                    if crop.entered_region(cx).is_some() {
                        panel = panel.child(
                            div().flex().flex_wrap().gap_2().children([
                                button(
                                    "presentation-confirm-crop",
                                    locale
                                        .pick("Use selected area", "Utiliser la zone sélectionnée")
                                        .into(),
                                    Reader::confirm_teams_crop,
                                    cx,
                                )
                                .into_any_element(),
                                button(
                                    "presentation-confirm-full-window",
                                    locale
                                        .pick("Capture full window", "Capturer toute la fenêtre")
                                        .into(),
                                    Reader::confirm_full_presentation_window,
                                    cx,
                                )
                                .into_any_element(),
                            ]),
                        );
                    } else {
                        panel = panel.child(
                            div().flex().child(button(
                                "presentation-confirm-full-window",
                                locale
                                    .pick("Capture full window", "Capturer toute la fenêtre")
                                    .into(),
                                Reader::confirm_full_presentation_window,
                                cx,
                            )),
                        );
                    }
                }
            }
            TeamsSlidesPhase::Capturing => {
                let count = snapshot.saved;
                let message = if snapshot.waiting_for_frame && (count == 0 || snapshot.pin_pending)
                {
                    locale
                        .pick(
                            "Waiting for a fresh image…",
                            "En attente d’une nouvelle image…",
                        )
                        .into()
                } else {
                    locale.pick(
                        format!("Saving changed images · {count} saved"),
                        format!("Enregistrement des changements · {count} image(s) enregistrée(s)"),
                    )
                };
                panel = panel.child(status(message));
                if snapshot.pin_timed_out {
                    let label = locale.pick(
                        "No fresh image arrived. You can try saving it again.",
                        "Aucune nouvelle image n’est arrivée. Vous pouvez réessayer.",
                    );
                    panel = panel.child(
                        div()
                            .id("teams-slide-pin-timeout")
                            .role(Role::Status)
                            .aria_label(label)
                            .child(label),
                    );
                }
                if snapshot.pin_pending {
                    panel =
                        panel.child(
                            div()
                                .id("teams-slide-pin-pending")
                                .role(Role::Status)
                                .aria_label(locale.pick(
                                    "Saving this slide…",
                                    "Enregistrement de cette diapositive…",
                                ))
                                .child(locale.pick(
                                    "Saving this slide…",
                                    "Enregistrement de cette diapositive…",
                                )),
                        );
                } else {
                    panel = panel.child(
                        div().flex().child(button(
                            "teams-pin-slide",
                            locale
                                .pick("Save image now", "Enregistrer cette image")
                                .into(),
                            Reader::pin_teams_slide,
                            cx,
                        )),
                    );
                }
            }
            TeamsSlidesPhase::Closed => {
                panel = panel.child(status(
                    locale
                        .pick("Presentation capture stopped.", "La capture est arrêtée.")
                        .into(),
                ));
            }
            TeamsSlidesPhase::Failed => {
                let problem = snapshot.error.as_deref().unwrap_or_default();
                panel = panel.child(status(locale.pick(
                    format!("Presentation capture ended. {problem}"),
                    format!("La capture s’est arrêtée. {problem}"),
                )));
            }
        }
        panel.child(actions)
    }
}

fn close_button(cx: &mut Context<Reader>) -> impl IntoElement {
    button(
        "teams-stop-slides",
        language(cx)
            .pick(
                "Stop presentation capture",
                "Arrêter la capture de la présentation",
            )
            .into(),
        Reader::close_teams_slides,
        cx,
    )
}

fn status(message: String) -> impl IntoElement {
    div()
        .id("teams-slide-status")
        .role(Role::Status)
        .aria_label(message.clone())
        .child(message)
}

fn preview_panel(
    preview: &PreviewImage,
    crop: &CropForm,
    cx: &mut Context<Reader>,
) -> impl IntoElement {
    let bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
    let measure = Rc::clone(&bounds);
    let down = Rc::clone(&bounds);
    let moving = Rc::clone(&bounds);
    let outside = Rc::clone(&bounds);
    let locale = language(cx);
    let outline = crop
        .drag
        .map(Drag::edges)
        .or_else(|| crop.entered_region(cx).map(SlideRegion::edges));
    div()
        .on_children_prepainted(move |children, _, _| measure.set(children.first().copied()))
        .id("teams-preview-image")
        .relative()
        .w_full()
        .max_w(px(preview.frame.width as f32))
        .aspect_ratio(preview.frame.width as f32 / preview.frame.height as f32)
        .cursor_crosshair()
        .overflow_hidden()
        .role(Role::Image)
        .aria_label(locale.pick(
            "Preview of the selected application window",
            "Aperçu de la fenêtre sélectionnée",
        ))
        .child(
            img(Arc::clone(&preview.image))
                .size_full()
                .object_fit(ObjectFit::Fill),
        )
        .when_some(outline, |preview, [left, top, right, bottom]| {
            preview.child(
                div()
                    .absolute()
                    .left(relative(left as f32))
                    .top(relative(top as f32))
                    .w(relative((right - left) as f32))
                    .h(relative((bottom - top) as f32))
                    .border_2()
                    .border_color(colors(cx).accent),
            )
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |reader, event: &gpui::MouseDownEvent, _, cx| {
                if let Some(at) = normalized(down.get(), event.position)
                    && let Some(form) = reader.teams_crop()
                {
                    form.drag = Some(Drag { start: at, end: at });
                    cx.notify();
                }
            }),
        )
        .on_mouse_move(
            cx.listener(move |reader, event: &gpui::MouseMoveEvent, _, cx| {
                if let Some(at) = normalized(moving.get(), event.position)
                    && let Some(form) = reader.teams_crop()
                    && let Some(drag) = &mut form.drag
                {
                    drag.end = at;
                    cx.notify();
                }
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |reader, event: &gpui::MouseUpEvent, _, cx| {
                reader.finish_teams_drag(normalized(bounds.get(), event.position), cx);
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(move |reader, event: &gpui::MouseUpEvent, _, cx| {
                reader.finish_teams_drag(normalized(outside.get(), event.position), cx);
            }),
        )
}

fn normalized(bounds: Option<Bounds<Pixels>>, position: Point<Pixels>) -> Option<(f64, f64)> {
    let bounds = bounds?;
    let width = f64::from(f32::from(bounds.size.width));
    let height = f64::from(f32::from(bounds.size.height));
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some((
        (f64::from(f32::from(position.x - bounds.origin.x)) / width).clamp(0.0, 1.0),
        (f64::from(f32::from(position.y - bounds.origin.y)) / height).clamp(0.0, 1.0),
    ))
}

impl Reader {
    fn find_presentation_windows(&mut self, cx: &mut Context<Self>) {
        self.recording.teams_slides.reset(cx);
        let request = self.recording.teams_slides.request;
        self.recording.teams_slides.picker = Picker::Scanning;
        cx.notify();
        cx.spawn(async move |reader, cx| {
            let windows = cx
                .background_spawn(async move { presentation_windows() })
                .await;
            _ = reader.update(cx, |reader, cx| {
                let panel = &mut reader.recording.teams_slides;
                if request != panel.request {
                    return;
                }
                match windows {
                    Ok(windows) => panel.picker = Picker::Windows(windows),
                    Err(error) => {
                        panel.picker = Picker::Closed;
                        panel.notice = Some(language(cx).pick(
                            format!("Could not list available windows. {error}"),
                            format!("Impossible de lister les fenêtres disponibles. {error}"),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select_presentation_window(&mut self, target: CaptureWindow, cx: &mut Context<Self>) {
        let title = format!("{} · {}", target.application(), target.title());
        if self
            .recording
            .active
            .as_ref()
            .is_none_or(|recording| recording.progress().phase != Phase::Recording)
        {
            self.recording.teams_slides.picker = Picker::Prepared { target, title };
            self.recording.teams_slides.notice = None;
            cx.notify();
            return;
        }
        self.start_presentation_window(target, title, cx);
    }

    /// Start a setup selection once the caller has started recording. The native source
    /// revalidates the selected window identity before any frame is captured.
    pub fn start_preselected_presentation(&mut self, cx: &mut Context<Self>) -> bool {
        let Picker::Prepared { target, title } =
            std::mem::take(&mut self.recording.teams_slides.picker)
        else {
            return false;
        };
        if !self
            .recording
            .active
            .as_ref()
            .is_some_and(|recording| recording.progress().phase == Phase::Recording)
        {
            self.recording.teams_slides.picker = Picker::Prepared { target, title };
            return false;
        }
        self.start_presentation_window(target, title, cx);
        true
    }

    fn start_presentation_window(
        &mut self,
        target: CaptureWindow,
        title: String,
        cx: &mut Context<Self>,
    ) {
        let result = self
            .recording
            .active
            .as_ref()
            .expect("recording phase was checked")
            .start_presentation_capture(target);
        match result {
            Ok(capture) => {
                self.recording.teams_slides.reset(cx);
                self.recording.teams_slides.picker = Picker::Selected(Box::new(SelectedWindow {
                    title,
                    capture,
                    preview: None,
                    crop: Some(CropForm::new(cx)),
                }));
            }
            Err(error) => {
                self.recording.teams_slides.notice = Some(language(cx).pick(
                    format!("Could not start presentation capture. {error}"),
                    format!("Impossible de démarrer la capture de la présentation. {error}"),
                ))
            }
        }
        cx.notify();
    }

    fn teams_crop(&mut self) -> Option<&mut CropForm> {
        match &mut self.recording.teams_slides.picker {
            Picker::Selected(window) => window.crop.as_mut(),
            _ => None,
        }
    }

    fn finish_teams_drag(&mut self, end: Option<(f64, f64)>, cx: &mut Context<Self>) {
        if let Some(form) = self.teams_crop() {
            if let Some(end) = end {
                form.finish_drag(end, cx);
            } else {
                form.drag = None;
            }
            cx.notify();
        }
    }

    fn confirm_teams_crop(&mut self, cx: &mut Context<Self>) {
        let panel = &mut self.recording.teams_slides;
        let Picker::Selected(window) = &mut panel.picker else {
            return;
        };
        let Some(region) = window
            .crop
            .as_ref()
            .and_then(|crop| crop.entered_region(cx))
        else {
            return;
        };
        match window.capture.confirm(region) {
            Ok(()) => {
                window.crop = None;
                release_image(window.preview.take(), cx);
                panel.notice = None;
            }
            Err(error) => {
                panel.notice = Some(language(cx).pick(
                    format!("Could not use that area. {error}"),
                    format!("Impossible d’utiliser cette zone. {error}"),
                ))
            }
        }
        cx.notify();
    }

    fn confirm_full_presentation_window(&mut self, cx: &mut Context<Self>) {
        let panel = &mut self.recording.teams_slides;
        if let Picker::Selected(window) = &mut panel.picker {
            match SlideRegion::new(0.0, 0.0, 1.0, 1.0)
                .and_then(|region| window.capture.confirm(region))
            {
                Ok(()) => {
                    window.crop = None;
                    release_image(window.preview.take(), cx);
                    panel.notice = None;
                }
                Err(error) => {
                    panel.notice = Some(language(cx).pick(
                        format!("Could not use the full window. {error}"),
                        format!("Impossible d’utiliser toute la fenêtre. {error}"),
                    ));
                }
            }
        }
        cx.notify();
    }

    fn pin_teams_slide(&mut self, cx: &mut Context<Self>) {
        let panel = &mut self.recording.teams_slides;
        if let Picker::Selected(window) = &panel.picker {
            panel.notice = window.capture.pin().err().map(|error| {
                language(cx).pick(
                    format!("Could not save this slide. {error}"),
                    format!("Impossible d’enregistrer cette diapositive. {error}"),
                )
            });
            cx.notify();
        }
    }

    fn close_teams_slides(&mut self, cx: &mut Context<Self>) {
        self.recording.teams_slides.reset(cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_fields_accept_french_decimal_notation_and_reject_out_of_window_values() {
        assert_eq!(percent(" 23,5 % "), Some(0.235));
        assert_eq!(percent("100"), Some(1.0));
        assert_eq!(percent("101"), None);
        assert_eq!(percent("NaN"), None);
    }
}
