//! The real Warp Scribe main window (T22): the family titlebar and rail with
//! History (default), About and Settings pinned to the bottom, and the kit
//! About screen with Warp Scribe's MIT identity, version facts, installed
//! siblings, `Copy version` and the full MIT licence dialog. T25 fills the
//! History pane and T30/T31 fill Settings; the shell and navigation are real
//! here.

use gpui::prelude::*;
use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, IntoElement, MouseButton, MouseMoveEvent,
    Render, Window, WindowControlArea, div, px,
};
use warpui_kit_core::about::{self, AppId, Member};
use warpui_kit_core::{icon, shell};

use super::about as scribe_about;
use crate::host::{Host, MainSection};
use crate::theme;

/// The main window view. It observes the host so section changes, phase
/// updates and settings repaint it.
pub struct MainWindow {
    host: Entity<Host>,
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
    pub fn new(host: Entity<Host>, cx: &mut Context<Self>) -> Self {
        Self::build(host, scribe_about::seeded_members(), true, cx)
    }

    /// Build the window with an explicit family list (headless probes can seed
    /// installed siblings without spawning processes).
    pub fn with_about(
        host: Entity<Host>,
        members: Vec<Member>,
        scan_about: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(host, members, scan_about, cx)
    }

    fn build(
        host: Entity<Host>,
        about_members: Vec<Member>,
        scan_about: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&host, |_, _, cx| cx.notify()).detach();
        Self {
            host,
            about_members,
            about_selected: AppId::Scribe,
            about_scanning: false,
            about_scanned: false,
            scan_about,
            titlebar_drag_pressed: false,
            zoom_retry: false,
        }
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

    fn render_history_page(&self) -> AnyElement {
        div()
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
                    .child(
                        "Your dictation history appears here in T25, with search, detail, \
                         copy and re-paste. Nothing is shown yet so this shell never invents \
                         entries.",
                    ),
            )
            .into_any_element()
    }

    fn render_settings_page(&self) -> AnyElement {
        div()
            .debug_selector(|| "scribe-settings-page".into())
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
                    .child("Settings"),
            )
            .child(
                div()
                    .text_size(px(theme::font_body()))
                    .text_color(theme::text_dim())
                    .child(
                        "The settings controls arrive in T30–T31. Start at login, close to \
                         tray, show popup and reduce motion already apply live from the \
                         settings file and the tray; palette and text size follow the shared \
                         suite controls.",
                    ),
            )
            .into_any_element()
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

    fn render_stage(&mut self, cx: &mut Context<Self>) -> AnyElement {
        match self.host.read(cx).section() {
            MainSection::History => self.render_history_page(),
            MainSection::Settings => self.render_settings_page(),
            MainSection::About => self.render_about_page(cx),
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
        let stage = self.render_stage(cx);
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
