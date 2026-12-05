use crate::{
    Reader,
    appearance::{Palette, colors, language},
    workspace::{glyph, icon},
};
use gpui::{
    AccessibleAction, AnyElement, App, Context, ElementId, FocusHandle, Role, ScrollHandle,
    SharedString, Window, div, prelude::*, px,
};
use gpui_base::{
    A11yDisabledExt as _,
    actions::{SelectDown, SelectUp},
};
use std::rc::Rc;

struct State {
    focus: FocusHandle,
    scroll: ScrollHandle,
    active: Option<usize>,
    open: bool,
}

type OpenSelect = Rc<dyn Fn(&mut App)>;
type SelectValue<T> = Rc<dyn Fn(T, &mut App)>;

#[derive(IntoElement)]
pub(crate) struct Select<T: Clone + Eq + 'static> {
    id: ElementId,
    label: SharedString,
    placeholder: SharedString,
    selected: Option<T>,
    options: Vec<(T, SharedString, bool)>,
    leading_icon: Option<AnyElement>,
    palette: Palette,
    on_open: Option<OpenSelect>,
    on_select: SelectValue<T>,
}

pub(crate) fn select<T: Clone + Eq + 'static>(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: Option<T>,
    options: Vec<(T, SharedString, bool)>,
    on_open: Option<fn(&mut Reader, &mut Context<Reader>)>,
    on_select: impl Fn(&mut Reader, T, &mut Context<Reader>) + 'static,
    cx: &mut Context<Reader>,
) -> Select<T> {
    let reader = cx.weak_entity();
    let open_reader = reader.clone();
    Select {
        id: id.into(),
        label: label.into(),
        placeholder: language(cx).pick("Choose…", "Choisir…").into(),
        selected,
        options,
        leading_icon: None,
        palette: colors(cx),
        on_open: on_open.map(|open| {
            Rc::new(move |app: &mut App| {
                let _ = open_reader.update(app, open);
            }) as Rc<dyn Fn(&mut App)>
        }),
        on_select: Rc::new(move |value, app| {
            let _ = reader.update(app, |reader, cx| on_select(reader, value, cx));
        }),
    }
}

impl<T: Clone + Eq + 'static> Select<T> {
    pub(crate) fn leading_icon(mut self, icon: impl IntoElement) -> Self {
        self.leading_icon = Some(icon.into_any_element());
        self
    }
}

fn next_option(enabled: &[usize], active: Option<usize>, forward: bool) -> Option<usize> {
    if forward {
        enabled
            .iter()
            .copied()
            .find(|&index| active.is_none_or(|active| index > active))
            .or_else(|| enabled.first().copied())
    } else {
        enabled
            .iter()
            .rev()
            .copied()
            .find(|&index| active.is_none_or(|active| index < active))
            .or_else(|| enabled.last().copied())
    }
}

impl<T: Clone + Eq + 'static> RenderOnce for Select<T> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state((self.id.clone(), "select-state"), cx, |_, cx| State {
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            active: None,
            open: false,
        });
        let State {
            open,
            active,
            focus,
            scroll,
        } = state.read(cx);
        let (open, active, focus, scroll) = (*open, *active, focus.clone(), scroll.clone());
        let enabled: Vec<_> = self
            .options
            .iter()
            .enumerate()
            .filter_map(|(index, (_, _, enabled))| enabled.then_some(index))
            .collect();
        let selected = self
            .options
            .iter()
            .position(|(value, _, _)| self.selected.as_ref() == Some(value));
        let active = active
            .filter(|index| enabled.contains(index))
            .or_else(|| selected.filter(|index| enabled.contains(index)))
            .or_else(|| enabled.first().copied());
        let value = selected.map_or(self.placeholder, |index| self.options[index].1.clone());
        let disabled = enabled.is_empty();
        let p = self.palette;
        let change = {
            let state = state.clone();
            move |open, app: &mut App| {
                state.update(app, |state, cx| {
                    state.open = open;
                    if open {
                        state.active = active;
                        if let Some(index) = active {
                            state.scroll.scroll_to_item(index);
                        }
                    } else {
                        state.active = None;
                    }
                    cx.notify();
                });
                if open && let Some(on_open) = &self.on_open {
                    on_open(app);
                }
            }
        };
        let trigger = div()
            .id((self.id.clone(), "trigger"))
            .flex()
            .items_center()
            .gap_3()
            .max_w_full()
            .min_w_0()
            .px_3()
            .py_2()
            .text_sm()
            .rounded_md()
            .border_1()
            .border_color(if focus.is_focused(window) {
                p.accent
            } else {
                p.border
            })
            .bg(p.surface)
            .text_color(if disabled { p.muted } else { p.text })
            .when(!disabled, |trigger| {
                let change = change.clone();
                let focus = focus.clone();
                trigger
                    .cursor_pointer()
                    .hover(|s| s.bg(p.selected))
                    .on_click(move |_, window, cx| {
                        focus.focus(window, cx);
                        change(!open, cx);
                    })
            })
            .children(self.leading_icon)
            .child(div().min_w_0().truncate().child(value.clone()))
            .child(glyph(icon!("chevron-down"), 14., p.muted));

        let mut popup = gpui_base::Popup::new((self.id.clone(), "popup"), trigger).offset(px(4.));
        if open {
            let on_click_outside = change.clone();
            let mut list = div()
                .id((self.id.clone(), "options"))
                .role(Role::ListBox)
                .aria_label(self.label.clone())
                .flex()
                .flex_col()
                .min_w(px(180.))
                .max_w((window.viewport_size().width - px(16.)).min(px(420.)))
                .max_h(px(240.))
                .overflow_y_scroll()
                .track_scroll(&scroll)
                .on_mouse_down_out(move |_, _, app| on_click_outside(false, app))
                .p_1()
                .rounded_md()
                .border_1()
                .border_color(p.border)
                .bg(p.surface);
            for (index, (value, label, enabled)) in self.options.iter().enumerate() {
                let chosen = selected == Some(index);
                let mut row = div()
                    .id((self.id.clone(), index.to_string()))
                    .role(Role::ListBoxOption)
                    .aria_selected(chosen)
                    .text_color(if *enabled { p.text } else { p.muted })
                    .px_2()
                    .py_1()
                    .text_sm()
                    .rounded_sm()
                    .when(active == Some(index), |row| {
                        row.bg(p.selected).aria_active_descendant()
                    })
                    .child(label.clone());
                if *enabled {
                    let change = change.clone();
                    let select = self.on_select.clone();
                    let value = value.clone();
                    let choose = move |_: &mut Window, app: &mut App| {
                        select(value.clone(), app);
                        change(false, app);
                    };
                    let click = choose.clone();
                    row = row
                        .cursor_pointer()
                        .hover(|style| style.bg(p.selected))
                        .on_click(move |_, window, app| click(window, app))
                        .on_a11y_action(AccessibleAction::Click, move |_, window, app| {
                            choose(window, app)
                        });
                }
                list = list.child(row.a11y_disabled(!*enabled));
            }
            popup = popup.content(list);
        }

        let confirm = active
            .and_then(|index| self.options.get(index))
            .map(|(value, _, _)| value.clone());
        let on_select = self.on_select.clone();
        let close = change.clone();
        let root = gpui_base::Select::new(self.id.clone())
            .open(open)
            .disabled(disabled)
            .focus_handle(&focus)
            .accessibility_label(self.label)
            .accessibility_value(value)
            .on_open_change(move |open, _, app| change(open, app))
            .on_confirm({
                let close = close.clone();
                move |_, app| {
                    if let Some(value) = &confirm {
                        on_select(value.clone(), app);
                    }
                    close(false, app);
                }
            })
            .child(popup);
        let step = move |forward, app: &mut App| {
            let next = next_option(&enabled, active, forward);
            state.update(app, |state, cx| {
                state.active = next;
                if let Some(index) = next {
                    state.scroll.scroll_to_item(index);
                }
                cx.notify();
            });
        };
        div()
            .id((self.id, "select-host"))
            .flex()
            .min_w_0()
            .max_w_full()
            .self_start()
            .when(open, |host| {
                let close_on_tab = close.clone();
                host.on_key_down(move |event, _, app| {
                    if event.keystroke.key == "tab" {
                        close_on_tab(false, app);
                    }
                })
                .on_action({
                    let step = step.clone();
                    move |_: &SelectDown, _, cx| step(true, cx)
                })
                .on_action(move |_: &SelectUp, _, cx| step(false, cx))
            })
            .child(root)
    }
}

#[cfg(test)]
mod tests {
    use super::next_option;

    #[test]
    fn arrows_wrap_and_skip_disabled_options() {
        let enabled = [0, 2, 4];
        assert_eq!(next_option(&enabled, Some(0), true), Some(2));
        assert_eq!(next_option(&enabled, Some(0), false), Some(4));
        assert_eq!(next_option(&enabled, Some(4), true), Some(0));
        assert_eq!(next_option(&[], None, true), None);
    }
}
