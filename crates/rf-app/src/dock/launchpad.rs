//! macOS 27 Golden Gate "Applications" / Launchpad floating Liquid Glass panel (`rf-app::dock::launchpad`).
//!
//! Matches Apple's macOS 26 Tahoe / macOS 27 Golden Gate Applications popover:
//! - Centered ~752 × 508 px frosted Liquid Glass card (`rf_win::glass`) that adapts to Light & Dark mode.
//! - Large top header (`| Aplicaciones`) with instant live search typing across ALL installed apps.
//! - Smart macOS-style organization:
//!   - **Esenciales** (default tab): shows everyday user apps & core OS essentials at the top, followed
//!     by a clean `Otras` section for remaining clean third-party apps — completely hiding Windows
//!     uninstallers, dev CLI prompts, READMEs, and deep administrative MMC tools (like Defragment,
//!     Registry Editor, Event Viewer, etc.) from the main view.
//!   - **Social / Creatividad / Productividad / Utilidades / Otras**: dedicated category tabs. System
//!     & admin utilities live cleanly inside `Utilidades` under a separate `Herramientas del sistema`
//!     subsection, and every app (even hidden helpers) remains instantly reachable via search.
//! - 8-worker parallel UWP/MSIX + Shell icon loading, native mouse-wheel vertical scrolling,
//!   macOS spring rise + opacity open/close animation, and Escape / outside-click dismissal.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::*;
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::apps::App as AppEntry;
use rf_win::dock::IconSource;
use rf_win::dock::layout::Rect;
use rf_win::dock::panel as geo;
use rf_win::dock::spring;

use super::icons::{self, IconCache};

const COLS: usize = 7;
const PANEL_W: f32 = 752.0;
const PANEL_H: f32 = 512.0;
const PANEL_RADIUS: f32 = 22.0;
const OPEN_ANIM_MS: f32 = 210.0;
const CLOSE_ANIM_MS: f32 = 135.0;
const ICON_SIZE_PX: u32 = 96;
const WATCH_EVERY: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Category {
    Essentials,
    Social,
    Creativity,
    Productivity,
    Utilities,
    Other,
}

impl Category {
    const PILLS: [(Category, &'static str); 6] = [
        (Category::Essentials, "Esenciales"),
        (Category::Social, "Social"),
        (Category::Creativity, "Creatividad"),
        (Category::Productivity, "Productividad"),
        (Category::Utilities, "Utilidades"),
        (Category::Other, "Otras"),
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Essentials => "Esenciales",
            Self::Social => "Social",
            Self::Creativity => "Creatividad",
            Self::Productivity => "Productividad",
            Self::Utilities => "Utilidades",
            Self::Other => "Otras",
        }
    }

    fn slug(self) -> &'static str {
        match self {
            Self::Essentials => "essentials",
            Self::Social => "social",
            Self::Creativity => "creativity",
            Self::Productivity => "productivity",
            Self::Utilities => "utilities",
            Self::Other => "other",
        }
    }

    fn from_slug(s: &str) -> Option<Self> {
        match s {
            "essentials" => Some(Self::Essentials),
            "social" => Some(Self::Social),
            "creativity" => Some(Self::Creativity),
            "productivity" => Some(Self::Productivity),
            "utilities" => Some(Self::Utilities),
            "other" => Some(Self::Other),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppTier {
    /// Core everyday user apps & Apple-equivalent OS apps shown prominently at the top of `Esenciales`.
    Essential,
    /// Clean third-party installed apps shown in `Otras` (and below the `Otras` header in `Esenciales`).
    Standard,
    /// Windows system & administrative tools (Defrag, Event Viewer, Control Panel, etc.) — tucked in `Utilidades`.
    SystemTool,
    /// Uninstallers, dev CLI prompts, docs, READMEs, repair/setup clutter — hidden from grids, searchable only.
    Clutter,
}

/// Returns true if an entry from Windows `FOLDERID_AppsFolder` is Start-Menu junk (uninstallers,
/// READMEs, help links, Visual Studio CLI prompts, diagnostic verifiers) that macOS never displays.
fn is_clutter_app(name: &str) -> bool {
    let n = name.to_lowercase();
    const JUNK_CONTAINS: &[&str] = &[
        "desinstalar",
        "uninstall",
        "readme",
        "léeme",
        "leeme",
        "documentation",
        "documentación",
        "release notes",
        "notas de la versión",
        "developer command prompt",
        "developer powershell",
        "native tools command prompt",
        "x64_x86",
        "x86_x64",
        "debuggable package",
        "application verifier",
        "module docs",
        "git cmd",
        "git faqs",
        "git release",
        "node.js command",
        "python 3.",
        "idle (python",
        "check for updates",
        "buscar actualizaciones",
        "obtener ayuda",
        "get help",
        "centro de comentarios",
        "feedback hub",
        "sugerencias",
        "click to do",
        "grabación de acciones",
        "steps recorder",
        "windows fax",
        "fax y escáner",
        "licencia",
        "license",
        "visit ",
        "website",
        "web site",
        "manual de ",
        "ayuda de ",
        "reparar ",
        "repair ",
        "remove ",
        "modify ",
        "reset ",
        "setup wizard",
    ];
    if JUNK_CONTAINS.iter().any(|k| n.contains(k)) {
        return true;
    }
    n.starts_with("unins") || n.ends_with(" help") || n.ends_with(" manual")
}

/// Returns true if an entry is a Windows administrative / deep system tool (Defrag, Computer Management,
/// Event Viewer, Registry Editor, Accessibility snap-ins, etc.) that belongs ONLY in `Utilidades` -> Sistema.
fn is_system_admin_tool(name: &str) -> bool {
    let n = name.to_lowercase();
    const ADMIN_TOOLS: &[&str] = &[
        "desfragmentar",
        "defragment",
        "administración de equipos",
        "computer management",
        "administración de impresión",
        "print management",
        "visor de eventos",
        "event viewer",
        "monitor de recursos",
        "resource monitor",
        "monitor de rendimiento",
        "performance monitor",
        "directiva de seguridad",
        "local security policy",
        "orígenes de datos odbc",
        "odbc data sources",
        "servicios de componentes",
        "component services",
        "programador de tareas",
        "task scheduler",
        "editor del registro",
        "registry editor",
        "regedit",
        "diagnóstico de memoria",
        "memory diagnostic",
        "información del sistema",
        "system information",
        "configuración del sistema",
        "system configuration",
        "liberador de espacio",
        "disk cleanup",
        "unidades de recuperación",
        "recovery drive",
        "copias de seguridad",
        "backup",
        "mapa de caracteres",
        "character map",
        "asistencia rápida",
        "quick assist",
        "acceso por voz",
        "voice access",
        "narrador",
        "narrator",
        "lupa",
        "magnifier",
        "teclado en pantalla",
        "on-screen keyboard",
        "subtítulos en directo",
        "live captions",
        "transferencia de archivos por bluetooth",
        "iniciador iscsi",
        "iscsi initiator",
        "windows powershell",
        "símbolo del sistema",
        "command prompt",
        "panel de control",
        "control panel",
        "conexión a escritorio",
        "remote desktop",
        "herramientas de windows",
        "windows tools",
        "seguridad de windows",
        "windows security",
        "defender",
        "firewall",
        "hyper-v",
        "dev home",
        "servicios",
        "services",
        "ejecutar",
    ];
    ADMIN_TOOLS.iter().any(|k| n.contains(k))
}

/// Returns true if an app is an essential everyday macOS-equivalent app or major user app
/// that should headline the `Esenciales` view.
fn is_essential_app(name: &str) -> bool {
    let n = name.to_lowercase();
    const ESSENTIALS: &[&str] = &[
        // Browsers
        "chrome", "edge", "firefox", "brave", "opera", "vivaldi", "arc", "safari",
        // Core OS essentials (macOS equivalents)
        "rustyfiles", "configuración", "settings", "calculadora", "calculator",
        "bloc de notas", "notepad", "fotos", "photos", "cámara", "camera",
        "calendario", "calendar", "reloj", "clock", "tiempo", "clima", "weather",
        "terminal", "microsoft store", "paint", "recortes", "snipping",
        "reproductor", "media player", "grabadora", "voice recorder",
        // Social & Comms
        "discord", "whatsapp", "telegram", "slack", "teams", "zoom", "outlook", "correo", "mail", "skype",
        // Creativity, 3D, CAD, Media
        "spotify", "vlc", "netflix", "apple music", "apple tv", "itunes",
        "archform", "blue sky plan", "exocad", "onyxceph", "dental", "blender",
        "unity", "unreal", "photoshop", "illustrator", "premiere", "after effects",
        "lightroom", "acrobat", "figma", "canva", "gimp", "inkscape", "krita",
        "obs", "davinci", "audacity", "clipchamp",
        // Productivity & Dev
        "antigravity", "visual studio", "code", "cursor", "word", "excel",
        "powerpoint", "onenote", "notion", "obsidian", "libreoffice", "docker",
        "github", "sublime", "copilot",
        // Gaming & Launchers
        "steam", "epic games", "xbox", "minecraft", "battle.net", "riot", "ea app", "ubisoft",
    ];
    ESSENTIALS.iter().any(|k| n.contains(k))
}

fn app_tier(name: &str) -> AppTier {
    if is_clutter_app(name) {
        return AppTier::Clutter;
    }
    if is_system_admin_tool(name) {
        return AppTier::SystemTool;
    }
    if is_essential_app(name) {
        return AppTier::Essential;
    }
    AppTier::Standard
}

fn classify_app(name: &str) -> Category {
    let n = name.to_lowercase();
    if n == "arc"
        || n.starts_with("arc ")
        || [
            "discord", "whatsapp", "telegram", "slack", "teams", "zoom", "skype", "messenger",
            "chrome", "edge", "firefox", "brave", "opera", "vivaldi", "mail", "correo",
            "outlook", "phone", "teléfono", "vínculo móvil", "phone link", "twitter", "instagram",
        ]
        .iter()
        .any(|k| n.contains(k))
    {
        return Category::Social;
    }
    if [
        "photo", "foto", "blender", "photoshop", "illustrator", "figma", "gimp", "inkscape",
        "krita", "paint", "obs", "vlc", "spotify", "music", "música", "video", "vídeo",
        "premiere", "davinci", "audacity", "clipchamp", "canva", "media", "cine", "camera",
        "cámara", "unity", "unreal", "3d", "cad", "exocad", "dental", "archform", "blue sky",
        "onyx", "reproductor", "grabadora", "xbox", "steam", "epic games", "netflix",
    ]
    .iter()
    .any(|k| n.contains(k))
    {
        return Category::Creativity;
    }
    if [
        "code", "visual studio", "word", "excel", "powerpoint", "onenote", "notion", "obsidian",
        "antigravity", "opencode", "cursor", "git", "github", "docker", "python", "node",
        "terminal", "sublime", "notepad", "bloc de notas", "calendar", "calendario", "todo",
        "recordatorio", "acrobat", "pdf", "office", "libreoffice", "copilot", "claude",
    ]
    .iter()
    .any(|k| n.contains(k))
    {
        return Category::Productivity;
    }
    if is_system_admin_tool(name)
        || [
            "rustyfiles", "explorador", "explorer", "configuración", "settings", "ajuste",
            "calculadora", "calculator", "reloj", "clock", "administrador de tareas",
            "task manager", "7-zip", "winrar", "recortes", "snipping", "tiempo", "weather",
            "clima", "store", "tienda", "winget", "core temp", "cloudflare", "warp", "vpn",
            "nvidia", "amd", "intel", "realtek", "logitech", "razer", "whocrashed",
        ]
        .iter()
        .any(|k| n.contains(k))
    {
        return Category::Utilities;
    }
    Category::Other
}

/// Priority score within `Esenciales` so everyday core apps appear in the first clean rows
/// (just like Safari, Settings, Notes, Calendar on macOS 27).
fn essential_rank(name: &str) -> u8 {
    let n = name.to_lowercase();
    if ["rustyfiles", "chrome", "edge", "firefox", "brave", "antigravity", "visual studio code", "configuración", "settings"]
        .iter()
        .any(|k| n.contains(k))
    {
        0
    } else if ["archform", "blue sky", "discord", "whatsapp", "spotify", "terminal", "word", "excel", "powerpoint", "fotos", "calculadora", "bloc de notas", "microsoft store"]
        .iter()
        .any(|k| n.contains(k))
    {
        1
    } else {
        2
    }
}

const ORDER_FILE: &str = "launchpad-order.json";
const CATEGORIES_FILE: &str = "launchpad-categories.json";

fn order_path() -> Option<std::path::PathBuf> {
    crate::settings::app_dir().map(|d| d.join(ORDER_FILE))
}

fn categories_path() -> Option<std::path::PathBuf> {
    crate::settings::app_dir().map(|d| d.join(CATEGORIES_FILE))
}

fn load_custom_order() -> Vec<String> {
    let Some(p) = order_path() else { return Vec::new() };
    let Ok(raw) = std::fs::read_to_string(p) else { return Vec::new() };
    serde_json::from_str(&raw).unwrap_or_default()
}

fn save_custom_order(order: &[String]) {
    let Some(p) = order_path() else { return };
    if let Ok(json) = serde_json::to_string_pretty(order) {
        let _ = std::fs::write(p, json);
    }
}

fn load_custom_categories() -> HashMap<String, Category> {
    let Some(p) = categories_path() else { return HashMap::new() };
    let Ok(raw) = std::fs::read_to_string(p) else { return HashMap::new() };
    let Ok(map) = serde_json::from_str::<HashMap<String, String>>(&raw) else { return HashMap::new() };
    map.into_iter()
        .filter_map(|(k, v)| Category::from_slug(&v).map(|c| (k, c)))
        .collect()
}

fn save_custom_categories(cats: &HashMap<String, Category>) {
    let Some(p) = categories_path() else { return };
    let map: HashMap<&String, &'static str> = cats.iter().map(|(k, v)| (k, v.slug())).collect();
    if let Ok(json) = serde_json::to_string_pretty(&map) {
        let _ = std::fs::write(p, json);
    }
}

/// Returns false for core OS/shell apps that should never display a macOS `✕` uninstall badge.
fn is_removable_app(name: &str) -> bool {
    let n = name.to_lowercase();
    const PROTECTED: &[&str] = &[
        "rustyfiles",
        "configuración",
        "settings",
        "explorador de archivos",
        "file explorer",
        "microsoft store",
        "calculadora",
        "calculator",
        "bloc de notas",
        "notepad",
        "terminal",
        "panel de control",
        "control panel",
        "administrador de tareas",
        "task manager",
        "seguridad de windows",
        "windows security",
    ];
    !PROTECTED.iter().any(|k| n.contains(k))
}

/// Safely launches the app's native Windows uninstaller from the Uninstall registry keys,
/// or opens Windows Apps & Features (`ms-settings:appsfeatures`) for packaged/Store apps.
fn launch_uninstaller(app: AppEntry) {
    let name = app.name.clone();
    std::thread::spawn(move || {
        // Escape single quotes for PowerShell literal string
        let safe_name = name.replace('\'', "''");
        let script = format!(
            "$n = '{safe_name}'; \
            $paths = @('HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*', \
                       'HKLM:\\SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*', \
                       'HKCU:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*'); \
            $hit = Get-ItemProperty $paths -ErrorAction SilentlyContinue | Where-Object {{ $_.DisplayName -and ($_.DisplayName -eq $n -or $_.DisplayName -like \"*$n*\") }} | Select-Object -First 1; \
            if ($hit -and $hit.UninstallString) {{ Start-Process cmd.exe -ArgumentList '/c', $hit.UninstallString }} \
            else {{ Start-Process 'ms-settings:appsfeatures' }}"
        );
        let _ = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
            .spawn();
    });
}

struct LaunchpadHost {
    handle: WindowHandle<LaunchpadView>,
    hwnd: isize,
    open: bool,
    closing: bool,
    rect: Rect,
    scale: f32,
    previous_hwnd: isize,
    mouse_was_down: bool,
    serial: u64,
    watcher: Option<Task<()>>,
    anim_task: Option<Task<()>>,
}

impl Global for LaunchpadHost {}

fn host_mut(cx: &mut App) -> Option<&mut LaunchpadHost> {
    if cx.has_global::<LaunchpadHost>() {
        Some(cx.global_mut::<LaunchpadHost>())
    } else {
        None
    }
}

/// Opens or closes the macOS 27 Applications / Launchpad floating glass popover.
pub(crate) fn toggle(cx: &mut App) {
    let is_open = cx.try_global::<LaunchpadHost>().is_some_and(|h| h.open && !h.closing);
    if is_open {
        close(cx);
    } else {
        open(cx);
    }
}

/// Closes Launchpad smoothly if open.
pub(crate) fn close(cx: &mut App) {
    let Some((handle, hwnd, prev)) = cx.try_global::<LaunchpadHost>().and_then(|h| {
        (h.open && !h.closing).then_some((h.handle, h.hwnd, h.previous_hwnd))
    }) else {
        return;
    };
    if let Some(h) = host_mut(cx) {
        h.closing = true;
        h.serial += 1;
        h.watcher = None;
    }
    let _ = handle.update(cx, |v, _, cx| {
        v.begin_anim(false);
        cx.notify();
    });
    let task = cx.spawn(async move |cx| {
        let start = Instant::now();
        loop {
            cx.background_executor().timer(Duration::from_millis(16)).await;
            let elapsed = start.elapsed().as_secs_f32() * 1000.0;
            let done = elapsed >= CLOSE_ANIM_MS;
            let _ = cx.update(|cx| {
                let _ = handle.update(cx, |v, _, cx| {
                    v.step_anim(elapsed);
                    cx.notify();
                });
                if done {
                    if let Some(h) = host_mut(cx) {
                        h.open = false;
                        h.closing = false;
                        h.anim_task = None;
                    }
                    rf_win::glass::detach(hwnd);
                    geo::hide(hwnd);
                    if prev != 0 && geo::exists(prev) {
                        rf_win::window::bring_to_front_quietly(prev);
                    }
                }
            });
            if done {
                break;
            }
        }
    });
    if let Some(h) = host_mut(cx) {
        h.anim_task = Some(task);
    }
}

/// Clean shutdown when the Dock/Shell process ends.
pub(crate) fn stop(cx: &mut App) {
    if !cx.has_global::<LaunchpadHost>() {
        return;
    }
    let h = cx.remove_global::<LaunchpadHost>();
    rf_win::glass::detach(h.hwnd);
    let _ = h.handle.update(cx, |_, window, _| window.remove_window());
}

fn compute_panel_rect(cx: &App) -> Option<(Rect, f32)> {
    let mon = rf_win::dock::primary_monitor()?;
    let scale = mon.scale();
    let work = mon.work;
    let top_bar_bottom = super::menubar::bar_rect(cx)
        .map(|b| b.bottom)
        .unwrap_or(work.top);
    let w_px = (PANEL_W * scale).round().min((work.width() as f32) - 48.0 * scale).max(480.0) as i32;
    let avail_h = (work.bottom - top_bar_bottom - (28.0 * scale).round() as i32).max(320);
    let h_px = ((PANEL_H * scale).round() as i32).min(avail_h);
    let left = work.left + (work.width() - w_px) / 2;
    let top = top_bar_bottom + ((work.bottom - top_bar_bottom) - h_px) / 2;
    Some((Rect::from_xywh(left, top, w_px, h_px), scale))
}

fn ensure_window(cx: &mut App) -> Option<(WindowHandle<LaunchpadView>, isize, Rect, f32)> {
    let (rect, scale) = compute_panel_rect(cx)?;
    if let Some(h) = host_mut(cx) {
        h.rect = rect;
        h.scale = scale;
        return Some((h.handle, h.hwnd, rect, scale));
    }
    let display = cx.primary_display().map(|d| d.id());
    let w = (rect.width() as f32 / scale).max(480.0);
    let h = (rect.height() as f32 / scale).max(320.0);

    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(rect.left as f32 / scale), px(rect.top as f32 / scale)),
            size(px(w), px(h)),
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

    let handle = cx
        .open_window_sync(opts, |window, cx| cx.new(|cx| LaunchpadView::new(window, cx)))
        .ok()?;
    let hwnd = handle
        .update(cx, |_, window, _| crate::look::window::hwnd_of(window))
        .ok()
        .filter(|h| *h != 0)?;

    let _ = handle.update(cx, |_, window, cx| {
        window.on_window_should_close(cx, |_, cx| {
            cx.defer(close);
            false
        });
    });

    cx.set_global(LaunchpadHost {
        handle,
        hwnd,
        open: false,
        closing: false,
        rect,
        scale,
        previous_hwnd: 0,
        mouse_was_down: false,
        serial: 0,
        watcher: None,
        anim_task: None,
    });
    Some((handle, hwnd, rect, scale))
}

fn open(cx: &mut App) {
    let Some((handle, hwnd, rect, scale)) = ensure_window(cx) else {
        log::warn!("launchpad: cannot create window");
        return;
    };
    let prev = rf_win::dock::foreground_root();
    let serial = {
        let Some(h) = host_mut(cx) else { return };
        h.serial += 1;
        h.open = true;
        h.closing = false;
        h.previous_hwnd = if prev == hwnd { 0 } else { prev };
        h.mouse_was_down = geo::any_button_down();
        h.serial
    };

    let dark = crate::settings::effective_dark();
    let _ = handle.update(cx, |v, window, cx| {
        v.on_open(dark, window, cx);
        cx.notify();
    });

    let radius_px = PANEL_RADIUS * scale;
    cx.spawn(async move |cx| {
        geo::prepare_panel_window(hwnd);
        rf_win::window::set_dark_mode(hwnd, dark);
        geo::show_at(hwnd, rect);
        rf_win::window::bring_to_front_quietly(hwnd);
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
        let start = Instant::now();
        loop {
            cx.background_executor().timer(Duration::from_millis(16)).await;
            let elapsed = start.elapsed().as_secs_f32() * 1000.0;
            let done = elapsed >= OPEN_ANIM_MS;
            let keep = cx.update(|cx| {
                let still_opening = cx
                    .try_global::<LaunchpadHost>()
                    .is_some_and(|h| h.open && !h.closing && h.serial == serial);
                if !still_opening {
                    return false;
                }
                let _ = handle.update(cx, |v, _, cx| {
                    v.step_anim(elapsed);
                    cx.notify();
                });
                !done
            });
            if !keep {
                break;
            }
        }
    })
    .detach();

    // Outside-click watcher: closes Launchpad cleanly when clicking outside the floating glass card.
    let watcher = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(WATCH_EVERY).await;
            let keep = cx.update(|cx| watch_outside(serial, cx));
            if !keep {
                break;
            }
        }
    });
    if let Some(h) = host_mut(cx) {
        h.watcher = Some(watcher);
    }
}

fn watch_outside(serial: u64, cx: &mut App) -> bool {
    let Some((open, rect, was_down)) = host_mut(cx).map(|h| (h.open && !h.closing && h.serial == serial, h.rect, h.mouse_was_down)) else {
        return false;
    };
    if !open {
        return false;
    }
    let down = geo::any_button_down();
    if let Some(h) = host_mut(cx) {
        h.mouse_was_down = down;
    }
    if down && !was_down {
        if let Some((x, y)) = geo::cursor() {
            let in_panel = rect.contains(x, y);
            if !in_panel {
                close(cx);
                return false;
            }
        }
    }
    true
}

// ---------------------------------------------------------------- View

struct LaunchpadView {
    focus: FocusHandle,
    apps: Vec<AppEntry>,
    custom_order: Vec<String>,
    custom_categories: HashMap<String, Category>,
    /// Memoized `(primary, secondary)` tile slices to avoid O(N log N) sorting/allocating on hover frames.
    cached_sections: Option<(Vec<AppEntry>, Vec<AppEntry>)>,
    loaded: bool,
    loading: bool,
    query: String,
    category: Category,
    dark: bool,
    icons: IconCache,
    opening: bool,
    progress: f32,
    tab_serial: usize,
    // Interactive macOS features: edit/jiggle mode, drag-reorder, drag-to-category, drag-to-Dock, context sheet, uninstall confirm
    edit_mode: bool,
    press_candidate: Option<(AppEntry, Point<Pixels>)>,
    dragging: Option<AppEntry>,
    drag_over_id: Option<String>,
    drag_over_cat: Option<Category>,
    drag_to_dock: bool,
    swallow_click: bool,
    ctx_app: Option<(AppEntry, bool)>,
    confirm_uninstall: Option<AppEntry>,
    toast: Option<String>,
}

impl LaunchpadView {
    fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            apps: Vec::new(),
            custom_order: load_custom_order(),
            custom_categories: load_custom_categories(),
            cached_sections: None,
            loaded: false,
            loading: false,
            query: String::new(),
            category: Category::Essentials,
            dark: crate::settings::effective_dark(),
            icons: IconCache::default(),
            opening: true,
            progress: 0.0,
            tab_serial: 0,
            edit_mode: false,
            press_candidate: None,
            dragging: None,
            drag_over_id: None,
            drag_over_cat: None,
            drag_to_dock: false,
            swallow_click: false,
            ctx_app: None,
            confirm_uninstall: None,
            toast: None,
        }
    }

    fn begin_anim(&mut self, opening: bool) {
        self.opening = opening;
        self.progress = if opening { 0.0 } else { 1.0 };
    }

    fn step_anim(&mut self, elapsed_ms: f32) {
        let dur = if self.opening { OPEN_ANIM_MS } else { CLOSE_ANIM_MS };
        let t = (elapsed_ms / dur).clamp(0.0, 1.0);
        if self.opening {
            // Silky Apple spring pop-in with a subtle 10% bounce
            self.progress = spring::curve_with(t, 0.10);
        } else {
            let eased = spring::curve_with(t, 0.0);
            self.progress = (1.0 - eased).clamp(0.0, 1.0);
        }
    }

    fn on_open(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.dark = dark;
        self.query.clear();
        self.category = Category::Essentials;
        self.cached_sections = None;
        self.edit_mode = false;
        self.press_candidate = None;
        self.dragging = None;
        self.drag_over_id = None;
        self.drag_over_cat = None;
        self.drag_to_dock = false;
        self.swallow_click = false;
        self.ctx_app = None;
        self.confirm_uninstall = None;
        self.toast = None;
        self.begin_anim(true);
        self.focus.focus(window, cx);

        if (!self.loaded || self.apps.is_empty()) && !self.loading {
            self.loading = true;
            if let Some(cached) = crate::quick_search::apps_if_read() {
                if !cached.is_empty() {
                    self.apps = sort_catalog((*cached).clone());
                    self.cached_sections = None;
                    self.loaded = true;
                    self.loading = false;
                    self.load_all_icons(cx);
                    return;
                }
            }
            cx.spawn(async move |this, cx| {
                let raw = cx
                    .background_executor()
                    .spawn(async {
                        let cached = crate::quick_search::apps();
                        if !cached.is_empty() {
                            (*cached).clone()
                        } else {
                            rf_win::apps::list().unwrap_or_default()
                        }
                    })
                    .await;
                let sorted = sort_catalog(raw);
                let _ = this.update(cx, |v, cx| {
                    v.loading = false;
                    if !sorted.is_empty() {
                        v.apps = sorted;
                        v.cached_sections = None;
                        v.loaded = true;
                        v.load_all_icons(cx);
                    }
                    cx.notify();
                });
            })
            .detach();
        } else {
            self.load_all_icons(cx);
        }
    }

    fn load_all_icons(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        // Prioritize icons visible in the current tab first so they appear in < 200 ms.
        let (primary, secondary) = self.sectioned_apps().clone();
        let mut to_load = Vec::new();
        for app in primary.iter().chain(secondary.iter()).chain(self.apps.iter()) {
            if self.icons.start_loading(&app.id, now) {
                to_load.push((app.id.clone(), app.parsing()));
            }
        }
        if to_load.is_empty() {
            return;
        }
        const WORKERS: usize = 8;
        let mut buckets: Vec<Vec<(String, String)>> = (0..WORKERS).map(|_| Vec::new()).collect();
        for (i, item) in to_load.into_iter().enumerate() {
            buckets[i % WORKERS].push(item);
        }
        for bucket in buckets {
            if bucket.is_empty() {
                continue;
            }
            cx.spawn(async move |this, cx| {
                for (id, parsing) in bucket {
                    let id_src = id.clone();
                    let bgra = cx
                        .background_executor()
                        .spawn(async move {
                            icons::load_bgra(
                                &[IconSource::Packaged(id_src), IconSource::Shell(parsing)],
                                ICON_SIZE_PX,
                            )
                        })
                        .await;
                    let img = bgra.and_then(icons::to_image);
                    let ok = this
                        .update(cx, |v, cx| {
                            v.icons.finish(&id, img, Instant::now());
                            cx.notify();
                        })
                        .is_ok();
                    if !ok {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    fn effective_category(&self, app: &AppEntry) -> Category {
        if let Some(&cat) = self.custom_categories.get(&app.id) {
            return cat;
        }
        if app_tier(&app.name) == AppTier::Essential {
            Category::Essentials
        } else {
            classify_app(&app.name)
        }
    }

    fn assign_category(&mut self, app: &AppEntry, cat: Category, cx: &mut Context<Self>) {
        self.custom_categories.insert(app.id.clone(), cat);
        self.cached_sections = None;
        let snapshot = self.custom_categories.clone();
        cx.background_executor()
            .spawn(async move {
                save_custom_categories(&snapshot);
            })
            .detach();
        self.load_all_icons(cx);
        self.show_toast(format!("«{}» movida a {}", app.name, cat.label()), cx);
    }

    fn reset_category(&mut self, app: &AppEntry, cx: &mut Context<Self>) {
        if self.custom_categories.remove(&app.id).is_some() {
            self.cached_sections = None;
            let snapshot = self.custom_categories.clone();
            cx.background_executor()
                .spawn(async move {
                    save_custom_categories(&snapshot);
                })
                .detach();
            self.load_all_icons(cx);
            self.show_toast(format!("Categoría de «{}» restablecida", app.name), cx);
        }
    }

    /// Returns `(primary_section, secondary_section)` matching macOS 27 Golden Gate's layout,
    /// using the memoized cache when inputs haven't changed (zero sorting/allocations per hover frame).
    fn sectioned_apps(&mut self) -> &(Vec<AppEntry>, Vec<AppEntry>) {
        if self.cached_sections.is_none() {
            self.cached_sections = Some(section_apps_with_overrides(
                &self.apps,
                &self.query,
                self.category,
                &self.custom_order,
                &self.custom_categories,
            ));
        }
        self.cached_sections.as_ref().unwrap()
    }

    fn reorder_apps(&mut self, from_id: &str, to_id: &str, cx: &mut Context<Self>) {
        if from_id == to_id {
            return;
        }
        let (p, s) = self.sectioned_apps().clone();
        let mut ids: Vec<String> = p.into_iter().chain(s).map(|a| a.id).collect();
        for existing in &self.custom_order {
            if !ids.contains(existing) {
                ids.push(existing.clone());
            }
        }
        let Some(from_ix) = ids.iter().position(|id| id == from_id) else { return };
        let item = ids.remove(from_ix);
        let to_ix = ids.iter().position(|id| id == to_id).unwrap_or(ids.len());
        ids.insert(to_ix, item);
        self.custom_order = ids.clone();
        self.cached_sections = None;
        cx.background_executor()
            .spawn(async move {
                save_custom_order(&ids);
            })
            .detach();
        self.show_toast("Orden guardado", cx);
    }

    fn show_toast(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.toast = Some(msg.into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1600)).await;
            let _ = this.update(cx, |v, cx| {
                v.toast = None;
                cx.notify();
            });
        })
        .detach();
    }

    fn open_context_menu(&mut self, app: AppEntry, cx: &mut Context<Self>) {
        let probe = app.clone();
        self.ctx_app = Some((app.clone(), false));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (_can_pin, pinned) = cx
                .background_executor()
                .spawn(async move { super::own_pins::start_app_dock_state(&probe) })
                .await;
            let _ = this.update(cx, |v, cx| {
                if let Some((cur, p)) = &mut v.ctx_app {
                    if cur.id == app.id {
                        *p = pinned;
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn finish_drag(&mut self, cx: &mut Context<Self>) {
        self.press_candidate = None;
        let Some(app) = self.dragging.take() else {
            self.drag_over_cat = None;
            return;
        };
        let target_cat = self.drag_over_cat.take();
        let target = self.drag_over_id.take();
        let to_dock = std::mem::take(&mut self.drag_to_dock);
        // Also detect if physical screen cursor was released over the bottom Dock band
        let released_over_dock = to_dock
            || geo::cursor()
                .zip(rf_win::dock::primary_monitor())
                .is_some_and(|((_, cy), mon)| cy >= mon.rect.bottom - (130.0 * mon.scale()).round() as i32);

        if let Some(cat) = target_cat {
            self.assign_category(&app, cat, cx);
        } else if released_over_dock {
            let name = app.name.clone();
            super::own_pins::pin_start_app(app, cx);
            self.show_toast(format!("«{name}» fijada en el Dock"), cx);
        } else if let Some(to_id) = target {
            self.reorder_apps(&app.id, &to_id, cx);
        }
        cx.notify();
    }

    fn launch_app(&mut self, app: AppEntry, cx: &mut Context<Self>) {
        close(cx);
        cx.background_executor()
            .spawn(async move {
                let _ = rf_win::dock::startapps::launch(&app);
            })
            .detach();
    }

    fn handle_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        match key {
            "escape" => {
                if self.confirm_uninstall.is_some() {
                    self.confirm_uninstall = None;
                    cx.notify();
                } else if self.ctx_app.is_some() {
                    self.ctx_app = None;
                    cx.notify();
                } else if self.edit_mode {
                    self.edit_mode = false;
                    cx.notify();
                } else if !self.query.is_empty() {
                    self.query.clear();
                    self.cached_sections = None;
                    cx.notify();
                } else {
                    close(cx);
                }
            }
            "backspace" => {
                if self.query.pop().is_some() {
                    self.cached_sections = None;
                    cx.notify();
                }
            }
            "enter" => {
                let first = {
                    let (p, s) = self.sectioned_apps();
                    p.iter().chain(s.iter()).next().cloned()
                };
                if let Some(first) = first {
                    self.launch_app(first, cx);
                }
            }
            _ => {
                if !ev.keystroke.modifiers.control && !ev.keystroke.modifiers.alt {
                    if let Some(ch) = ev.keystroke.key_char.as_deref() {
                        if !ch.is_empty() && !ch.chars().any(|c| c.is_control()) {
                            self.query.push_str(ch);
                            self.cached_sections = None;
                            cx.notify();
                        }
                    }
                }
            }
        }
    }

    fn render_app_tile(
        &self,
        idx: usize,
        app: &AppEntry,
        label_color: Hsla,
        hover_bg: Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let app_click = app.clone();
        let app_down = app.clone();
        let app_right = app.clone();
        let app_uninst = app.clone();
        let hover_id = app.id.clone();
        let is_dragged = self.dragging.as_ref().is_some_and(|d| d.id == app.id);
        let is_drop_target = self.dragging.is_some()
            && !is_dragged
            && !self.drag_to_dock
            && self.drag_over_id.as_deref() == Some(app.id.as_str());
        let show_delete = self.edit_mode && is_removable_app(&app.name);
        let is_finder = app.name.to_lowercase().contains("rustyfiles");
        let icon_img = if is_finder {
            Some(icons::macos_finder_icon())
        } else {
            self.icons.get(&app.id)
        };
        let display_name = if is_finder { "Finder" } else { app.name.as_str() };
        let first_letter: SharedString = display_name
            .chars()
            .next()
            .unwrap_or('A')
            .to_uppercase()
            .to_string()
            .into();
        let label: SharedString = display_name.to_string().into();
        v_flex()
            .id(("lp-app", idx))
            .relative()
            .flex_1()
            .min_w_0()
            .h(px(94.))
            .rounded(px(14.))
            .items_center()
            .justify_center()
            .gap(px(6.))
            .px(px(4.))
            .cursor_pointer()
            .when(is_dragged, |d| d.opacity(0.42))
            .hover(move |s| s.bg(hover_bg))
            .active(|s| s.opacity(0.75))
            .on_mouse_down(MouseButton::Left, cx.listener(move |v, ev: &MouseDownEvent, _, _| {
                v.press_candidate = Some((app_down.clone(), ev.position));
                v.swallow_click = false;
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(move |v, _, _, cx| {
                cx.stop_propagation();
                v.open_context_menu(app_right.clone(), cx);
            }))
            .on_hover(cx.listener(move |v, over: &bool, _, cx| {
                if v.dragging.is_some() {
                    if *over {
                        v.drag_over_id = Some(hover_id.clone());
                        cx.notify();
                    } else if v.drag_over_id.as_deref() == Some(hover_id.as_str()) {
                        v.drag_over_id = None;
                        cx.notify();
                    }
                }
            }))
            .on_click(cx.listener(move |v, _, _, cx| {
                if std::mem::take(&mut v.swallow_click) || v.edit_mode {
                    return;
                }
                v.launch_app(app_click.clone(), cx);
            }))
            // Apple Blue vertical insertion marker while dragging to reorder
            .when(is_drop_target, |d| {
                d.child(
                    div()
                        .absolute()
                        .left(px(1.))
                        .top(px(12.))
                        .bottom(px(20.))
                        .w(px(3.))
                        .rounded_full()
                        .bg(rgb(0x007AFF)),
                )
            })
            .child(
                div()
                    .relative()
                    .size(px(56.))
                    .child(match icon_img {
                        Some(img_arc) => div()
                            .size(px(56.))
                            .rounded(px(13.))
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(img(img_arc).size(px(56.)))
                            .into_any_element(),
                        None => div()
                            .size(px(56.))
                            .rounded(px(14.))
                            .bg(if self.dark { rgba(0xFFFFFF18) } else { rgba(0x0000000C) })
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(20.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(label_color)
                            .child(first_letter)
                            .into_any_element(),
                    })
                    .when(show_delete, |d| {
                        d.child(
                            div()
                                .id(("lp-del", idx))
                                .absolute()
                                .top(px(-5.))
                                .left(px(-5.))
                                .size(px(20.))
                                .rounded_full()
                                .bg(rgb(0xFF3B30))
                                .border_1()
                                .border_color(gpui::white())
                                .shadow_xs()
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    cx.stop_propagation();
                                    v.confirm_uninstall = Some(app_uninst.clone());
                                    cx.notify();
                                }))
                                .child(Icon::new(L::X).size(px(11.)).text_color(gpui::white())),
                        )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .text_center()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(label_color)
                    .truncate()
                    .child(label),
            )
            .into_any_element()
    }
}

fn apply_order_list(list: &mut [AppEntry], custom_order: &[String]) {
    if custom_order.is_empty() {
        return;
    }
    list.sort_by(|a, b| {
        let ra = custom_order.iter().position(|id| id == &a.id);
        let rb = custom_order.iter().position(|id| id == &b.id);
        match (ra, rb) {
            (Some(ia), Some(ib)) => ia.cmp(&ib),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
        }
    });
}

fn section_apps_with_overrides(
    apps: &[AppEntry],
    query: &str,
    category: Category,
    custom_order: &[String],
    custom_categories: &HashMap<String, Category>,
) -> (Vec<AppEntry>, Vec<AppEntry>) {
    let q = query.trim().to_lowercase();
    if !q.is_empty() {
        let mut hits: Vec<AppEntry> = apps
            .iter()
            .filter(|a| a.name.to_lowercase().contains(&q))
            .cloned()
            .collect();
        hits.sort_by(|a, b| {
            let a_starts = a.name.to_lowercase().starts_with(&q);
            let b_starts = b.name.to_lowercase().starts_with(&q);
            b_starts
                .cmp(&a_starts)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        return (hits, Vec::new());
    }

    match category {
        Category::Essentials => {
            let mut essential: Vec<AppEntry> = apps
                .iter()
                .filter(|a| match custom_categories.get(&a.id) {
                    Some(&Category::Essentials) => true,
                    Some(_) => false,
                    None => app_tier(&a.name) == AppTier::Essential,
                })
                .cloned()
                .collect();
            essential.sort_by(|a, b| {
                let ra = custom_order.iter().position(|id| id == &a.id);
                let rb = custom_order.iter().position(|id| id == &b.id);
                match (ra, rb) {
                    (Some(ia), Some(ib)) => ia.cmp(&ib),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => essential_rank(&a.name)
                        .cmp(&essential_rank(&b.name))
                        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
                }
            });
            let mut other_clean: Vec<AppEntry> = apps
                .iter()
                .filter(|a| match custom_categories.get(&a.id) {
                    Some(&Category::Other) => true,
                    Some(_) => false,
                    None => app_tier(&a.name) == AppTier::Standard,
                })
                .cloned()
                .collect();
            apply_order_list(&mut other_clean, custom_order);
            (essential, other_clean)
        }
        Category::Utilities => {
            let mut core_utils: Vec<AppEntry> = apps
                .iter()
                .filter(|a| match custom_categories.get(&a.id) {
                    Some(&Category::Utilities) => true,
                    Some(_) => false,
                    None => {
                        let t = app_tier(&a.name);
                        t != AppTier::Clutter && t != AppTier::SystemTool && classify_app(&a.name) == Category::Utilities
                    }
                })
                .cloned()
                .collect();
            apply_order_list(&mut core_utils, custom_order);
            let sys_tools: Vec<AppEntry> = apps
                .iter()
                .filter(|a| !custom_categories.contains_key(&a.id) && app_tier(&a.name) == AppTier::SystemTool)
                .cloned()
                .collect();
            (core_utils, sys_tools)
        }
        cat => {
            let mut matching: Vec<AppEntry> = apps
                .iter()
                .filter(|a| match custom_categories.get(&a.id) {
                    Some(&ov) => ov == cat,
                    None => {
                        let t = app_tier(&a.name);
                        t != AppTier::Clutter && t != AppTier::SystemTool && classify_app(&a.name) == cat
                    }
                })
                .cloned()
                .collect();
            apply_order_list(&mut matching, custom_order);
            (matching, Vec::new())
        }
    }
}

fn sort_catalog(mut list: Vec<AppEntry>) -> Vec<AppEntry> {
    list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    list.dedup_by(|a, b| a.name.eq_ignore_ascii_case(&b.name));
    list
}

impl Render for LaunchpadView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p_raw = self.progress;
        let p = p_raw.clamp(0.0, 1.0);
        let dark = self.dark;
        let (primary, secondary) = self.sectioned_apps().clone();
        let searching = !self.query.trim().is_empty();

        // Adaptive macOS 27 Golden Gate Liquid Glass palette
        let panel_bg: Hsla = if dark {
            Hsla { h: 0.67, s: 0.08, l: 0.13, a: 0.74 * p }
        } else {
            Hsla { h: 0.09, s: 0.12, l: 0.96, a: 0.80 * p }
        };
        let rim_c: Hsla = if dark { rgba(0xFFFFFF2A).into() } else { rgba(0xFFFFFFB8).into() };
        let fg: Hsla = if dark { rgb(0xF5F5F7).into() } else { rgb(0x1D1D1F).into() };
        let muted: Hsla = if dark { rgba(0xFFFFFF88).into() } else { rgba(0x1D1D1F88).into() };
        let pill_idle_bg: Hsla = if dark { rgba(0xFFFFFF16).into() } else { rgba(0xFFFFFF88).into() };
        let pill_active_bg: Hsla = if dark { rgba(0xFFFFFF33).into() } else { rgba(0xFFFFFFEA).into() };
        let pill_border: Hsla = if dark { rgba(0xFFFFFF22).into() } else { rgba(0x00000012).into() };
        let tile_hover: Hsla = if dark { rgba(0xFFFFFF1C).into() } else { rgba(0x0000000F).into() };

        // Top large macOS 27 "| Aplicaciones" search header
        let title_display: SharedString = if self.query.is_empty() {
            "Aplicaciones".into()
        } else {
            self.query.clone().into()
        };
        let header = h_flex()
            .w_full()
            .h(px(52.))
            .px(px(20.))
            .pt(px(8.))
            .items_center()
            .justify_between()
            .flex_shrink_0()
            .child(
                h_flex()
                    .items_center()
                    .gap(px(10.))
                    .min_w_0()
                    .flex_1()
                    .child(Icon::new(L::Grid2x2).size(px(18.)).text_color(muted))
                    .child(
                        div()
                            .w(px(1.5))
                            .h(px(22.))
                            .rounded_full()
                            .bg(if dark { rgb(0x0A84FF) } else { rgb(0x007AFF) }),
                    )
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(if searching { fg } else { muted })
                            .truncate()
                            .child(title_display),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.))
                    .children(searching.then(|| {
                        h_flex()
                            .id("lp-clear")
                            .size(px(24.))
                            .rounded_full()
                            .bg(pill_idle_bg)
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.query.clear();
                                v.cached_sections = None;
                                cx.notify();
                            }))
                            .child(Icon::new(L::X).size(px(12.)).text_color(fg))
                    }))
                    .child(
                        h_flex()
                            .id("lp-edit-toggle")
                            .h(px(26.))
                            .px(px(if self.edit_mode { 11. } else { 7. }))
                            .rounded_full()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .when(self.edit_mode, |d| d.bg(rgb(0x007AFF)).text_color(gpui::white()).text_size(px(12.)).font_weight(FontWeight::SEMIBOLD))
                            .when(!self.edit_mode, |d| d.hover(move |s| s.bg(tile_hover)))
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.edit_mode = !v.edit_mode;
                                v.ctx_app = None;
                                cx.notify();
                            }))
                            .map(|d| {
                                if self.edit_mode {
                                    d.child("Listo")
                                } else {
                                    d.child(Icon::new(L::Ellipsis).size(px(16.)).text_color(muted))
                                }
                            }),
                    ),
            );

        // Full-width Category Pills row
        let mut pills = h_flex()
            .w_full()
            .px(px(18.))
            .pt(px(4.))
            .pb(px(10.))
            .gap(px(7.))
            .flex_shrink_0();
        for (cat, name) in Category::PILLS {
            let active = self.category == cat && !searching;
            let drop_here = self.dragging.is_some() && self.drag_over_cat == Some(cat);
            let p_bg: Hsla = if drop_here {
                rgb(0x007AFF).into()
            } else if active {
                pill_active_bg
            } else {
                pill_idle_bg
            };
            let p_fg: Hsla = if drop_here {
                gpui::white()
            } else if active {
                fg
            } else {
                muted
            };
            let p_border: Hsla = if drop_here {
                rgba(0xFFFFFF88).into()
            } else if self.dragging.is_some() {
                rgba(0x007AFF66).into()
            } else {
                pill_border
            };
            pills = pills.child(
                h_flex()
                    .id(("lp-cat", cat as usize))
                    .flex_1()
                    .h(px(26.))
                    .px(px(8.))
                    .rounded_full()
                    .bg(p_bg)
                    .border_1()
                    .border_color(p_border)
                    .when(active || drop_here, |d| d.shadow_xs())
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .font_weight(if active || drop_here { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                    .text_color(p_fg)
                    .hover(move |s| s.bg(if drop_here { Hsla::from(rgb(0x007AFF)) } else { pill_active_bg }).text_color(if drop_here { gpui::white() } else { fg }))
                    .on_hover(cx.listener(move |v, over: &bool, _, cx| {
                        if v.dragging.is_some() {
                            if *over {
                                v.drag_over_cat = Some(cat);
                                v.drag_over_id = None;
                                cx.notify();
                            } else if v.drag_over_cat == Some(cat) {
                                v.drag_over_cat = None;
                                cx.notify();
                            }
                        }
                    }))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.category = cat;
                        v.query.clear();
                        v.cached_sections = None;
                        v.tab_serial = v.tab_serial.wrapping_add(1);
                        v.load_all_icons(cx);
                        cx.notify();
                    }))
                    .child(name),
            );
        }

        // Smoothly mouse-scrollable 7-column app grid with macOS 27 section headers
        let mut grid = v_flex()
            .id("lp-scroll-grid")
            .flex_1()
            .w_full()
            .overflow_y_scroll()
            .px(px(16.))
            .pb(px(18.))
            .gap(px(8.));

        let mut tile_id = 0usize;
        for chunk in primary.chunks(COLS) {
            let mut row = h_flex().w_full().gap(px(6.));
            for app in chunk {
                row = row.child(self.render_app_tile(tile_id, app, fg, tile_hover, cx));
                tile_id += 1;
            }
            for _ in chunk.len()..COLS {
                row = row.child(div().flex_1());
            }
            grid = grid.child(row);
        }

        if !secondary.is_empty() {
            let sec_title = match self.category {
                Category::Utilities => "Herramientas del sistema",
                _ => "Otras",
            };
            grid = grid.child(
                div()
                    .w_full()
                    .px(px(8.))
                    .pt(if primary.is_empty() { px(2.) } else { px(10.) })
                    .pb(px(2.))
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(fg)
                    .child(sec_title),
            );
            for chunk in secondary.chunks(COLS) {
                let mut row = h_flex().w_full().gap(px(6.));
                for app in chunk {
                    row = row.child(self.render_app_tile(tile_id, app, fg, tile_hover, cx));
                    tile_id += 1;
                }
                for _ in chunk.len()..COLS {
                    row = row.child(div().flex_1());
                }
                grid = grid.child(row);
            }
        }

        if primary.is_empty() && secondary.is_empty() {
            let msg = if self.loading {
                "Cargando aplicaciones…"
            } else {
                "Sin aplicaciones en esta categoría"
            };
            grid = grid.child(
                h_flex()
                    .w_full()
                    .py(px(48.))
                    .justify_center()
                    .text_size(px(13.5))
                    .text_color(muted)
                    .child(msg),
            );
        }

        // Subtle cross-fade + vertical glide when switching category tabs
        let animated_grid = grid.with_animation(
            ("lp-tab-fade", self.tab_serial),
            Animation::new(Duration::from_millis(140)).with_easing(|t| spring::curve_with(t, 0.0)),
            |el, t| el.opacity(0.45 + 0.55 * t).mt(px((1.0 - t) * 6.0)),
        );

        // Drag-to-Category / Drag-to-Dock live drop banner + transient toast feedback
        let dock_drop_banner = self.dragging.as_ref().map(|drag_app| {
            let active_drop = self.drag_over_cat.is_some() || self.drag_to_dock;
            let text: SharedString = if let Some(cat) = self.drag_over_cat {
                format!("Suelta para mover «{}» a {}", drag_app.name, cat.label()).into()
            } else if self.drag_to_dock {
                format!("↓ Suelta ahora para fijar «{}» en el Dock", drag_app.name).into()
            } else {
                format!("Suelta «{}» en una pestaña (Utilidades, Otras…), sobre un icono o abajo en el Dock", drag_app.name).into()
            };
            h_flex()
                .absolute()
                .bottom(px(12.))
                .left(px(24.))
                .right(px(24.))
                .h(px(34.))
                .px(px(14.))
                .rounded_full()
                .items_center()
                .justify_center()
                .bg(if active_drop { Hsla::from(rgb(0x007AFF)) } else if dark { rgba(0x1E1E22E8).into() } else { rgba(0xFFFFFFEB).into() })
                .border_1()
                .border_color(if active_drop { rgba(0xFFFFFF55).into() } else { pill_border })
                .shadow_md()
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if active_drop { gpui::white() } else { fg })
                .child(text)
        });

        let toast_banner = self.toast.clone().filter(|_| self.dragging.is_none()).map(|msg| {
            h_flex()
                .absolute()
                .bottom(px(14.))
                .left(px(180.))
                .right(px(180.))
                .h(px(30.))
                .px(px(14.))
                .rounded_full()
                .items_center()
                .justify_center()
                .bg(if dark { rgba(0x28282CE8) } else { rgba(0x1D1D1FE0) })
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(gpui::white())
                .shadow_sm()
                .child(msg)
        });

        // Right-click macOS action sheet overlay (includes direct "Mover a categoría")
        let ctx_overlay = self.ctx_app.clone().map(|(app, pinned)| {
            let app_open = app.clone();
            let app_dock = app.clone();
            let app_loc = app.clone();
            let app_del = app.clone();
            let app_reset = app.clone();
            let removable = is_removable_app(&app.name);
            let cur_cat = self.effective_category(&app);
            let has_override = self.custom_categories.contains_key(&app.id);
            let card_bg: Hsla = if dark { rgba(0x26262BF4).into() } else { rgba(0xFFFFFFF7).into() };
            let dock_label = if pinned { "Quitar del Dock" } else { "Mantener en el Dock" };
            let app_name: SharedString = app.name.clone().into();

            let mut cat_rows = v_flex().px(px(6.)).py(px(4.)).gap(px(5.));
            for row_cats in Category::PILLS.chunks(3) {
                let mut r = h_flex().w_full().gap(px(5.));
                for &(cat, label) in row_cats {
                    let selected = cur_cat == cat;
                    let app_move = app.clone();
                    r = r.child(
                        h_flex()
                            .id(("lp-ctx-cat", cat as usize))
                            .flex_1()
                            .h(px(26.))
                            .px(px(6.))
                            .gap(px(4.))
                            .rounded(px(8.))
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .bg(if selected { Hsla::from(rgb(0x007AFF)) } else { pill_idle_bg })
                            .border_1()
                            .border_color(if selected { rgba(0xFFFFFF44).into() } else { pill_border })
                            .text_size(px(11.))
                            .font_weight(if selected { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                            .text_color(if selected { gpui::white() } else { fg })
                            .hover(move |s| s.bg(rgb(0x007AFF)).text_color(gpui::white()))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.ctx_app = None;
                                v.assign_category(&app_move, cat, cx);
                            }))
                            .when(selected, |d| d.child(Icon::new(L::Check).size(px(11.))))
                            .child(label),
                    );
                }
                cat_rows = cat_rows.child(r);
            }

            div()
                .id("lp-ctx-backdrop")
                .absolute()
                .inset_0()
                .bg(hsla(0., 0., 0., 0.18))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(MouseButton::Left, cx.listener(|v, _, _, cx| {
                    v.ctx_app = None;
                    cx.notify();
                }))
                .child(
                    v_flex()
                        .id("lp-ctx-card")
                        .w(px(296.))
                        .p(px(8.))
                        .gap(px(2.))
                        .rounded(px(14.))
                        .bg(card_bg)
                        .border_1()
                        .border_color(rim_c)
                        .shadow_lg()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .px(px(10.))
                                .py(px(6.))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(muted)
                                .truncate()
                                .child(app_name),
                        )
                        .child(div().h(px(1.)).mx(px(6.)).my(px(2.)).bg(pill_border))
                        .child(
                            h_flex()
                                .id("lp-ctx-open")
                                .h(px(30.))
                                .px(px(10.))
                                .rounded(px(8.))
                                .items_center()
                                .gap(px(8.))
                                .cursor_pointer()
                                .text_size(px(13.))
                                .text_color(fg)
                                .hover(|s| s.bg(rgb(0x007AFF)).text_color(gpui::white()))
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.ctx_app = None;
                                    v.launch_app(app_open.clone(), cx);
                                }))
                                .child(Icon::new(L::ExternalLink).size(px(14.)))
                                .child("Abrir"),
                        )
                        .child(
                            h_flex()
                                .id("lp-ctx-dock")
                                .h(px(30.))
                                .px(px(10.))
                                .rounded(px(8.))
                                .items_center()
                                .gap(px(8.))
                                .cursor_pointer()
                                .text_size(px(13.))
                                .text_color(fg)
                                .hover(|s| s.bg(rgb(0x007AFF)).text_color(gpui::white()))
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    let name = app_dock.name.clone();
                                    if pinned {
                                        super::own_pins::unpin_start_app(app_dock.clone(), cx);
                                        v.show_toast(format!("«{name}» quitada del Dock"), cx);
                                    } else {
                                        super::own_pins::pin_start_app(app_dock.clone(), cx);
                                        v.show_toast(format!("«{name}» fijada en el Dock"), cx);
                                    }
                                    v.ctx_app = None;
                                    cx.notify();
                                }))
                                .child(Icon::new(L::Pin).size(px(14.)))
                                .child(dock_label),
                        )
                        .child(
                            h_flex()
                                .id("lp-ctx-loc")
                                .h(px(30.))
                                .px(px(10.))
                                .rounded(px(8.))
                                .items_center()
                                .gap(px(8.))
                                .cursor_pointer()
                                .text_size(px(13.))
                                .text_color(fg)
                                .hover(|s| s.bg(rgb(0x007AFF)).text_color(gpui::white()))
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.ctx_app = None;
                                    let target = app_loc.clone();
                                    close(cx);
                                    cx.background_executor()
                                        .spawn(async move {
                                            if let Some(loc) = rf_win::dock::startapps::location(&target) {
                                                super::actions::run_rustyfiles(super::actions::show_in_folder_args(&loc));
                                            }
                                        })
                                        .detach();
                                }))
                                .child(Icon::new(L::Folder).size(px(14.)))
                                .child("Mostrar en Finder"),
                        )
                        .child(div().h(px(1.)).mx(px(6.)).my(px(4.)).bg(pill_border))
                        .child(
                            div()
                                .px(px(10.))
                                .pt(px(2.))
                                .pb(px(2.))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(muted)
                                .child("MOVER A CATEGORÍA"),
                        )
                        .child(cat_rows)
                        .when(has_override, |d| {
                            d.child(
                                h_flex()
                                    .id("lp-ctx-reset-cat")
                                    .h(px(26.))
                                    .px(px(10.))
                                    .rounded(px(8.))
                                    .items_center()
                                    .gap(px(6.))
                                    .cursor_pointer()
                                    .text_size(px(11.5))
                                    .text_color(muted)
                                    .hover(move |s| s.bg(tile_hover).text_color(fg))
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        v.ctx_app = None;
                                        v.reset_category(&app_reset, cx);
                                    }))
                                    .child(Icon::new(L::RotateCcw).size(px(12.)))
                                    .child("Restablecer categoría automática"),
                            )
                        })
                        .when(removable, |d| {
                            d.child(div().h(px(1.)).mx(px(6.)).my(px(2.)).bg(pill_border)).child(
                                h_flex()
                                    .id("lp-ctx-uninst")
                                    .h(px(30.))
                                    .px(px(10.))
                                    .rounded(px(8.))
                                    .items_center()
                                    .gap(px(8.))
                                    .cursor_pointer()
                                    .text_size(px(13.))
                                    .text_color(rgb(0xFF3B30))
                                    .hover(|s| s.bg(rgb(0xFF3B30)).text_color(gpui::white()))
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        v.ctx_app = None;
                                        v.confirm_uninstall = Some(app_del.clone());
                                        cx.notify();
                                    }))
                                    .child(Icon::new(L::Trash).size(px(14.)))
                                    .child("Desinstalar…"),
                            )
                        }),
                )
        });

        // Safe macOS confirmation dialog before launching an app's uninstaller
        let uninstall_overlay = self.confirm_uninstall.clone().map(|app| {
            let app_go = app.clone();
            let card_bg: Hsla = if dark { rgba(0x26262BF5).into() } else { rgba(0xFFFFFFF8).into() };
            let title: SharedString = format!("¿Desinstalar «{}»?", app.name).into();
            div()
                .id("lp-uninst-backdrop")
                .absolute()
                .inset_0()
                .bg(hsla(0., 0., 0., 0.28))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(MouseButton::Left, cx.listener(|v, _, _, cx| {
                    v.confirm_uninstall = None;
                    cx.notify();
                }))
                .child(
                    v_flex()
                        .id("lp-uninst-card")
                        .w(px(320.))
                        .p(px(18.))
                        .gap(px(10.))
                        .rounded(px(16.))
                        .bg(card_bg)
                        .border_1()
                        .border_color(rim_c)
                        .shadow_lg()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(fg).child(title))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(muted)
                                .child("Se abrirá el desinstalador oficial de esta aplicación en Windows."),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .pt(px(6.))
                                .gap(px(8.))
                                .justify_end()
                                .child(
                                    div()
                                        .id("lp-uninst-cancel")
                                        .h(px(30.))
                                        .px(px(14.))
                                        .rounded_full()
                                        .bg(pill_idle_bg)
                                        .border_1()
                                        .border_color(pill_border)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .text_size(px(12.5))
                                        .text_color(fg)
                                        .on_click(cx.listener(|v, _, _, cx| {
                                            v.confirm_uninstall = None;
                                            cx.notify();
                                        }))
                                        .child("Cancelar"),
                                )
                                .child(
                                    div()
                                        .id("lp-uninst-ok")
                                        .h(px(30.))
                                        .px(px(16.))
                                        .rounded_full()
                                        .bg(rgb(0xFF3B30))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(gpui::white())
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            v.confirm_uninstall = None;
                                            close(cx);
                                            launch_uninstaller(app_go.clone());
                                        }))
                                        .child("Desinstalar"),
                                ),
                        ),
                )
        });

        // macOS spring vertical rise + opacity pop-in on open/close
        let lift_y = (1.0 - p_raw) * 14.0;
        v_flex()
            .id("macos-launchpad")
            .relative()
            .track_focus(&self.focus)
            .size_full()
            .mt(px(lift_y.max(-4.0)))
            .bg(panel_bg)
            .opacity(p)
            .border_1()
            .border_color(rim_c)
            .rounded(px(PANEL_RADIUS))
            .overflow_hidden()
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, _, cx| {
                v.handle_key(ev, cx);
            }))
            .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, _, cx| {
                if v.dragging.is_none() {
                    if let Some((cand, start)) = &v.press_candidate {
                        let dx = f32::from(ev.position.x - start.x);
                        let dy = f32::from(ev.position.y - start.y);
                        if dx * dx + dy * dy >= 64.0 {
                            v.dragging = Some(cand.clone());
                            v.swallow_click = true;
                            cx.notify();
                        }
                    }
                }
                if v.dragging.is_some() {
                    let near_bottom = f32::from(ev.position.y) >= PANEL_H - 46.0;
                    if v.drag_to_dock != near_bottom {
                        v.drag_to_dock = near_bottom;
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|v, _, _, cx| {
                v.finish_drag(cx);
            }))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|v, _, _, cx| {
                v.finish_drag(cx);
            }))
            .child(header)
            .child(pills)
            .child(animated_grid)
            .children(dock_drop_banner)
            .children(toast_banner)
            .children(ctx_overlay)
            .children(uninstall_overlay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn windows_junk_and_admin_tools_stay_out_of_essentials() {
        assert_eq!(app_tier("Desfragmentar y optimizar unidades"), AppTier::SystemTool);
        assert_eq!(app_tier("Administración de equipos"), AppTier::SystemTool);
        assert_eq!(app_tier("Panel de control"), AppTier::SystemTool);
        assert_eq!(app_tier("Desinstalar Blue Sky Plan 5"), AppTier::Clutter);
        assert_eq!(app_tier("Developer PowerShell for VS 2022"), AppTier::Clutter);
        assert_eq!(app_tier("Debuggable Package Manager"), AppTier::Clutter);
        assert_eq!(app_tier("Application Verifier (WOW)"), AppTier::Clutter);

        assert_eq!(app_tier("Google Chrome"), AppTier::Essential);
        assert_eq!(app_tier("Antigravity"), AppTier::Essential);
        assert_eq!(app_tier("Archform"), AppTier::Essential);
        assert_eq!(app_tier("Blue Sky Plan 5"), AppTier::Essential);
        assert_eq!(app_tier("Calculadora"), AppTier::Essential);
        assert_eq!(app_tier("Configuración"), AppTier::Essential);
    }

    #[::core::prelude::v1::test]
    fn system_tools_classify_into_utilities_only() {
        assert_eq!(classify_app("Desfragmentar y optimizar unidades"), Category::Utilities);
        assert_eq!(classify_app("Google Chrome"), Category::Social);
        assert_eq!(classify_app("Archform"), Category::Creativity);
        assert_eq!(classify_app("Antigravity"), Category::Productivity);
    }

    #[::core::prelude::v1::test]
    fn custom_category_overrides_move_apps_between_tabs_cleanly() {
        let app = |id: &str, name: &str| AppEntry { id: id.into(), name: name.into() };
        let catalog = vec![
            app("chrome", "Google Chrome"),
            app("calc", "Calculadora"),
            app("defrag", "Desfragmentar y optimizar unidades"),
        ];
        let mut overrides = HashMap::new();
        // User moves Chrome to Utilidades and promotes Defrag to Esenciales
        overrides.insert("chrome".into(), Category::Utilities);
        overrides.insert("defrag".into(), Category::Essentials);

        let (ess_pri, _) = section_apps_with_overrides(&catalog, "", Category::Essentials, &[], &overrides);
        assert!(ess_pri.iter().any(|a| a.id == "defrag"), "promoted tool appears in Esenciales");
        assert!(!ess_pri.iter().any(|a| a.id == "chrome"), "moved app leaves Esenciales");

        let (util_pri, util_sys) = section_apps_with_overrides(&catalog, "", Category::Utilities, &[], &overrides);
        assert!(util_pri.iter().any(|a| a.id == "chrome"), "moved app appears in Utilidades");
        assert!(!util_sys.iter().any(|a| a.id == "defrag"), "promoted system tool is no longer duplicated in system section");

        // Moving Calc to Otras puts it in Otras tab AND lower Otras section of Esenciales
        overrides.insert("calc".into(), Category::Other);
        let (other_pri, _) = section_apps_with_overrides(&catalog, "", Category::Other, &[], &overrides);
        assert!(other_pri.iter().any(|a| a.id == "calc"));
        let (_, ess_other) = section_apps_with_overrides(&catalog, "", Category::Essentials, &[], &overrides);
        assert!(ess_other.iter().any(|a| a.id == "calc"));
    }
}
