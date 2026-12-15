//! The minimal T21 main window placeholder.
//!
//! T22 replaces this with the real suite window: family titlebar and rail
//! (History default, Settings, About) and the family About screen with the
//! MIT identity. The T21 walking skeleton shows only the app identity, the
//! live core phase and a short status line, and must stay readable while the
//! overlay and tray are exercised.

use gpui::prelude::*;
use gpui::{Context, Entity, FontWeight, IntoElement, Render, SharedString, Window, div, px};
use warp_scribe_core::session::Phase;

use crate::host::Host;
use crate::theme;

/// The placeholder main window. It observes the host so phase, partial and
/// snapshot changes repaint it.
pub struct MainWindow {
    host: Entity<Host>,
}

impl MainWindow {
    pub fn new(host: Entity<Host>, cx: &mut Context<Self>) -> Self {
        cx.observe(&host, |_, _, cx| cx.notify()).detach();
        Self { host }
    }
}

/// A readable sentence for a core phase in the placeholder window.
fn phase_word(phase: Phase) -> &'static str {
    match phase {
        Phase::Idle => "Idle",
        Phase::Connecting => "Preparing",
        Phase::Recording => "Recording",
        Phase::Finalising => "Transcribing",
        Phase::Error => "Error",
    }
}

impl Render for MainWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (phase, detail, partial, overlay, tray, model) = {
            let host = self.host.read(cx);
            let snapshot = host.snapshot();
            let detail = host
                .partial()
                .filter(|text| !text.trim().is_empty())
                .map(|text| text.to_string())
                .unwrap_or_else(|| snapshot.detail().to_string());
            (
                phase_word(snapshot.phase).to_string(),
                detail,
                host.partial().map(|text| text.to_string()),
                host.overlay_status_label(),
                host.tray_status().label(),
                snapshot.model.clone(),
            )
        };

        div()
            .size_full()
            .debug_selector(|| "scribe-main".into())
            .flex()
            .flex_col()
            .bg(theme::surface())
            .text_color(theme::text())
            .font_family(theme::ui_font())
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
                                    .child("dictation"),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(theme::font_meta()))
                            .text_color(theme::text_muted())
                            .child("T21 walking skeleton"),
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
                            .child("Warp Scribe"),
                    )
                    .child(
                        div()
                            .text_size(px(theme::font_body()))
                            .text_color(theme::text_dim())
                            .child(
                                "Hold Right Alt to dictate, or start and stop from the tray. \
                                 History, Settings and About arrive with T22.",
                            ),
                    )
                    .child(
                        div()
                            .debug_selector(|| "scribe-status-card".into())
                            .flex()
                            .flex_col()
                            .gap_2()
                            .p_4()
                            .rounded(px(8.))
                            .bg(theme::panel())
                            .border_1()
                            .border_color(theme::hairline())
                            .child(status_row("Phase", phase))
                            .child(status_row(
                                if partial.is_some() {
                                    "Live text"
                                } else {
                                    "Last text"
                                },
                                detail,
                            ))
                            .child(status_row("Model", model))
                            .child(status_row("Overlay", overlay))
                            .child(status_row("Tray", tray)),
                    )
                    .child(
                        div()
                            .text_size(px(theme::font_meta()))
                            .text_color(theme::text_muted())
                            .child(
                                "Close this window at any time: the tray and core keep running. \
                                 Quit from the tray (or `warp-scribe-cli quit`) to stop them.",
                            ),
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
