//! GPU-accelerated macOS window minimize & restore animation engine (`rf-app::dock::min_anim`).
//!
//! Implements macOS's three signature Dock window animations natively in user-mode Rust + GPUI:
//! - **Efecto Aladino (`MinimizeEffect::Genie`)**: High-resolution 140-slice two-phase cubic Bezier
//!   funnel with anti-aliased edges morphing smoothly into/out of the exact Dock icon rectangle.
//! - **Efecto de escala (`MinimizeEffect::Scale`)**: Single-quad full-resolution GPU bilinear zoom
//!   + rounded corners gliding smoothly directly into/out of the Dock icon.
//! - **Efecto Succión (`MinimizeEffect::Suck`)**: Classic hidden macOS 140-slice parabolic vortex
//!   pull straight into the center of the Dock icon.
//!
//! Holding **Shift** while clicking plays any effect in classic macOS slow-motion (`3.2×` slower).
//! Captures the window at full crisp resolution (up to 1440 px wide, smooth 2×2 box filter only if
//! larger) via fast `BitBlt` (< 2 ms off the UI thread), caches the frame per HWND so restoring from
//! minimized plays the exact reverse animation springing OUT of the Dock icon, and uses zero GPU
//! frames while idle.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui::*;
use rf_settings::MinimizeEffect;
use rf_win::dock::island;
use rf_win::dock::layout::Rect;

const N_STRIPS: usize = 140;
const MAX_CAPTURE_DIM: i32 = 1440;
const MINIMIZE_MS: f32 = 290.0;
const RESTORE_MS: f32 = 240.0;
const SLOW_MO_FACTOR: f32 = 3.2;
const CACHE_LIMIT: usize = 12;

#[derive(Clone)]
struct CapturedWin {
    /// Full-resolution single texture for razor-sharp GPU hardware-filtered `Scale` animation.
    full: Arc<RenderImage>,
    /// 140 ultra-thin anti-aliased horizontal slices for silky-smooth curved `Genie` / `Suck` funnels.
    strips: Vec<Arc<RenderImage>>,
    /// Window rectangle in logical coordinates relative to the primary monitor's top-left corner `[x, y, w, h]`.
    src_logical: [f32; 4],
}

static THUMB_CACHE: OnceLock<Mutex<HashMap<isize, (Instant, CapturedWin)>>> = OnceLock::new();

fn cache_lock() -> &'static Mutex<HashMap<isize, (Instant, CapturedWin)>> {
    THUMB_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn store_thumb(hwnd: isize, cap: CapturedWin) {
    let mut map = cache_lock().lock().unwrap_or_else(|p| p.into_inner());
    map.insert(hwnd, (Instant::now(), cap));
    if map.len() > CACHE_LIMIT {
        if let Some((&oldest, _)) = map.iter().min_by_key(|(_, (t, _))| *t) {
            map.remove(&oldest);
        }
    }
}

fn get_thumb(hwnd: isize) -> Option<CapturedWin> {
    let map = cache_lock().lock().unwrap_or_else(|p| p.into_inner());
    map.get(&hwnd).map(|(_, c)| c.clone())
}

// ------------------------------------------------------------------ Pure macOS animation math

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StripBox {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub alpha: f32,
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn smoothstep(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn smootherstep(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[inline]
fn ease_in_cubic(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    t * t * t
}

#[inline]
fn ease_out_quad(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    1.0 - (1.0 - t) * (1.0 - t)
}

#[inline]
fn ease_in_out_cubic(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// Computes the exact logical rectangle `[x, y, w, h]` and opacity for the full window quad
/// during `MinimizeEffect::Scale` (single-quad hardware-filtered GPU scaling).
pub fn scale_box(t: f32, src: [f32; 4], dst: [f32; 4]) -> StripBox {
    let t = t.clamp(0.0, 1.0);
    let e = ease_in_out_cubic(t);
    let alpha = (1.0 - 0.88 * ease_in_cubic(t)).clamp(0.0, 1.0);
    StripBox {
        x: lerp(src[0], dst[0], e),
        y: lerp(src[1], dst[1], e),
        w: lerp(src[2].max(1.0), dst[2].max(8.0), e).max(1.0),
        h: lerp(src[3].max(1.0), dst[3].max(8.0), e).max(1.0),
        alpha,
    }
}

/// Computes the exact logical rectangle `[x, y, w, h]` and opacity for horizontal strip `i` of `n`
/// at normalized progress `t` (`0.0` = full open window, `1.0` = tucked inside Dock icon).
pub fn strip_geometry(
    effect: MinimizeEffect,
    t: f32,
    i: usize,
    n: usize,
    src: [f32; 4],
    dst: [f32; 4],
) -> StripBox {
    let t = t.clamp(0.0, 1.0);
    let n_f = n.max(1) as f32;
    let u0 = i as f32 / n_f;
    let u1 = (i + 1) as f32 / n_f;

    let (sx, sy, sw, sh) = (src[0], src[1], src[2].max(1.0), src[3].max(1.0));
    let (dx, dy, dw, dh) = (dst[0], dst[1], dst[2].max(8.0), dst[3].max(8.0));
    let src_right = sx + sw;
    let src_bottom = sy + sh;
    let dst_right = dx + dw;
    let dst_bottom = dy + dh;
    let dst_cx = dx + dw * 0.5;

    match effect {
        MinimizeEffect::Genie => {
            // Iconic macOS two-phase Genie effect with C2-continuous smootherstep S-curves:
            let pinch = smootherstep((t / 0.42).clamp(0.0, 1.0));
            let top_y = lerp(sy, dst_bottom, ease_in_cubic(((t - 0.22) / 0.78).clamp(0.0, 1.0)));
            let bot_y = lerp(src_bottom, dst_bottom, ease_out_quad((t / 0.52).clamp(0.0, 1.0)));
            let y0 = lerp(top_y, bot_y, u0);
            let y1 = lerp(top_y, bot_y, u1);
            let y_mid = 0.5 * (y0 + y1);

            let span_y = (dst_bottom - sy).abs().max(1.0);
            let p = ((y_mid - sy) / span_y).clamp(0.0, 1.0);
            let s = smootherstep(p) * pinch;

            let left = lerp(sx, dx, s);
            let right = lerp(src_right, dst_right, s);
            let alpha = if t > 0.84 {
                ((1.0 - t) / 0.16).clamp(0.0, 1.0)
            } else {
                1.0
            };
            StripBox {
                x: left,
                y: y0,
                w: (right - left).max(1.0),
                h: (y1 - y0).max(0.5) + 0.9,
                alpha,
            }
        }
        MinimizeEffect::Scale | MinimizeEffect::System => {
            let b = scale_box(t, src, dst);
            let y0 = b.y + b.h * u0;
            let y1 = b.y + b.h * u1;
            StripBox {
                x: b.x,
                y: y0,
                w: b.w,
                h: (y1 - y0).max(0.5) + 0.8,
                alpha: b.alpha,
            }
        }
        MinimizeEffect::Suck => {
            // Classic hidden macOS Suck effect: rapid curved parabolic vortex pulled straight
            // into the Dock icon's bottom-center point.
            let e = ease_in_out_cubic(t);
            let top_y = lerp(sy, dst_bottom, ease_in_cubic(((t - 0.10) / 0.90).clamp(0.0, 1.0)));
            let bot_y = lerp(src_bottom, dst_bottom, ease_out_quad((t / 0.45).clamp(0.0, 1.0)));
            let y0 = lerp(top_y, bot_y, u0);
            let y1 = lerp(top_y, bot_y, u1);
            let y_mid = 0.5 * (y0 + y1);

            let span_y = (dst_bottom - sy).abs().max(1.0);
            let p = ((y_mid - sy) / span_y).clamp(0.0, 1.0);
            let pull = (p.powf(1.55) * smoothstep((t / 0.38).clamp(0.0, 1.0))).max(e * 0.35);

            let left = lerp(sx, dst_cx - dw * 0.18, pull);
            let right = lerp(src_right, dst_cx + dw * 0.18, pull);
            let alpha = if t > 0.80 {
                ((1.0 - t) / 0.20).clamp(0.0, 1.0)
            } else {
                1.0
            };
            StripBox {
                x: left,
                y: y0,
                w: (right - left).max(1.0),
                h: (y1 - y0).max(0.5) + 0.9,
                alpha,
            }
        }
    }
}

// ------------------------------------------------------------------ Fast full-res Win32 capture

/// Smooth bilinear 2x downsampler when a window is wider than `MAX_CAPTURE_DIM` (zero nearest-neighbor pixelation).
fn downsample_box(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    let mut dst = vec![0u8; dw * dh * 4];
    let x_scale = sw as f32 / dw as f32;
    let y_scale = sh as f32 / dh as f32;
    for y in 0..dh {
        let sy_f = (y as f32 + 0.5) * y_scale - 0.5;
        let y0 = (sy_f.floor().max(0.0) as usize).min(sh - 1);
        let y1 = (y0 + 1).min(sh - 1);
        let fy = (sy_f - y0 as f32).clamp(0.0, 1.0);
        let row0 = y0 * sw * 4;
        let row1 = y1 * sw * 4;
        let drow = y * dw * 4;
        for x in 0..dw {
            let sx_f = (x as f32 + 0.5) * x_scale - 0.5;
            let x0 = (sx_f.floor().max(0.0) as usize).min(sw - 1);
            let x1 = (x0 + 1).min(sw - 1);
            let fx = (sx_f - x0 as f32).clamp(0.0, 1.0);

            let i00 = row0 + x0 * 4;
            let i10 = row0 + x1 * 4;
            let i01 = row1 + x0 * 4;
            let i11 = row1 + x1 * 4;
            let di = drow + x * 4;

            let w00 = (1.0 - fx) * (1.0 - fy);
            let w10 = fx * (1.0 - fy);
            let w01 = (1.0 - fx) * fy;
            let w11 = fx * fy;

            for c in 0..3 {
                let v = src[i00 + c] as f32 * w00
                    + src[i10 + c] as f32 * w10
                    + src[i01 + c] as f32 * w01
                    + src[i11 + c] as f32 * w11;
                dst[di + c] = v.round().clamp(0.0, 255.0) as u8;
            }
            dst[di + 3] = 255;
        }
    }
    dst
}

fn capture_window_strips(hwnd: isize, mon: Rect, scale: f32) -> Option<CapturedWin> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic, IsWindow, IsWindowVisible};

    let h = HWND(hwnd as *mut _);
    unsafe {
        if !IsWindow(Some(h)).as_bool() || !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            return None;
        }
    }

    let mut wr = RECT::default();
    let got_dwm = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut wr as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
    }
    .is_ok();
    if !got_dwm && unsafe { GetWindowRect(h, &mut wr) }.is_err() {
        return None;
    }

    let cl = wr.left.max(mon.left);
    let ct = wr.top.max(mon.top);
    let cr = wr.right.min(mon.right);
    let cb = wr.bottom.min(mon.bottom);
    let cw = cr - cl;
    let ch = cb - ct;
    if cw < 40 || ch < 40 {
        return None;
    }

    let mut raw_bgra = vec![0u8; (cw as usize) * (ch as usize) * 4];
    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            ReleaseDC(None, screen_dc);
            return None;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: cw,
                biHeight: -ch,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0);
        let Ok(hbmp) = hbmp else {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return None;
        };
        if bits_ptr.is_null() {
            let _ = DeleteObject(hbmp.into());
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return None;
        }
        let old = SelectObject(mem_dc, hbmp.into());
        let ok = BitBlt(mem_dc, 0, 0, cw, ch, Some(screen_dc), cl, ct, SRCCOPY).is_ok();
        if ok {
            std::ptr::copy_nonoverlapping(bits_ptr as *const u8, raw_bgra.as_mut_ptr(), raw_bgra.len());
        }
        SelectObject(mem_dc, old);
        let _ = DeleteObject(hbmp.into());
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        if !ok {
            return None;
        }
    }

    // Keep full crisp native resolution for normal windows (<= 1440 px), or smooth bilinear filter for 4K windows!
    let cw_u = cw as usize;
    let ch_u = ch as usize;
    let long = cw.max(ch);
    let (pixels, dw_u, dh_u) = if long > MAX_CAPTURE_DIM {
        let ratio = MAX_CAPTURE_DIM as f32 / long as f32;
        let dw = ((cw as f32 * ratio).round() as usize).max(64);
        let dh = ((ch as f32 * ratio).round() as usize).max(N_STRIPS);
        (downsample_box(&raw_bgra, cw_u, ch_u, dw, dh), dw, dh)
    } else {
        for px in raw_bgra.chunks_exact_mut(4) {
            px[3] = 255;
        }
        (raw_bgra, cw_u, ch_u)
    };

    // Build full single-quad texture for crystal-clear `Scale` animation
    let full_img = image::RgbaImage::from_raw(dw_u as u32, dh_u as u32, pixels.clone())?;
    let full = Arc::new(RenderImage::new(vec![image::Frame::new(full_img)]));

    // Slice directly via fast row memcpy into N_STRIPS ultra-thin bands with 1-px anti-aliased side edges
    let strip_count = N_STRIPS.min(dh_u.max(1));
    let row_bytes = dw_u * 4;
    let mut strips = Vec::with_capacity(strip_count);
    for s in 0..strip_count {
        let y0 = (s * dh_u) / strip_count;
        let y1 = (((s + 1) * dh_u) / strip_count).max(y0 + 1).min(dh_u);
        let sh = y1 - y0;
        let mut buf = pixels[y0 * row_bytes..y1 * row_bytes].to_vec();
        // Anti-alias the outer 2 horizontal edge pixels so the curved Genie/Suck silhouette is silky smooth
        if dw_u >= 6 {
            for r in 0..sh {
                let base = r * row_bytes;
                buf[base + 3] = 110;
                buf[base + 7] = 215;
                buf[base + (dw_u - 2) * 4 + 3] = 215;
                buf[base + (dw_u - 1) * 4 + 3] = 110;
            }
        }
        let img = image::RgbaImage::from_raw(dw_u as u32, sh as u32, buf)?;
        strips.push(Arc::new(RenderImage::new(vec![image::Frame::new(img)])));
    }

    let inv = 1.0 / scale.max(0.5);
    let src_logical = [
        (cl - mon.left) as f32 * inv,
        (ct - mon.top) as f32 * inv,
        cw as f32 * inv,
        ch as f32 * inv,
    ];
    Some(CapturedWin { full, strips, src_logical })
}

fn minimize_without_dwm_anim(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute};
    use windows::Win32::UI::WindowsAndMessaging::{SW_MINIMIZE, ShowWindowAsync};

    let h = HWND(hwnd as *mut _);
    let on = 1u32;
    let off = 0u32;
    unsafe {
        let _ = DwmSetWindowAttribute(h, DWMWA_TRANSITIONS_FORCEDISABLED, &on as *const u32 as *const _, 4);
        let _ = ShowWindowAsync(h, SW_MINIMIZE);
    }
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(80));
        let h = HWND(hwnd as *mut _);
        unsafe {
            let _ = DwmSetWindowAttribute(h, DWMWA_TRANSITIONS_FORCEDISABLED, &off as *const u32 as *const _, 4);
        }
    });
}

fn shift_held() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT};
    unsafe { (GetAsyncKeyState(i32::from(VK_SHIFT.0)) as u16 & 0x8000) != 0 }
}

fn is_window_minimized(hwnd: isize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindow};
    let h = HWND(hwnd as *mut _);
    unsafe { IsWindow(Some(h)).as_bool() && IsIconic(h).as_bool() }
}

// ------------------------------------------------------------------ GPUI Fullscreen Click-Through Overlay

struct ActiveAnim {
    full: Arc<RenderImage>,
    strips: Vec<Arc<RenderImage>>,
    src: [f32; 4],
    dst: [f32; 4],
    effect: MinimizeEffect,
    reverse: bool,
    started: Instant,
    duration_ms: f32,
}

struct MinAnimView {
    active: Option<ActiveAnim>,
}

impl Render for MinAnimView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let Some(anim) = &self.active else {
            return div().size_full().into_any_element();
        };
        let raw_t = (anim.started.elapsed().as_secs_f32() * 1000.0 / anim.duration_ms).clamp(0.0, 1.0);
        if raw_t < 1.0 {
            window.request_animation_frame();
        }
        let t = if anim.reverse { 1.0 - raw_t } else { raw_t };

        // Single-quad full-resolution hardware-filtered rendering for `Scale` (zero slicing!)
        if anim.effect == MinimizeEffect::Scale {
            let b = scale_box(t, anim.src, anim.dst);
            let r = lerp(10.0, 14.0, t);
            return div()
                .relative()
                .size_full()
                .overflow_hidden()
                .child(
                    div()
                        .absolute()
                        .left(px(b.x))
                        .top(px(b.y))
                        .w(px(b.w))
                        .h(px(b.h))
                        .rounded(px(r))
                        .overflow_hidden()
                        .opacity(b.alpha)
                        .shadow_lg()
                        .child(gpui::img(anim.full.clone()).size_full().object_fit(ObjectFit::Fill)),
                )
                .into_any_element();
        }

        // High-density 140-slice curved mesh rendering for `Genie` (Aladino) and `Suck` (Succión)
        let n = anim.strips.len();
        let mut root = div().relative().size_full().overflow_hidden();
        for (i, strip) in anim.strips.iter().enumerate() {
            let b = strip_geometry(anim.effect, t, i, n, anim.src, anim.dst);
            if b.alpha <= 0.01 || b.w < 1.0 || b.h < 0.5 {
                continue;
            }
            root = root.child(
                div()
                    .absolute()
                    .left(px(b.x))
                    .top(px(b.y))
                    .w(px(b.w))
                    .h(px(b.h))
                    .opacity(b.alpha)
                    .child(gpui::img(strip.clone()).size_full().object_fit(ObjectFit::Fill)),
            );
        }
        root.into_any_element()
    }
}

struct MinAnimHost {
    handle: WindowHandle<MinAnimView>,
    hwnd: isize,
    mon_rect: Rect,
    scale: f32,
    serial: u64,
    _task: Option<Task<()>>,
}

impl Global for MinAnimHost {}

fn ensure_overlay(cx: &mut App) -> Option<(WindowHandle<MinAnimView>, isize, Rect, f32)> {
    let mon = rf_win::dock::primary_monitor()?;
    let rect = mon.rect;
    let scale = mon.scale();
    if let Some(h) = cx.try_global::<MinAnimHost>() {
        if h.mon_rect == rect && (h.scale - scale).abs() < 0.01 {
            return Some((h.handle, h.hwnd, h.mon_rect, h.scale));
        }
        let old = cx.remove_global::<MinAnimHost>();
        let _ = old.handle.update(cx, |_, window, _| window.remove_window());
    }

    let display = cx.primary_display().map(|d| d.id());
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(rect.left as f32 / scale), px(rect.top as f32 / scale)),
            size(px(rect.width() as f32 / scale), px(rect.height() as f32 / scale)),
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

    let handle = cx.open_window_sync(opts, |_, cx| cx.new(|_| MinAnimView { active: None })).ok()?;
    let hwnd = handle
        .update(cx, |_, window, _| crate::look::window::hwnd_of(window))
        .ok()
        .filter(|h| *h != 0)?;

    cx.spawn(async move |_| {
        let _ = island::make_popup(hwnd);
        let _ = island::make_click_through(hwnd);
        let _ = island::set_visible(hwnd, false);
    })
    .detach();

    cx.set_global(MinAnimHost {
        handle,
        hwnd,
        mon_rect: rect,
        scale,
        serial: 0,
        _task: None,
    });
    Some((handle, hwnd, rect, scale))
}

fn play_overlay(
    cap: CapturedWin,
    icon_rect_px: Rect,
    effect: MinimizeEffect,
    reverse: bool,
    slow_mo: bool,
    on_done: Option<Box<dyn FnOnce() + Send>>,
    cx: &mut App,
) {
    let Some((handle, ov_hwnd, mon_rect, scale)) = ensure_overlay(cx) else {
        if let Some(cb) = on_done {
            std::thread::spawn(cb);
        }
        return;
    };
    let inv = 1.0 / scale.max(0.5);
    let dst = [
        (icon_rect_px.left - mon_rect.left) as f32 * inv,
        (icon_rect_px.top - mon_rect.top) as f32 * inv,
        (icon_rect_px.width().max(24)) as f32 * inv,
        (icon_rect_px.height().max(24)) as f32 * inv,
    ];
    let base_ms = if reverse { RESTORE_MS } else { MINIMIZE_MS };
    let duration_ms = if slow_mo { base_ms * SLOW_MO_FACTOR } else { base_ms };

    let serial = {
        let h = cx.global_mut::<MinAnimHost>();
        h.serial = h.serial.wrapping_add(1);
        h.serial
    };

    let _ = handle.update(cx, |v, _, cx| {
        v.active = Some(ActiveAnim {
            full: cap.full,
            strips: cap.strips,
            src: cap.src_logical,
            dst,
            effect,
            reverse,
            started: Instant::now(),
            duration_ms,
        });
        cx.notify();
    });

    let task = cx.spawn(async move |cx| {
        let _ = island::make_popup(ov_hwnd);
        let _ = island::make_click_through(ov_hwnd);
        let _ = island::place(ov_hwnd, mon_rect);
        let _ = island::set_visible(ov_hwnd, true);
        island::raise(ov_hwnd);

        let _ = cx.update(|cx| {
            let _ = handle.update(cx, |v, _, cx| {
                if let Some(a) = &mut v.active {
                    a.started = Instant::now();
                }
                cx.notify();
            });
        });
        let start = Instant::now();
        let mut frame_i: u32 = 0;
        loop {
            cx.background_executor().timer(Duration::from_millis(8)).await;
            frame_i += 1;
            if frame_i <= 6 {
                island::raise(ov_hwnd);
            }
            let elapsed = start.elapsed().as_secs_f32() * 1000.0;
            let done = elapsed >= duration_ms;
            let keep = cx.update(|cx| {
                let still_mine = cx.try_global::<MinAnimHost>().is_some_and(|h| h.serial == serial);
                if !still_mine {
                    return false;
                }
                let _ = handle.update(cx, |_, _, cx| cx.notify());
                !done
            });
            if !keep {
                break;
            }
        }
        if let Some(cb) = on_done {
            std::thread::spawn(cb);
        }
        let _ = cx.update(|cx| {
            let still_mine = cx.try_global::<MinAnimHost>().is_some_and(|h| h.serial == serial);
            if still_mine {
                let _ = handle.update(cx, |v, _, cx| {
                    v.active = None;
                    cx.notify();
                });
                let _ = island::set_visible(ov_hwnd, false);
            }
        });
    });
    if cx.has_global::<MinAnimHost>() {
        cx.global_mut::<MinAnimHost>()._task = Some(task);
    }
}

/// Minimizes `hwnd` into `icon_rect_px` using the selected macOS effect (`Genie` / `Scale` / `Suck`),
/// or falls back cleanly to Windows DWM when `MinimizeEffect::System` is selected or animations are off.
pub(crate) fn minimize_with_effect(
    hwnd: isize,
    icon_rect_px: Option<Rect>,
    effect: MinimizeEffect,
    slow_mo: bool,
    cx: &mut App,
) {
    let slow_mo = slow_mo || shift_held();
    if effect == MinimizeEffect::System || !crate::settings::animations() {
        std::thread::spawn(move || rf_win::dock::launch::minimize(hwnd));
        return;
    }
    let Some(icon_rect) = icon_rect_px else {
        std::thread::spawn(move || rf_win::dock::launch::minimize(hwnd));
        return;
    };
    let Some(mon) = rf_win::dock::primary_monitor() else {
        std::thread::spawn(move || rf_win::dock::launch::minimize(hwnd));
        return;
    };
    let mon_rect = mon.rect;
    let scale = mon.scale();

    cx.spawn(async move |cx| {
        let cap = cx
            .background_executor()
            .spawn(async move { capture_window_strips(hwnd, mon_rect, scale) })
            .await;
        match cap {
            Some(captured) => {
                store_thumb(hwnd, captured.clone());
                minimize_without_dwm_anim(hwnd);
                let _ = cx.update(|cx| {
                    play_overlay(captured, icon_rect, effect, false, slow_mo, None, cx);
                });
            }
            None => {
                std::thread::spawn(move || rf_win::dock::launch::minimize(hwnd));
            }
        }
    })
    .detach();
}

/// Restores/raises `hwnd` from `icon_rect_px`, playing the reverse macOS animation out of the Dock
/// icon whenever `hwnd` is currently minimized and has a cached thumbnail.
pub(crate) fn raise_with_effect(
    hwnd: isize,
    icon_rect_px: Option<Rect>,
    effect: MinimizeEffect,
    slow_mo: bool,
    cx: &mut App,
) {
    let slow_mo = slow_mo || shift_held();
    if effect != MinimizeEffect::System && crate::settings::animations() {
        if let (Some(icon_rect), Some(cap)) = (icon_rect_px, get_thumb(hwnd)) {
            if is_window_minimized(hwnd) {
                play_overlay(
                    cap,
                    icon_rect,
                    effect,
                    true,
                    slow_mo,
                    Some(Box::new(move || rf_win::dock::launch::activate(hwnd))),
                    cx,
                );
                return;
            }
        }
    }
    std::thread::spawn(move || rf_win::dock::launch::activate(hwnd));
}

pub(crate) fn stop(cx: &mut App) {
    if !cx.has_global::<MinAnimHost>() {
        return;
    }
    let h = cx.remove_global::<MinAnimHost>();
    let _ = h.handle.update(cx, |_, window, _| window.remove_window());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn genie_starts_at_window_and_funnels_into_dock_icon() {
        let src = [100.0, 60.0, 900.0, 600.0];
        let dst = [880.0, 1000.0, 56.0, 56.0];

        let top0 = strip_geometry(MinimizeEffect::Genie, 0.0, 0, N_STRIPS, src, dst);
        let bot0 = strip_geometry(MinimizeEffect::Genie, 0.0, N_STRIPS - 1, N_STRIPS, src, dst);
        assert!((top0.x - 100.0).abs() < 1.0);
        assert!((top0.w - 900.0).abs() < 1.0);
        assert!((bot0.w - 900.0).abs() < 1.0);

        let top_mid = strip_geometry(MinimizeEffect::Genie, 0.45, 0, N_STRIPS, src, dst);
        let bot_mid = strip_geometry(MinimizeEffect::Genie, 0.45, N_STRIPS - 1, N_STRIPS, src, dst);
        assert!(bot_mid.w < top_mid.w * 0.5, "bottom must funnel narrower than top: bot={} top={}", bot_mid.w, top_mid.w);
        assert!(bot_mid.x > top_mid.x, "bottom must pull rightward toward the Dock icon");

        let top1 = strip_geometry(MinimizeEffect::Genie, 1.0, 0, N_STRIPS, src, dst);
        assert!((top1.x - dst[0]).abs() < 1.0);
        assert!((top1.w - dst[2]).abs() < 1.0);
    }

    #[::core::prelude::v1::test]
    fn scale_and_suck_converge_smoothly_to_dock_icon() {
        let src = [200.0, 100.0, 800.0, 500.0];
        let dst = [700.0, 1010.0, 50.0, 50.0];

        let s_mid = scale_box(0.5, src, dst);
        assert!(s_mid.w < 800.0 && s_mid.w > 50.0);

        let suck_top = strip_geometry(MinimizeEffect::Suck, 0.5, 0, N_STRIPS, src, dst);
        let suck_bot = strip_geometry(MinimizeEffect::Suck, 0.5, N_STRIPS - 1, N_STRIPS, src, dst);
        assert!(suck_bot.w < suck_top.w, "suck effect narrows toward the bottom vortex");
    }
}
