//! The real Warp Scribe main window (T22): the family titlebar and rail with
//! History (default), About and Settings pinned to the bottom, the kit About
//! screen, the T30/T31 Settings panes, the T32 first-run Onboarding page and
//! the live History clear action the Settings link reaches. The shell,
//! navigation and these surfaces are real here; T25's full History list,
//! search, detail and re-paste build on the same page later.

use gpui::prelude::*;
use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, IntoElement, MouseButton, MouseMoveEvent,
    Render, Window, WindowControlArea, div, px,
};
use warpui_kit_core::about::{self, AppId, Member};
use warpui_kit_core::{icon, shell};

use super::about as scribe_about;
use super::onboarding::{OnboardingSeed, OnboardingUi};
use super::settings::{SettingsSeed, SettingsUi};
use super::widgets::keyboard_button;
use crate::host::{Host, MainSection};
use crate::theme;

/// The main window view. It observes the host so section changes, phase
/// updates and settings repaint it.
pub struct MainWindow {
    pub(super) host: Entity<Host>,
    pub(super) settings_ui: SettingsUi,
    pub(super) onboarding_ui: OnboardingUi,
    pub(super) history_clear_armed: bool,
    pub(super) history_clearing: bool,
    pub(super) history_notice: Option<String>,
    pub(super) history_error: Option<String>,
    about_members: Vec<Member>,
    about_selected: AppId,
    about_scanning: bool,
    about_scanned: bool,
    /// False only for probes that seed a fixed family list and must not spawn
    /// sibling `--version` processes.
    scan_about: bool,
    titlebar_drag_pressed: bool,
    zoom_retry: bool,
}

impl MainWindow {
    /// The production window: the running app's row is present immediately;
    /// installed siblings are scanned off the UI thread the first time About
    /// is shown.
    pub fn new(host: Entity<Host>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(host, scribe_about::seeded_members(), true, window, cx)
    }

    /// Build the window with an explicit family list (headless probes can seed
    /// installed siblings without spawning processes).
    pub fn with_about(
        host: Entity<Host>,
        members: Vec<Member>,
        scan_about: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(host, members, scan_about, window, cx)
    }

    fn build(
        host: Entity<Host>,
        about_members: Vec<Member>,
        scan_about: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings_seed = SettingsSeed::from_host(host.read(cx));
        let onboarding_seed = OnboardingSeed::from_host(host.read(cx));
        let settings_ui = SettingsUi::new(settings_seed, window, cx);
        let onboarding_ui = OnboardingUi::new(onboarding_seed, window, cx);
        cx.observe(&host, |this, host, cx| {
            let host = host.read(cx);
            this.sync_settings_from_host(host);
            cx.notify();
        })
        .detach();
        let mut window = Self {
            host,
            settings_ui,
            onboarding_ui,
            history_clear_armed: false,
            history_clearing: false,
            history_notice: None,
            history_error: None,
            about_members,
            about_selected: AppId::Scribe,
            about_scanning: false,
            about_scanned: false,
            scan_about,
            titlebar_drag_pressed: false,
            zoom_retry: false,
        };
        window.subscribe_settings_fields(cx);
        window.subscribe_onboarding_fields(cx);
        window
    }

    /// Re-read the installed family off the foreground thread. `detect_members`
    /// spawns `<sibling> --version` and waits on each process, so it belongs in
    /// the background executor; the seeded row stays until the scan lands.
    fn ensure_about_scan(&mut self, cx: &mut Context<Self>) {
        if !self.scan_about || self.about_scanning || self.about_scanned {
            return;
        }
        self.about_scanning = true;
        cx.spawn(async move |this, cx| {
            let members = cx
                .background_executor()
                .spawn(async { scribe_about::detect_members() })
                .await;
            let _ = this.update(cx, |this: &mut Self, cx| {
                this.about_scanning = false;
                this.about_scanned = true;
                if !members.is_empty() {
                    this.about_members = members;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_about_action(&mut self, action: about::Action, cx: &mut Context<Self>) {
        match action {
            about::Action::ReleaseNotes => {
                let url = format!("{}/releases", about::repository());
                cx.open_url(&url);
            }
            about::Action::OpenApp(id) => launch_sibling(about::app(id).binary),
            about::Action::SnapIt => launch_sibling("warp-station"),
            about::Action::CopyVersion => {
                if let Some(member) =
                    about::selected_member(&self.about_members, self.about_selected, AppId::Scribe)
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(member.version_line()));
                }
            }
        }
    }

    fn apply_about_link(&mut self, link: about::Link, cx: &mut Context<Self>) {
        if link == about::Link::License {
            self.host.update(cx, |host, cx| host.open_license(cx));
            return;
        }
        let url = link.url(about::app(self.about_selected));
        cx.open_url(&url);
    }

    fn render_titlebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let maximized = shell::is_window_maximized(window, cx);
        let zoom_available = shell::zoom_control_in_render(window, &mut self.zoom_retry);
        shell::title_bar()
            .debug_selector(|| "scribe-titlebar".into())
            // The whole bar drags; buttons occlude it and stop the press so a
            // click stays a click. Wayland needs the explicit move start.
            .window_control_area(WindowControlArea::Drag)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.titlebar_drag_pressed = true;
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.titlebar_drag_pressed = false;
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, _| {
                if this.titlebar_drag_pressed && event.pressed_button == Some(MouseButton::Left) {
                    this.titlebar_drag_pressed = false;
                    window.start_window_move();
                }
            }))
            .on_mouse_down_out(cx.listener(|this, _, _, _| {
                this.titlebar_drag_pressed = false;
            }))
            .child(
                shell::title_bar_left()
                    .debug_selector(|| "scribe-titlebar-left".into())
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(about::glyph(
                                AppId::Scribe,
                                px(theme::icon_large()),
                                theme::accent_ink(),
                            ))
                            .child(shell::wordmark(AppId::Scribe)),
                    )
                    .child(shell::bar_separator())
                    .child(
                        div()
                            .text_size(px(theme::font_meta()))
                            .text_color(theme::text_muted())
                            .child("Live dictation"),
                    ),
            )
            .child(div().flex_1().min_w_0())
            .child(
                shell::window_cluster()
                    .when(shell::minimize_control_visible(), |row| {
                        row.child(shell::window_button(
                            "scribe-minimize",
                            "Minimize",
                            true,
                            icon(
                                "icons/minus.svg",
                                px(theme::icon_medium()),
                                theme::text_muted(),
                            )
                            .into_any_element(),
                            |_, window, _| window.minimize_window(),
                        ))
                    })
                    .when(zoom_available, |row| {
                        row.child(shell::window_button(
                            "scribe-zoom",
                            shell::zoom_label(maximized),
                            true,
                            shell::zoom_glyph(maximized, theme::text_muted()),
                            cx.listener(|_, _, window, cx| {
                                window.zoom_window();
                                cx.notify();
                            }),
                        ))
                    })
                    .child(shell::window_close_button(
                        "scribe-close",
                        true,
                        icon("icons/x.svg", px(theme::icon_medium()), theme::text_muted())
                            .into_any_element(),
                        cx.listener(|this, _, _, cx| {
                            let host = this.host.clone();
                            host.update(cx, |host, cx| host.close_main(cx));
                        }),
                    )),
            )
            .into_any_element()
    }

    fn render_rail(&self, cx: &mut Context<Self>) -> AnyElement {
        let section = self.host.read(cx).section();
        shell::rail()
            .debug_selector(|| "scribe-rail".into())
            .child(
                shell::rail_item(
                    "rail-history",
                    "icons/clock.svg",
                    "History",
                    section == MainSection::History,
                )
                .debug_selector(|| "rail-history".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.host
                        .update(cx, |host, cx| host.set_section(MainSection::History, cx));
                })),
            )
            .child(div().flex_1())
            .child(
                shell::rail_item(
                    "rail-about",
                    "icons/info.svg",
                    "About",
                    section == MainSection::About,
                )
                .debug_selector(|| "rail-about".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.host
                        .update(cx, |host, cx| host.set_section(MainSection::About, cx));
                })),
            )
            .child(
                shell::rail_item(
                    "rail-settings",
                    "icons/settings.svg",
                    "Settings",
                    section == MainSection::Settings,
                )
                .debug_selector(|| "rail-settings".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.host
                        .update(cx, |host, cx| host.set_section(MainSection::Settings, cx));
                })),
            )
            .into_any_element()
    }

    fn render_history_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let count = self.host.read(cx).history_count();
        let available = count.is_some();
        let count = count.unwrap_or(0);
        let clearing = self.history_clearing;
        let armed = self.history_clear_armed;
        let notice = self.history_notice.clone();
        let error = self.history_error.clone();

        let clear_focus = self
            .settings_ui
            .focus
            .get("history_clear")
            .cloned()
            .unwrap_or_else(|| cx.focus_handle());
        let confirm_focus = self
            .settings_ui
            .focus
            .get("history_clear_confirm")
            .cloned()
            .unwrap_or_else(|| cx.focus_handle());
        let cancel_focus = self
            .settings_ui
            .focus
            .get("history_clear_cancel")
            .cloned()
            .unwrap_or_else(|| cx.focus_handle());
        let clear_entity = cx.entity();
        let confirm_entity = cx.entity();
        let cancel_entity = cx.entity();
        let clear_button = keyboard_button(
            "history-clear",
            "Clear history…",
            warpui_kit_core::controls::BtnKind::Chip,
            available && count > 0 && !clearing,
            &clear_focus,
            move |_window, cx| {
                clear_entity.update(cx, |this, cx| this.history_clear_arm(cx));
            },
        );
        let confirm_button = keyboard_button(
            "history-clear-confirm",
            if clearing {
                "Clearing…".to_string()
            } else {
                format!(
                    "Clear {count} {}",
                    if count == 1 { "entry" } else { "entries" }
                )
            },
            warpui_kit_core::controls::BtnKind::Primary(theme::on_accent()),
            available && count > 0 && !clearing,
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

        let mut page = div()
            .debug_selector(|| "scribe-history-page".into())
            .flex_1()
            .min_w_0()
            .min_h_0()
            .p(px(24.))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_size(px(theme::font_screen_title()))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("History"),
            )
            .child(
                div()
                    .text_size(px(theme::font_body()))
                    .text_color(theme::text_dim())
                    .whitespace_normal()
                    .child(
                        "History is kept locally as text and metadata, never audio paths. \
                         Clearing asks once with the exact entry count; the full list, search, \
                         detail and re-paste are the next History step.",
                    ),
            );
        if available {
            page = page.child(
                div()
                    .debug_selector(|| "history-count".into())
                    .text_size(px(theme::font_body()))
                    .text_color(theme::text())
                    .child(format!(
                        "{count} stored {}",
                        if count == 1 { "entry" } else { "entries" }
                    )),
            );
        } else {
            page = page.child(
                div()
                    .debug_selector(|| "history-unavailable".into())
                    .text_size(px(theme::font_body()))
                    .text_color(theme::text_dim())
                    .child("History is not available in this host."),
            );
        }
        if let Some(notice) = notice {
            page = page.child(
                div()
                    .debug_selector(|| "history-notice".into())
                    .text_size(px(theme::font_meta()))
                    .text_color(theme::text_dim())
                    .child(notice),
            );
        }
        if let Some(error) = error {
            page = page.child(
                div()
                    .debug_selector(|| "history-error".into())
                    .whitespace_normal()
                    .text_size(px(theme::font_meta()))
                    .text_color(warpui_kit_core::palette::DANGER)
                    .child(error),
            );
        }
        if armed {
            page = page
                .child(
                    div()
                        .debug_selector(|| "history-clear-confirm-text".into())
                        .whitespace_normal()
                        .text_size(px(theme::font_body()))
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
            page = page.child(div().flex().flex_row().child(clear_button));
        }
        page.into_any_element()
    }

    fn render_about_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.ensure_about_scan(cx);
        let entity = cx.entity();
        let pick = entity.clone();
        let on_pick = move |id: AppId, _: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            pick.update(cx, |this, cx| {
                this.about_selected = id;
                cx.notify();
            });
        };
        let act = entity.clone();
        let on_action =
            move |action: about::Action, _: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                act.update(cx, |this, cx| this.apply_about_action(action, cx));
            };
        let link_entity = entity;
        let on_link =
            move |link: about::Link, _: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                link_entity.update(cx, |this, cx| this.apply_about_link(link, cx));
            };
        shell::panes()
            .debug_selector(|| "scribe-about-page".into())
            .child(about::list(
                shell::LIST_WIDTH,
                self.about_selected,
                AppId::Scribe,
                &self.about_members,
                on_pick,
            ))
            .child(about::detail(
                self.about_selected,
                AppId::Scribe,
                &self.about_members,
                "Open Station",
                on_action,
                on_link,
            ))
            .into_any_element()
    }

    fn render_onboarding_banner(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let focus = self
            .settings_ui
            .focus
            .get("continue_setup")
            .cloned()
            .unwrap_or_else(|| cx.focus_handle());
        let entity = cx.entity();
        let button = keyboard_button(
            "not-ready-continue-setup",
            "Continue setup",
            warpui_kit_core::controls::BtnKind::Chip,
            true,
            &focus,
            move |_window, cx| {
                entity.update(cx, |this, cx| {
                    this.host.update(cx, |host, cx| host.open_onboarding(cx));
                });
            },
        );
        div()
            .debug_selector(|| "onboarding-not-ready-banner".into())
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .flex_shrink_0()
            .px(px(24.))
            .py_2()
            .bg(theme::well())
            .border_b_1()
            .border_color(theme::hairline())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(px(theme::font_body()))
                    .text_color(theme::text_dim())
                    .child("Setup is not finished. Continue setup to finish the API key, fcitx5 addon and Right Alt keybinding."),
            )
            .child(button)
            .into_any_element()
    }

    fn render_stage(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let (section, pending) = {
            let host = self.host.read(cx);
            (host.section(), host.onboarding_pending())
        };
        let page = match section {
            MainSection::History => self.render_history_page(cx),
            MainSection::Settings => self.render_settings_page(window, cx),
            MainSection::About => self.render_about_page(cx),
            MainSection::Onboarding => self.render_onboarding_page(window, cx),
        };
        if pending && section != MainSection::Onboarding {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .child(self.render_onboarding_banner(cx))
                .child(page)
                .into_any_element()
        } else {
            page
        }
    }
}

fn launch_sibling(binary: &str) {
    if let Err(error) = warpui_kit_platform::sibling::open(binary) {
        tracing::warn!("could not launch {binary}: {error}");
    }
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let titlebar = self.render_titlebar(window, cx);
        let rail = self.render_rail(cx);
        let stage = self.render_stage(window, cx);
        let (license_open, section) = {
            let host = self.host.read(cx);
            (host.license_open(), host.section())
        };

        let mut root = div()
            .size_full()
            .debug_selector(|| "scribe-main".into())
            .relative()
            .flex()
            .flex_col()
            .bg(theme::surface())
            .text_color(theme::text())
            .font_family(theme::ui_font())
            .child(titlebar)
            .child(div().flex().flex_1().min_h_0().child(rail).child(stage));

        if license_open {
            let host = self.host.clone();
            root = root.child(about::license_dialog(
                "scribe-about-license",
                "MIT License",
                scribe_about::license_body(),
                cx.listener(move |_this, _, _, cx| {
                    host.update(cx, |host, cx| host.close_license(cx));
                }),
            ));
        }
        let _ = section;
        root
    }
}
