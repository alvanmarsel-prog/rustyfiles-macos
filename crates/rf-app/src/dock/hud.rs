//! macOS Liquid Glass Floating HUD / OSD for Fn Volume, Mute, and Display Brightness keys (`rf-app::dock::hud`).
//!
//! When `rustyfiles` replaces Windows Explorer (`--shell`), Windows' native volume/brightness
//! flyout is unavailable. This module passively observes Core Audio master volume/mute callbacks
//! and laptop internal LCD (`\\.\LCD`) brightness changes, showing an iconic macOS translucent
//! Liquid Glass bezel with a 16-segment spring-animated progress meter whenever Fn keys are used.
//!
//! Click-through (`island::make_click_through`), never activates or steals focus, and uses zero
//! GPU frames while hidden.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::StreamExt;
use gpui::*;
use rf_ui::{Icon, IconName as L, h_flex, v_flex};
use rf_win::dock::island;
use rf_win::dock::layout::Rect;
use rf_win::dock::spring;
use rf_win::sysstatus::{Subscription, audio, brightness};

use crate::settings::Settings;

const HUD_W: f32 = 252.0;
const HUD_H: f32 = 66.0;
const HUD_RADIUS: f32 = 20.0;
const OPEN_MS: f32 = 175.0;
const HOLD_MS: u64 = 1350;
const CLOSE_MS: f32 = 260.0;
const SEGMENTS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq)]
enum HudKind {
    Volume { level: f32, muted: bool },
    Brightness { level: f32 },
}

struct HudHost {
    handle: WindowHandle<HudView>,
    hwnd: isize,
    rect: Rect,
    scale: f32,
    visible: bool,
    serial: u64,
    anim_task: Option<Task<()>>,
    _audio_sub: Subscription,
    _audio_task: Task<()>,
    _bright_stop: Arc<AtomicBool>,
    _bright_task: Task<()>,
}

impl Global for HudHost {}

fn host_mut(cx: &mut App) -> Option<&mut HudHost> {
    if cx.has_global::<HudHost>() {
        Some(cx.global_mut::<HudHost>())
    } else {
        None
    }
}

/// Starts or stops the macOS Fn HUD based on settings.
pub(crate) fn on_settings(cx: &mut App) {
    let want = cx.try_global::<Settings>().is_some_and(|s| s.macos_menubar_enabled);
    match (want, cx.has_global::<HudHost>()) {
        (true, false) => start(cx),
        (false, true) => stop(cx),
        _ => {}
    }
}

pub(crate) fn stop(cx: &mut App) {
    if !cx.has_global::<HudHost>() {
        return;
    }
    let h = cx.remove_global::<HudHost>();
    h._bright_stop.store(true, Ordering::Relaxed);
    rf_win::glass::detach(h.hwnd);
    let _ = h.handle.update(cx, |_, window, _| window.remove_window());
}

fn compute_hud_rect() -> Option<(Rect, f32)> {
    let mon = rf_win::dock::primary_monitor()?;
    let scale = mon.scale();
    let work = mon.work;
    let w_px = (HUD_W * scale).round() as i32;
    let h_px = (HUD_H * scale).round() as i32;
    let left = work.left + (work.width() - w_px) / 2;
    // Float cleanly centered just above the bottom Dock area
    let bottom_margin = (44.0 * scale).round() as i32;
    let top = (work.bottom - h_px - bottom_margin).max(work.top + (40.0 * scale).round() as i32);
    Some((Rect::from_xywh(left, top, w_px, h_px), scale))
}

fn start(cx: &mut App) {
    let Some((rect, scale)) = compute_hud_rect() else { return };
    let display = cx.primary_display().map(|d| d.id());
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(rect.left as f32 / scale), px(rect.top as f32 / scale)),
            size(px(HUD_W), px(HUD_H)),
        ))),
        display_id: display,
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        inactive_frame_interval: None,
        ..Default::default()
    };

    let Ok(handle) = cx.open_window_sync(opts, |_, cx| cx.new(|_| HudView::new())) else {
        log::warn!("hud: cannot open OSD window");
        return;
    };
    let Some(hwnd) = handle
        .update(cx, |_, window, _| crate::look::window::hwnd_of(window))
        .ok()
        .filter(|h| *h != 0)
    else {
        return;
    };

    // Prepare click-through popup off the update stack
    cx.spawn(async move |_| {
        let _ = island::make_popup(hwnd);
        let _ = island::make_click_through(hwnd);
        let _ = island::set_visible(hwnd, false);
    })
    .detach();

    // 1. Core Audio volume/mute live subscription (instant on Fn+Vol Up/Down/Mute)
    let (atx, mut arx) = futures::channel::mpsc::unbounded::<(bool, f32, bool)>();
    let audio_sub = audio::subscribe(move |snap| {
        let _ = atx.unbounded_send((snap.available, snap.volume, snap.muted));
    });
    let audio_task = cx.spawn(async move |cx| {
        let mut last: Option<(u8, bool)> = None;
        while let Some((avail, vol, muted)) = arx.next().await {
            if !avail {
                continue;
            }
            let pct = audio::percent(vol);
            let cur = (pct, muted);
            if let Some(prev) = last {
                if prev != cur {
                    let _ = cx.update(|cx| {
                        // Skip HUD if a dock panel (e.g. Control Center) is currently open
                        if !super::panel::is_open(cx) {
                            show_hud(HudKind::Volume { level: vol.clamp(0.0, 1.0), muted }, cx);
                        }
                    });
                }
            }
            last = Some(cur);
        }
    });

    // 2. Laptop internal LCD brightness watcher (`\\.\LCD`, exits immediately on desktops without LCD)
    let (btx, mut brx) = futures::channel::mpsc::unbounded::<f32>();
    let bright_stop = Arc::new(AtomicBool::new(false));
    let stop_flag = bright_stop.clone();
    let _ = std::thread::Builder::new().name("rf-hud-brightness".into()).spawn(move || {
        let Some(first) = brightness::read_lcd_once() else {
            return;
        };
        let mut last_val = first.value;
        while !stop_flag.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(120));
            if let Some(snap) = brightness::read_lcd_once() {
                if snap.value != last_val {
                    last_val = snap.value;
                    let _ = btx.unbounded_send(snap.fraction());
                }
            }
        }
    });
    let bright_task = cx.spawn(async move |cx| {
        while let Some(frac) = brx.next().await {
            let _ = cx.update(|cx| {
                if !super::panel::is_open(cx) {
                    show_hud(HudKind::Brightness { level: frac.clamp(0.0, 1.0) }, cx);
                }
            });
        }
    });

    cx.set_global(HudHost {
        handle,
        hwnd,
        rect,
        scale,
        visible: false,
        serial: 0,
        anim_task: None,
        _audio_sub: audio_sub,
        _audio_task: audio_task,
        _bright_stop: bright_stop,
        _bright_task: bright_task,
    });
}

fn show_hud(kind: HudKind, cx: &mut App) {
    let Some((rect, scale)) = compute_hud_rect() else { return };
    let dark = crate::settings::effective_dark();
    let (handle, hwnd, was_visible, serial) = {
        let Some(h) = host_mut(cx) else { return };
        h.rect = rect;
        h.scale = scale;
        h.serial = h.serial.wrapping_add(1);
        let prev = h.visible;
        h.visible = true;
        (h.handle, h.hwnd, prev, h.serial)
    };

    let _ = handle.update(cx, |v, _, cx| {
        v.set_value(kind, dark, !was_visible);
        cx.notify();
    });

    let radius_px = HUD_RADIUS * scale;
    let task = cx.spawn(async move |cx| {
        if !was_visible {
            let _ = island::make_popup(hwnd);
            let _ = island::make_click_through(hwnd);
            rf_win::window::set_dark_mode(hwnd, dark);
            let _ = island::place(hwnd, rect);
            island::set_visible(hwnd, true);
            island::raise(hwnd);
            rf_win::glass::attach_with(
                hwnd,
                rf_win::glass::GlassOptions {
                    dark,
                    radius_px: Some(radius_px),
                    cut_corners: true,
                    shape: None,
                    shadow: Some(rf_win::glass::Shadow::SOFT),
                    notch_ear: None,
                },
            );
            // Smooth spring entrance
            let t0 = Instant::now();
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                let elapsed = t0.elapsed().as_secs_f32() * 1000.0;
                let done = elapsed >= OPEN_MS;
                let keep = cx.update(|cx| {
                    let ok = cx.try_global::<HudHost>().is_some_and(|h| h.serial == serial);
                    if !ok {
                        return false;
                    }
                    let _ = handle.update(cx, |v, _, cx| {
                        v.step_open(elapsed);
                        cx.notify();
                    });
                    !done
                });
                if !keep {
                    break;
                }
            }
        } else {
            // Smoothly interpolate bar value while already visible
            let t0 = Instant::now();
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                let elapsed = t0.elapsed().as_secs_f32() * 1000.0;
                let done = elapsed >= 110.0;
                let keep = cx.update(|cx| {
                    let ok = cx.try_global::<HudHost>().is_some_and(|h| h.serial == serial);
                    if !ok {
                        return false;
                    }
                    let _ = handle.update(cx, |v, _, cx| {
                        v.step_level(elapsed / 110.0);
                        cx.notify();
                    });
                    !done
                });
                if !keep {
                    break;
                }
            }
        }

        // Hold cleanly while user reads level
        cx.background_executor().timer(Duration::from_millis(HOLD_MS)).await;
        let still_mine = cx.update(|cx| cx.try_global::<HudHost>().is_some_and(|h| h.serial == serial));
        if !still_mine {
            return;
        }

        // Smooth macOS fade-out
        let t1 = Instant::now();
        loop {
            cx.background_executor().timer(Duration::from_millis(16)).await;
            let elapsed = t1.elapsed().as_secs_f32() * 1000.0;
            let done = elapsed >= CLOSE_MS;
            let keep = cx.update(|cx| {
                let ok = cx.try_global::<HudHost>().is_some_and(|h| h.serial == serial);
                if !ok {
                    return false;
                }
                let _ = handle.update(cx, |v, _, cx| {
                    v.step_close(elapsed);
                    cx.notify();
                });
                if done {
                    if let Some(h) = host_mut(cx) {
                        h.visible = false;
                        h.anim_task = None;
                    }
                    rf_win::glass::detach(hwnd);
                    island::set_visible(hwnd, false);
                }
                !done
            });
            if !keep {
                break;
            }
        }
    });

    if let Some(h) = host_mut(cx) {
        h.anim_task = Some(task);
    }
}

struct HudView {
    kind: HudKind,
    dark: bool,
    progress: f32,
    shown_level: f32,
    start_level: f32,
    target_level: f32,
}

impl HudView {
    fn new() -> Self {
        Self {
            kind: HudKind::Volume { level: 0.5, muted: false },
            dark: false,
            progress: 0.0,
            shown_level: 0.5,
            start_level: 0.5,
            target_level: 0.5,
        }
    }

    fn set_value(&mut self, kind: HudKind, dark: bool, fresh_open: bool) {
        self.dark = dark;
        let next = match kind {
            HudKind::Volume { level, muted } => if muted { 0.0 } else { level },
            HudKind::Brightness { level } => level,
        };
        if fresh_open {
            self.progress = 0.0;
            self.shown_level = next;
            self.start_level = next;
        } else {
            self.progress = 1.0;
            self.start_level = self.shown_level;
        }
        self.target_level = next;
        self.kind = kind;
    }

    fn step_open(&mut self, elapsed_ms: f32) {
        let t = (elapsed_ms / OPEN_MS).clamp(0.0, 1.0);
        self.progress = spring::curve_with(t, 0.10);
        self.shown_level = self.target_level;
    }

    fn step_level(&mut self, t: f32) {
        let e = spring::curve_with(t.clamp(0.0, 1.0), 0.0);
        self.shown_level = self.start_level + (self.target_level - self.start_level) * e;
    }

    fn step_close(&mut self, elapsed_ms: f32) {
        let t = (elapsed_ms / CLOSE_MS).clamp(0.0, 1.0);
        self.progress = (1.0 - spring::curve_with(t, 0.0)).clamp(0.0, 1.0);
    }
}

impl Render for HudView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.progress.clamp(0.0, 1.0);
        let dark = self.dark;
        let bg: Hsla = if dark {
            Hsla { h: 0.67, s: 0.08, l: 0.14, a: 0.78 * p }
        } else {
            Hsla { h: 0.0, s: 0.0, l: 0.98, a: 0.84 * p }
        };
        let rim: Hsla = if dark { rgba(0xFFFFFF2E).into() } else { rgba(0xFFFFFFC8).into() };
        let fg: Hsla = if dark { rgb(0xF5F5F7).into() } else { rgb(0x1D1D1F).into() };
        let muted_fg: Hsla = if dark { rgba(0xFFFFFF80).into() } else { rgba(0x1D1D1F78).into() };
        let seg_off: Hsla = if dark { rgba(0xFFFFFF22).into() } else { rgba(0x00000016).into() };
        let seg_on: Hsla = if dark { rgb(0xFFFFFF).into() } else { rgb(0x1D1D1F).into() };

        let (icon, title, pct) = match self.kind {
            HudKind::Volume { muted: true, .. } => (L::VolumeX, "Silencio", 0u8),
            HudKind::Volume { level, muted: false } => {
                let pct = (level * 100.0).round() as u8;
                let ic = if pct == 0 {
                    L::Volume
                } else if pct < 50 {
                    L::Volume1
                } else {
                    L::Volume2
                };
                (ic, "Volumen", pct)
            }
            HudKind::Brightness { level } => (L::Sun, "Brillo", (level * 100.0).round() as u8),
        };

        let filled_segs = (self.shown_level * SEGMENTS as f32).round().clamp(0.0, SEGMENTS as f32) as usize;
        let mut meter = h_flex().w_full().h(px(6.)).gap(px(3.)).items_center();
        for i in 0..SEGMENTS {
            let on = i < filled_segs;
            meter = meter.child(
                div()
                    .flex_1()
                    .h_full()
                    .rounded_full()
                    .bg(if on { seg_on } else { seg_off }),
            );
        }

        let rise = (1.0 - self.progress) * 10.0;
        h_flex()
            .id("macos-fn-hud")
            .size_full()
            .mt(px(rise.clamp(-3.0, 12.0)))
            .px(px(16.))
            .gap(px(14.))
            .items_center()
            .bg(bg)
            .opacity(p)
            .border_1()
            .border_color(rim)
            .rounded(px(HUD_RADIUS))
            .child(
                div()
                    .size(px(34.))
                    .rounded_full()
                    .bg(if dark { rgba(0xFFFFFF14) } else { rgba(0x0000000A) })
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(icon).size(px(18.)).text_color(fg)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(7.))
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(fg).child(title))
                            .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(muted_fg).child(format!("{pct}%"))),
                    )
                    .child(meter),
            )
    }
}
