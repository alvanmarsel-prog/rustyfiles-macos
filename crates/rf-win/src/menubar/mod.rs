//! Universal macOS-style Top Menu Bar backend for Windows (`rf-win::menubar`).
//!
//! Tracks the active foreground window (excluding our own shell/dock/menubar process) and builds a
//! 3-tier universal menu snapshot without injecting DLLs into other processes:
//!
//! 1. **Finder Native** (`MenuSource::Finder`): when a `rustyfiles` file-manager window (or the desktop)
//!    is active, provides authentic macOS Finder menus wired to real `rustyfiles` shortcuts and actions.
//! 2. **Live App Extraction**:
//!    - **Tier 2A (`MenuSource::Win32Menu`)**: reads classic Win32 `HMENU` trees via `GetMenu` /
//!      `GetMenuItemInfoW` and dispatches real `WM_COMMAND` messages.
//!    - **Tier 2B (`MenuSource::UiAutomation`)**: queries `IUIAutomation` for `UIA_MenuBarControlTypeId`
//!      (supporting VS Code, Electron, Qt, WinUI, WPF, etc.) on a background worker thread and invokes
//!      real items via `InvokePattern` / `ExpandCollapsePattern`.
//! 3. **Smart Universal Fallback (`MenuSource::Universal`)**: for apps that expose neither `HMENU` nor
//!    a UIA `MenuBar` (e.g. browsers, borderless apps, games), provides standard macOS App / File /
//!    Edit / View / Window / Help menus mapped to real Win32 window operations and keyboard shortcuts.

use std::ffi::c_void;
use std::path::Path;

use windows::Win32::Foundation::{HWND, LPARAM, MAX_PATH, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW,
    TerminateProcess,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
    IUIAutomationInvokePattern, TreeScope_Children, TreeScope_Subtree, UIA_AcceleratorKeyPropertyId,
    UIA_ControlTypePropertyId, UIA_ExpandCollapsePatternId, UIA_InvokePatternId,
    UIA_MenuBarControlTypeId, UIA_MenuItemControlTypeId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
    VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GA_ROOTOWNER, GetAncestor, GetClassNameW, GetForegroundWindow, GetMenu,
    GetMenuItemCount, GetMenuItemInfoW, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, HMENU, IsIconic, IsWindow, IsWindowVisible, IsZoomed, MENUITEMINFOW,
    MFS_CHECKED, MFS_DISABLED, MFS_GRAYED, MFT_SEPARATOR, MIIM_FTYPE, MIIM_ID, MIIM_STATE,
    MIIM_STRING, MIIM_SUBMENU, PostMessageW, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SWP_NOZORDER,
    SetForegroundWindow, SetWindowPos, ShowWindow, WM_CLOSE, WM_COMMAND,
};
use windows::core::{Interface, PWSTR};

/// Logical height of the macOS-style top menu bar in DIPs (matches macOS Sonoma/Sequoia).
pub const BAR_HEIGHT_LOGICAL: f32 = 28.0;

/// Which tier produced the active application's menus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuSource {
    Finder,
    Win32Menu,
    UiAutomation,
    Universal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowOp {
    Minimize,
    MaximizeOrRestore,
    Close,
    ForceQuit,
    HideOthers,
    TileLeft,
    TileRight,
    BringAllToFront,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemCmd {
    AboutThisPc,
    SystemSettings,
    TaskManager,
    OpenFinder,
    Lock,
    Sleep,
    SignOut,
    Restart,
    Shutdown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuAction {
    Win32Command {
        hwnd: isize,
        cmd_id: u32,
    },
    SendShortcut {
        hwnd: isize,
        vk: u16,
        ctrl: bool,
        shift: bool,
        alt: bool,
    },
    WindowOp {
        hwnd: isize,
        op: WindowOp,
    },
    UiaInvoke {
        hwnd: isize,
        top_title: String,
        item_title: String,
    },
    OpenFolder(String),
    SystemCmd(SystemCmd),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuEntry {
    Item {
        label: String,
        shortcut: String,
        enabled: bool,
        checked: bool,
        action: MenuAction,
    },
    Submenu {
        label: String,
        enabled: bool,
        items: Vec<MenuEntry>,
    },
    Separator,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopMenu {
    pub title: String,
    pub is_app_menu: bool,
    pub items: Vec<MenuEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuBarSnapshot {
    pub target_hwnd: isize,
    pub app_name: String,
    pub source: MenuSource,
    pub menus: Vec<TopMenu>,
}

/// Strips Win32 mnemonic ampersands (`&File` -> `File`, `Save && Exit` -> `Save & Exit`).
pub fn strip_mnemonic(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if let Some(&next) = chars.peek() {
                if next == '&' {
                    out.push('&');
                    chars.next();
                }
                // Single '&' marks the mnemonic underline; omit it.
            }
        } else {
            out.push(c);
        }
    }
    out.trim().to_string()
}

/// Splits a Win32 menu item caption (`"&Save\tCtrl+S"`) into `(label, shortcut)`.
pub fn split_menu_caption(raw: &str) -> (String, String) {
    if let Some((left, right)) = raw.split_once('\t') {
        (strip_mnemonic(left), right.trim().to_string())
    } else {
        (strip_mnemonic(raw), String::new())
    }
}

/// Derives a clean macOS-style application name from an executable path and window title.
pub fn friendly_app_name(exe_path: Option<&str>, window_title: &str) -> String {
    if let Some(path) = exe_path {
        if let Some(stem) = Path::new(path).file_stem().and_then(|s| s.to_str()) {
            let lower = stem.to_ascii_lowercase();
            return match lower.as_str() {
                "rustyfiles" | "explorer" => "Finder".into(),
                "code" | "code - insiders" => "Visual Studio Code".into(),
                "chrome" => "Google Chrome".into(),
                "msedge" => "Microsoft Edge".into(),
                "firefox" => "Firefox".into(),
                "brave" => "Brave".into(),
                "notepad" => "Bloc de notas".into(),
                "notepad++" => "Notepad++".into(),
                "windowsterminal" | "wt" => "Terminal".into(),
                "cmd" => "Símbolo del sistema".into(),
                "powershell" | "pwsh" => "PowerShell".into(),
                "discord" => "Discord".into(),
                "spotify" => "Spotify".into(),
                "winword" => "Word".into(),
                "excel" => "Excel".into(),
                "powerpnt" => "PowerPoint".into(),
                "antigravity" => "Antigravity".into(),
                "opencode-desktop" => "OpenCode".into(),
                "steam" => "Steam".into(),
                "vlc" => "VLC".into(),
                "obs64" => "OBS Studio".into(),
                _ => title_case_stem(stem),
            };
        }
    }
    let trimmed = window_title.trim();
    if trimmed.is_empty() {
        "Finder".into()
    } else {
        trimmed.chars().take(28).collect()
    }
}

fn title_case_stem(stem: &str) -> String {
    let clean = stem.replace(['_', '-'], " ");
    let mut out = String::with_capacity(clean.len());
    for (i, word) in clean.split_whitespace().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            for up in first.to_uppercase() {
                out.push(up);
            }
            out.push_str(chars.as_str());
        }
    }
    if out.is_empty() { "App".into() } else { out }
}

fn hwnd_of(h: isize) -> HWND {
    HWND(h as *mut c_void)
}

fn window_text(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

fn process_exe_path(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; MAX_PATH as usize * 2];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            windows::Win32::System::Threading::PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(handle);
        if ok && size > 0 {
            Some(String::from_utf16_lossy(&buf[..size as usize]))
        } else {
            None
        }
    }
}

/// Whether the Escape key is currently held down (lets the non-activating dropdown close on Escape).
pub fn escape_pressed() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
    unsafe { (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x8000) != 0 }
}

/// Identifies the current user foreground window, ignoring our own shell/dock/menubar process.
/// Returns `None` when the foreground belongs to the shell process itself (caller should keep
/// the previous target or show the desktop Finder menu).
pub fn active_user_hwnd() -> Option<isize> {
    let raw = unsafe { GetForegroundWindow() };
    if raw.0.is_null() {
        return None;
    }
    let root = unsafe { GetAncestor(raw, GA_ROOTOWNER) };
    let hwnd = if root.0.is_null() { raw } else { root };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 || pid == std::process::id() {
        return None;
    }
    let class = window_class(hwnd);
    // Ignore Windows shell desktop / tray chrome windows.
    if matches!(
        class.as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "NotifyIconOverflowWindow"
    ) {
        return None;
    }
    Some(hwnd.0 as isize)
}

/// Builds the full macOS-style System (leftmost) menu.
pub fn system_menu_items() -> Vec<MenuEntry> {
    vec![
        MenuEntry::Item {
            label: "Acerca de este PC".into(),
            shortcut: String::new(),
            enabled: true,
            checked: false,
            action: MenuAction::SystemCmd(SystemCmd::AboutThisPc),
        },
        MenuEntry::Separator,
        MenuEntry::Item {
            label: "Ajustes del sistema…".into(),
            shortcut: String::new(),
            enabled: true,
            checked: false,
            action: MenuAction::SystemCmd(SystemCmd::SystemSettings),
        },
        MenuEntry::Item {
            label: "Abrir Finder (RustyFiles)".into(),
            shortcut: "Win+E".into(),
            enabled: true,
            checked: false,
            action: MenuAction::SystemCmd(SystemCmd::OpenFinder),
        },
        MenuEntry::Separator,
        MenuEntry::Item {
            label: "Forzar salida (Monitor de tareas)…".into(),
            shortcut: "Ctrl+Shift+Esc".into(),
            enabled: true,
            checked: false,
            action: MenuAction::SystemCmd(SystemCmd::TaskManager),
        },
        MenuEntry::Separator,
        MenuEntry::Item {
            label: "Suspender".into(),
            shortcut: String::new(),
            enabled: true,
            checked: false,
            action: MenuAction::SystemCmd(SystemCmd::Sleep),
        },
        MenuEntry::Item {
            label: "Reiniciar…".into(),
            shortcut: String::new(),
            enabled: true,
            checked: false,
            action: MenuAction::SystemCmd(SystemCmd::Restart),
        },
        MenuEntry::Item {
            label: "Apagar equipo…".into(),
            shortcut: String::new(),
            enabled: true,
            checked: false,
            action: MenuAction::SystemCmd(SystemCmd::Shutdown),
        },
        MenuEntry::Separator,
        MenuEntry::Item {
            label: "Bloquear pantalla".into(),
            shortcut: "Win+L".into(),
            enabled: true,
            checked: false,
            action: MenuAction::SystemCmd(SystemCmd::Lock),
        },
        MenuEntry::Item {
            label: "Cerrar sesión…".into(),
            shortcut: String::new(),
            enabled: true,
            checked: false,
            action: MenuAction::SystemCmd(SystemCmd::SignOut),
        },
    ]
}

/// Inspects `target_hwnd` (or builds the desktop Finder menu if `target_hwnd == 0`) off the UI thread.
pub fn inspect_window(target_hwnd: isize) -> MenuBarSnapshot {
    if target_hwnd == 0 || !unsafe { IsWindow(Some(hwnd_of(target_hwnd))) }.as_bool() {
        return finder_snapshot(0);
    }

    let hwnd = hwnd_of(target_hwnd);
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let exe = process_exe_path(pid);
    let title = window_text(hwnd);
    let app_name = friendly_app_name(exe.as_deref(), &title);

    // Tier 1: RustyFiles (Finder or standalone Ajustes del Sistema) native menu
    let is_finder = exe
        .as_deref()
        .and_then(|p| Path::new(p).file_stem().and_then(|s| s.to_str()))
        .is_some_and(|s| s.eq_ignore_ascii_case("rustyfiles"));
    if is_finder {
        if title.trim().eq_ignore_ascii_case("Ajustes del Sistema") {
            return settings_snapshot(target_hwnd);
        }
        return finder_snapshot(target_hwnd);
    }

    // Tier 2A: Classic Win32 HMENU
    if let Some(mut win32_menus) = extract_win32_menus(target_hwnd) {
        if !win32_menus.is_empty() {
            let mut menus = Vec::with_capacity(win32_menus.len() + 1);
            menus.push(app_identity_menu(&app_name, target_hwnd));
            menus.append(&mut win32_menus);
            return MenuBarSnapshot {
                target_hwnd,
                app_name,
                source: MenuSource::Win32Menu,
                menus,
            };
        }
    }

    // Tier 2B: Windows UI Automation MenuBar (VS Code, Electron, Qt, WinUI, WPF)
    if let Some(mut uia_menus) = extract_uia_menus(target_hwnd) {
        if !uia_menus.is_empty() {
            let mut menus = Vec::with_capacity(uia_menus.len() + 1);
            menus.push(app_identity_menu(&app_name, target_hwnd));
            menus.append(&mut uia_menus);
            return MenuBarSnapshot {
                target_hwnd,
                app_name,
                source: MenuSource::UiAutomation,
                menus,
            };
        }
    }

    // Tier 3: Smart Universal macOS Menu Fallback
    universal_snapshot(target_hwnd, app_name)
}

fn app_identity_menu(app_name: &str, hwnd: isize) -> TopMenu {
    TopMenu {
        title: app_name.to_string(),
        is_app_menu: true,
        items: vec![
            MenuEntry::Item {
                label: format!("Ocultar {app_name}"),
                shortcut: String::new(),
                enabled: hwnd != 0,
                checked: false,
                action: MenuAction::WindowOp { hwnd, op: WindowOp::Minimize },
            },
            MenuEntry::Item {
                label: "Ocultar otros".into(),
                shortcut: String::new(),
                enabled: hwnd != 0,
                checked: false,
                action: MenuAction::WindowOp { hwnd, op: WindowOp::HideOthers },
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Cerrar ventana".into(),
                shortcut: "Ctrl+W".into(),
                enabled: hwnd != 0,
                checked: false,
                action: MenuAction::SendShortcut { hwnd, vk: b'W' as u16, ctrl: true, shift: false, alt: false },
            },
            MenuEntry::Item {
                label: format!("Salir de {app_name}"),
                shortcut: "Alt+F4".into(),
                enabled: hwnd != 0,
                checked: false,
                action: MenuAction::WindowOp { hwnd, op: WindowOp::Close },
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: format!("Forzar salida de {app_name}"),
                shortcut: String::new(),
                enabled: hwnd != 0,
                checked: false,
                action: MenuAction::WindowOp { hwnd, op: WindowOp::ForceQuit },
            },
        ],
    }
}

fn sc(label: &str, shortcut: &str, hwnd: isize, vk: u16, ctrl: bool, shift: bool, alt: bool) -> MenuEntry {
    MenuEntry::Item {
        label: label.into(),
        shortcut: shortcut.into(),
        enabled: true,
        checked: false,
        action: MenuAction::SendShortcut { hwnd, vk, ctrl, shift, alt },
    }
}

fn window_menu(hwnd: isize) -> TopMenu {
    TopMenu {
        title: "Ventana".into(),
        is_app_menu: false,
        items: vec![
            MenuEntry::Item {
                label: "Minimizar".into(),
                shortcut: String::new(),
                enabled: hwnd != 0,
                checked: false,
                action: MenuAction::WindowOp { hwnd, op: WindowOp::Minimize },
            },
            MenuEntry::Item {
                label: "Zoom / Maximizar".into(),
                shortcut: String::new(),
                enabled: hwnd != 0,
                checked: false,
                action: MenuAction::WindowOp { hwnd, op: WindowOp::MaximizeOrRestore },
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Mosaico a la izquierda".into(),
                shortcut: String::new(),
                enabled: hwnd != 0,
                checked: false,
                action: MenuAction::WindowOp { hwnd, op: WindowOp::TileLeft },
            },
            MenuEntry::Item {
                label: "Mosaico a la derecha".into(),
                shortcut: String::new(),
                enabled: hwnd != 0,
                checked: false,
                action: MenuAction::WindowOp { hwnd, op: WindowOp::TileRight },
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                label: "Traer todo al frente".into(),
                shortcut: String::new(),
                enabled: hwnd != 0,
                checked: false,
                action: MenuAction::WindowOp { hwnd, op: WindowOp::BringAllToFront },
            },
        ],
    }
}

/// Tier 1: Authentic macOS Finder menu bound to RustyFiles shortcuts and locations.
pub fn finder_snapshot(hwnd: isize) -> MenuBarSnapshot {
    let user_profile = std::env::var("USERPROFILE").unwrap_or_default();
    let folder_item = |label: &str, sub: &str| {
        let target = if sub.is_empty() {
            user_profile.clone()
        } else {
            format!("{user_profile}\\{sub}")
        };
        MenuEntry::Item {
            label: label.into(),
            shortcut: String::new(),
            enabled: !target.is_empty(),
            checked: false,
            action: MenuAction::OpenFolder(target),
        }
    };

    let menus = vec![
        TopMenu {
            title: "Finder".into(),
            is_app_menu: true,
            items: vec![
                MenuEntry::Item {
                    label: "Nueva ventana de Finder".into(),
                    shortcut: "Win+E".into(),
                    enabled: true,
                    checked: false,
                    action: MenuAction::SystemCmd(SystemCmd::OpenFinder),
                },
                MenuEntry::Item {
                    label: "Ajustes del sistema…".into(),
                    shortcut: "Ctrl+,".into(),
                    enabled: true,
                    checked: false,
                    action: MenuAction::SystemCmd(SystemCmd::SystemSettings),
                },
                MenuEntry::Separator,
                MenuEntry::Item {
                    label: "Ocultar Finder".into(),
                    shortcut: String::new(),
                    enabled: hwnd != 0,
                    checked: false,
                    action: MenuAction::WindowOp { hwnd, op: WindowOp::Minimize },
                },
                MenuEntry::Item {
                    label: "Ocultar otros".into(),
                    shortcut: String::new(),
                    enabled: hwnd != 0,
                    checked: false,
                    action: MenuAction::WindowOp { hwnd, op: WindowOp::HideOthers },
                },
            ],
        },
        TopMenu {
            title: "Archivo".into(),
            is_app_menu: false,
            items: vec![
                MenuEntry::Item {
                    label: "Nueva ventana".into(),
                    shortcut: "Ctrl+N".into(),
                    enabled: true,
                    checked: false,
                    action: if hwnd != 0 {
                        MenuAction::SendShortcut { hwnd, vk: b'N' as u16, ctrl: true, shift: false, alt: false }
                    } else {
                        MenuAction::SystemCmd(SystemCmd::OpenFinder)
                    },
                },
                sc("Nueva pestaña", "Ctrl+T", hwnd, b'T' as u16, true, false, false),
                sc("Nueva carpeta", "Ctrl+Shift+N", hwnd, b'N' as u16, true, true, false),
                MenuEntry::Separator,
                sc("Vista rápida (DirectLook)", "Espacio", hwnd, 0x20, false, false, false),
                sc("Renombrar", "F2", hwnd, 0x71, false, false, false),
                sc("Duplicar", "Ctrl+Alt+D", hwnd, b'D' as u16, true, false, true),
                MenuEntry::Separator,
                sc("Cerrar pestaña", "Ctrl+W", hwnd, b'W' as u16, true, false, false),
                sc("Mover a la papelera", "Supr", hwnd, 0x2E, false, false, false),
            ],
        },
        TopMenu {
            title: "Edición".into(),
            is_app_menu: false,
            items: vec![
                sc("Deshacer", "Ctrl+Z", hwnd, b'Z' as u16, true, false, false),
                sc("Rehacer", "Ctrl+Y", hwnd, b'Y' as u16, true, false, false),
                MenuEntry::Separator,
                sc("Cortar", "Ctrl+X", hwnd, b'X' as u16, true, false, false),
                sc("Copiar", "Ctrl+C", hwnd, b'C' as u16, true, false, false),
                sc("Pegar", "Ctrl+V", hwnd, b'V' as u16, true, false, false),
                sc("Seleccionar todo", "Ctrl+A", hwnd, b'A' as u16, true, false, false),
                MenuEntry::Separator,
                sc("Buscar…", "Ctrl+F", hwnd, b'F' as u16, true, false, false),
            ],
        },
        TopMenu {
            title: "Visualización".into(),
            is_app_menu: false,
            items: vec![
                sc("Como lista detallada", "Ctrl+Shift+1", hwnd, b'1' as u16, true, true, false),
                sc("Como iconos", "Ctrl+Shift+2", hwnd, b'2' as u16, true, true, false),
                sc("Como columnas", "Ctrl+Shift+3", hwnd, b'3' as u16, true, true, false),
                MenuEntry::Separator,
                sc("Panel doble", "Ctrl+Shift+D", hwnd, b'D' as u16, true, true, false),
                sc("Mostrar / ocultar barra lateral", "Ctrl+B", hwnd, b'B' as u16, true, false, false),
                sc("Panel de vista previa", "Alt+P", hwnd, b'P' as u16, false, false, true),
                MenuEntry::Separator,
                sc("Mostrar archivos ocultos", "Ctrl+H", hwnd, b'H' as u16, true, false, false),
                sc("Paleta de comandos…", "Ctrl+Shift+P", hwnd, b'P' as u16, true, true, false),
            ],
        },
        TopMenu {
            title: "Ir".into(),
            is_app_menu: false,
            items: vec![
                sc("Atrás", "Alt+←", hwnd, 0x25, false, false, true),
                sc("Adelante", "Alt+→", hwnd, 0x27, false, false, true),
                sc("Carpeta contenedora", "Alt+↑", hwnd, 0x26, false, false, true),
                MenuEntry::Separator,
                folder_item("Inicio", ""),
                folder_item("Escritorio", "Desktop"),
                folder_item("Documentos", "Documents"),
                folder_item("Descargas", "Downloads"),
                MenuEntry::Separator,
                sc("Ir a la barra de ruta…", "Ctrl+L", hwnd, b'L' as u16, true, false, false),
            ],
        },
        window_menu(hwnd),
        TopMenu {
            title: "Ayuda".into(),
            is_app_menu: false,
            items: vec![
                sc("Buscar comandos…", "Ctrl+Shift+P", hwnd, b'P' as u16, true, true, false),
                sc("Buscar en esta carpeta…", "Ctrl+F", hwnd, b'F' as u16, true, false, false),
                MenuEntry::Separator,
                MenuEntry::Item {
                    label: "Acerca de este equipo".into(),
                    shortcut: String::new(),
                    enabled: true,
                    checked: false,
                    action: MenuAction::SystemCmd(SystemCmd::AboutThisPc),
                },
            ],
        },
    ];

    MenuBarSnapshot {
        target_hwnd: hwnd,
        app_name: "Finder".into(),
        source: MenuSource::Finder,
        menus,
    }
}

/// Tier 1B: Dedicated macOS Top Menu Bar when `Ajustes del Sistema` is the active foreground window.
pub fn settings_snapshot(hwnd: isize) -> MenuBarSnapshot {
    let menus = vec![
        app_identity_menu("Ajustes del Sistema", hwnd),
        TopMenu {
            title: "Edición".into(),
            is_app_menu: false,
            items: vec![
                sc("Cortar", "Ctrl+X", hwnd, b'X' as u16, true, false, false),
                sc("Copiar", "Ctrl+C", hwnd, b'C' as u16, true, false, false),
                sc("Pegar", "Ctrl+V", hwnd, b'V' as u16, true, false, false),
                sc("Seleccionar todo", "Ctrl+A", hwnd, b'A' as u16, true, false, false),
            ],
        },
        window_menu(hwnd),
        TopMenu {
            title: "Ayuda".into(),
            is_app_menu: false,
            items: vec![MenuEntry::Item {
                label: "Acerca de este equipo".into(),
                shortcut: String::new(),
                enabled: true,
                checked: false,
                action: MenuAction::SystemCmd(SystemCmd::AboutThisPc),
            }],
        },
    ];
    MenuBarSnapshot {
        target_hwnd: hwnd,
        app_name: "Ajustes del Sistema".into(),
        source: MenuSource::Finder,
        menus,
    }
}

/// Tier 3: Smart Universal macOS fallback menu for apps without HMENU or UIA MenuBar.
pub fn universal_snapshot(hwnd: isize, app_name: String) -> MenuBarSnapshot {
    let menus = vec![
        app_identity_menu(&app_name, hwnd),
        TopMenu {
            title: "Archivo".into(),
            is_app_menu: false,
            items: vec![
                sc("Nuevo", "Ctrl+N", hwnd, b'N' as u16, true, false, false),
                sc("Nueva pestaña", "Ctrl+T", hwnd, b'T' as u16, true, false, false),
                sc("Abrir…", "Ctrl+O", hwnd, b'O' as u16, true, false, false),
                MenuEntry::Separator,
                sc("Guardar", "Ctrl+S", hwnd, b'S' as u16, true, false, false),
                sc("Guardar como…", "Ctrl+Shift+S", hwnd, b'S' as u16, true, true, false),
                MenuEntry::Separator,
                sc("Imprimir…", "Ctrl+P", hwnd, b'P' as u16, true, false, false),
                sc("Cerrar pestaña", "Ctrl+W", hwnd, b'W' as u16, true, false, false),
            ],
        },
        TopMenu {
            title: "Edición".into(),
            is_app_menu: false,
            items: vec![
                sc("Deshacer", "Ctrl+Z", hwnd, b'Z' as u16, true, false, false),
                sc("Rehacer", "Ctrl+Y", hwnd, b'Y' as u16, true, false, false),
                MenuEntry::Separator,
                sc("Cortar", "Ctrl+X", hwnd, b'X' as u16, true, false, false),
                sc("Copiar", "Ctrl+C", hwnd, b'C' as u16, true, false, false),
                sc("Pegar", "Ctrl+V", hwnd, b'V' as u16, true, false, false),
                sc("Seleccionar todo", "Ctrl+A", hwnd, b'A' as u16, true, false, false),
                MenuEntry::Separator,
                sc("Buscar…", "Ctrl+F", hwnd, b'F' as u16, true, false, false),
            ],
        },
        TopMenu {
            title: "Visualización".into(),
            is_app_menu: false,
            items: vec![
                sc("Recargar", "Ctrl+R", hwnd, b'R' as u16, true, false, false),
                MenuEntry::Separator,
                sc("Acercar", "Ctrl++", hwnd, 0xBB, true, false, false),
                sc("Alejar", "Ctrl+-", hwnd, 0xBD, true, false, false),
                sc("Tamaño real", "Ctrl+0", hwnd, b'0' as u16, true, false, false),
                MenuEntry::Separator,
                sc("Pantalla completa", "F11", hwnd, 0x7A, false, false, false),
            ],
        },
        window_menu(hwnd),
        TopMenu {
            title: "Ayuda".into(),
            is_app_menu: false,
            items: vec![sc("Ayuda", "F1", hwnd, 0x70, false, false, false)],
        },
    ];

    MenuBarSnapshot {
        target_hwnd: hwnd,
        app_name,
        source: MenuSource::Universal,
        menus,
    }
}

// ---------------------------------------------------------------- Tier 2A: Win32 HMENU extraction

fn extract_win32_menus(target_hwnd: isize) -> Option<Vec<TopMenu>> {
    let hwnd = hwnd_of(target_hwnd);
    let hmenu = unsafe { GetMenu(hwnd) };
    if hmenu.0.is_null() {
        return None;
    }
    let count = unsafe { GetMenuItemCount(Some(hmenu)) };
    if count <= 0 {
        return None;
    }

    let mut out = Vec::new();
    let max_top = (count as usize).min(14);
    for idx in 0..max_top {
        let Some((raw_label, _enabled, _checked, _id, submenu, is_sep)) = read_hmenu_item(hmenu, idx as u32) else {
            continue;
        };
        if is_sep {
            continue;
        }
        let (title, _) = split_menu_caption(&raw_label);
        if title.is_empty() {
            continue;
        }
        let items = if let Some(sub) = submenu {
            read_hmenu_entries(target_hwnd, sub, 0)
        } else {
            Vec::new()
        };
        if !items.is_empty() {
            out.push(TopMenu { title, is_app_menu: false, items });
        }
    }
    (!out.is_empty()).then_some(out)
}

fn read_hmenu_item(hmenu: HMENU, pos: u32) -> Option<(String, bool, bool, u32, Option<HMENU>, bool)> {
    let mut text_buf = [0u16; 256];
    let mut mii = MENUITEMINFOW {
        cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
        fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU | MIIM_STRING,
        dwTypeData: PWSTR(text_buf.as_mut_ptr()),
        cch: (text_buf.len() - 1) as u32,
        ..Default::default()
    };
    unsafe { GetMenuItemInfoW(hmenu, pos, true, &mut mii) }.ok()?;
    let is_sep = (mii.fType.0 & MFT_SEPARATOR.0) != 0;
    let enabled = (mii.fState.0 & (MFS_DISABLED.0 | MFS_GRAYED.0)) == 0;
    let checked = (mii.fState.0 & MFS_CHECKED.0) != 0;
    let len = (mii.cch as usize).min(text_buf.len());
    let label = String::from_utf16_lossy(&text_buf[..len]);
    let sub = (!mii.hSubMenu.0.is_null()).then_some(mii.hSubMenu);
    Some((label, enabled, checked, mii.wID, sub, is_sep))
}

fn read_hmenu_entries(target_hwnd: isize, hmenu: HMENU, depth: u8) -> Vec<MenuEntry> {
    if depth > 2 {
        return Vec::new();
    }
    let count = unsafe { GetMenuItemCount(Some(hmenu)) };
    if count <= 0 {
        return Vec::new();
    }
    let mut entries = Vec::new();
    let max_items = (count as usize).min(48);
    for idx in 0..max_items {
        let Some((raw_label, enabled, checked, cmd_id, submenu, is_sep)) = read_hmenu_item(hmenu, idx as u32) else {
            continue;
        };
        if is_sep {
            if !entries.is_empty() && !matches!(entries.last(), Some(MenuEntry::Separator)) {
                entries.push(MenuEntry::Separator);
            }
            continue;
        }
        let (label, shortcut) = split_menu_caption(&raw_label);
        if label.is_empty() {
            continue;
        }
        if let Some(sub) = submenu {
            let sub_items = read_hmenu_entries(target_hwnd, sub, depth + 1);
            if !sub_items.is_empty() {
                entries.push(MenuEntry::Submenu { label, enabled, items: sub_items });
            }
        } else {
            entries.push(MenuEntry::Item {
                label,
                shortcut,
                enabled,
                checked,
                action: MenuAction::Win32Command { hwnd: target_hwnd, cmd_id },
            });
        }
    }
    while matches!(entries.last(), Some(MenuEntry::Separator)) {
        entries.pop();
    }
    entries
}

// ---------------------------------------------------------------- Tier 2B: UI Automation MenuBar extraction

fn create_uia() -> Option<IUIAutomation> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()
    }
}

fn find_app_menubar_uia(uia: &IUIAutomation, target_hwnd: isize) -> Option<IUIAutomationElement> {
    let root = unsafe { uia.ElementFromHandle(hwnd_of(target_hwnd)) }.ok()?;
    let cond = unsafe { uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &UIA_MenuBarControlTypeId.0.into()) }.ok()?;
    let bars = unsafe { root.FindAll(TreeScope_Subtree, &cond) }.ok()?;
    let count = unsafe { bars.Length() }.ok()?;
    for i in 0..count.min(6) {
        let Ok(bar) = (unsafe { bars.GetElement(i) }) else { continue };
        let name = unsafe { bar.CurrentName() }.map(|b| b.to_string()).unwrap_or_default();
        let lower = name.to_ascii_lowercase();
        // Skip the standard Win32 title-bar System menu ("System" / "Sistema").
        if lower == "system" || lower == "sistema" {
            continue;
        }
        // Require at least 2 top-level MenuItems so we don't pick a stray 1-button toolbar.
        let item_cond = unsafe { uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &UIA_MenuItemControlTypeId.0.into()) }.ok()?;
        if let Ok(children) = unsafe { bar.FindAll(TreeScope_Children, &item_cond) } {
            if unsafe { children.Length() }.unwrap_or(0) >= 2 {
                return Some(bar);
            }
        }
    }
    None
}

fn extract_uia_menus(target_hwnd: isize) -> Option<Vec<TopMenu>> {
    let uia = create_uia()?;
    let bar = find_app_menubar_uia(&uia, target_hwnd)?;
    let item_cond = unsafe { uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &UIA_MenuItemControlTypeId.0.into()) }.ok()?;
    let children = unsafe { bar.FindAll(TreeScope_Children, &item_cond) }.ok()?;
    let count = unsafe { children.Length() }.ok()?;
    let mut out = Vec::new();
    for i in 0..count.min(12) {
        let Ok(el) = (unsafe { children.GetElement(i) }) else { continue };
        let raw_name = unsafe { el.CurrentName() }.map(|b| b.to_string()).unwrap_or_default();
        let title = strip_mnemonic(&raw_name);
        if title.is_empty() {
            continue;
        }
        // Try reading already-present children without visually popping the app's own menu open.
        let mut items = read_uia_children(&uia, target_hwnd, &title, &el);
        if items.is_empty() {
            // Provide a direct action to open that real menu in the target app via UIA Expand/Invoke.
            items.push(MenuEntry::Item {
                label: format!("Abrir menú «{title}» en la app"),
                shortcut: String::new(),
                enabled: true,
                checked: false,
                action: MenuAction::UiaInvoke {
                    hwnd: target_hwnd,
                    top_title: title.clone(),
                    item_title: String::new(),
                },
            });
        }
        out.push(TopMenu { title, is_app_menu: false, items });
    }
    (!out.is_empty()).then_some(out)
}

fn read_uia_children(
    uia: &IUIAutomation,
    target_hwnd: isize,
    top_title: &str,
    parent: &IUIAutomationElement,
) -> Vec<MenuEntry> {
    let Ok(item_cond) = (unsafe { uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &UIA_MenuItemControlTypeId.0.into()) }) else {
        return Vec::new();
    };
    let Ok(children) = (unsafe { parent.FindAll(TreeScope_Subtree, &item_cond) }) else {
        return Vec::new();
    };
    let count = unsafe { children.Length() }.unwrap_or(0);
    let mut out = Vec::new();
    for i in 0..count.min(40) {
        let Ok(el) = (unsafe { children.GetElement(i) }) else { continue };
        let raw_name = unsafe { el.CurrentName() }.map(|b| b.to_string()).unwrap_or_default();
        let (label, mut shortcut) = split_menu_caption(&raw_name);
        if label.is_empty() || label == top_title {
            continue;
        }
        if shortcut.is_empty() {
            if let Ok(var) = unsafe { el.GetCurrentPropertyValue(UIA_AcceleratorKeyPropertyId) } {
                let s = var.to_string();
                if !s.is_empty() {
                    shortcut = s;
                }
            }
        }
        let enabled = unsafe { el.CurrentIsEnabled() }.map(|b| b.as_bool()).unwrap_or(true);
        out.push(MenuEntry::Item {
            label: label.clone(),
            shortcut,
            enabled,
            checked: false,
            action: MenuAction::UiaInvoke {
                hwnd: target_hwnd,
                top_title: top_title.to_string(),
                item_title: label,
            },
        });
    }
    out
}

// ---------------------------------------------------------------- Action execution

/// Executes a chosen menu action. Call on a background thread (may restore focus and send input).
pub fn execute_action(action: MenuAction) {
    match action {
        MenuAction::Win32Command { hwnd, cmd_id } => {
            if hwnd != 0 && unsafe { IsWindow(Some(hwnd_of(hwnd))) }.as_bool() {
                let h = hwnd_of(hwnd);
                unsafe {
                    let _ = SetForegroundWindow(h);
                    let _ = PostMessageW(Some(h), WM_COMMAND, WPARAM(cmd_id as usize), LPARAM(0));
                }
            }
        }
        MenuAction::SendShortcut { hwnd, vk, ctrl, shift, alt } => {
            if hwnd != 0 && unsafe { IsWindow(Some(hwnd_of(hwnd))) }.as_bool() {
                unsafe {
                    let _ = SetForegroundWindow(hwnd_of(hwnd));
                }
                std::thread::sleep(std::time::Duration::from_millis(45));
            }
            send_key_combo(vk, ctrl, shift, alt);
        }
        MenuAction::WindowOp { hwnd, op } => execute_window_op(hwnd, op),
        MenuAction::UiaInvoke { hwnd, top_title, item_title } => {
            execute_uia_invoke(hwnd, &top_title, &item_title);
        }
        MenuAction::OpenFolder(path) => {
            let _ = std::process::Command::new(
                std::env::current_exe().unwrap_or_else(|_| "rustyfiles.exe".into()),
            )
            .arg(&path)
            .spawn();
        }
        MenuAction::SystemCmd(cmd) => execute_system_cmd(cmd),
    }
}

fn execute_system_cmd(cmd: SystemCmd) {
    match cmd {
        SystemCmd::AboutThisPc => {
            let _ = std::process::Command::new("cmd").args(["/C", "start", "", "ms-settings:about"]).spawn();
        }
        SystemCmd::SystemSettings => {
            let _ = std::process::Command::new(
                std::env::current_exe().unwrap_or_else(|_| "rustyfiles.exe".into()),
            )
            .arg("--settings=overview")
            .spawn();
        }
        SystemCmd::TaskManager => {
            let _ = std::process::Command::new("taskmgr.exe").spawn();
        }
        SystemCmd::OpenFinder => {
            let _ = std::process::Command::new(
                std::env::current_exe().unwrap_or_else(|_| "rustyfiles.exe".into()),
            )
            .arg(crate::jumplist::NEW_WINDOW_ARG)
            .spawn();
        }
        SystemCmd::Lock => {
            let _ = crate::dock::power::perform(crate::dock::power::Action::Lock);
        }
        SystemCmd::Sleep => {
            let _ = crate::dock::power::perform(crate::dock::power::Action::Sleep);
        }
        SystemCmd::SignOut => {
            let _ = crate::dock::power::perform(crate::dock::power::Action::SignOut);
        }
        SystemCmd::Restart => {
            let _ = crate::dock::power::perform(crate::dock::power::Action::Restart);
        }
        SystemCmd::Shutdown => {
            let _ = crate::dock::power::perform(crate::dock::power::Action::Shutdown);
        }
    }
}

fn execute_window_op(target_hwnd: isize, op: WindowOp) {
    if target_hwnd == 0 || !unsafe { IsWindow(Some(hwnd_of(target_hwnd))) }.as_bool() {
        return;
    }
    let hwnd = hwnd_of(target_hwnd);
    match op {
        WindowOp::Minimize => unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        },
        WindowOp::MaximizeOrRestore => unsafe {
            let _ = SetForegroundWindow(hwnd);
            if IsZoomed(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
            }
        },
        WindowOp::Close => unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        },
        WindowOp::ForceQuit => {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if pid != 0 && pid != std::process::id() {
                if let Ok(handle) = unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) } {
                    unsafe {
                        let _ = TerminateProcess(handle, 1);
                        let _ = windows::Win32::Foundation::CloseHandle(handle);
                    }
                }
            }
        }
        WindowOp::HideOthers => {
            let mut keep_pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut keep_pid)) };
            let ctx = (keep_pid, std::process::id());
            unsafe extern "system" fn enum_cb(h: HWND, lp: LPARAM) -> windows::core::BOOL {
                let (keep_pid, self_pid) = unsafe { *(lp.0 as *const (u32, u32)) };
                if !unsafe { IsWindowVisible(h) }.as_bool() || unsafe { IsIconic(h) }.as_bool() {
                    return true.into();
                }
                let mut pid = 0u32;
                unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
                if pid != 0 && pid != keep_pid && pid != self_pid {
                    let cls = window_class(h);
                    if !matches!(cls.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd") {
                        let _ = unsafe { ShowWindow(h, SW_MINIMIZE) };
                    }
                }
                true.into()
            }
            unsafe {
                let _ = EnumWindows(Some(enum_cb), LPARAM(&ctx as *const _ as isize));
                let _ = SetForegroundWindow(hwnd);
            }
        }
        WindowOp::TileLeft | WindowOp::TileRight => {
            if let Some(work) = monitor_work_of(hwnd) {
                let half = (work.right - work.left) / 2;
                let x = if op == WindowOp::TileLeft { work.left } else { work.left + half };
                unsafe {
                    if IsZoomed(hwnd).as_bool() {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                    }
                    let _ = SetWindowPos(hwnd, None, x, work.top, half, work.bottom - work.top, SWP_NOZORDER);
                    let _ = SetForegroundWindow(hwnd);
                }
            }
        }
        WindowOp::BringAllToFront => {
            let mut target_pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut target_pid)) };
            unsafe extern "system" fn bring_cb(h: HWND, lp: LPARAM) -> windows::core::BOOL {
                let target_pid = lp.0 as u32;
                let mut pid = 0u32;
                unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
                if pid == target_pid && unsafe { IsWindowVisible(h) }.as_bool() {
                    if unsafe { IsIconic(h) }.as_bool() {
                        let _ = unsafe { ShowWindow(h, SW_RESTORE) };
                    }
                    let _ = unsafe { SetForegroundWindow(h) };
                }
                true.into()
            }
            unsafe {
                let _ = EnumWindows(Some(bring_cb), LPARAM(target_pid as isize));
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }
}

fn monitor_work_of(hwnd: HWND) -> Option<RECT> {
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
        Some(info.rcWork)
    } else {
        None
    }
}

fn execute_uia_invoke(target_hwnd: isize, top_title: &str, item_title: &str) {
    if target_hwnd == 0 || !unsafe { IsWindow(Some(hwnd_of(target_hwnd))) }.as_bool() {
        return;
    }
    unsafe {
        let _ = SetForegroundWindow(hwnd_of(target_hwnd));
    }
    std::thread::sleep(std::time::Duration::from_millis(20));
    let Some(uia) = create_uia() else { return };
    let Some(bar) = find_app_menubar_uia(&uia, target_hwnd) else { return };
    let Ok(item_cond) = (unsafe { uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &UIA_MenuItemControlTypeId.0.into()) }) else {
        return;
    };
    let Ok(children) = (unsafe { bar.FindAll(TreeScope_Children, &item_cond) }) else { return };
    let count = unsafe { children.Length() }.unwrap_or(0);
    for i in 0..count.min(16) {
        let Ok(top_el) = (unsafe { children.GetElement(i) }) else { continue };
        let name = strip_mnemonic(&unsafe { top_el.CurrentName() }.map(|b| b.to_string()).unwrap_or_default());
        if !name.eq_ignore_ascii_case(top_title) {
            continue;
        }
        if item_title.is_empty() {
            if let Ok(pat) = unsafe { top_el.GetCurrentPattern(UIA_ExpandCollapsePatternId) } {
                if let Ok(ec) = pat.cast::<IUIAutomationExpandCollapsePattern>() {
                    let _ = unsafe { ec.Expand() };
                    return;
                }
            }
            if let Ok(pat) = unsafe { top_el.GetCurrentPattern(UIA_InvokePatternId) } {
                if let Ok(inv) = pat.cast::<IUIAutomationInvokePattern>() {
                    let _ = unsafe { inv.Invoke() };
                }
            }
            return;
        }
        if let Ok(sub) = unsafe { top_el.FindAll(TreeScope_Subtree, &item_cond) } {
            let sub_n = unsafe { sub.Length() }.unwrap_or(0);
            for j in 0..sub_n.min(48) {
                let Ok(el) = (unsafe { sub.GetElement(j) }) else { continue };
                let (label, _) = split_menu_caption(&unsafe { el.CurrentName() }.map(|b| b.to_string()).unwrap_or_default());
                if label.eq_ignore_ascii_case(item_title) {
                    if let Ok(pat) = unsafe { el.GetCurrentPattern(UIA_InvokePatternId) } {
                        if let Ok(inv) = pat.cast::<IUIAutomationInvokePattern>() {
                            let _ = unsafe { inv.Invoke() };
                            return;
                        }
                    }
                }
            }
        }
        return;
    }
}

fn send_key_combo(vk: u16, ctrl: bool, shift: bool, alt: bool) {
    let key_input = |code: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: code,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };

    let mut inputs = Vec::with_capacity(8);
    if ctrl {
        inputs.push(key_input(VK_CONTROL, false));
    }
    if shift {
        inputs.push(key_input(VK_SHIFT, false));
    }
    if alt {
        inputs.push(key_input(VK_MENU, false));
    }
    inputs.push(key_input(VIRTUAL_KEY(vk), false));
    inputs.push(key_input(VIRTUAL_KEY(vk), true));
    if alt {
        inputs.push(key_input(VK_MENU, true));
    }
    if shift {
        inputs.push(key_input(VK_SHIFT, true));
    }
    if ctrl {
        inputs.push(key_input(VK_CONTROL, true));
    }
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_mnemonic_handles_single_and_escaped_ampersands() {
        assert_eq!(strip_mnemonic("&File"), "File");
        assert_eq!(strip_mnemonic("Save && &Exit"), "Save & Exit");
        assert_eq!(strip_mnemonic("  &Edit  "), "Edit");
    }

    #[test]
    fn split_menu_caption_extracts_label_and_shortcut() {
        assert_eq!(split_menu_caption("&Save\tCtrl+S"), ("Save".into(), "Ctrl+S".into()));
        assert_eq!(split_menu_caption("&Quit"), ("Quit".into(), String::new()));
    }

    #[test]
    fn friendly_app_name_maps_common_apps_and_finder() {
        assert_eq!(friendly_app_name(Some(r"C:\Apps\rustyfiles.exe"), "Docs"), "Finder");
        assert_eq!(friendly_app_name(Some(r"C:\Program Files\VSCode\Code.exe"), "main.rs"), "Visual Studio Code");
        assert_eq!(friendly_app_name(Some(r"C:\chrome.exe"), "Tab"), "Google Chrome");
        assert_eq!(friendly_app_name(Some(r"C:\my_cool-tool.exe"), ""), "My Cool Tool");
    }

    #[test]
    fn finder_and_universal_snapshots_provide_macos_menus() {
        let f = finder_snapshot(0);
        assert_eq!(f.app_name, "Finder");
        assert_eq!(f.source, MenuSource::Finder);
        assert!(f.menus[0].is_app_menu);
        assert_eq!(f.menus.iter().map(|m| m.title.as_str()).collect::<Vec<_>>(), ["Finder", "Archivo", "Edición", "Visualización", "Ir", "Ventana", "Ayuda"]);

        let u = universal_snapshot(42, "Google Chrome".into());
        assert_eq!(u.source, MenuSource::Universal);
        assert_eq!(u.menus[0].title, "Google Chrome");
        assert!(u.menus[0].is_app_menu);
    }
}
