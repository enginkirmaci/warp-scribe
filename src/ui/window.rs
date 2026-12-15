//! The main window of the T07 surface probe.
//!
//! It is a normal, suite-styled window whose only job is to show the host's
//! state and offer the probe verbs (show/hide overlay, advance phase, quit)
//! so the real desktop gate can exercise every surface without a tray menu.
//! History, Settings, About and the titlebar family kit land with T22.

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, Entity, FontWeight, IntoElement, Render, SharedString, Window, div, px,
};
use warpui_kit_core::controls::{BtnKind, button};

use crate::host::Host;
use crate::theme;

/// The probe main window. It observes the host so tray, door and phase
/// changes repaint it.
pub struct MainWindow {
    host: Entity<Host>,
}

impl MainWindow {
    pub fn new(host: Entity<Host>, cx: &mut Context<Self>) -> Self {
        cx.observe(&host, |_, _, cx| cx.notify()).detach();
        Self { host }
    }

    fn action_button(
        &self,
        id: &'static str,
        label: &'static str,
        kind: BtnKind,
        action: fn(&mut Host, &mut Context<Host>),
    ) -> AnyElement {
        let host = self.host.clone();
        button(
            id,
            label,
            kind,
            theme::accent(),
            theme::font_control(),
            true,
            move |_, _, cx| {
                host.update(cx, action);
            },
        )
    }
}

impl Render for MainWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (phase, overlay, tray, main, door, forwarded) = {
            let host = self.host.read(cx);
            (
                host.phase().label().to_string(),
                host.overlay_status_label(),
                host.tray_status().label(),
                if host.main_window().is_some() {
                    "open"
                } else {
                    "closed"
                }
                .to_string(),
                match host.door_port() {
                    Some(port) => format!("127.0.0.1:{port}"),
                    None => "not listening".into(),
                },
                host.forwarded_opens().to_string(),
            )
        };

        let show = self.action_button(
            "probe-show-overlay",
            "Show overlay",
            BtnKind::Outline,
            Host::show_overlay,
        );
        let hide = self.action_button(
            "probe-hide-overlay",
            "Hide overlay",
            BtnKind::Outline,
            Host::hide_overlay,
        );
        let cycle = self.action_button(
            "probe-cycle-phase",
            "Advance phase",
            BtnKind::Chip,
            Host::cycle_phase,
        );
        let quit = self.action_button("probe-quit", "Quit", BtnKind::Outline, Host::quit);

        div()
            .size_full()
            .debug_selector(|| "probe-main".into())
            .flex()
            .flex_col()
            .bg(theme::surface())
            .text_color(theme::text())
            .font_family(theme::ui_font())
            // the bar is the family's chrome step; the real titlebar arrives with T22
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .h(px(theme::scaled(46.)))
                    .px(px(theme::scaled(16.)))
                    .bg(theme::window_chrome())
                    .border_b_1()
                    .border_color(theme::hairline())
                    .child(
                        div()
                            .debug_selector(|| "probe-status-card".into())
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(theme::font_brand()))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Warp Scribe"),
                            )
                            .child(
                                div()
                                    .text_size(px(theme::font_meta()))
                                    .text_color(theme::text_muted())
                                    .child("T07 surfaces probe"),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(theme::font_meta()))
                            .text_color(theme::text_muted())
                            .child("throwaway host"),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p(px(theme::scaled(24.)))
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .text_size(px(theme::font_screen_title()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Surfaces probe"),
                    )
                    .child(
                        div()
                            .text_size(px(theme::font_body()))
                            .text_color(theme::text_dim())
                            .child(
                                "Normal window, non-focusing layer-shell overlay, ksni tray and the \
                                 zero-window lifecycle. The real History, Settings and About host \
                                 replaces this probe in T21–T22.",
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .p_4()
                            .rounded(px(8.))
                            .bg(theme::panel())
                            .border_1()
                            .border_color(theme::hairline())
                            .child(status_row("Phase", phase))
                            .child(status_row("Overlay", overlay))
                            .child(status_row("Tray", tray))
                            .child(status_row("Main window", main))
                            .child(status_row("Door", door))
                            .child(status_row("Forwarded opens", forwarded)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(show)
                            .child(hide)
                            .child(cycle)
                            .child(div().flex_1())
                            .child(quit),
                    ),
            )
    }
}

fn status_row(label: &'static str, value: impl Into<SharedString>) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .child(
            div()
                .flex_none()
                .text_size(px(theme::font_meta()))
                .text_color(theme::text_muted())
                .child(label),
        )
        .child(
            div()
                .min_w_0()
                .text_size(px(theme::font_control()))
                .text_color(theme::text())
                .child(value.into()),
        )
}
