//! Small keyboard-focusable wrappers around the suite kit's pointer controls.
//!
//! The kit's `button` and `segmented` shapes are the family's visuals; they do
//! not expose a focus handle of their own. A settings page that is only
//! mouse-operable is not acceptable, so the panels wrap those controls in a
//! focusable element that answers Enter/Space (buttons) or Left/Right/Home/End
//! (segmented choices) and keeps the kit's drawing untouched. The focus
//! handles live in the app-owned panel state and stay stable across frames.

use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, ElementId, FocusHandle, KeyDownEvent, Rgba, Role, SharedString, Window, div,
    px,
};
use warpui_kit_core::controls::{self, BtnKind};
use warpui_kit_core::palette;
use warpui_kit_core::settings::Choice;

use crate::theme;

type Activate = Rc<dyn Fn(&mut Window, &mut App)>;
type Pick = Rc<dyn Fn(&'static str, &mut Window, &mut App)>;

/// A kit button at the shared control height with a real keyboard path.
/// The wrapper carries the debug selector probes click and the focus ring;
/// clicking it still lands on the kit button inside.
pub fn keyboard_button(
    id: &'static str,
    label: impl Into<SharedString>,
    kind: BtnKind,
    enabled: bool,
    focus: &FocusHandle,
    on_activate: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let label: SharedString = label.into();
    let activate: Activate = Rc::new(on_activate);
    let click_activate = Rc::clone(&activate);
    let click_enabled = enabled;
    let button = controls::button(
        id,
        label.clone(),
        kind,
        theme::accent(),
        theme::font_control(),
        enabled,
        move |_event, window, cx| {
            if click_enabled {
                click_activate(window, cx);
            }
        },
    );
    let wrapper_id = ElementId::Name(format!("{id}-focus").into());
    let a11y_label = label.clone();
    div()
        .id(wrapper_id)
        .debug_selector(move || id.to_string())
        .role(Role::Button)
        .aria_label(a11y_label)
        .track_focus(focus)
        .rounded(px(6.))
        .focus(|style| style.border_1().border_color(palette::accent_ink()))
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if !enabled {
                return;
            }
            if event.keystroke.key == "enter" || event.keystroke.key == "space" {
                activate(window, cx);
                cx.stop_propagation();
            }
        })
        .child(button)
        .into_any_element()
}

/// The kit segmented control with a focusable wrapper: Left/Right/Home/End
/// change the selected choice through the same settings write a click uses.
pub fn keyboard_segmented(
    prefix: &'static str,
    choices: Vec<Choice>,
    keys: Vec<&'static str>,
    focus: &FocusHandle,
    on_pick: impl Fn(&'static str, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let on_pick: Pick = Rc::new(on_pick);
    let click_pick = Rc::clone(&on_pick);
    let kit_choices = choices.clone();
    let click_keys = keys.clone();
    let kit = warpui_kit_core::settings::segmented(
        prefix,
        kit_choices,
        move |picked: SharedString, window, cx| {
            if let Some(key) = click_keys.iter().find(|key| **key == picked.as_ref()) {
                click_pick(key, window, cx);
            }
        },
    );
    let current = choices.iter().position(|choice| choice.selected);
    let wrapper_selector = format!("{prefix}-segmented");
    div()
        .id(ElementId::Name(format!("{prefix}-segmented-focus").into()))
        .debug_selector(move || wrapper_selector.clone())
        .track_focus(focus)
        .rounded(px(8.))
        .focus(|style| style.border_1().border_color(palette::accent_ink()))
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            let count = keys.len();
            if count == 0 {
                return;
            }
            let current = current.unwrap_or(0);
            let next = match event.keystroke.key.as_str() {
                "left" => Some((current + count - 1) % count),
                "right" => Some((current + 1) % count),
                "home" => Some(0),
                "end" => Some(count - 1),
                _ => None,
            };
            if let Some(next) = next {
                if next != current {
                    on_pick(keys[next], window, cx);
                }
                cx.stop_propagation();
            }
        })
        .child(kit)
        .into_any_element()
}

/// Focus ring used by our own stateful rows (section list, cards) that are
/// already `Stateful<Div>` and can take `track_focus` directly.
pub fn focus_ring(_focus: &FocusHandle) -> Rgba {
    palette::accent_ink()
}
