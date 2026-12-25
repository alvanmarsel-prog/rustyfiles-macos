//! macOS-style Universal Top Menu Bar (`rf-app::dock::menubar`).
//!
//! Draws a fixed 28 px translucent bar across the top edge of the primary monitor inside the
//! `--dock` / `--shell` process, displaying:
//! - Left: System menu (`⌘`), active application name (bold), and dynamic Universal Menus
//!   (Tier 1 Finder Native, Tier 2A Win32 `HMENU`, Tier 2B UI Automation `MenuBar`, Tier 3 Universal Fallback).
//! - Right: Spotlight (`quick_search`), Control Center (`control_centre`), Notifications (`notif_view`),
//!   and macOS-formatted Date & Time (`cal_view`).

use std::time::{Duration, Instant};

use chrono::{Datelike, Local, Timelike};
use gpui::*;
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::dock::island;
use rf_win::dock::layout::Rect;
use rf_win::dock::panel as geo;
use rf_win::menubar::{
    self, BAR_HEIGHT_LOGICAL, MenuAction, MenuBarSnapshot, MenuEntry,
};

use super::actions;
use super::host::{self, MonId};
use super::launchpad;
use super::panel;
use super::popup_win;
use crate::settings::Settings;

const FOCUS_POLL: Duration = Duration::from_millis(300);
const CLOCK_POLL: Duration = Duration::from_secs(5);
const DROPDOWN_WATCH: Duration = Duration::from_millis(50);
const DROPDOWN_ANIM_MS: f32 = 115.0;
const DROPDOWN_W: f32 = 264.0;
const SEARCH_BAR_H: f32 = 34.0;
const ROW_H: f32 = 26.0;
const SEP_H: f32 = 9.0;
const PAD_V: f32 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveMenu {
    System,
    Top(usize),
}

struct MenuBarHost {
    bar_win: WindowHandle<MenuBarView>,
    bar_hwnd: isize,
    bar_view: Entity<MenuBarView>,
    bar_rect: Rect,
    scale: f32,
    dropdown: Option<DropdownMade>,
    dropdown_open: bool,
    active_menu: Option<ActiveMenu>,
    dropdown_rect: Rect,
    dropdown_opened_at: Option<Instant>,
    dropdown_mouse_was_down: bool,
    dropdown_serial: u64,
    dropdown_watcher: Option<Task<()>>,
    _focus_task: Task<()>,
    _clock_task: Task<()>,
    last_hwnd: isize,
    hidden_fullscreen: bool,
}

struct DropdownMade {
    handle: WindowHandle<DropdownView>,
    hwnd: isize,
}

impl Global for MenuBarHost {}

fn host_mut(cx: &mut App) -> Option<&mut MenuBarHost> {
    if cx.has_global::<MenuBarHost>() {
        Some(cx.global_mut::<MenuBarHost>())
    } else {
        None
    }
}

/// The screen rectangle of the top menu bar (device px), when active and visible.
pub(crate) fn bar_rect(cx: &App) -> Option<Rect> {
    cx.try_global::<MenuBarHost>()
        .filter(|h| !h.hidden_fullscreen)
        .map(|h| h.bar_rect)
}

/// Called on Dock start and whenever `settings.toml` is reloaded.
pub(crate) fn on_settings(cx: &mut App) {
    let want = cx.try_global::<Settings>().is_some_and(|s| s.macos_menubar_enabled);
    match (want, cx.has_global::<MenuBarHost>()) {
        (true, false) => start(cx),
        (false, true) => stop(cx),
        (true, true) => refresh_appearance(cx),
        (false, false) => {}
    }
}

/// Called when fullscreen state changes on the primary monitor.
pub(crate) fn sync_fullscreen(hidden: bool, cx: &mut App) {
    let Some(h) = host_mut(cx) else { return };
    if h.hidden_fullscreen == hidden {
        return;
    }
    h.hidden_fullscreen = hidden;
    let bar_hwnd = h.bar_hwnd;
    let rect = h.bar_rect;
    if hidden {
        close_dropdown(cx);
        launchpad::close(cx);
        cx.spawn(async move |_| {
            let _ = island::set_visible(bar_hwnd, false);
        })
        .detach();
    } else {
        cx.spawn(async move |_| {
            let _ = island::place(bar_hwnd, rect);
            let _ = island::set_visible(bar_hwnd, true);
        })
        .detach();
    }
}

/// Clean shutdown when the Dock/Shell process stops.
pub(crate) fn stop(cx: &mut App) {
    if !cx.has_global::<MenuBarHost>() {
        return;
    }
    let h = cx.remove_global::<MenuBarHost>();
    if let Some(dd) = h.dropdown {
        rf_win::glass::detach(dd.hwnd);
        let _ = dd.handle.update(cx, |_, window, _| window.remove_window());
    }
    rf_win::glass::detach(h.bar_hwnd);
    let _ = h.bar_win.update(cx, |_, window, _| window.remove_window());
    log::info!("menubar: stopped");
}

pub(crate) fn refresh_appearance(cx: &mut App) {
    if let Some(h) = cx.try_global::<MenuBarHost>() {
        let view = h.bar_view.clone();
        let _ = view.update(cx, |_, cx| cx.notify());
    }
}

fn start(cx: &mut App) {
    let Some(mon) = rf_win::dock::primary_monitor() else {
        log::warn!("menubar: no primary monitor available");
        return;
    };
    let scale = mon.scale();
    let h_px = (BAR_HEIGHT_LOGICAL * scale).round().max(24.0) as i32;
    let bar_rect = Rect::new(mon.rect.left, mon.rect.top, mon.rect.right, mon.rect.top + h_px);
    let logical_w = (bar_rect.width() as f32 / scale).max(320.0);
    let logical_h = BAR_HEIGHT_LOGICAL;
    let display = cx.primary_display().map(|d| d.id());

    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(bar_rect.left as f32 / scale), px(bar_rect.top as f32 / scale)),
            size(px(logical_w), px(logical_h)),
        ))),
        window_min_size: Some(size(px(1.0), px(1.0))),
        display_id: display,
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        inactive_frame_interval: None,
        ..Default::default()
    };

    let mut view_holder: Option<Entity<MenuBarView>> = None;
    let handle = match cx.open_window_sync(opts, |_, cx| {
        let v = cx.new(|_| MenuBarView::new());
        view_holder = Some(v.clone());
        v
    }) {
        Ok(h) => h,
        Err(e) => {
            log::error!("menubar: failed to open top bar window: {e:#}");
            return;
        }
    };
    let Some(bar_view) = view_holder else { return };
    let bar_hwnd = handle
        .update(cx, |_, window, _| crate::look::window::hwnd_of(window))
        .unwrap_or(0);
    if bar_hwnd == 0 {
        log::error!("menubar: failed to acquire HWND");
        return;
    }

    // Style, place, and attach GPU frosted glass behind the top bar off the update stack.
    let fullscreen = host::is_fullscreen_on(MonId::HOME, cx);
    let dark = is_dark(cx);
    cx.spawn(async move |_| {
        let _ = island::make_popup(bar_hwnd);
        let _ = island::place(bar_hwnd, bar_rect);
        let _ = island::set_visible(bar_hwnd, !fullscreen);
        rf_win::glass::attach_with(
            bar_hwnd,
            rf_win::glass::GlassOptions {
                dark,
                radius_px: Some(0.0),
                cut_corners: false,
                shape: None,
                shadow: None,
                notch_ear: None,
            },
        );
    })
    .detach();

    // Background watcher: polls active foreground window and updates menus only on change.
    let bar_view_focus = bar_view.clone();
    let focus_task = cx.spawn(async move |cx| {
        let mut last_hwnd: isize = -1;
        loop {
            let fg = cx
                .background_executor()
                .spawn(async { menubar::active_user_hwnd() })
                .await;
            let next_hwnd = fg.unwrap_or(0);
            let dropdown_open = cx
                .update(|cx| cx.try_global::<MenuBarHost>().is_some_and(|h| h.dropdown_open));
            // Do not swap the active menu bar while the user is navigating an open dropdown.
            if !dropdown_open && next_hwnd != last_hwnd {
                last_hwnd = next_hwnd;
                let snapshot = cx
                    .background_executor()
                    .spawn(async move { menubar::inspect_window(next_hwnd) })
                    .await;
                let _ = cx.update(|cx| {
                    if let Some(h) = host_mut(cx) {
                        h.last_hwnd = next_hwnd;
                    }
                    let _ = bar_view_focus.update(cx, |v, cx| {
                        v.snapshot = snapshot;
                        cx.notify();
                    });
                });
            }
            cx.background_executor().timer(FOCUS_POLL).await;
        }
    });

    // Clock + macOS Privacy indicator (Mic/Camera in-use) updater
    let bar_view_clock = bar_view.clone();
    let clock_task = cx.spawn(async move |cx| {
        loop {
            let text = format_macos_clock();
            let in_use = cx
                .background_executor()
                .spawn(async { rf_win::sysstatus::inuse::read() })
                .await;
            let mic_on = !in_use.microphone.is_empty();
            let cam_on = !in_use.camera.is_empty();
            let _ = cx.update(|cx| {
                let _ = bar_view_clock.update(cx, |v, cx| {
                    if v.clock_text != text || v.mic_in_use != mic_on || v.cam_in_use != cam_on {
                        v.clock_text = text;
                        v.mic_in_use = mic_on;
                        v.cam_in_use = cam_on;
                        cx.notify();
                    }
                });
            });
            cx.background_executor().timer(CLOCK_POLL).await;
        }
    });

    cx.set_global(MenuBarHost {
        bar_win: handle,
        bar_hwnd,
        bar_view,
        bar_rect,
        scale,
        dropdown: None,
        dropdown_open: false,
        active_menu: None,
        dropdown_rect: Rect::default(),
        dropdown_opened_at: None,
        dropdown_mouse_was_down: false,
        dropdown_serial: 0,
        dropdown_watcher: None,
        _focus_task: focus_task,
        _clock_task: clock_task,
        last_hwnd: 0,
        hidden_fullscreen: fullscreen,
    });
    log::info!("menubar: started at {:?} (scale={scale})", bar_rect);
}

fn format_macos_clock() -> String {
    let now = Local::now();
    let weekday = match now.weekday() {
        chrono::Weekday::Mon => "lun",
        chrono::Weekday::Tue => "mar",
        chrono::Weekday::Wed => "mié",
        chrono::Weekday::Thu => "jue",
        chrono::Weekday::Fri => "vie",
        chrono::Weekday::Sat => "sáb",
        chrono::Weekday::Sun => "dom",
    };
    let month = match now.month() {
        1 => "ene",
        2 => "feb",
        3 => "mar",
        4 => "abr",
        5 => "may",
        6 => "jun",
        7 => "jul",
        8 => "ago",
        9 => "sep",
        10 => "oct",
        11 => "nov",
        _ => "dic",
    };
    format!("{weekday} {} {month}  {:02}:{:02}", now.day(), now.hour(), now.minute())
}

fn is_dark(_cx: &App) -> bool {
    crate::settings::effective_dark()
}

// ---------------------------------------------------------------- Dropdown management

fn ensure_dropdown(cx: &mut App) -> Option<(WindowHandle<DropdownView>, isize)> {
    if let Some(dd) = cx.try_global::<MenuBarHost>().and_then(|h| h.dropdown.as_ref()) {
        return Some((dd.handle, dd.hwnd));
    }
    let (bar_rect, scale) = cx.try_global::<MenuBarHost>().map(|h| (h.bar_rect, h.scale))?;
    let display = cx.primary_display().map(|d| d.id());
    let handle = popup_win::open_hidden(
        (DROPDOWN_W, 200.0),
        display,
        bar_rect,
        scale,
        close_dropdown,
        |_, cx| DropdownView::new(cx),
        cx,
    )?;
    let hwnd = handle
        .update(cx, |_, window, _| crate::look::window::hwnd_of(window))
        .ok()
        .filter(|h| *h != 0)?;
    if let Some(h) = host_mut(cx) {
        h.dropdown = Some(DropdownMade { handle, hwnd });
    }
    Some((handle, hwnd))
}

fn toggle_or_switch_menu(which: ActiveMenu, anchor_x_logical: f32, hover_only: bool, cx: &mut App) {
    let currently_open = cx.try_global::<MenuBarHost>().is_some_and(|h| h.dropdown_open);
    let current_which = cx.try_global::<MenuBarHost>().and_then(|h| h.active_menu);
    if hover_only {
        if !currently_open || current_which == Some(which) {
            return;
        }
    } else if currently_open && current_which == Some(which) {
        close_dropdown(cx);
        return;
    }

    let (items, is_help_menu, all_commands) = match which {
        ActiveMenu::System => (menubar::system_menu_items(), false, Vec::new()),
        ActiveMenu::Top(idx) => {
            let Some(view) = cx.try_global::<MenuBarHost>().map(|h| h.bar_view.clone()) else { return };
            let snap = view.read(cx).snapshot.clone();
            let menu = snap.menus.get(idx);
            let is_help = menu.is_some_and(|m| m.title.eq_ignore_ascii_case("Ayuda") || m.title.eq_ignore_ascii_case("Help"));
            let all_cmds = if is_help { collect_searchable_commands(&snap) } else { Vec::new() };
            let items = menu.map(|m| m.items.clone()).unwrap_or_default();
            (items, is_help, all_cmds)
        }
    };
    if items.is_empty() {
        return;
    }

    let Some((handle, hwnd)) = ensure_dropdown(cx) else { return };
    let Some((bar_rect, scale, bar_view)) = cx
        .try_global::<MenuBarHost>()
        .map(|h| (h.bar_rect, h.scale, h.bar_view.clone()))
    else {
        return;
    };

    let search_extra = if is_help_menu { SEARCH_BAR_H + SEP_H } else { 0.0 };
    let height_logical = (measure_dropdown_height(&items) + search_extra).min(560.0);
    let w_px = (DROPDOWN_W * scale).round() as i32;
    let h_px = (height_logical * scale).round() as i32;
    let raw_x = bar_rect.left + (anchor_x_logical * scale).round() as i32;
    let max_x = (bar_rect.right - w_px - (4.0 * scale).round() as i32).max(bar_rect.left);
    let x = raw_x.clamp(bar_rect.left + 2, max_x);
    let y = bar_rect.bottom + (2.0 * scale).round() as i32;
    let dd_rect = Rect::from_xywh(x, y, w_px, h_px);
    let dark = is_dark(cx);

    let _ = handle.update(cx, |v, window, cx| {
        v.set_root_items(items, dark, !hover_only, is_help_menu, all_commands);
        if is_help_menu {
            v.focus.focus(window, cx);
        }
        cx.notify();
    });
    let _ = bar_view.update(cx, |v, cx| {
        v.active_menu = Some(which);
        cx.notify();
    });

    let serial = {
        let Some(h) = host_mut(cx) else { return };
        h.dropdown_serial += 1;
        h.dropdown_open = true;
        h.active_menu = Some(which);
        h.dropdown_rect = dd_rect;
        h.dropdown_opened_at = Some(Instant::now());
        h.dropdown_mouse_was_down = geo::any_button_down();
        h.dropdown_serial
    };

    let dd_radius_px = 12.0 * scale;
    let focus_help = is_help_menu;
    cx.spawn(async move |cx| {
        geo::prepare_panel_window(hwnd);
        rf_win::window::set_dark_mode(hwnd, dark);
        geo::show_at(hwnd, dd_rect);
        if focus_help {
            rf_win::window::bring_to_front_quietly(hwnd);
        }
        rf_win::glass::attach_with(
            hwnd,
            rf_win::glass::GlassOptions {
                dark,
                radius_px: Some(dd_radius_px),
                cut_corners: true,
                shape: None,
                shadow: Some(rf_win::glass::Shadow::SOFT),
                notch_ear: None,
            },
        );
        if !hover_only {
            let start = Instant::now();
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                let elapsed = start.elapsed().as_secs_f32() * 1000.0;
                let done = elapsed >= DROPDOWN_ANIM_MS;
                let keep = cx.update(|cx| {
                    let ok = cx.try_global::<MenuBarHost>().is_some_and(|h| h.dropdown_open && h.dropdown_serial == serial);
                    if !ok {
                        return false;
                    }
                    let _ = handle.update(cx, |v, _, cx| {
                        v.step_open_anim(elapsed);
                        cx.notify();
                    });
                    !done
                });
                if !keep {
                    break;
                }
            }
        }
    })
    .detach();

    let watcher = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(DROPDOWN_WATCH).await;
            let keep = cx.update(|cx| watch_dropdown(serial, cx));
            if !keep {
                break;
            }
        }
    });
    if let Some(h) = host_mut(cx) {
        h.dropdown_watcher = Some(watcher);
    }
}

fn watch_dropdown(serial: u64, cx: &mut App) -> bool {
    let Some(h) = host_mut(cx) else { return false };
    if !h.dropdown_open || h.dropdown_serial != serial {
        return false;
    }
    if menubar::escape_pressed() {
        close_dropdown(cx);
        return false;
    }
    let down = geo::any_button_down();
    let just_pressed = down && !h.dropdown_mouse_was_down;
    h.dropdown_mouse_was_down = down;
    if just_pressed {
        if let Some((px_x, px_y)) = geo::cursor() {
            let in_dd = h.dropdown_rect.contains(px_x, px_y);
            let in_bar = h.bar_rect.contains(px_x, px_y);
            if !in_dd && !in_bar {
                close_dropdown(cx);
                return false;
            }
        }
    }
    true
}

fn close_dropdown(cx: &mut App) {
    let Some((hwnd, bar_view)) = host_mut(cx).map(|h| {
        h.dropdown_open = false;
        h.active_menu = None;
        h.dropdown_watcher = None;
        h.dropdown_serial += 1;
        (h.dropdown.as_ref().map(|d| d.hwnd).unwrap_or(0), h.bar_view.clone())
    }) else {
        return;
    };
    let _ = bar_view.update(cx, |v, cx| {
        if v.active_menu.is_some() {
            v.active_menu = None;
            cx.notify();
        }
    });
    if hwnd != 0 {
        cx.spawn(async move |_| {
            rf_win::glass::detach(hwnd);
            geo::hide(hwnd);
        })
        .detach();
    }
}

fn run_action(action: MenuAction, cx: &mut App) {
    close_dropdown(cx);
    cx.background_executor()
        .spawn(async move {
            menubar::execute_action(action);
        })
        .detach();
}

fn measure_dropdown_height(items: &[MenuEntry]) -> f32 {
    let mut h = PAD_V * 2.0 + 2.0;
    for entry in items {
        match entry {
            MenuEntry::Separator => h += SEP_H,
            MenuEntry::Item { .. } | MenuEntry::Submenu { .. } => h += ROW_H,
        }
    }
    h.max(40.0)
}

fn resize_dropdown_for_entries(entries: &[MenuEntry], has_back: bool, cx: &mut App) {
    let extra = if has_back { ROW_H + SEP_H } else { 0.0 };
    let height_logical = (measure_dropdown_height(entries) + extra).min(560.0);
    let Some((hwnd, rect)) = host_mut(cx).and_then(|h| {
        let hwnd = h.dropdown.as_ref()?.hwnd;
        let h_px = (height_logical * h.scale).round() as i32;
        let new_rect = Rect::from_xywh(h.dropdown_rect.left, h.dropdown_rect.top, h.dropdown_rect.width(), h_px);
        h.dropdown_rect = new_rect;
        Some((hwnd, new_rect))
    }) else {
        return;
    };
    cx.spawn(async move |_| {
        geo::show_at(hwnd, rect);
    })
    .detach();
}

// ---------------------------------------------------------------- Top Bar View

struct MenuBarView {
    snapshot: MenuBarSnapshot,
    active_menu: Option<ActiveMenu>,
    clock_text: String,
    mic_in_use: bool,
    cam_in_use: bool,
}

impl MenuBarView {
    fn new() -> Self {
        Self {
            snapshot: menubar::finder_snapshot(0),
            active_menu: None,
            clock_text: format_macos_clock(),
            mic_in_use: false,
            cam_in_use: false,
        }
    }
}

impl Render for MenuBarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = is_dark(cx);
        // Ultra-clear macOS 26/27 Tahoe / Golden Gate Liquid Glass top bar over the live wallpaper
        let bg: Hsla = if dark { rgba(0x1010143E).into() } else { rgba(0xFFFFFF30).into() };
        let fg: Hsla = if dark { rgb(0xF5F5F7).into() } else { rgb(0x1D1D1F).into() };
        let hover_bg: Hsla = if dark { rgba(0xFFFFFF22).into() } else { rgba(0x00000012).into() };
        let active_bg: Hsla = if dark { rgba(0xFFFFFF30).into() } else { rgba(0x0000001C).into() };
        let active_fg: Hsla = fg;

        let active_menu = self.active_menu;

        // Left: System icon + active app name + universal menus
        let mut left = h_flex().items_center().h_full().pl(px(8.)).gap(px(2.));

        let sys_active = active_menu == Some(ActiveMenu::System);
        left = left.child(
            h_flex()
                .id("mb-sys")
                .h(px(22.))
                .px(px(10.))
                .rounded_full()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when(sys_active, |d| d.bg(active_bg).text_color(active_fg))
                .when(!sys_active, |d| d.hover(|s| s.bg(hover_bg)))
                .on_mouse_down(MouseButton::Left, |ev, _, cx| {
                    let x = f32::from(ev.position.x) - 10.0;
                    toggle_or_switch_menu(ActiveMenu::System, x.max(4.0), false, cx);
                })
                .on_mouse_move(|ev, _, cx| {
                    let x = f32::from(ev.position.x) - 10.0;
                    toggle_or_switch_menu(ActiveMenu::System, x.max(4.0), true, cx);
                })
                .child(Icon::new(L::Command).size(px(14.))),
        );

        for (idx, menu) in self.snapshot.menus.iter().enumerate() {
            let is_active = active_menu == Some(ActiveMenu::Top(idx));
            let is_bold = menu.is_app_menu;
            let title: SharedString = menu.title.clone().into();
            left = left.child(
                h_flex()
                    .id(("mb-top", idx))
                    .h(px(22.))
                    .px(px(10.))
                    .rounded_full()
                    .items_center()
                    .cursor_pointer()
                    .text_size(px(13.))
                    .when(is_bold, |d| d.font_weight(FontWeight::SEMIBOLD))
                    .when(!is_bold, |d| d.font_weight(FontWeight::MEDIUM))
                    .when(is_active, |d| d.bg(active_bg).text_color(active_fg))
                    .when(!is_active, |d| d.hover(|s| s.bg(hover_bg)))
                    .on_mouse_down(MouseButton::Left, move |ev, _, cx| {
                        let x = (f32::from(ev.position.x) - 12.0).max(4.0);
                        toggle_or_switch_menu(ActiveMenu::Top(idx), x, false, cx);
                    })
                    .on_mouse_move(move |ev, _, cx| {
                        let x = (f32::from(ev.position.x) - 12.0).max(4.0);
                        toggle_or_switch_menu(ActiveMenu::Top(idx), x, true, cx);
                    })
                    .child(title),
            );
        }

        // Right: Live macOS Status Extras (Privacy dot, Tray overflow, Battery %, Wi-Fi, Bluetooth, Volume w/ scroll, Spotlight, Control Center, Clock)
        let wifi_icon = super::sysstate::network_icon(cx);
        let vol_icon = super::sysstate::volume_icon(cx);
        let has_bat = super::sysstate::has_battery(cx);
        let bat_icon = super::sysstate::battery_icon(cx);
        let bat_pct = cx.try_global::<super::sysstate::SysState>().and_then(|s| s.battery.percent);
        let privacy_dot = (self.mic_in_use || self.cam_in_use).then(|| {
            let dot_color = if self.cam_in_use { rgb(0x34C759) } else { rgb(0xFF9500) };
            h_flex()
                .id("mb-privacy")
                .h(px(22.))
                .px(px(6.))
                .rounded_full()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(hover_bg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    close_dropdown(cx);
                    panel::toggle_control_centre_on(MonId::HOME, cx);
                })
                .child(div().size(px(6.5)).rounded_full().bg(dot_color))
        });

        let right = h_flex()
            .items_center()
            .h_full()
            .pr(px(10.))
            .gap(px(2.))
            .children(privacy_dot)
            .child(
                h_flex()
                    .id("mb-tray")
                    .h(px(22.))
                    .px(px(6.))
                    .rounded_full()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(hover_bg))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        close_dropdown(cx);
                        panel::clear_menubar_anchor(cx);
                        panel::toggle_overflow(cx);
                    })
                    .child(Icon::new(L::ChevronDown).size(px(12.5))),
            )
            .when(has_bat, |d| {
                let pct_label: SharedString = bat_pct.map(|p| format!("{p}%")).unwrap_or_default().into();
                d.child(
                    h_flex()
                        .id("mb-bat")
                        .h(px(22.))
                        .px(px(7.))
                        .gap(px(4.))
                        .rounded_full()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .hover(|s| s.bg(hover_bg))
                        .on_mouse_down(MouseButton::Left, |ev, _, cx| {
                            close_dropdown(cx);
                            panel::toggle_menubar_popover(
                                Some(super::control_centre::SoloView::Battery),
                                Some(f32::from(ev.position.x)),
                                cx,
                            );
                        })
                        .child(pct_label)
                        .child(Icon::new(bat_icon).size(px(14.))),
                )
            })
            .child(
                h_flex()
                    .id("mb-wifi")
                    .h(px(22.))
                    .px(px(7.))
                    .rounded_full()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(hover_bg))
                    .on_mouse_down(MouseButton::Left, |ev, _, cx| {
                        close_dropdown(cx);
                        panel::toggle_menubar_popover(
                            Some(super::control_centre::SoloView::Wifi),
                            Some(f32::from(ev.position.x)),
                            cx,
                        );
                    })
                    .child(Icon::new(wifi_icon).size(px(13.5))),
            )
            .child(
                h_flex()
                    .id("mb-bt")
                    .h(px(22.))
                    .px(px(6.))
                    .rounded_full()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(hover_bg))
                    .on_mouse_down(MouseButton::Left, |ev, _, cx| {
                        close_dropdown(cx);
                        panel::toggle_menubar_popover(
                            Some(super::control_centre::SoloView::Bluetooth),
                            Some(f32::from(ev.position.x)),
                            cx,
                        );
                    })
                    .child(Icon::new(L::Bluetooth).size(px(13.))),
            )
            .child(
                h_flex()
                    .id("mb-vol")
                    .h(px(22.))
                    .px(px(7.))
                    .rounded_full()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(hover_bg))
                    .on_mouse_down(MouseButton::Left, |ev, _, cx| {
                        close_dropdown(cx);
                        panel::toggle_menubar_popover(
                            Some(super::control_centre::SoloView::Sound),
                            Some(f32::from(ev.position.x)),
                            cx,
                        );
                    })
                    .on_scroll(|ev: &ScrollEvent, _, cx| {
                        let dy = f32::from(ev.delta.pixel_delta(px(16.)).y);
                        if dy.abs() > 0.1 {
                            let cur = super::sysstate::audio(cx).map_or(0.5, |a| a.volume);
                            let step = if dy > 0.0 { 0.04 } else { -0.04 };
                            rf_win::sysstatus::audio::set_volume((cur + step).clamp(0.0, 1.0));
                        }
                    })
                    .child(Icon::new(vol_icon).size(px(13.5))),
            )
            .child(
                h_flex()
                    .id("mb-spotlight")
                    .h(px(22.))
                    .px(px(7.))
                    .rounded_full()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(hover_bg))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        close_dropdown(cx);
                        actions::open_quick_search();
                    })
                    .child(Icon::new(L::Search).size(px(13.5))),
            )
            .child(
                h_flex()
                    .id("mb-cc")
                    .h(px(22.))
                    .px(px(7.))
                    .rounded_full()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(hover_bg))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        close_dropdown(cx);
                        panel::toggle_menubar_popover(None, None, cx);
                    })
                    .child(Icon::new(L::SlidersHorizontal).size(px(13.5))),
            )
            .child(
                h_flex()
                    .id("mb-clock")
                    .h(px(22.))
                    .px(px(8.))
                    .rounded_full()
                    .items_center()
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .hover(|s| s.bg(hover_bg))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        close_dropdown(cx);
                        panel::clear_menubar_anchor(cx);
                        panel::toggle_calendar_on(MonId::HOME, cx);
                    })
                    .child(self.clock_text.clone()),
            );

        h_flex()
            .id("macos-menubar")
            .size_full()
            .justify_between()
            .items_center()
            .bg(bg)
            .text_color(fg)
            .child(left)
            .child(right)
    }
}

// ---------------------------------------------------------------- Dropdown View

#[derive(Clone)]
struct SearchCommand {
    menu_title: String,
    label: String,
    action: MenuAction,
}

fn collect_searchable_commands(snap: &MenuBarSnapshot) -> Vec<SearchCommand> {
    fn walk(menu_title: &str, entries: &[MenuEntry], out: &mut Vec<SearchCommand>) {
        for e in entries {
            match e {
                MenuEntry::Item { label, enabled: true, action, .. } => {
                    out.push(SearchCommand {
                        menu_title: menu_title.to_string(),
                        label: label.clone(),
                        action: action.clone(),
                    });
                }
                MenuEntry::Submenu { items, enabled: true, .. } => walk(menu_title, items, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    for m in &snap.menus {
        walk(&m.title, &m.items, &mut out);
    }
    out
}

struct DropdownView {
    focus: FocusHandle,
    /// Navigation stack: root menu at index 0, pushed submenus above it.
    stack: Vec<(Option<String>, Vec<MenuEntry>)>,
    dark: bool,
    open_progress: f32,
    help_search: bool,
    query: String,
    all_commands: Vec<SearchCommand>,
}

impl DropdownView {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            stack: Vec::new(),
            dark: true,
            open_progress: 1.0,
            help_search: false,
            query: String::new(),
            all_commands: Vec::new(),
        }
    }

    fn set_root_items(
        &mut self,
        items: Vec<MenuEntry>,
        dark: bool,
        animate: bool,
        help_search: bool,
        all_commands: Vec<SearchCommand>,
    ) {
        self.stack.clear();
        self.stack.push((None, items));
        self.dark = dark;
        self.open_progress = if animate { 0.0 } else { 1.0 };
        self.help_search = help_search;
        self.query.clear();
        self.all_commands = all_commands;
    }

    fn step_open_anim(&mut self, elapsed_ms: f32) {
        let t = (elapsed_ms / DROPDOWN_ANIM_MS).clamp(0.0, 1.0);
        self.open_progress = rf_win::dock::spring::curve_with(t, 0.08);
    }

    fn matching_commands(&self) -> Vec<SearchCommand> {
        let q = self.query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        self.all_commands
            .iter()
            .filter(|c| c.label.to_lowercase().contains(&q) || c.menu_title.to_lowercase().contains(&q))
            .take(12)
            .cloned()
            .collect()
    }

    fn on_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        if !self.help_search {
            return;
        }
        let key = ev.keystroke.key.as_str();
        match key {
            "escape" => close_dropdown(cx),
            "backspace" => {
                if self.query.pop().is_some() {
                    self.resize_for_help_results(cx);
                    cx.notify();
                }
            }
            "enter" => {
                if let Some(first) = self.matching_commands().into_iter().next() {
                    run_action(first.action, cx);
                }
            }
            _ => {
                if !ev.keystroke.modifiers.control && !ev.keystroke.modifiers.alt {
                    if let Some(ch) = ev.keystroke.key_char.as_deref() {
                        if !ch.is_empty() && !ch.chars().any(|c| c.is_control()) {
                            self.query.push_str(ch);
                            self.resize_for_help_results(cx);
                            cx.notify();
                        }
                    }
                }
            }
        }
    }

    fn resize_for_help_results(&self, cx: &mut App) {
        let h_logical = if self.query.trim().is_empty() {
            let entries = self.stack.last().map(|(_, e)| e.as_slice()).unwrap_or(&[]);
            measure_dropdown_height(entries) + SEARCH_BAR_H + SEP_H
        } else {
            let hits = self.matching_commands().len().max(1);
            PAD_V * 2.0 + SEARCH_BAR_H + SEP_H + hits as f32 * ROW_H + 4.0
        }
        .min(560.0);
        let Some((hwnd, rect)) = host_mut(cx).and_then(|h| {
            let hwnd = h.dropdown.as_ref()?.hwnd;
            let h_px = (h_logical * h.scale).round() as i32;
            let new_rect = Rect::from_xywh(h.dropdown_rect.left, h.dropdown_rect.top, h.dropdown_rect.width(), h_px);
            h.dropdown_rect = new_rect;
            Some((hwnd, new_rect))
        }) else {
            return;
        };
        cx.spawn(async move |_| {
            geo::show_at(hwnd, rect);
        })
        .detach();
    }
}

impl Render for DropdownView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = self.dark;
        let bg: Hsla = if dark { rgba(0x222226BA).into() } else { rgba(0xF6F6F9C8).into() };
        let border_c: Hsla = if dark { rgba(0xFFFFFF2A).into() } else { rgba(0xFFFFFFB8).into() };
        let fg: Hsla = if dark { rgb(0xF5F5F7).into() } else { rgb(0x1D1D1F).into() };
        let muted: Hsla = if dark { rgb(0x98989D).into() } else { rgb(0x6E6E73).into() };
        let disabled_c: Hsla = if dark { rgb(0x636366).into() } else { rgb(0xAEAEB2).into() };
        let sep_c: Hsla = if dark { rgba(0xFFFFFF1A).into() } else { rgba(0x00000014).into() };
        let hover_bg: Hsla = if dark { rgb(0x0A84FF).into() } else { rgb(0x007AFF).into() };
        let search_bg: Hsla = if dark { rgba(0xFFFFFF14).into() } else { rgba(0x0000000B).into() };

        let has_back = self.stack.len() > 1;
        let header_title = self.stack.last().and_then(|(t, _)| t.clone());
        let entries = self.stack.last().map(|(_, e)| e.clone()).unwrap_or_default();
        let prog = self.open_progress.clamp(0.0, 1.0);
        let slide_y = (1.0 - self.open_progress) * -6.0;

        let mut list = v_flex()
            .id("mb-dropdown")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, _, cx| v.on_key(ev, cx)))
            .size_full()
            .mt(px(slide_y.clamp(-8.0, 2.0)))
            .bg(bg)
            .opacity(prog)
            .text_color(fg)
            .border_1()
            .border_color(border_c)
            .rounded(px(12.))
            .py(px(PAD_V))
            .px(px(6.))
            .overflow_y_scroll();

        // macOS Help menu live command search box
        if self.help_search && !has_back {
            let placeholder = self.query.is_empty();
            let display: SharedString = if placeholder {
                "Buscar comandos…".into()
            } else {
                self.query.clone().into()
            };
            list = list
                .child(
                    h_flex()
                        .id("mb-help-search")
                        .h(px(28.))
                        .mx(px(4.))
                        .my(px(3.))
                        .px(px(9.))
                        .gap(px(6.))
                        .items_center()
                        .rounded_full()
                        .bg(search_bg)
                        .text_size(px(12.5))
                        .text_color(if placeholder { muted } else { fg })
                        .child(Icon::new(L::Search).size(px(12.5)).text_color(muted))
                        .child(div().flex_1().truncate().child(display)),
                )
                .child(div().h(px(1.)).mx(px(8.)).my(px(4.)).bg(sep_c));

            if !self.query.trim().is_empty() {
                let hits = self.matching_commands();
                if hits.is_empty() {
                    list = list.child(
                        h_flex()
                            .h(px(ROW_H))
                            .px(px(10.))
                            .items_center()
                            .text_size(px(12.5))
                            .text_color(muted)
                            .child("Sin coincidencias"),
                    );
                } else {
                    for (i, cmd) in hits.into_iter().enumerate() {
                        let act = cmd.action.clone();
                        let subtitle: SharedString = cmd.menu_title.into();
                        let label: SharedString = cmd.label.into();
                        list = list.child(
                            h_flex()
                                .id(("mb-help-hit", i))
                                .h(px(ROW_H))
                                .px(px(10.))
                                .rounded(px(5.))
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .text_size(px(12.5))
                                .cursor_pointer()
                                .hover(|s| s.bg(hover_bg).text_color(gpui::white()))
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    run_action(act.clone(), cx);
                                })
                                .child(div().min_w_0().flex_1().truncate().child(label))
                                .child(div().flex_shrink_0().text_size(px(11.)).text_color(muted).child(subtitle)),
                        );
                    }
                }
                return list;
            }
        }

        if has_back {
            let title: SharedString = format!("‹  {}", header_title.unwrap_or_else(|| "Atrás".into())).into();
            list = list
                .child(
                    h_flex()
                        .id("mb-back")
                        .h(px(ROW_H))
                        .px(px(10.))
                        .rounded(px(5.))
                        .items_center()
                        .cursor_pointer()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .hover(|s| s.bg(hover_bg).text_color(gpui::white()))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|v, _, _, cx| {
                                if v.stack.len() > 1 {
                                    v.stack.pop();
                                    let top_entries = v.stack.last().map(|(_, e)| e.clone()).unwrap_or_default();
                                    let back = v.stack.len() > 1;
                                    resize_dropdown_for_entries(&top_entries, back, cx);
                                    cx.notify();
                                }
                            }),
                        )
                        .child(title),
                )
                .child(div().h(px(1.)).mx(px(8.)).my(px(4.)).bg(sep_c));
        }

        for (i, entry) in entries.into_iter().enumerate() {
            match entry {
                MenuEntry::Separator => {
                    list = list.child(div().h(px(1.)).mx(px(8.)).my(px(4.)).bg(sep_c));
                }
                MenuEntry::Submenu { label, enabled, items } => {
                    let sub_label = label.clone();
                    let sub_items = items.clone();
                    list = list.child(
                        h_flex()
                            .id(("mb-sub", i))
                            .h(px(ROW_H))
                            .px(px(10.))
                            .rounded(px(5.))
                            .items_center()
                            .justify_between()
                            .text_size(px(13.))
                            .when(enabled, |d| {
                                d.cursor_pointer()
                                    .hover(|s| s.bg(hover_bg).text_color(gpui::white()))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |v, _, _, cx| {
                                            v.stack.push((Some(sub_label.clone()), sub_items.clone()));
                                            resize_dropdown_for_entries(&sub_items, true, cx);
                                            cx.notify();
                                        }),
                                    )
                            })
                            .when(!enabled, |d| d.text_color(disabled_c))
                            .child(div().truncate().child(label))
                            .child(Icon::new(L::ChevronRight).size(px(12.))),
                    );
                }
                MenuEntry::Item { label, shortcut, enabled, checked, action } => {
                    let act = action.clone();
                    list = list.child(
                        h_flex()
                            .id(("mb-item", i))
                            .h(px(ROW_H))
                            .px(px(10.))
                            .rounded(px(5.))
                            .items_center()
                            .justify_between()
                            .gap(px(12.))
                            .text_size(px(13.))
                            .when(enabled, |d| {
                                d.cursor_pointer()
                                    .hover(|s| s.bg(hover_bg).text_color(gpui::white()))
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        run_action(act.clone(), cx);
                                    })
                            })
                            .when(!enabled, |d| d.text_color(disabled_c))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .min_w_0()
                                    .flex_1()
                                    .when(checked, |d| d.child(Icon::new(L::Check).size(px(12.))))
                                    .child(div().truncate().child(label)),
                            )
                            .when(!shortcut.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(11.5))
                                        .text_color(muted)
                                        .child(shortcut),
                                )
                            }),
                    );
                }
            }
        }

        list
    }
}
