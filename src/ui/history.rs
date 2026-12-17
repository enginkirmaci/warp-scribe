//! The T25 History view: newest-first rows over the shared history document,
//! Turkish-lenient search, a full selectable transcript with metadata, Copy,
//! Paste/Insert, Delete, two-step clear with the exact count, usage and
//! keyboard list navigation.
//!
//! History stores text and metadata only; no audio path is ever displayed.
//! Delete runs `History::remove` under the shared lock off the foreground
//! thread and writes atomically; clear uses the core's serialized history
//! path. Paste hands focus back to the external app: the host hides the main
//! window, waits for the previous target to regain focus, then asks the core's
//! target-verified (focus-token) paste helper to insert once. A target change,
//! own-window focus or missing token makes the core copy instead, and the
//! reopened window shows the safe message.

use std::collections::BTreeMap;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, FocusHandle, Focusable as _, FontWeight,
    IntoElement, KeyDownEvent, ScrollHandle, SharedString, Window, div, px,
};
use gpui_kit::base::SelectableText;
use gpui_kit::component::input::{InputEvent, InputState};
use warp_scribe_core::history::{self, Entry};
use warp_scribe_core::usage;
use warpui_kit_core::{field, shell};

use super::settings::spawn_polled;
use super::widgets::keyboard_button;
use super::window::MainWindow;
use crate::theme;

/// App-owned state of the History view.
pub struct HistoryUi {
    pub search: Entity<InputState>,
    pub query: String,
    pub selected_id: Option<String>,
    pub list_scroll: ScrollHandle,
    pub detail_scroll: ScrollHandle,
    pub focus: BTreeMap<&'static str, FocusHandle>,
    pub clear_armed: bool,
    pub clearing: bool,
    pub deleting: bool,
    pub notice: Option<String>,
    pub error: Option<String>,
}

impl HistoryUi {
    pub fn new(window: &mut Window, cx: &mut Context<MainWindow>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search history…"));
        let mut focus = BTreeMap::new();
        for key in [
            "list",
            "copy",
            "paste",
            "delete",
            "clear",
            "clear_confirm",
            "clear_cancel",
        ] {
            focus.insert(key, cx.focus_handle());
        }
        cx.subscribe(
            &search,
            |this: &mut MainWindow, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.history_search_changed(cx);
                }
            },
        )
        .detach();
        Self {
            search,
            query: String::new(),
            selected_id: None,
            list_scroll: ScrollHandle::new(),
            detail_scroll: ScrollHandle::new(),
            focus,
            clear_armed: false,
            clearing: false,
            deleting: false,
            notice: None,
            error: None,
        }
    }
}

fn format_duration(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms} ms")
    } else {
        usage::span(ms)
    }
}

fn preview(text: &str) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = one_line.chars();
    let head: String = chars.by_ref().take(110).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn meta_line(label: &str, value: String) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .gap_2()
        .min_w_0()
        .child(
            div()
                .flex_shrink_0()
                .w(px(92.))
                .text_size(px(theme::font_meta()))
                .text_color(theme::text_muted())
                .child(label.to_string()),
        )
        .child(
            div()
                .min_w_0()
                .flex_1()
                .whitespace_normal()
                .text_size(px(theme::font_meta()))
                .text_color(theme::text())
                .child(value),
        )
        .into_any_element()
}

fn notice_line(selector: &'static str, message: String, ink: gpui::Rgba) -> AnyElement {
    div()
        .id(selector)
        .debug_selector(move || selector.to_string())
        .w_full()
        .min_w_0()
        .whitespace_normal()
        .rounded(px(6.))
        .border_1()
        .border_color(theme::hairline())
        .bg(theme::well())
        .px_3()
        .py_2()
        .text_size(px(theme::font_meta()))
        .text_color(ink)
        .child(message)
        .into_any_element()
}

fn effective_selection<'a>(
    entries: &'a [Entry],
    selected_id: &Option<String>,
) -> Option<&'a Entry> {
    selected_id
        .as_deref()
        .and_then(|id| entries.iter().find(|entry| entry.id == id))
        .or_else(|| entries.first())
}

impl MainWindow {
    fn history_search_changed(&mut self, cx: &mut Context<Self>) {
        self.history_ui.query = self.history_ui.search.read(cx).value().to_string();
        cx.notify();
    }

    fn history_copy_selected(&mut self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.history_ui.notice = Some("Copied the transcript to the clipboard.".to_string());
        self.history_ui.error = None;
        cx.notify();
    }

    fn history_paste_selected(&mut self, id: String, cx: &mut Context<Self>) {
        self.host
            .update(cx, |host, cx| host.paste_history(Some(id), cx));
    }

    fn history_delete_selected(&mut self, id: String, cx: &mut Context<Self>) {
        if self.history_ui.deleting {
            return;
        }
        let Some(history) = self.host.read(cx).history() else {
            self.history_ui.error = Some("History is not available in this host.".to_string());
            cx.notify();
            return;
        };
        self.history_ui.deleting = true;
        self.history_ui.notice = None;
        self.history_ui.error = None;
        cx.notify();
        spawn_polled(
            cx,
            move || {
                let mut history = history
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                history
                    .remove(&id)
                    .map_err(|error| format!("could not delete the history entry: {error}"))
            },
            |this, result, cx| {
                this.history_ui.deleting = false;
                match result {
                    Ok(true) => {
                        this.history_ui.selected_id = None;
                        this.history_ui.notice = Some("Deleted the history entry.".to_string());
                        this.history_ui.error = None;
                    }
                    Ok(false) => {
                        this.history_ui.selected_id = None;
                        this.history_ui.error =
                            Some("That history entry is no longer in history.".to_string());
                    }
                    Err(error) => {
                        this.history_ui.error = Some(error);
                    }
                }
                cx.notify();
            },
        );
    }

    /// Start the two-step history clear confirmation (armed -> confirm). The
    /// confirm runs through the core's serialized history path off the
    /// foreground thread.
    pub(super) fn history_clear_arm(&mut self, cx: &mut Context<Self>) {
        self.history_ui.clear_armed = true;
        self.history_ui.error = None;
        self.history_ui.notice = None;
        cx.notify();
    }

    pub(super) fn history_clear_cancel(&mut self, cx: &mut Context<Self>) {
        self.history_ui.clear_armed = false;
        cx.notify();
    }

    pub(super) fn history_clear_confirm(&mut self, cx: &mut Context<Self>) {
        if self.history_ui.clearing {
            return;
        }
        self.history_ui.clear_armed = false;
        self.history_ui.clearing = true;
        self.history_ui.error = None;
        self.history_ui.notice = None;
        let core = self.host.read(cx).core_backend();
        cx.notify();
        spawn_polled(
            cx,
            move || core.history_clear(true),
            |this, result, cx| {
                this.history_ui.clearing = false;
                match result {
                    Ok(count) => {
                        this.history_ui.selected_id = None;
                        this.history_ui.error = None;
                        this.history_ui.notice = Some(format!(
                            "Cleared {count} history {}.",
                            if count == 1 { "entry" } else { "entries" }
                        ));
                    }
                    Err(error) => {
                        this.history_ui.error = Some(error);
                        this.history_ui.notice = None;
                    }
                }
                cx.notify();
            },
        );
    }

    /// `(all oldest-first, filtered newest-first, usage text)` from the shared
    /// history document.
    fn history_data(&self, cx: &App) -> Option<(Vec<Entry>, Vec<Entry>, String)> {
        let handle = self.host.read(cx).history()?;
        let history = handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let all = history.entries().to_vec();
        let filtered: Vec<Entry> = history
            .search(&self.history_ui.query)
            .into_iter()
            .cloned()
            .collect();
        let usage_text = usage::Report::from_entries(&all, history::now_ms()).render();
        Some((all, filtered, usage_text))
    }

    pub(super) fn render_history_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let data = self.history_data(cx);
        let total = data.as_ref().map(|(all, _, _)| all.len());
        let filtered: Vec<Entry> = data
            .as_ref()
            .map(|(_, filtered, _)| filtered.clone())
            .unwrap_or_default();
        let usage_text = data.as_ref().map(|(_, _, usage)| usage.clone());
        let selected_id = effective_selection(&filtered, &self.history_ui.selected_id)
            .map(|entry| entry.id.clone());
        let selected_entry = selected_id
            .as_deref()
            .and_then(|id| filtered.iter().find(|entry| entry.id == id).cloned());
        let query_active = !self.history_ui.query.trim().is_empty();

        let compact = window.viewport_size().width < px(900.);
        let list_width = if compact {
            theme::scaled(220.)
        } else {
            theme::scaled(360.)
        };

        // ---- list pane -----------------------------------------------------
        let search = self.history_ui.search.clone();
        let list_focus = self
            .history_ui
            .focus
            .get("list")
            .cloned()
            .unwrap_or_else(|| cx.focus_handle());
        let clear_focus = self
            .history_ui
            .focus
            .get("clear")
            .cloned()
            .unwrap_or_else(|| cx.focus_handle());
        let confirm_focus = self
            .history_ui
            .focus
            .get("clear_confirm")
            .cloned()
            .unwrap_or_else(|| cx.focus_handle());
        let cancel_focus = self
            .history_ui
            .focus
            .get("clear_cancel")
            .cloned()
            .unwrap_or_else(|| cx.focus_handle());
        let clearing = self.history_ui.clearing;
        let clear_armed = self.history_ui.clear_armed;
        let clear_enabled = total.unwrap_or(0) > 0 && !clearing;

        let clear_entity = cx.entity();
        let clear_button = keyboard_button(
            "history-clear",
            "Clear history…",
            warpui_kit_core::controls::BtnKind::Chip,
            clear_enabled && !clear_armed,
            &clear_focus,
            move |_window, cx| {
                clear_entity.update(cx, |this, cx| this.history_clear_arm(cx));
            },
        );
        let confirm_entity = cx.entity();
        let cancel_entity = cx.entity();
        let confirm_button = keyboard_button(
            "history-clear-confirm",
            if clearing {
                "Clearing…".to_string()
            } else {
                format!(
                    "Clear {} {}",
                    total.unwrap_or(0),
                    if total == Some(1) { "entry" } else { "entries" }
                )
            },
            warpui_kit_core::controls::BtnKind::Primary(theme::on_accent()),
            clear_enabled,
            &confirm_focus,
            move |_window, cx| {
                confirm_entity.update(cx, |this, cx| this.history_clear_confirm(cx));
            },
        );
        let cancel_button = keyboard_button(
            "history-clear-cancel",
            "Cancel",
            warpui_kit_core::controls::BtnKind::Chip,
            !clearing,
            &cancel_focus,
            move |_window, cx| {
                cancel_entity.update(cx, |this, cx| this.history_clear_cancel(cx));
            },
        );

        let mut clear_area = div().flex().flex_col().gap_2().w_full().min_w_0();
        if total == Some(0) && !clear_armed {
            clear_area = clear_area.child(clear_button);
        } else if clear_armed {
            let count = total.unwrap_or(0);
            clear_area = clear_area
                .child(
                    div()
                        .debug_selector(|| "history-clear-confirm-text".into())
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(px(theme::font_meta()))
                        .text_color(theme::text())
                        .child(format!(
                            "Clear all {count} history {}? This cannot be undone.",
                            if count == 1 { "entry" } else { "entries" }
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(confirm_button)
                        .child(cancel_button),
                );
        } else {
            clear_area = clear_area.child(clear_button);
        }

        let count_text = match total {
            Some(count) => format!(
                "{count} stored {}",
                if count == 1 { "entry" } else { "entries" }
            ),
            None => "History is not available in this host.".to_string(),
        };
        let mut header = div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .pt_3p5()
            .pb_3()
            .border_b_1()
            .border_color(theme::hairline())
            .child(
                div()
                    .text_size(px(theme::font_list_title()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child("History"),
            )
            .child(
                div()
                    .debug_selector(|| "history-count".into())
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child(count_text),
            );
        if let Some(usage) = usage_text {
            header = header.child(
                div()
                    .debug_selector(|| "history-usage".into())
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .font_family(theme::code_font())
                    .text_size(px(theme::font_mono_meta()))
                    .text_color(theme::text_dim())
                    .child(usage),
            );
        }
        header = header
            .child(field::text("history-search", &search, window, cx))
            .child(clear_area);

        let ids: Vec<String> = filtered.iter().map(|entry| entry.id.clone()).collect();
        let current_index = selected_id
            .as_ref()
            .and_then(|id| ids.iter().position(|candidate| candidate == id));
        let entity_keys = cx.entity();
        let ids_for_keys = ids.clone();
        let list = div()
            .id("history-list")
            .debug_selector(|| "history-list".into())
            .track_focus(&list_focus)
            .on_key_down(move |event: &KeyDownEvent, _window, cx| {
                let count = ids_for_keys.len();
                if count == 0 {
                    return;
                }
                let current = current_index.unwrap_or(0);
                let next = match event.keystroke.key.as_str() {
                    "down" => Some((current + 1).min(count - 1)),
                    "up" => Some(current.saturating_sub(1)),
                    "home" => Some(0),
                    "end" => Some(count - 1),
                    _ => None,
                };
                if let Some(next) = next {
                    let id = ids_for_keys[next].clone();
                    entity_keys.update(cx, |this, cx| {
                        this.history_ui.selected_id = Some(id);
                        cx.notify();
                    });
                    cx.stop_propagation();
                }
            });

        let mut list = list.flex().flex_col().w_full().min_w_0();
        if filtered.is_empty() {
            if data.is_none() {
                list = list.child(
                    div()
                        .debug_selector(|| "history-unavailable".into())
                        .p_4()
                        .whitespace_normal()
                        .text_size(px(theme::font_body()))
                        .text_color(theme::text_dim())
                        .child("History is not available in this host."),
                );
            } else if query_active {
                list = list.child(
                    div()
                        .debug_selector(|| "history-empty-search".into())
                        .p_4()
                        .whitespace_normal()
                        .text_size(px(theme::font_body()))
                        .text_color(theme::text_dim())
                        .child("No history entries match this search."),
                );
            } else {
                list = list.child(
                    div()
                        .debug_selector(|| "history-empty".into())
                        .p_4()
                        .whitespace_normal()
                        .text_size(px(theme::font_body()))
                        .text_color(theme::text_dim())
                        .child("No dictations yet. Finished dictations appear here as text and metadata; audio is never stored."),
                );
            }
        } else {
            for (index, entry) in filtered.iter().enumerate() {
                let entry_id = entry.id.clone();
                let is_selected = selected_id.as_deref() == Some(entry.id.as_str());
                let selector = format!("history-row-{index}");
                let sel = selector.clone();
                let row_id = SharedString::from(format!("history-row-id-{index}"));
                let focus_for_click = list_focus.clone();
                let id_for_click = entry_id.clone();
                let entity = cx.entity();
                let mut row = shell::list_row(row_id, is_selected)
                    .debug_selector(move || sel.clone())
                    .role(gpui::Role::Button)
                    .aria_label(format!("History entry {}", index + 1))
                    .on_click(move |_, window, cx| {
                        entity.update(cx, |this, cx| {
                            this.history_ui.selected_id = Some(id_for_click.clone());
                            cx.notify();
                        });
                        window.focus(&focus_for_click, cx);
                    });
                let mut meta = format!(
                    "{} · {}",
                    history::format_timestamp(entry.ended_at),
                    format_duration(entry.duration_ms)
                );
                if let Some(source) = &entry.source {
                    meta.push_str(&format!(" · {source}"));
                } else if let Some(outcome) = &entry.outcome {
                    meta.push_str(&format!(" · {outcome}"));
                }
                row = row.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .min_w_0()
                        .w_full()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(theme::font_body()))
                                .text_color(theme::text())
                                .child(preview(&entry.text)),
                        )
                        .child(
                            div()
                                .text_size(px(theme::font_meta()))
                                .text_color(theme::text_dim())
                                .child(meta),
                        ),
                );
                list = list.child(row);
            }
        }

        let list_scroll = self.history_ui.list_scroll.clone();
        let list_pane = shell::list_pane(list_width).child(header).child(
            div()
                .id("history-list-scroll")
                .debug_selector(|| "history-list-scroll".into())
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.history_ui.list_scroll)
                .on_scroll(
                    cx.listener(move |_, event: &gpui::ScrollEvent, window, cx| {
                        warpui_kit_core::scroll::consume_wheel(&list_scroll, event, window, cx);
                    }),
                )
                .child(list),
        );

        // ---- detail pane ---------------------------------------------------
        let copy_focus = self
            .history_ui
            .focus
            .get("copy")
            .cloned()
            .unwrap_or_else(|| cx.focus_handle());
        let paste_focus = self
            .history_ui
            .focus
            .get("paste")
            .cloned()
            .unwrap_or_else(|| cx.focus_handle());
        let delete_focus = self
            .history_ui
            .focus
            .get("delete")
            .cloned()
            .unwrap_or_else(|| cx.focus_handle());

        let mut detail = shell::detail_pane().debug_selector(|| "history-detail".into());
        let mut notices = div().flex().flex_col().gap_2().w_full().min_w_0();
        if let Some(notice) = self.history_ui.notice.clone() {
            notices = notices.child(notice_line("history-notice", notice, theme::text_dim()));
        }
        if let Some(error) = self.history_ui.error.clone() {
            notices = notices.child(notice_line(
                "history-error",
                error,
                warpui_kit_core::palette::DANGER,
            ));
        }
        if let Some(notice) = self.host.read(cx).last_paste_notice().map(str::to_string) {
            notices = notices.child(notice_line(
                "history-paste-notice",
                notice,
                theme::text_dim(),
            ));
        }
        if let Some(error) = self.host.read(cx).last_paste_error().map(str::to_string) {
            notices = notices.child(notice_line(
                "history-paste-error",
                error,
                warpui_kit_core::palette::DANGER,
            ));
        }

        if let Some(entry) = selected_entry.clone() {
            let text = entry.text.clone();
            let id = entry.id.clone();
            let copy_entity = cx.entity();
            let copy_button = keyboard_button(
                "history-copy",
                "Copy",
                warpui_kit_core::controls::BtnKind::Chip,
                true,
                &copy_focus,
                move |_window, cx| {
                    let text = text.clone();
                    copy_entity.update(cx, |this, cx| this.history_copy_selected(text, cx));
                },
            );
            let paste_entity = cx.entity();
            let paste_text_id = id.clone();
            let snapshot_active = self.host.read(cx).snapshot().is_active();
            let paste_in_flight = self.host.read(cx).paste_in_flight();
            let paste_button = keyboard_button(
                "history-paste",
                "Paste",
                warpui_kit_core::controls::BtnKind::Chip,
                !snapshot_active && !paste_in_flight,
                &paste_focus,
                move |_window, cx| {
                    let id = paste_text_id.clone();
                    paste_entity.update(cx, |this, cx| this.history_paste_selected(id, cx));
                },
            );
            let delete_entity = cx.entity();
            let delete_id = id.clone();
            let deleting = self.history_ui.deleting;
            let delete_button = keyboard_button(
                "history-delete",
                "Delete",
                warpui_kit_core::controls::BtnKind::Chip,
                !deleting,
                &delete_focus,
                move |_window, cx| {
                    let id = delete_id.clone();
                    delete_entity.update(cx, |this, cx| this.history_delete_selected(id, cx));
                },
            );
            let mut actions = div().flex().flex_row().items_center().gap_2();
            actions = actions
                .child(copy_button)
                .child(paste_button)
                .child(delete_button);
            let mut detail_head = div()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_2()
                .px(px(24.))
                .pt_4()
                .pb_3()
                .border_b_1()
                .border_color(theme::hairline());
            if self.history_ui.notice.is_some()
                || self.history_ui.error.is_some()
                || self.host.read(cx).last_paste_notice().is_some()
                || self.host.read(cx).last_paste_error().is_some()
            {
                detail_head = detail_head.child(notices);
            }
            detail_head = detail_head
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(theme::font_screen_title()))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text())
                                .child("Transcript"),
                        )
                        .child(actions),
                )
                .child(
                    div()
                        .debug_selector(|| "history-paste-hint".into())
                        .whitespace_normal()
                        .text_size(px(theme::font_meta()))
                        .text_color(theme::text_dim())
                        .child(history_paste_hint()),
                );
            detail = detail.child(detail_head);

            let mut meta_rows = vec![
                meta_line("Started", history::format_timestamp(entry.started_at)),
                meta_line("Ended", history::format_timestamp(entry.ended_at)),
                meta_line("Duration", format_duration(entry.duration_ms)),
                meta_line("Model", entry.model.clone()),
                meta_line("Language", entry.language.clone()),
            ];
            if let Some(outcome) = &entry.outcome {
                meta_rows.push(meta_line("Outcome", outcome.clone()));
            }
            if let Some(source) = &entry.source {
                meta_rows.push(meta_line("Source", source.clone()));
            }
            if let Some(error) = &entry.error {
                meta_rows.push(meta_line("Error", error.clone()));
            }
            let mut meta = div()
                .debug_selector(|| "history-detail-meta".into())
                .flex()
                .flex_col()
                .gap_1()
                .w_full()
                .min_w_0();
            for row in meta_rows {
                meta = meta.child(row);
            }
            let detail_scroll = self.history_ui.detail_scroll.clone();
            detail = detail.child(
                div()
                    .id("history-detail-scroll")
                    .debug_selector(|| "history-detail-scroll".into())
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.history_ui.detail_scroll)
                    .on_scroll(
                        cx.listener(move |_, event: &gpui::ScrollEvent, window, cx| {
                            warpui_kit_core::scroll::consume_wheel(
                                &detail_scroll,
                                event,
                                window,
                                cx,
                            );
                        }),
                    )
                    .p(px(24.))
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(meta)
                    .child(
                        div()
                            .debug_selector(|| "history-detail-text".into())
                            .w_full()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(px(theme::font_body()))
                            .text_color(theme::text())
                            .font_family(theme::ui_font())
                            .child(SelectableText::new(
                                "history-detail-selectable",
                                entry.text.clone(),
                            )),
                    ),
            );
        } else {
            let mut detail_head = div()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_2()
                .px(px(24.))
                .pt_4()
                .pb_3()
                .border_b_1()
                .border_color(theme::hairline());
            if self.history_ui.notice.is_some()
                || self.history_ui.error.is_some()
                || self.host.read(cx).last_paste_notice().is_some()
                || self.host.read(cx).last_paste_error().is_some()
            {
                detail_head = detail_head.child(notices);
            }
            detail_head = detail_head.child(
                div()
                    .text_size(px(theme::font_screen_title()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child("Transcript"),
            );
            detail = detail.child(detail_head).child(
                div()
                    .debug_selector(|| "history-detail-empty".into())
                    .p(px(24.))
                    .whitespace_normal()
                    .text_size(px(theme::font_body()))
                    .text_color(theme::text_dim())
                    .child(if data.is_none() {
                        "History is not available in this host."
                    } else if query_active {
                        "Select a matching entry, or clear the search."
                    } else {
                        "Select a history entry to see its full text and metadata."
                    }),
            );
        }

        shell::panes()
            .debug_selector(|| "scribe-history-page".into())
            .child(list_pane)
            .child(detail)
            .into_any_element()
    }
}

fn history_paste_hint() -> &'static str {
    #[cfg(windows)]
    {
        "Paste hides this window, lets the previous app regain focus, then types the transcript once with Unicode SendInput only if the original non-elevated external window still has focus. Elevated or administrator windows, UAC and the secure desktop, Warp Scribe's own windows, and unconfirmed targets are never injected into; the transcript is copied to the clipboard instead."
    }
    #[cfg(not(windows))]
    {
        "Paste hides this window, lets the previous app regain focus, then inserts once through the focus-token addon. If the target cannot be confirmed it copies instead, and never pastes into Warp Scribe itself."
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn windows_history_paste_hint_describes_the_guarded_native_route() {
        let copy = history_paste_hint().to_ascii_lowercase();
        assert!(copy.contains("unicode sendinput"));
        assert!(copy.contains("non-elevated external window"));
        assert!(copy.contains("elevated or administrator windows"));
        assert!(copy.contains("uac"));
        assert!(copy.contains("secure desktop"));
        assert!(copy.contains("own windows"));
        assert!(copy.contains("copied to the clipboard"));
        for linux_only in ["fcitx", "addon", "focus-token", "hyprland", "d-bus"] {
            assert!(
                !copy.contains(linux_only),
                "Windows History hint still mentions {linux_only}"
            );
        }
    }
}

// ---- probe accessors (read-only) -------------------------------------------

impl MainWindow {
    #[doc(hidden)]
    pub fn history_action_focus(&self, key: &str) -> Option<FocusHandle> {
        self.history_ui.focus.get(key).cloned()
    }

    #[doc(hidden)]
    pub fn history_search_focus(&self, cx: &App) -> FocusHandle {
        self.history_ui.search.read(cx).focus_handle(cx)
    }

    #[doc(hidden)]
    pub fn history_visible_entries(&self, cx: &App) -> Vec<Entry> {
        self.history_data(cx)
            .map(|(_, filtered, _)| filtered)
            .unwrap_or_default()
    }

    #[doc(hidden)]
    pub fn history_selected_entry(&self, cx: &App) -> Option<Entry> {
        let (_, filtered, _) = self.history_data(cx)?;
        effective_selection(&filtered, &self.history_ui.selected_id).cloned()
    }

    #[doc(hidden)]
    pub fn history_usage_text(&self, cx: &App) -> Option<String> {
        self.history_data(cx).map(|(_, _, usage)| usage)
    }

    #[doc(hidden)]
    pub fn history_clear_state(&self) -> (bool, bool, Option<String>, Option<String>) {
        (
            self.history_ui.clear_armed,
            self.history_ui.clearing,
            self.history_ui.notice.clone(),
            self.history_ui.error.clone(),
        )
    }
}
