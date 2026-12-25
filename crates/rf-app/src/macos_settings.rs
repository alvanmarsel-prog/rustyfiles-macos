//! Full macOS 27 `Ajustes del Sistema` (System Settings) built natively in Rust + GPUI.
//!
//! Directly controls REAL Windows 11 hardware & system settings via `rf_win::sysstatus`:
//! - **Wi-Fi**: WinRT radio switch + Native Wifi scan + connect/disconnect networks.
//! - **Bluetooth**: WinRT radio switch + paired & connected devices + headset battery.
//! - **Sonido**: Core Audio master output volume/mute + output device switcher + microphone mute.
//! - **Batería y energía**: Battery %, charging state, real Windows Power Mode (Efficiency / Balanced /
//!   Performance), and Keep Awake (Caffeine).
//! - **Privacidad y seguridad**: Live Windows Consent Store monitor (apps currently using Mic/Camera).
//! - **Apariencia**: Syncs real Windows System Dark/Light mode (`toggles::set_dark`) + RustyFiles theme,
//!   Apple accent swatches, Liquid Glass frost intensity, and typography scale.
//! - **Escritorio y Dock / Finder / Spotlight y ventanas**: Streamlined macOS personalization.
//! - **General y Acerca de**: Real PC specs (CPU, RAM, OS build, user/host, storage overview) +
//!   quick links to Windows Update / Startup + discreet one-click switch to full RustyFiles Advanced Settings.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use gpui::*;
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::sysstatus::{
    audio::{self, AudioSnapshot},
    bluetooth::{self, BluetoothSnapshot},
    inuse::{self, InUse},
    power::{self, BatterySnapshot},
    radio::{self, Kind as RadioKind, Power as RadioPower},
    toggles::{self, PowerMode},
    wifi::{self, WifiSnapshot},
};

use crate::settings::{self, DefaultView, DockMagnify, FolderAnimPref, MinimizeEffect, Settings, ThemePref};
use crate::theme::Palette;

static ADVANCED_MODE: AtomicBool = AtomicBool::new(false);
static ACTIVE_SECTION: AtomicU8 = AtomicU8::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Section {
    Wifi = 0,
    Bluetooth = 1,
    Sound = 2,
    Battery = 3,
    Privacy = 4,
    Appearance = 5,
    DesktopDock = 6,
    Finder = 7,
    Spotlight = 8,
    About = 9,
}

impl Section {
    const GROUPS: &[&[(Section, &'static str, L, u32)]] = &[
        &[
            (Section::Wifi, "Wi-Fi", L::Wifi, 0x007AFF),
            (Section::Bluetooth, "Bluetooth", L::Bluetooth, 0x007AFF),
        ],
        &[
            (Section::Sound, "Sonido", L::Volume2, 0xFF2D55),
            (Section::Battery, "Batería y energía", L::Battery, 0x34C759),
            (Section::Privacy, "Privacidad y seguridad", L::ShieldCheck, 0x007AFF),
        ],
        &[
            (Section::Appearance, "Apariencia", L::Palette, 0x5856D6),
            (Section::DesktopDock, "Escritorio y Dock", L::PanelBottom, 0x007AFF),
            (Section::Finder, "Finder", L::Folder, 0x32ADE6),
            (Section::Spotlight, "Spotlight y ventanas", L::Search, 0xFF9500),
        ],
        &[
            (Section::About, "General y Acerca de", L::Monitor, 0x8E8E93),
        ],
    ];

    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Wifi,
            1 => Self::Bluetooth,
            2 => Self::Sound,
            3 => Self::Battery,
            4 => Self::Privacy,
            5 => Self::Appearance,
            6 => Self::DesktopDock,
            7 => Self::Finder,
            8 => Self::Spotlight,
            _ => Self::About,
        }
    }
}

/// Cached live Windows hardware state read asynchronously so rendering never blocks the UI thread.
#[derive(Clone, Default)]
struct LiveSysCache {
    wifi: WifiSnapshot,
    bt: BluetoothSnapshot,
    audio_out: AudioSnapshot,
    audio_in: AudioSnapshot,
    battery: BatterySnapshot,
    power_mode: Option<PowerMode>,
    awake: bool,
    sys_dark: bool,
    in_use: InUse,
    cpu_name: String,
    ram_gb: u64,
    pc_name: String,
    user_name: String,
    os_build: u32,
    loading: bool,
    last_refresh: Option<Instant>,
}

impl Global for LiveSysCache {}

fn ensure_sys_cache(cx: &mut App) -> LiveSysCache {
    let need_refresh = match cx.try_global::<LiveSysCache>() {
        None => true,
        Some(c) => !c.loading && c.last_refresh.is_none_or(|t| t.elapsed() >= Duration::from_secs(4)),
    };
    if !cx.has_global::<LiveSysCache>() {
        cx.set_global(LiveSysCache {
            user_name: std::env::var("USERNAME").unwrap_or_else(|_| "Usuario".into()),
            pc_name: std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".into()),
            os_build: rf_win::osver::build(),
            ..Default::default()
        });
    }
    if need_refresh {
        trigger_refresh(cx);
    }
    cx.global::<LiveSysCache>().clone()
}

fn trigger_refresh(cx: &mut App) {
    if !cx.has_global::<LiveSysCache>() {
        return;
    }
    cx.global_mut::<LiveSysCache>().loading = true;
    cx.spawn(async move |cx| {
        let data = cx
            .background_executor()
            .spawn(async move {
                let wifi = wifi::read_once();
                let bt = bluetooth::read_once();
                let audio_out = audio::read_once();
                let audio_in = audio::read_input_once();
                let battery = power::read();
                let power_mode = toggles::power_mode();
                let awake = toggles::is_awake();
                let sys_dark = toggles::is_dark();
                let in_use = inuse::read();
                let (cpu_name, ram_gb) = read_hw_info();
                (wifi, bt, audio_out, audio_in, battery, power_mode, awake, sys_dark, in_use, cpu_name, ram_gb)
            })
            .await;
        let _ = cx.update(|cx| {
            if cx.has_global::<LiveSysCache>() {
                let c = cx.global_mut::<LiveSysCache>();
                c.wifi = data.0;
                c.bt = data.1;
                c.audio_out = data.2;
                c.audio_in = data.3;
                c.battery = data.4;
                c.power_mode = data.5;
                c.awake = data.6;
                c.sys_dark = data.7;
                c.in_use = data.8;
                if !data.9.is_empty() {
                    c.cpu_name = data.9;
                }
                if data.10 > 0 {
                    c.ram_gb = data.10;
                }
                c.loading = false;
                c.last_refresh = Some(Instant::now());
                cx.refresh_windows();
            }
        });
    })
    .detach();
}

fn read_reg_sz(subkey: &str, value: &str) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW};
    let k: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let v: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = vec![0u16; 512];
    let mut len = (buf.len() * 2) as u32;
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            windows::core::PCWSTR(k.as_ptr()),
            windows::core::PCWSTR(v.as_ptr()),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut len),
        )
    }
    .ok()
    .ok()?;
    let n = (len as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..n]);
    Some(s.trim_end_matches('\0').trim().to_string())
}

fn read_hw_info() -> (String, u64) {
    static HW: std::sync::OnceLock<(String, u64)> = std::sync::OnceLock::new();
    HW.get_or_init(|| {
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

        let cpu = read_reg_sz(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Procesador x64".into());

        let mut mem = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        let ram_gb = if unsafe { GlobalMemoryStatusEx(&mut mem) }.is_ok() {
            (mem.ullTotalPhys as f64 / (1024.0 * 1024.0 * 1024.0)).round() as u64
        } else {
            0
        };
        (cpu, ram_gb)
    })
    .clone()
}

fn open_ms_settings(uri: &'static str) {
    std::thread::spawn(move || {
        let _ = std::process::Command::new("cmd.exe").args(["/C", "start", "", uri]).spawn();
    });
}

pub(crate) fn is_advanced() -> bool {
    ADVANCED_MODE.load(Ordering::Relaxed)
}

pub(crate) fn set_advanced(on: bool) {
    ADVANCED_MODE.store(on, Ordering::Relaxed);
}

/// Maps `--settings=<section>` arguments from Menu Bar popovers or the Dock directly
/// to the matching section in our standalone macOS System Settings app.
pub(crate) fn open_section_arg(arg: &str) {
    let base = arg.split('#').next().unwrap_or(arg).trim().to_ascii_lowercase();
    let sec = match base.as_str() {
        "wifi" | "network" => Some(Section::Wifi),
        "bluetooth" | "bt" => Some(Section::Bluetooth),
        "sound" | "audio" | "sonido" => Some(Section::Sound),
        "battery" | "power" | "bateria" => Some(Section::Battery),
        "privacy" | "privacidad" => Some(Section::Privacy),
        "appearance" | "apariencia" | "theme" => Some(Section::Appearance),
        "dock" | "dock/dock" | "desktop" => Some(Section::DesktopDock),
        "finder" | "files" => Some(Section::Finder),
        "spotlight" | "search" => Some(Section::Spotlight),
        "about" | "general" | "system" => Some(Section::About),
        "overview" | "" => None,
        _ => None,
    };
    if let Some(s) = sec {
        ADVANCED_MODE.store(false, Ordering::Relaxed);
        ACTIVE_SECTION.store(s as u8, Ordering::Relaxed);
    } else if base == "overview" || base.is_empty() {
        ADVANCED_MODE.store(false, Ordering::Relaxed);
    }
}

/// Renders the full macOS 27 `Ajustes del Sistema` experience with native Windows hardware control.
pub(crate) fn render(p: &Palette, _window: &mut Window, cx: &mut App, scroll: &ScrollHandle) -> AnyElement {
    let s = cx.global::<Settings>().clone();
    let live = ensure_sys_cache(cx);
    let active = Section::from_u8(ACTIVE_SECTION.load(Ordering::Relaxed));

    let nav_bg: Hsla = if p.dark { rgba(0xFFFFFF06).into() } else { rgba(0x00000004).into() };
    let card_bg: Hsla = if p.dark { rgba(0xFFFFFF0A).into() } else { rgb(0xFFFFFF).into() };
    let card_border: Hsla = if p.dark { rgba(0xFFFFFF16).into() } else { rgba(0x00000010).into() };
    let pill_bg: Hsla = if p.dark { rgba(0xFFFFFF14).into() } else { rgba(0x0000000A).into() };

    let initial: SharedString = live
        .user_name
        .chars()
        .next()
        .unwrap_or('U')
        .to_uppercase()
        .to_string()
        .into();

    // Left macOS System Settings Sidebar (Account header + Apple grouped categories)
    let mut sidebar = v_flex()
        .id("mac-settings-nav")
        .w(px(236.))
        .flex_shrink_0()
        .h_full()
        .overflow_y_scroll()
        .px_3()
        .py_4()
        .gap_1()
        .bg(nav_bg)
        .border_r_1()
        .border_color(p.divider)
        .child(
            // macOS Apple Account / Profile card at top of sidebar
            h_flex()
                .id("mac-profile-card")
                .w_full()
                .px_2()
                .py_2()
                .mb_2()
                .gap_2p5()
                .items_center()
                .rounded(px(10.))
                .cursor_pointer()
                .hover(|h| h.bg(p.hover))
                .on_click(|_, _, cx| {
                    ACTIVE_SECTION.store(Section::About as u8, Ordering::Relaxed);
                    cx.refresh_windows();
                })
                .child(
                    div()
                        .size(px(36.))
                        .rounded_full()
                        .bg(p.accent)
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .text_size(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(gpui::white())
                        .child(initial),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).truncate().child(live.user_name.clone()))
                        .child(div().text_size(px(11.)).text_color(p.text_secondary).truncate().child(format!("{} · Cuenta local", live.pc_name))),
                ),
        );

    for (gi, grp) in Section::GROUPS.iter().enumerate() {
        if gi > 0 {
            sidebar = sidebar.child(div().h(px(1.)).mx_2().my_1p5().bg(p.divider));
        }
        for &(sec, label, icon, color) in *grp {
            let is_on = active == sec;
            sidebar = sidebar.child(
                h_flex()
                    .id(("mac-sec", sec as usize))
                    .h(px(32.))
                    .px_2()
                    .gap_2p5()
                    .items_center()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(is_on, |d| d.bg(p.accent).text_color(p.accent_text))
                    .when(!is_on, |d| d.text_color(p.text).hover(|h| h.bg(p.hover)))
                    .on_click(move |_, _, cx| {
                        ACTIVE_SECTION.store(sec as u8, Ordering::Relaxed);
                        trigger_refresh(cx);
                        cx.refresh_windows();
                    })
                    .child(
                        div()
                            .size(px(21.))
                            .rounded(px(6.))
                            .bg(if is_on { rgba(0xFFFFFF30).into() } else { Hsla::from(rgb(color)) })
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Icon::new(icon).size(px(12.5)).text_color(gpui::white())),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(if is_on { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                            .truncate()
                            .child(label),
                    ),
            );
        }
    }

    // Reusable Apple-style group card
    let group = |title: &'static str, rows: Vec<AnyElement>| -> AnyElement {
        let mut card = v_flex()
            .w_full()
            .rounded(px(12.))
            .bg(card_bg)
            .border_1()
            .border_color(card_border)
            .overflow_hidden();
        let last = rows.len().saturating_sub(1);
        for (i, row) in rows.into_iter().enumerate() {
            card = card.child(row);
            if i < last {
                card = card.child(div().h(px(1.)).mx_4().bg(p.divider));
            }
        }
        v_flex()
            .w_full()
            .gap_2()
            .when(!title.is_empty(), |d| {
                d.child(
                    div()
                        .px_1()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_secondary)
                        .child(title),
                )
            })
            .child(card)
            .into_any_element()
    };

    let switch_pill = |on: bool| -> Div {
        let track_bg: Hsla = if on {
            p.accent
        } else if p.dark {
            rgba(0xFFFFFF24).into()
        } else {
            rgba(0x0000001E).into()
        };
        div()
            .w(px(38.))
            .h(px(22.))
            .rounded_full()
            .bg(track_bg)
            .p(px(2.))
            .flex()
            .items_center()
            .when(on, |d| d.justify_end())
            .when(!on, |d| d.justify_start())
            .child(div().size(px(18.)).rounded_full().bg(gpui::white()).shadow_xs())
    };

    let toggle_row = |id: &'static str, title: &'static str, subtitle: &'static str, on: bool, on_toggle: Box<dyn Fn(&mut Settings) + 'static>| -> AnyElement {
        h_flex()
            .id(id)
            .w_full()
            .min_h(px(50.))
            .px_4()
            .py_2p5()
            .gap_4()
            .items_center()
            .justify_between()
            .cursor_pointer()
            .hover(|h| h.bg(p.hover))
            .on_click(move |_, _, cx| {
                settings::update(cx, |st| on_toggle(st));
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(p.text).child(title))
                    .when(!subtitle.is_empty(), |d| {
                        d.child(div().text_size(px(11.5)).text_color(p.text_secondary).child(subtitle))
                    }),
            )
            .child(switch_pill(on))
            .into_any_element()
    };

    let action_btn = |id: ElementId, label: &'static str, primary: bool, on_click: Box<dyn Fn(&mut App) + 'static>| -> AnyElement {
        div()
            .id(id)
            .h(px(28.))
            .px_3()
            .rounded_full()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .text_size(px(12.))
            .font_weight(FontWeight::MEDIUM)
            .when(primary, |d| d.bg(p.accent).text_color(p.accent_text))
            .when(!primary, |d| d.bg(pill_bg).border_1().border_color(card_border).text_color(p.text).hover(|h| h.bg(p.hover)))
            .on_click(move |_, _, cx| on_click(cx))
            .child(label)
            .into_any_element()
    };

    let seg_row = |id: &'static str, title: &'static str, subtitle: &'static str, opts: Vec<(&'static str, bool, Box<dyn Fn(&mut App) + 'static>)>| -> AnyElement {
        let mut bar = h_flex()
            .p(px(2.))
            .gap(px(2.))
            .rounded_full()
            .bg(pill_bg)
            .border_1()
            .border_color(card_border);
        for (i, (label, is_sel, act)) in opts.into_iter().enumerate() {
            bar = bar.child(
                div()
                    .id((id, i))
                    .h(px(26.))
                    .px_3()
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_size(px(12.))
                    .font_weight(if is_sel { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                    .when(is_sel, |d| d.bg(if p.dark { rgba(0xFFFFFF2A).into() } else { Hsla::from(rgb(0xFFFFFF)) }).text_color(p.text).shadow_xs())
                    .when(!is_sel, |d| d.text_color(p.text_secondary).hover(|h| h.text_color(p.text)))
                    .on_click(move |_, _, cx| act(cx))
                    .child(label),
            );
        }
        h_flex()
            .w_full()
            .min_h(px(52.))
            .px_4()
            .py_2p5()
            .gap_4()
            .items_center()
            .justify_between()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(p.text).child(title))
                    .when(!subtitle.is_empty(), |d| {
                        d.child(div().text_size(px(11.5)).text_color(p.text_secondary).child(subtitle))
                    }),
            )
            .child(bar)
            .into_any_element()
    };

    // Build active section body with REAL Windows controls
    let (heading, sections): (&'static str, Vec<AnyElement>) = match active {
        Section::Wifi => {
            let wifi_on = live.wifi.power == RadioPower::On;
            let connected_name = live
                .wifi
                .connected()
                .map(|n| {
                    let wifi_gen = live
                        .wifi
                        .standard
                        .map(|s| format!(" · {}", s.name()))
                        .or_else(|| live.wifi.card_generation.map(|g| format!(" · Wi-Fi {g}")))
                        .unwrap_or_default();
                    let pct = (n.bars as u32 * 20).min(100);
                    format!("Conectado a «{}» ({pct}%){wifi_gen}", n.ssid)
                })
                .unwrap_or_else(|| if wifi_on { "Desconectado".into() } else { "Wi-Fi desactivado".into() });

            let mut rows = vec![
                h_flex()
                    .id("sys-wifi-radio")
                    .w_full()
                    .min_h(px(54.))
                    .px_4()
                    .py_2p5()
                    .items_center()
                    .justify_between()
                    .cursor_pointer()
                    .hover(|h| h.bg(p.hover))
                    .on_click(move |_, _, cx| {
                        let next = !wifi_on;
                        radio::set(RadioKind::WiFi, next);
                        cx.spawn(async move |cx| {
                            cx.background_executor().timer(Duration::from_millis(900)).await;
                            let _ = cx.update(trigger_refresh);
                        })
                        .detach();
                    })
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).child("Wi-Fi"))
                            .child(div().text_size(px(11.5)).text_color(p.text_secondary).child(connected_name)),
                    )
                    .child(switch_pill(wifi_on))
                    .into_any_element(),
            ];

            let mut net_rows: Vec<AnyElement> = Vec::new();
            for (i, net) in live.wifi.networks.iter().take(10).enumerate() {
                let ssid = net.ssid.clone();
                let is_conn = net.connected;
                let pct = (net.bars as u32 * 20).min(100);
                let is_saved = net.known();
                let sub = format!(
                    "{pct}% señal{}",
                    if is_conn { " · Conectada" } else if is_saved { " · Guardada" } else if net.secured { " · Protegida" } else { " · Abierta" }
                );
                let btn = if is_conn {
                    action_btn(("wifi-disc", i).into(), "Desconectar", false, Box::new(|cx| {
                        wifi::disconnect();
                        cx.spawn(async move |cx| {
                            cx.background_executor().timer(Duration::from_millis(800)).await;
                            let _ = cx.update(trigger_refresh);
                        })
                        .detach();
                    }))
                } else if is_saved || !net.secured {
                    let s2 = ssid.clone();
                    action_btn(("wifi-conn", i).into(), "Conectar", true, Box::new(move |cx| {
                        wifi::connect(&s2);
                        cx.spawn(async move |cx| {
                            cx.background_executor().timer(Duration::from_millis(1200)).await;
                            let _ = cx.update(trigger_refresh);
                        })
                        .detach();
                    }))
                } else {
                    action_btn(("wifi-win", i).into(), "Contraseña…", false, Box::new(|_| open_ms_settings("ms-settings:network-wifi")))
                };
                net_rows.push(
                    h_flex()
                        .w_full()
                        .min_h(px(46.))
                        .px_4()
                        .py_2()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .child(
                            h_flex()
                                .gap_2p5()
                                .items_center()
                                .min_w_0()
                                .child(Icon::new(L::Wifi).size(px(15.)).text_color(if is_conn { p.accent } else { p.text_secondary }))
                                .child(
                                    v_flex()
                                        .min_w_0()
                                        .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(p.text).truncate().child(ssid))
                                        .child(div().text_size(px(11.)).text_color(p.text_secondary).child(sub)),
                                ),
                        )
                        .child(btn)
                        .into_any_element(),
                );
            }
            if net_rows.is_empty() {
                net_rows.push(
                    div()
                        .px_4()
                        .py_3()
                        .text_size(px(12.5))
                        .text_color(p.text_secondary)
                        .child(if wifi_on { "No se encontraron redes Wi-Fi cercanas." } else { "Activa el Wi-Fi para ver redes disponibles." })
                        .into_any_element(),
                );
            }
            rows.push(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_2p5()
                    .items_center()
                    .justify_between()
                    .child(div().text_size(px(12.)).text_color(p.text_secondary).child("Configuración de red avanzada en Windows"))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(action_btn("wifi-refresh".into(), "Actualizar", false, Box::new(|cx| trigger_refresh(cx))))
                            .child(action_btn("wifi-adv".into(), "Avanzado…", false, Box::new(|_| open_ms_settings("ms-settings:network-wifi")))),
                    )
                    .into_any_element(),
            );
            ("Wi-Fi", vec![group("ESTADO DE RED", rows), group("REDES DISPONIBLES", net_rows)])
        }

        Section::Bluetooth => {
            let bt_on = live.bt.power == RadioPower::On;
            let bt_ver = live.bt.version.map(|v| format!("Bluetooth {v}")).unwrap_or_else(|| "Bluetooth".into());
            let head_rows = vec![
                h_flex()
                    .id("sys-bt-radio")
                    .w_full()
                    .min_h(px(54.))
                    .px_4()
                    .py_2p5()
                    .items_center()
                    .justify_between()
                    .cursor_pointer()
                    .hover(|h| h.bg(p.hover))
                    .on_click(move |_, _, cx| {
                        radio::set(RadioKind::Bluetooth, !bt_on);
                        cx.spawn(async move |cx| {
                            cx.background_executor().timer(Duration::from_millis(900)).await;
                            let _ = cx.update(trigger_refresh);
                        })
                        .detach();
                    })
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(bt_ver))
                            .child(div().text_size(px(11.5)).text_color(p.text_secondary).child(if bt_on { format!("{} conectado(s)", live.bt.connected.len()) } else { "Desactivado".into() })),
                    )
                    .child(switch_pill(bt_on))
                    .into_any_element(),
            ];
            let mut dev_rows: Vec<AnyElement> = live
                .bt
                .devices
                .iter()
                .take(12)
                .map(|d| {
                    let bat = d.battery.map(|b| format!(" · Batería {b}%")).unwrap_or_default();
                    let status = format!("{}{bat}", if d.connected { "Conectado" } else { "No conectado" });
                    h_flex()
                        .w_full()
                        .min_h(px(46.))
                        .px_4()
                        .py_2()
                        .items_center()
                        .justify_between()
                        .child(
                            h_flex()
                                .gap_2p5()
                                .items_center()
                                .child(Icon::new(L::Bluetooth).size(px(15.)).text_color(if d.connected { p.accent } else { p.text_secondary }))
                                .child(
                                    v_flex()
                                        .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(p.text).child(d.name.clone()))
                                        .child(div().text_size(px(11.)).text_color(p.text_secondary).child(status)),
                                ),
                        )
                        .into_any_element()
                })
                .collect();
            if dev_rows.is_empty() {
                dev_rows.push(div().px_4().py_3().text_size(px(12.5)).text_color(p.text_secondary).child("No hay dispositivos Bluetooth emparejados.").into_any_element());
            }
            dev_rows.push(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_2p5()
                    .items_center()
                    .justify_between()
                    .child(div().text_size(px(12.)).text_color(p.text_secondary).child("Emparejar nuevo dispositivo"))
                    .child(action_btn("bt-pair".into(), "Añadir dispositivo…", false, Box::new(|_| open_ms_settings("ms-settings:bluetooth"))))
                    .into_any_element(),
            );
            ("Bluetooth", vec![group("ADAPTADOR", head_rows), group("MIS DISPOSITIVOS", dev_rows)])
        }

        Section::Sound => {
            let vol_pct = audio::percent(live.audio_out.volume);
            let muted = live.audio_out.muted;
            let mic_muted = live.audio_in.muted;
            let out_rows = vec![
                seg_row(
                    "sys-vol-step",
                    "Volumen de salida",
                    if muted { "Audio silenciado actualmente" } else { "Control maestro real de Core Audio" },
                    vec![
                        (if muted { "Activar" } else { "Silenciar" }, muted, Box::new(move |cx| {
                            audio::set_muted(!muted);
                            trigger_refresh(cx);
                        })),
                        ("25%", !muted && vol_pct <= 35, Box::new(|cx| { audio::set_muted(false); audio::set_volume(0.25); trigger_refresh(cx); })),
                        ("50%", !muted && vol_pct > 35 && vol_pct <= 65, Box::new(|cx| { audio::set_muted(false); audio::set_volume(0.50); trigger_refresh(cx); })),
                        ("75%", !muted && vol_pct > 65 && vol_pct <= 88, Box::new(|cx| { audio::set_muted(false); audio::set_volume(0.75); trigger_refresh(cx); })),
                        ("100%", !muted && vol_pct > 88, Box::new(|cx| { audio::set_muted(false); audio::set_volume(1.0); trigger_refresh(cx); })),
                    ],
                ),
                h_flex()
                    .id("sys-mic-mute")
                    .w_full()
                    .min_h(px(48.))
                    .px_4()
                    .py_2()
                    .items_center()
                    .justify_between()
                    .cursor_pointer()
                    .hover(|h| h.bg(p.hover))
                    .on_click(move |_, _, cx| {
                        audio::set_input_muted(!mic_muted);
                        trigger_refresh(cx);
                    })
                    .child(
                        v_flex()
                            .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(p.text).child("Silenciar micrófono"))
                            .child(div().text_size(px(11.5)).text_color(p.text_secondary).child(format!("Entrada: {}", if live.audio_in.device.is_empty() { "Predeterminado" } else { &live.audio_in.device }))),
                    )
                    .child(switch_pill(mic_muted))
                    .into_any_element(),
            ];

            let mut dev_rows: Vec<AnyElement> = live
                .audio_out
                .devices
                .iter()
                .enumerate()
                .map(|(i, dev)| {
                    let id = dev.id.clone();
                    let is_def = dev.default;
                    h_flex()
                        .id(("sys-audio-dev", i))
                        .w_full()
                        .min_h(px(44.))
                        .px_4()
                        .py_2()
                        .items_center()
                        .justify_between()
                        .cursor_pointer()
                        .hover(|h| h.bg(p.hover))
                        .on_click(move |_, _, cx| {
                            audio::set_default_output(&id);
                            cx.spawn(async move |cx| {
                                cx.background_executor().timer(Duration::from_millis(300)).await;
                                let _ = cx.update(trigger_refresh);
                            })
                            .detach();
                        })
                        .child(div().text_size(px(13.)).font_weight(if is_def { FontWeight::SEMIBOLD } else { FontWeight::NORMAL }).text_color(p.text).child(dev.name.clone()))
                        .when(is_def, |d| d.child(Icon::new(L::Check).size(px(15.)).text_color(p.accent)))
                        .into_any_element()
                })
                .collect();
            if dev_rows.is_empty() {
                dev_rows.push(div().px_4().py_3().text_size(px(12.5)).text_color(p.text_secondary).child("No se detectaron dispositivos de salida.").into_any_element());
            }
            ("Sonido", vec![group("SALIDA Y ENTRADA", out_rows), group("DISPOSITIVO DE SALIDA", dev_rows)])
        }

        Section::Battery => {
            let bat_summary = if live.battery.present {
                let pct = live.battery.percent.map(|v| format!("{v}%")).unwrap_or_else(|| "—".into());
                format!("{pct} · {}", if live.battery.charging { "Cargando" } else { "Con batería" })
            } else {
                "Equipo de escritorio conectado a corriente alterna".into()
            };
            let pm = live.power_mode.unwrap_or(PowerMode::Balanced);
            let awake = live.awake;
            let rows = vec![
                h_flex()
                    .w_full()
                    .min_h(px(52.))
                    .px_4()
                    .py_2p5()
                    .items_center()
                    .justify_between()
                    .child(
                        v_flex()
                            .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(p.text).child("Estado de energía"))
                            .child(div().text_size(px(11.5)).text_color(p.text_secondary).child(bat_summary)),
                    )
                    .child(Icon::new(L::Battery).size(px(20.)).text_color(rgb(0x34C759)))
                    .into_any_element(),
                seg_row(
                    "sys-power-mode",
                    "Modo de energía de Windows",
                    "Ajusta rendimiento y consumo energético en tiempo real",
                    vec![
                        ("Ahorro", pm == PowerMode::Efficiency, Box::new(|cx| { toggles::set_power_mode(PowerMode::Efficiency); trigger_refresh(cx); })),
                        ("Equilibrado", pm == PowerMode::Balanced, Box::new(|cx| { toggles::set_power_mode(PowerMode::Balanced); trigger_refresh(cx); })),
                        ("Rendimiento", pm == PowerMode::Performance, Box::new(|cx| { toggles::set_power_mode(PowerMode::Performance); trigger_refresh(cx); })),
                    ],
                ),
                h_flex()
                    .id("sys-awake")
                    .w_full()
                    .min_h(px(50.))
                    .px_4()
                    .py_2p5()
                    .items_center()
                    .justify_between()
                    .cursor_pointer()
                    .hover(|h| h.bg(p.hover))
                    .on_click(move |_, _, cx| {
                        toggles::set_awake(!awake);
                        trigger_refresh(cx);
                    })
                    .child(
                        v_flex()
                            .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(p.text).child("Mantener pantalla despierta (Caffeine)"))
                            .child(div().text_size(px(11.5)).text_color(p.text_secondary).child("Evita que el equipo entre en reposo automáticamente")),
                    )
                    .child(switch_pill(awake))
                    .into_any_element(),
            ];
            ("Batería y energía", vec![group("ENERGÍA", rows)])
        }

        Section::Privacy => {
            let mic_text = if live.in_use.microphone.is_empty() {
                "Ninguna aplicación usa el micrófono ahora".into()
            } else {
                format!("En uso por: {}", live.in_use.microphone.join(", "))
            };
            let cam_text = if live.in_use.camera.is_empty() {
                "Ninguna aplicación usa la cámara ahora".into()
            } else {
                format!("En uso por: {}", live.in_use.camera.join(", "))
            };
            let rows = vec![
                h_flex()
                    .w_full()
                    .min_h(px(50.))
                    .px_4()
                    .py_2p5()
                    .items_center()
                    .justify_between()
                    .child(
                        v_flex()
                            .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(p.text).child("Micrófono"))
                            .child(div().text_size(px(11.5)).text_color(p.text_secondary).child(mic_text)),
                    )
                    .child(action_btn("priv-mic".into(), "Permisos…", false, Box::new(|_| open_ms_settings("ms-settings:privacy-microphone"))))
                    .into_any_element(),
                h_flex()
                    .w_full()
                    .min_h(px(50.))
                    .px_4()
                    .py_2p5()
                    .items_center()
                    .justify_between()
                    .child(
                        v_flex()
                            .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(p.text).child("Cámara"))
                            .child(div().text_size(px(11.5)).text_color(p.text_secondary).child(cam_text)),
                    )
                    .child(action_btn("priv-cam".into(), "Permisos…", false, Box::new(|_| open_ms_settings("ms-settings:privacy-webcam"))))
                    .into_any_element(),
                h_flex()
                    .w_full()
                    .min_h(px(50.))
                    .px_4()
                    .py_2p5()
                    .items_center()
                    .justify_between()
                    .child(
                        v_flex()
                            .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(p.text).child("Seguridad de Windows"))
                            .child(div().text_size(px(11.5)).text_color(p.text_secondary).child("Antivirus, firewall y protección del sistema")),
                    )
                    .child(action_btn("priv-sec".into(), "Abrir…", false, Box::new(|_| open_ms_settings("windowsdefender:"))))
                    .into_any_element(),
            ];
            ("Privacidad y seguridad", vec![group("SENSORES EN TIEMPO REAL", rows)])
        }

        Section::Appearance => {
            let accent_swatches: &[(&str, u32, &str)] = &[
                ("Azul Apple", 0x007AFF, ""),
                ("Púrpura", 0xAF52DE, "#AF52DE"),
                ("Rosa", 0xFF2D55, "#FF2D55"),
                ("Naranja", 0xFF9500, "#FF9500"),
                ("Verde", 0x34C759, "#34C759"),
                ("Grafito", 0x8E8E93, "#8E8E93"),
            ];
            let mut swatches = h_flex().gap_2p5().items_center();
            for (i, (_name, hex_c, val)) in accent_swatches.iter().enumerate() {
                let selected = s.accent_color.eq_ignore_ascii_case(val) || (val.is_empty() && s.accent_color.is_empty());
                let val_s = val.to_string();
                swatches = swatches.child(
                    div()
                        .id(("mac-accent", i))
                        .size(px(22.))
                        .rounded_full()
                        .bg(rgb(*hex_c))
                        .cursor_pointer()
                        .when(selected, |d| d.border_2().border_color(p.text))
                        .on_click(move |_, _, cx| {
                            let v = val_s.clone();
                            settings::update(cx, |st| st.accent_color = v);
                        }),
                );
            }
            let accent_row = h_flex()
                .w_full()
                .min_h(px(52.))
                .px_4()
                .py_2p5()
                .items_center()
                .justify_between()
                .child(
                    v_flex()
                        .gap_0p5()
                        .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(p.text).child("Color de énfasis"))
                        .child(div().text_size(px(11.5)).text_color(p.text_secondary).child("Resalta botones, menús y elementos seleccionados")),
                )
                .child(swatches)
                .into_any_element();

            (
                "Apariencia",
                vec![group(
                    "ESTILO VISUAL MACOS 27",
                    vec![
                        seg_row(
                            "mac-theme",
                            "Tema del sistema y Windows",
                            "Sincroniza el modo Claro u Oscuro en Windows y RustyFiles a la vez",
                            vec![
                                ("Automático", s.theme == ThemePref::System, Box::new(|cx| settings::update(cx, |st| st.theme = ThemePref::System))),
                                ("Claro", s.theme == ThemePref::Light, Box::new(|cx| {
                                    toggles::set_dark(false);
                                    settings::update(cx, |st| st.theme = ThemePref::Light);
                                })),
                                ("Oscuro", s.theme == ThemePref::Dark, Box::new(|cx| {
                                    toggles::set_dark(true);
                                    settings::update(cx, |st| st.theme = ThemePref::Dark);
                                })),
                            ],
                        ),
                        accent_row,
                        seg_row(
                            "mac-glass",
                            "Intensidad de Liquid Glass",
                            "Controla el esmerilado y refracción por GPU",
                            vec![
                                ("Sutil", s.hg_frost <= 42, Box::new(|cx| settings::update(cx, |st| { st.hg_frost = 35; st.hg_refraction = 38; }))),
                                ("Equilibrado", s.hg_frost > 42 && s.hg_frost < 72, Box::new(|cx| settings::update(cx, |st| { st.hg_frost = 58; st.hg_refraction = 55; }))),
                                ("Intenso", s.hg_frost >= 72, Box::new(|cx| settings::update(cx, |st| { st.hg_frost = 80; st.hg_refraction = 75; }))),
                            ],
                        ),
                        seg_row(
                            "mac-text",
                            "Tamaño de texto",
                            "Escala tipográfica en Finder y paneles",
                            vec![
                                ("Compacto", s.text_percent <= 92, Box::new(|cx| settings::update(cx, |st| st.text_percent = 90))),
                                ("Estándar", s.text_percent > 92 && s.text_percent < 108, Box::new(|cx| settings::update(cx, |st| st.text_percent = 100))),
                                ("Grande", s.text_percent >= 108, Box::new(|cx| settings::update(cx, |st| st.text_percent = 112))),
                            ],
                        ),
                        h_flex()
                            .w_full()
                            .min_h(px(48.))
                            .px_4()
                            .py_2()
                            .items_center()
                            .justify_between()
                            .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(p.text).child("Fondo de pantalla y pantallas"))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(action_btn("wp-open".into(), "Fondo…", false, Box::new(|_| open_ms_settings("ms-settings:personalization-background"))))
                                    .child(action_btn("disp-open".into(), "Pantallas…", false, Box::new(|_| open_ms_settings("ms-settings:display")))),
                            )
                            .into_any_element(),
                    ],
                )],
            )
        }

        Section::DesktopDock => {
            let size_bar = crate::dock::size_slider::control(p, &s, cx);
            let dock_size_row = v_flex()
                .w_full()
                .px_4()
                .py_3()
                .gap_2()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(
                            v_flex()
                                .gap_0p5()
                                .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(p.text).child("Tamaño del Dock"))
                                .child(div().text_size(px(11.5)).text_color(p.text_secondary).child("Arrastra la barra desde 50% (muy pequeño) hasta 150% (grande) en tiempo real")),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_3()
                        .child(div().text_size(px(11.)).text_color(p.text_secondary).child("Pequeño"))
                        .child(div().flex_1().child(size_bar))
                        .child(div().text_size(px(11.)).text_color(p.text_secondary).child("Grande")),
                )
                .into_any_element();

            (
                "Escritorio y Dock",
                vec![
                    group(
                        "DOCK DE MACOS",
                        vec![
                            dock_size_row,
                            seg_row(
                                "mac-min-effect",
                                "Animación al minimizar ventanas",
                                "Efecto macOS al minimizar y restaurar apps en el Dock (Shift + clic = cámara lenta)",
                                vec![
                                    ("Aladino", s.macos_minimize_effect == MinimizeEffect::Genie, Box::new(|cx| settings::update(cx, |st| st.macos_minimize_effect = MinimizeEffect::Genie))),
                                    ("Escala", s.macos_minimize_effect == MinimizeEffect::Scale, Box::new(|cx| settings::update(cx, |st| st.macos_minimize_effect = MinimizeEffect::Scale))),
                                    ("Succión", s.macos_minimize_effect == MinimizeEffect::Suck, Box::new(|cx| settings::update(cx, |st| st.macos_minimize_effect = MinimizeEffect::Suck))),
                                    ("Windows", s.macos_minimize_effect == MinimizeEffect::System, Box::new(|cx| settings::update(cx, |st| st.macos_minimize_effect = MinimizeEffect::System))),
                                ],
                            ),
                            seg_row(
                                "mac-dock-mag",
                                "Ampliación al pasar el cursor",
                                "Efecto lupa suave sobre los iconos del Dock",
                                vec![
                                    ("No", s.dock_magnify == DockMagnify::Off, Box::new(|cx| settings::update(cx, |st| st.dock_magnify = DockMagnify::Off))),
                                    ("Sutil", s.dock_magnify == DockMagnify::Subtle, Box::new(|cx| settings::update(cx, |st| st.dock_magnify = DockMagnify::Subtle))),
                                    ("Completa", s.dock_magnify == DockMagnify::Full, Box::new(|cx| settings::update(cx, |st| st.dock_magnify = DockMagnify::Full))),
                                ],
                            ),
                            toggle_row(
                                "mac-dock-auto",
                                "Ocultar y mostrar el Dock automáticamente",
                                "Amplía el espacio vertical y despliega el Dock al tocar el borde inferior",
                                s.dock_autohide,
                                Box::new(|st| st.dock_autohide = !st.dock_autohide),
                            ),
                            toggle_row(
                                "mac-dock-bounce",
                                "Animar apertura y avisos de aplicaciones",
                                "Rebote clásico de macOS al lanzar una app o recibir alertas",
                                s.dock_attention_bounce,
                                Box::new(|st| st.dock_attention_bounce = !st.dock_attention_bounce),
                            ),
                            toggle_row(
                                "mac-dock-recent",
                                "Mostrar aplicaciones recientes en el Dock",
                                "Muestra hasta 3 apps usadas recientemente junto al separador derecho",
                                s.dock_recent_apps,
                                Box::new(|st| st.dock_recent_apps = !st.dock_recent_apps),
                            ),
                        ],
                    ),
                    group(
                        "BARRA DE MENÚS Y CONTROLES",
                        vec![
                            toggle_row(
                                "mac-menubar",
                                "Barra de menús universal superior",
                                "Menú dinámico, indicadores Wi-Fi/BT/Batería/Privacidad y animaciones Fn",
                                s.macos_menubar_enabled,
                                Box::new(|st| st.macos_menubar_enabled = !st.macos_menubar_enabled),
                            ),
                            toggle_row(
                                "mac-win-ctrl",
                                "Semáforos de ventana a la izquierda",
                                "Desactivado por defecto para mantener los botones normales − □ × a la derecha",
                                s.macos_window_controls,
                                Box::new(|st| st.macos_window_controls = !st.macos_window_controls),
                            ),
                        ],
                    ),
                ],
            )
        }

        Section::Finder => (
            "Finder",
            vec![
                group(
                    "VISUALIZACIÓN DE ARCHIVOS",
                    vec![
                        seg_row(
                            "mac-view",
                            "Vista predeterminada",
                            "Cómo se muestran tus carpetas al abrirlas en Finder",
                            vec![
                                ("Iconos", s.default_view == DefaultView::Grid, Box::new(|cx| settings::update(cx, |st| st.default_view = DefaultView::Grid))),
                                ("Lista", s.default_view == DefaultView::Details, Box::new(|cx| settings::update(cx, |st| st.default_view = DefaultView::Details))),
                                ("Columnas", s.default_view == DefaultView::Columns, Box::new(|cx| settings::update(cx, |st| st.default_view = DefaultView::Columns))),
                                ("Auto", s.default_view == DefaultView::Adaptive, Box::new(|cx| settings::update(cx, |st| st.default_view = DefaultView::Adaptive))),
                            ],
                        ),
                        toggle_row(
                            "mac-hidden",
                            "Mostrar archivos ocultos",
                            "Muestra archivos y carpetas del sistema ocultos",
                            s.show_hidden,
                            Box::new(|st| st.show_hidden = !st.show_hidden),
                        ),
                        toggle_row(
                            "mac-ext",
                            "Mostrar todas las extensiones de archivo",
                            "Muestra .pdf, .png, .stl, etc. al final de cada nombre",
                            s.show_extensions,
                            Box::new(|st| st.show_extensions = !st.show_extensions),
                        ),
                    ],
                ),
                group(
                    "VISTA RÁPIDA Y ANIMACIONES",
                    vec![
                        toggle_row(
                            "mac-ql",
                            "Vista rápida instantánea con Espacio (DirectLook)",
                            "Pulsa la barra espaciadora sobre cualquier archivo para previsualizarlo al instante",
                            s.directlook_enabled,
                            Box::new(|st| st.directlook_enabled = !st.directlook_enabled),
                        ),
                        toggle_row(
                            "mac-fanim",
                            "Animaciones fluidas al navegar carpetas",
                            "Transiciones direccionales suaves al entrar, volver o cambiar de sección",
                            s.folder_animations != FolderAnimPref::Off,
                            Box::new(|st| {
                                st.folder_animations = if st.folder_animations == FolderAnimPref::Off {
                                    FolderAnimPref::Auto
                                } else {
                                    FolderAnimPref::Off
                                };
                            }),
                        ),
                    ],
                ),
            ],
        ),

        Section::Spotlight => (
            "Spotlight y ventanas",
            vec![group(
                "BÚSQUEDA Y CONMUTADOR",
                vec![
                    toggle_row(
                        "mac-spot",
                        "Spotlight instantáneo (Alt+Espacio)",
                        "Busca archivos, aplicaciones y carpetas en milisegundos",
                        s.quick_search,
                        Box::new(|st| st.quick_search = !st.quick_search),
                    ),
                    toggle_row(
                        "mac-sw",
                        "Conmutador en 2 niveles (Alt+Tab y Alt+~)",
                        "Cambia entre apps con Alt+Tab y entre ventanas de la misma app con Alt+~",
                        s.shell_own_switcher,
                        Box::new(|st| st.shell_own_switcher = !st.shell_own_switcher),
                    ),
                    toggle_row(
                        "mac-sw-glass",
                        "Fondo Liquid Glass en el conmutador",
                        "Usa refracción de cristal con miniaturas vivas de ventanas",
                        s.dock_switcher_glass,
                        Box::new(|st| st.dock_switcher_glass = !st.dock_switcher_glass),
                    ),
                ],
            )],
        ),

        Section::About => {
            let spec_row = |k: &'static str, v: String| -> AnyElement {
                h_flex()
                    .w_full()
                    .min_h(px(40.))
                    .px_4()
                    .items_center()
                    .justify_between()
                    .child(div().text_size(px(13.)).text_color(p.text_secondary).child(k))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(p.text).child(v))
                    .into_any_element()
            };
            let hero = v_flex()
                .w_full()
                .p_5()
                .gap_2()
                .items_center()
                .rounded(px(16.))
                .bg(card_bg)
                .border_1()
                .border_color(card_border)
                .child(
                    div()
                        .size(px(58.))
                        .rounded(px(16.))
                        .bg(p.accent)
                        .flex()
                        .items_center()
                        .justify_center()
                        .shadow_sm()
                        .child(Icon::new(L::Monitor).size(px(30.)).text_color(gpui::white())),
                )
                .child(div().text_size(px(19.)).font_weight(FontWeight::BOLD).text_color(p.text).child(live.pc_name.clone()))
                .child(div().text_size(px(12.)).text_color(p.text_secondary).child("RustyFiles · macOS 27 Golden Gate Edition"))
                .into_any_element();

            let specs = group(
                "ESPECIFICACIONES DEL EQUIPO",
                vec![
                    spec_row("Procesador", if live.cpu_name.is_empty() { "Detectando…".into() } else { live.cpu_name.clone() }),
                    spec_row("Memoria RAM", if live.ram_gb > 0 { format!("{} GB", live.ram_gb) } else { "Detectando…".into() }),
                    spec_row("Sistema base", format!("Windows 11 (Build {})", live.os_build)),
                    spec_row("Motor de entorno", "RustyFiles + GPUI + HyperGlass".into()),
                ],
            );

            let tools = group(
                "SISTEMA Y OPCIONES AVANZADAS",
                vec![
                    h_flex()
                        .w_full()
                        .min_h(px(48.))
                        .px_4()
                        .items_center()
                        .justify_between()
                        .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(p.text).child("Actualización de software y apps de inicio"))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(action_btn("win-upd".into(), "Windows Update", false, Box::new(|_| open_ms_settings("ms-settings:windowsupdate"))))
                                .child(action_btn("win-start".into(), "Inicio…", false, Box::new(|_| open_ms_settings("ms-settings:startupapps")))),
                        )
                        .into_any_element(),
                    h_flex()
                        .w_full()
                        .min_h(px(48.))
                        .px_4()
                        .items_center()
                        .justify_between()
                        .child(
                            v_flex()
                                .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(p.text).child("Ajustes avanzados de RustyFiles"))
                                .child(div().text_size(px(11.5)).text_color(p.text_secondary).child("Abre todas las opciones técnicas completas cuando las necesites")),
                        )
                        .child(action_btn("mac-open-adv".into(), "Abrir avanzados…", false, Box::new(|cx| {
                            set_advanced(true);
                            cx.refresh_windows();
                        })))
                        .into_any_element(),
                ],
            );
            ("General y Acerca de", vec![hero, specs, tools])
        }
    };

    let content = v_flex()
        .id("mac-settings-body")
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .px_8()
        .py_6()
        .gap_5()
        .child(
            div()
                .max_w(px(680.))
                .w_full()
                .mx_auto()
                .flex()
                .flex_col()
                .gap_5()
                .child(
                    div()
                        .text_size(px(22.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text)
                        .child(heading),
                )
                .children(sections),
        );

    h_flex()
        .id("mac-settings-root")
        .size_full()
        .child(sidebar)
        .child(content)
        .into_any_element()
}
