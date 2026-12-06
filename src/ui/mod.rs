//! Win32 tray icon host, borderless flyout window, worker thread, and message loop.

pub mod render;

use crate::config::{set_startup_enabled, AppConfig};
use crate::i18n::{app_title, tr_en};
use crate::model::Snapshot;
use crate::providers::{antigravity, claude, collect_snapshot, is_user_idle};
use crate::tray_icon::create_ring_icon;
use render::{point_in_rect, HitAction, Renderer, UiState, ViewMode, FLYOUT_WIDTH, MAX_FLYOUT_HEIGHT};
use std::cell::RefCell;
use std::sync::mpsc;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, ReleaseMutex};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW, KillTimer, LoadCursorW,
    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, SystemParametersInfoW,
    TrackPopupMenu, TranslateMessage, CS_HREDRAW, CS_VREDRAW, HICON, HWND_TOPMOST, IDC_ARROW,
    IDC_HAND, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, SPI_GETWORKAREA,
    SWP_NOACTIVATE, SW_HIDE, SW_SHOW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RIGHTBUTTON, WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_COMMAND, WM_DESTROY,
    WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP, WM_TIMER,
    WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

const WM_TRAYICON: u32 = WM_APP + 1;
const WM_SNAPSHOT_READY: u32 = WM_APP + 2;
const TRAY_ID: u32 = 1;
const TIMER_TICK_ID: usize = 1;
const TIMER_REFRESH_ID: usize = 2;

const MENU_TOGGLE: usize = 1001;
const MENU_REFRESH: usize = 1002;
const MENU_SETTINGS: usize = 1003;
const MENU_DIAG: usize = 1004;
const MENU_STARTUP: usize = 1005;
const MENU_EXIT: usize = 1006;

struct RefreshJob {
    config: AppConfig,
    force: bool,
}

struct AppContext {
    host_hwnd: HWND,
    flyout_hwnd: HWND,
    ui: UiState,
    renderer: Renderer,
    current_hicon: Option<HICON>,
    worker_tx: mpsc::Sender<RefreshJob>,
    latest_rx: mpsc::Receiver<Snapshot>,
    toggle_msg: u32,
}

thread_local! {
    static CTX: RefCell<Option<AppContext>> = const { RefCell::new(None) };
}

pub fn run_tray_app() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let toggle_msg = RegisterWindowMessageW(w!("StarkQuotaPanelToggleMessage"));

        // Single-instance check
        let mutex = CreateMutexW(None, true, w!("Local\\StarkQuotaPanelSingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(existing) = FindWindowW(w!("StarkQuotaPanelHost"), PCWSTR::null()) {
                if !existing.is_invalid() {
                    let _ = PostMessageW(Some(existing), toggle_msg, WPARAM(0), LPARAM(0));
                }
            }
            if let Ok(m) = mutex {
                let _ = ReleaseMutex(m);
            }
            return;
        }

        let host_class = WNDCLASSW {
            lpfnWndProc: Some(host_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: w!("StarkQuotaPanelHost"),
            ..Default::default()
        };
        RegisterClassW(&host_class);

        let flyout_class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(flyout_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: w!("StarkQuotaPanelFlyout"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&flyout_class);

        let host_hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("StarkQuotaPanelHost"),
            w!("StarkQuotaPanelHost"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .expect("Failed to create host window");

        let flyout_hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            w!("StarkQuotaPanelFlyout"),
            w!("Quota Panel"),
            WS_POPUP,
            0,
            0,
            368,
            300,
            Some(host_hwnd),
            None,
            Some(hinstance.into()),
            None,
        )
        .expect("Failed to create flyout window");

        let pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            flyout_hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const _,
            std::mem::size_of_val(&pref) as u32,
        );

        let config = AppConfig::load();
        let dark_mode = is_dark_theme();
        let renderer = Renderer::new().expect("Direct2D initialization failed");
        let (job_tx, job_rx) = mpsc::channel::<RefreshJob>();
        let (snap_tx, snap_rx) = mpsc::channel::<Snapshot>();

        let host_raw = host_hwnd.0 as usize;
        std::thread::spawn(move || {
            while let Ok(job) = job_rx.recv() {
                let snap = collect_snapshot(&job.config, job.force);
                let _ = snap_tx.send(snap);
                let target = HWND(host_raw as *mut _);
                let _ = PostMessageW(Some(target), WM_SNAPSHOT_READY, WPARAM(0), LPARAM(0));
            }
        });

        let icon = create_ring_icon(None, config.warning_threshold, 32);
        add_tray_icon(host_hwnd, icon, app_title(config.is_english()));

        let refresh_ms = (config.refresh_minutes.clamp(1, 60) * 60_000) as u32;
        SetTimer(Some(host_hwnd), TIMER_TICK_ID, 60_000, None);
        SetTimer(Some(host_hwnd), TIMER_REFRESH_ID, refresh_ms, None);

        let _ = job_tx.send(RefreshJob {
            config: config.clone(),
            force: false,
        });

        CTX.with(|cell| {
            *cell.borrow_mut() = Some(AppContext {
                host_hwnd,
                flyout_hwnd,
                ui: UiState::new(config, dark_mode),
                renderer,
                current_hicon: icon,
                worker_tx: job_tx,
                latest_rx: snap_rx,
                toggle_msg,
            });
        });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        remove_tray_icon(host_hwnd);
        CTX.with(|cell| {
            if let Some(mut ctx) = cell.borrow_mut().take() {
                if let Some(h) = ctx.current_hicon.take() {
                    let _ = DestroyIcon(h);
                }
            }
        });
    }
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let toggle_msg = CTX.with(|c| c.borrow().as_ref().map(|ctx| ctx.toggle_msg).unwrap_or(0));
    if toggle_msg != 0 && msg == toggle_msg {
        toggle_flyout(None);
        return LRESULT(0);
    }

    match msg {
        WM_TRAYICON => {
            let event = lparam.0 as u32;
            if event == WM_LBUTTONUP {
                toggle_flyout(None);
            } else if event == WM_RBUTTONUP {
                show_context_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_SNAPSHOT_READY => {
            apply_latest_snapshot();
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_TICK_ID {
                CTX.with(|cell| {
                    if let Some(ref mut ctx) = *cell.borrow_mut() {
                        if windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(ctx.flyout_hwnd)
                            .as_bool()
                        {
                            let _ = InvalidateRect(Some(ctx.flyout_hwnd), None, false);
                        }
                    }
                });
            } else if wparam.0 == TIMER_REFRESH_ID {
                if !is_user_idle(600) {
                    trigger_refresh(false);
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as usize;
            match id {
                MENU_TOGGLE => toggle_flyout(None),
                MENU_REFRESH => trigger_refresh(true),
                MENU_SETTINGS => toggle_flyout(Some(ViewMode::Settings)),
                MENU_DIAG => toggle_flyout(Some(ViewMode::Diagnostics)),
                MENU_STARTUP => {
                    CTX.with(|cell| {
                        if let Some(ref mut ctx) = *cell.borrow_mut() {
                            let next = !ctx.ui.config.start_with_windows;
                            if set_startup_enabled(next).is_ok() {
                                ctx.ui.config.start_with_windows = next;
                                let _ = ctx.ui.config.save();
                            }
                        }
                    });
                }
                MENU_EXIT => {
                    PostQuitMessage(0);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(Some(hwnd), TIMER_TICK_ID);
            let _ = KillTimer(Some(hwnd), TIMER_REFRESH_ID);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn flyout_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            CTX.with(|cell| {
                if let Some(ref mut ctx) = *cell.borrow_mut() {
                    ctx.ui.working_set_mb = current_working_set_mb();
                    ctx.renderer.paint(hwnd, &mut ctx.ui, dpi);
                }
            });
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 == 0x1B {
                // VK_ESCAPE
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let x = ((lparam.0 & 0xFFFF) as i16) as f32 * 96.0 / dpi;
            let y = (((lparam.0 >> 16) & 0xFFFF) as i16) as f32 * 96.0 / dpi;
            let mut changed = false;
            let mut over_btn = false;
            CTX.with(|cell| {
                if let Some(ref mut ctx) = *cell.borrow_mut() {
                    let found = ctx
                        .ui
                        .hit_regions
                        .iter()
                        .position(|h| point_in_rect(x, y, &h.rect));
                    over_btn = found.is_some();
                    if found != ctx.ui.hover_index {
                        ctx.ui.hover_index = found;
                        changed = true;
                    }
                }
            });
            let cursor = LoadCursorW(None, if over_btn { IDC_HAND } else { IDC_ARROW }).unwrap_or_default();
            SetCursor(Some(cursor));
            if changed {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let x = ((lparam.0 & 0xFFFF) as i16) as f32 * 96.0 / dpi;
            let y = (((lparam.0 >> 16) & 0xFFFF) as i16) as f32 * 96.0 / dpi;
            let action = CTX.with(|cell| {
                cell.borrow().as_ref().and_then(|ctx| {
                    ctx.ui
                        .hit_regions
                        .iter()
                        .find(|h| point_in_rect(x, y, &h.rect))
                        .map(|h| h.action.clone())
                })
            });
            if let Some(act) = action {
                handle_hit_action(act);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as f32;
            CTX.with(|cell| {
                if let Some(ref mut ctx) = *cell.borrow_mut() {
                    let max_scroll = (ctx.ui.content_height - MAX_FLYOUT_HEIGHT).max(0.0);
                    ctx.ui.scroll_y = (ctx.ui.scroll_y - delta * 0.25).clamp(0.0, max_scroll);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn handle_hit_action(action: HitAction) {
    let mut should_refresh = false;
    let mut should_resize = false;
    let mut new_timer_ms: Option<u32> = None;

    CTX.with(|cell| {
        if let Some(ref mut ctx) = *cell.borrow_mut() {
            let en = ctx.ui.config.is_english();
            match action {
                HitAction::Refresh => {
                    ctx.ui.loading = true;
                    should_refresh = true;
                }
                HitAction::OpenSettings => {
                    ctx.ui.view = ViewMode::Settings;
                    ctx.ui.scroll_y = 0.0;
                    ctx.ui.status_banner = None;
                    should_resize = true;
                }
                HitAction::OpenDiagnostics => {
                    ctx.ui.view = ViewMode::Diagnostics;
                    ctx.ui.scroll_y = 0.0;
                    should_resize = true;
                }
                HitAction::BackToMain => {
                    ctx.ui.view = ViewMode::Main;
                    ctx.ui.scroll_y = 0.0;
                    should_resize = true;
                }
                HitAction::ToggleShowCodex => {
                    ctx.ui.config.show_codex = !ctx.ui.config.show_codex;
                    let _ = ctx.ui.config.save();
                    should_refresh = true;
                }
                HitAction::ToggleShowClaude => {
                    ctx.ui.config.show_claude = !ctx.ui.config.show_claude;
                    let _ = ctx.ui.config.save();
                    should_refresh = true;
                }
                HitAction::ToggleShowAntigravity => {
                    ctx.ui.config.show_antigravity = !ctx.ui.config.show_antigravity;
                    let _ = ctx.ui.config.save();
                    should_refresh = true;
                }
                HitAction::ToggleHideUnavailable => {
                    ctx.ui.config.hide_unavailable = !ctx.ui.config.hide_unavailable;
                    let _ = ctx.ui.config.save();
                }
                HitAction::ToggleShowResetTime => {
                    ctx.ui.config.show_reset_time = !ctx.ui.config.show_reset_time;
                    let _ = ctx.ui.config.save();
                }
                HitAction::ToggleShowCredits => {
                    ctx.ui.config.show_credits = !ctx.ui.config.show_credits;
                    let _ = ctx.ui.config.save();
                }
                HitAction::ToggleStartup => {
                    let next = !ctx.ui.config.start_with_windows;
                    match set_startup_enabled(next) {
                        Ok(()) => {
                            ctx.ui.config.start_with_windows = next;
                            let _ = ctx.ui.config.save();
                        }
                        Err(e) => ctx.ui.status_banner = Some(e),
                    }
                }
                HitAction::CycleRingProvider => {
                    ctx.ui.config.ring_provider = match ctx.ui.config.ring_provider.as_str() {
                        "codex" => "claude".to_string(),
                        "claude" => "antigravity".to_string(),
                        _ => "codex".to_string(),
                    };
                    let _ = ctx.ui.config.save();
                    update_tray_visuals(ctx);
                }
                HitAction::CycleRefreshInterval => {
                    ctx.ui.config.refresh_minutes = match ctx.ui.config.refresh_minutes {
                        2 => 5,
                        5 => 10,
                        10 => 15,
                        _ => 2,
                    };
                    let _ = ctx.ui.config.save();
                    new_timer_ms = Some(ctx.ui.config.refresh_minutes * 60_000);
                }
                HitAction::CycleThreshold => {
                    ctx.ui.config.warning_threshold = match ctx.ui.config.warning_threshold {
                        20 => 30,
                        30 => 40,
                        40 => 50,
                        _ => 20,
                    };
                    let _ = ctx.ui.config.save();
                    update_tray_visuals(ctx);
                }
                HitAction::ToggleLanguage => {
                    ctx.ui.config.language = if en { "tr" } else { "en" }.to_string();
                    let _ = ctx.ui.config.save();
                    update_tray_visuals(ctx);
                }
                HitAction::SetupClaude => {
                    ctx.ui.status_banner = Some(claude::setup_statusline(en));
                    should_resize = true;
                }
                HitAction::SetupAntigravity => {
                    ctx.ui.status_banner = Some(antigravity::setup_statusline(en));
                    should_resize = true;
                }
            }
            if should_resize {
                position_and_resize_flyout(ctx);
            }
            let _ = InvalidateRect(Some(ctx.flyout_hwnd), None, false);
            if let Some(ms) = new_timer_ms {
                SetTimer(Some(ctx.host_hwnd), TIMER_REFRESH_ID, ms, None);
            }
            if should_refresh {
                let _ = ctx.worker_tx.send(RefreshJob {
                    config: ctx.ui.config.clone(),
                    force: true,
                });
            }
        }
    });
}

unsafe fn toggle_flyout(force_view: Option<ViewMode>) {
    CTX.with(|cell| {
        if let Some(ref mut ctx) = *cell.borrow_mut() {
            let visible =
                windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(ctx.flyout_hwnd)
                    .as_bool();
            if visible && force_view.is_none() {
                let _ = ShowWindow(ctx.flyout_hwnd, SW_HIDE);
                return;
            }
            if let Some(v) = force_view {
                ctx.ui.view = v;
            }
            ctx.ui.dark_mode = is_dark_theme();
            ctx.ui.scroll_y = 0.0;
            position_and_resize_flyout(ctx);
            let _ = ShowWindow(ctx.flyout_hwnd, SW_SHOW);
            let _ = SetForegroundWindow(ctx.flyout_hwnd);
            let _ = InvalidateRect(Some(ctx.flyout_hwnd), None, false);
        }
    });
}

unsafe fn position_and_resize_flyout(ctx: &mut AppContext) {
    let dpi = GetDpiForWindow(ctx.flyout_hwnd).max(96) as f32;
    let scale = dpi / 96.0;
    let height_dip = Renderer::measure_height(&mut ctx.ui);
    let w_px = (FLYOUT_WIDTH * scale).round() as i32;
    let h_px = (height_dip * scale).round() as i32;

    let mut work = RECT::default();
    let _ = SystemParametersInfoW(
        SPI_GETWORKAREA,
        0,
        Some(&mut work as *mut _ as *mut _),
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
    );
    let margin = (10.0 * scale).round() as i32;
    let x = work.right - w_px - margin;
    let y = work.bottom - h_px - margin;

    let _ = SetWindowPos(
        ctx.flyout_hwnd,
        Some(HWND_TOPMOST),
        x,
        y,
        w_px,
        h_px,
        SWP_NOACTIVATE,
    );
    ctx.renderer.resize(w_px as u32, h_px as u32, dpi);
}

unsafe fn trigger_refresh(force: bool) {
    CTX.with(|cell| {
        if let Some(ref mut ctx) = *cell.borrow_mut() {
            ctx.ui.loading = true;
            let _ = ctx.worker_tx.send(RefreshJob {
                config: ctx.ui.config.clone(),
                force,
            });
            let _ = InvalidateRect(Some(ctx.flyout_hwnd), None, false);
        }
    });
}

unsafe fn apply_latest_snapshot() {
    CTX.with(|cell| {
        if let Some(ref mut ctx) = *cell.borrow_mut() {
            while let Ok(snap) = ctx.latest_rx.try_recv() {
                ctx.ui.snapshot = snap;
                ctx.ui.loading = false;
            }
            update_tray_visuals(ctx);
            if windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(ctx.flyout_hwnd)
                .as_bool()
            {
                position_and_resize_flyout(ctx);
                let _ = InvalidateRect(Some(ctx.flyout_hwnd), None, false);
            }
        }
    });
}

unsafe fn update_tray_visuals(ctx: &mut AppContext) {
    let ring_prov = ctx
        .ui
        .snapshot
        .providers
        .iter()
        .find(|p| p.id == ctx.ui.config.ring_provider && !p.windows.is_empty())
        .or_else(|| {
            ctx.ui
                .snapshot
                .providers
                .iter()
                .find(|p| !p.windows.is_empty())
        });

    let remaining = ring_prov
        .and_then(|p| p.windows.first())
        .map(|w| 100u8.saturating_sub(w.used_percent));

    if let Some(new_icon) = create_ring_icon(remaining, ctx.ui.config.warning_threshold, 32) {
        if let Some(old) = ctx.current_hicon.replace(new_icon) {
            let _ = DestroyIcon(old);
        }
        let tip = build_tooltip(&ctx.ui.snapshot, &ctx.ui.config);
        modify_tray_icon(ctx.host_hwnd, Some(new_icon), &tip);
    }
}

fn build_tooltip(snap: &Snapshot, cfg: &AppConfig) -> String {
    let en = cfg.is_english();
    let mut lines = Vec::new();
    for p in &snap.providers {
        if p.windows.is_empty() {
            continue;
        }
        let w_parts: Vec<String> = p
            .windows
            .iter()
            .take(2)
            .map(|w| {
                let rem = 100u8.saturating_sub(w.used_percent);
                format!("%{rem}")
            })
            .collect();
        lines.push(format!("{}: {}", p.name, w_parts.join(" · ")));
    }
    if lines.is_empty() {
        app_title(en).to_string()
    } else {
        lines.join("\n")
    }
}

unsafe fn show_context_menu(hwnd: HWND) {
    let (en, startup) = CTX.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|c| (c.ui.config.is_english(), c.ui.config.start_with_windows))
            .unwrap_or((false, false))
    });
    let Ok(hmenu) = CreatePopupMenu() else {
        return;
    };
    let append = |id: usize, txt: &str, flags| {
        let wide: Vec<u16> = txt.encode_utf16().chain(Some(0)).collect();
        let _ = AppendMenuW(hmenu, flags, id, PCWSTR(wide.as_ptr()));
    };
    append(MENU_TOGGLE, tr_en(en, "Aç / Gizle", "Show / Hide"), MF_STRING);
    append(MENU_REFRESH, tr_en(en, "Şimdi Yenile", "Refresh Now"), MF_STRING);
    append(MENU_SETTINGS, tr_en(en, "Ayarlar", "Settings"), MF_STRING);
    append(MENU_DIAG, tr_en(en, "Tanı", "Diagnostics"), MF_STRING);
    let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
    append(
        MENU_STARTUP,
        tr_en(en, "Başlangıçta Çalıştır", "Start with Windows"),
        MF_STRING | if startup { MF_CHECKED } else { MF_UNCHECKED },
    );
    append(MENU_EXIT, tr_en(en, "Çıkış", "Exit"), MF_STRING);

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(
        hmenu,
        TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_LEFTALIGN,
        pt.x,
        pt.y,
        Some(0),
        hwnd,
        None,
    );
    let _ = DestroyMenu(hmenu);
}

unsafe fn add_tray_icon(hwnd: HWND, icon: Option<HICON>, tip: &str) {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ID,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAYICON,
        hIcon: icon.unwrap_or_default(),
        ..Default::default()
    };
    write_tip(&mut nid.szTip, tip);
    let _ = Shell_NotifyIconW(NIM_ADD, &nid);
}

unsafe fn modify_tray_icon(hwnd: HWND, icon: Option<HICON>, tip: &str) {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ID,
        uFlags: NIF_ICON | NIF_TIP,
        hIcon: icon.unwrap_or_default(),
        ..Default::default()
    };
    write_tip(&mut nid.szTip, tip);
    let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
}

unsafe fn remove_tray_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ID,
        ..Default::default()
    };
    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
}

fn write_tip(dest: &mut [u16; 128], tip: &str) {
    let mut i = 0;
    for ch in tip.encode_utf16() {
        if i >= dest.len() - 1 {
            break;
        }
        dest[i] = ch;
        i += 1;
    }
    dest[i] = 0;
}

fn is_dark_theme() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        let subkey = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), KEY_READ, &mut hkey).is_err() {
            return true;
        }
        let mut val: u32 = 0;
        let mut size: u32 = std::mem::size_of::<u32>() as u32;
        let ok = RegQueryValueExW(
            hkey,
            w!("AppsUseLightTheme"),
            None,
            None,
            Some(&mut val as *mut _ as *mut u8),
            Some(&mut size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if ok {
            val == 0
        } else {
            true
        }
    }
}

fn current_working_set_mb() -> f64 {
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb).is_ok() {
            pmc.WorkingSetSize as f64 / (1024.0 * 1024.0)
        } else {
            0.0
        }
    }
}
