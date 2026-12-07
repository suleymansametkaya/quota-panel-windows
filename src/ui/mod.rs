//! Win32 tray icon host, borderless flyout window, worker thread, and message loop.

pub mod render;
mod cache_watch;
mod low_quota;

use crate::config::{set_startup_enabled, sync_startup_command_if_enabled, AppConfig};
use crate::i18n::{app_title, percent_remaining_label, tr_en, window_label};
use crate::model::{now_epoch, ProviderSnapshot, Snapshot};
use crate::providers::{antigravity, claude, collect_snapshot, is_user_idle, load_cached_snapshot};
use crate::tray_icon::create_ring_icon;
use cache_watch::CacheWatcher;
use low_quota::LowQuotaAlerts;
use render::{point_in_rect, HitAction, Renderer, UiState, ViewMode, FLYOUT_WIDTH};
use std::cell::RefCell;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, UpdateWindow, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, ReleaseMutex};
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForWindow, GetSystemMetricsForDpi, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconGetRect, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP,
    NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NINF_KEY,
    NIN_SELECT, NOTIFYICONDATAW, NOTIFYICONIDENTIFIER, NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, AppendMenuW, CallNextHookEx, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyIcon, DestroyMenu, DispatchMessageW, FindWindowW, GetCursorPos,
    GetForegroundWindow, GetMessageTime, GetMessageW, GetWindowRect, GetWindowThreadProcessId,
    IsWindowVisible, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SetCursor, SetForegroundWindow, SetTimer, SetWindowPos,
    SetWindowsHookExW, ShowWindow, SystemParametersInfoW, TrackPopupMenu, TranslateMessage,
    UnhookWindowsHookEx, CS_HREDRAW, CS_VREDRAW, HC_ACTION, HHOOK, HICON, HWND_TOPMOST, IDC_ARROW,
    IDC_HAND, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, MSLLHOOKSTRUCT, SPI_GETWORKAREA,
    SM_CXSMICON, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOW,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON,
    WA_INACTIVE, WH_MOUSE_LL, WM_ACTIVATE, WM_APP, WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_DWMCOMPOSITIONCHANGED, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NULL, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SETTINGCHANGE, WM_THEMECHANGED, WM_TIMER, WM_XBUTTONDOWN, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};

const WM_TRAYICON: u32 = WM_APP + 1;
const WM_SNAPSHOT_READY: u32 = WM_APP + 2;
const WM_CACHE_CHANGED: u32 = WM_APP + 3;
const WM_DISMISS_FLYOUT: u32 = WM_APP + 4;
const WM_REPOSITION_FLYOUT: u32 = WM_APP + 5;
const WM_OUTSIDE_CLICK: u32 = WM_APP + 6;
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;
const TRAY_PAIR_MS: u32 = 80;
const TRAY_REOPEN_GRACE: Duration = Duration::from_millis(180);
const TRAY_ID: u32 = 1;
const TIMER_TICK_ID: usize = 1;
const TIMER_REFRESH_ID: usize = 2;
const TIMER_STARTUP_REFRESH_ID: usize = 3;
const STARTUP_REFRESH_MS: u32 = 60_000;
const MANUAL_LAUNCH_REFRESH_MS: u32 = 1_500;

const MENU_TOGGLE: usize = 1001;
const MENU_REFRESH: usize = 1002;
const MENU_SETTINGS: usize = 1003;
const MENU_DIAG: usize = 1004;
const MENU_STARTUP: usize = 1005;
const MENU_EXIT: usize = 1006;

struct RefreshJob {
    config: AppConfig,
    force: bool,
    cache_revisions: [u64; 2],
}

struct AppContext {
    host_hwnd: HWND,
    flyout_hwnd: HWND,
    ui: UiState,
    renderer: Option<Renderer>,
    current_hicon: Option<HICON>,
    worker_tx: mpsc::Sender<RefreshJob>,
    latest_rx: mpsc::Receiver<(Snapshot, [u64; 2])>,
    initial_refresh_pending: bool,
    toggle_msg: u32,
    taskbar_created_msg: u32,
    flyout_generation: usize,
    flyout_open: bool,
    opening: bool,
    closed_at: Option<Instant>,
    tray_rect: Option<RECT>,
    anchor: Option<POINT>,
    mouse_hook: Option<HHOOK>,
    last_left_event: Option<(u32, u32)>,
    last_context_event: Option<(u32, u32)>,
    cache_revisions: [u64; 2],
    alerts: LowQuotaAlerts,
}

thread_local! {
    static CTX: RefCell<Option<AppContext>> = const { RefCell::new(None) };
}

pub fn run_tray_app(show: bool, startup: bool) {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let toggle_msg = RegisterWindowMessageW(w!("StarkQuotaPanelToggleMessage"));
        let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));

        // Single-instance check
        let mutex = CreateMutexW(None, true, w!("Local\\StarkQuotaPanelSingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if !startup {
                if let Ok(existing) = FindWindowW(w!("StarkQuotaPanelHost"), PCWSTR::null()) {
                    if !existing.is_invalid() {
                        let mut pid = 0;
                        GetWindowThreadProcessId(existing, Some(&mut pid));
                        if pid != 0 {
                            let _ = AllowSetForegroundWindow(pid);
                        }
                        let _ = PostMessageW(
                            Some(existing),
                            toggle_msg,
                            WPARAM(show as usize),
                            LPARAM(0),
                        );
                    }
                }
            }
            if let Ok(m) = mutex {
                let _ = CloseHandle(m);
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
            FLYOUT_WIDTH as i32,
            300,
            Some(host_hwnd),
            None,
            Some(hinstance.into()),
            None,
        )
        .expect("Failed to create flyout window");

        let config = AppConfig::load();
        if config.start_with_windows {
            sync_startup_command_if_enabled();
        }
        let snapshot = load_cached_snapshot(&config);

        let (job_tx, job_rx) = mpsc::channel::<RefreshJob>();
        let (snap_tx, snap_rx) = mpsc::channel();

        let host_raw = host_hwnd.0 as usize;
        std::thread::spawn(move || {
            while let Ok(job) = job_rx.recv() {
                let snap = collect_snapshot(&job.config, job.force);
                let _ = snap_tx.send((snap, job.cache_revisions));
                let target = HWND(host_raw as *mut _);
                let _ = PostMessageW(Some(target), WM_SNAPSHOT_READY, WPARAM(0), LPARAM(0));
            }
        });

        let remaining = ring_remaining(&snapshot, &config);
        let icon = create_ring_icon(remaining, config.warning_threshold, tray_icon_size(None));
        add_tray_icon(host_hwnd, icon, &build_tooltip(&snapshot, &config));

        SetTimer(Some(host_hwnd), TIMER_TICK_ID, 60_000, None);

        CTX.with(|cell| {
            *cell.borrow_mut() = Some(AppContext {
                host_hwnd,
                flyout_hwnd,
                ui: UiState::new(config, snapshot),
                renderer: None,
                current_hicon: icon,
                worker_tx: job_tx,
                latest_rx: snap_rx,
                initial_refresh_pending: true,
                toggle_msg,
                taskbar_created_msg,
                flyout_generation: 0,
                flyout_open: false,
                opening: false,
                closed_at: None,
                tray_rect: None,
                anchor: None,
                mouse_hook: None,
                last_left_event: None,
                last_context_event: None,
                cache_revisions: [0; 2],
                alerts: LowQuotaAlerts::default(),
            });
        });

        let _watcher = CacheWatcher::start(host_hwnd, WM_CACHE_CHANGED);
        if show {
            show_flyout(Some(ViewMode::Main));
        } else {
            let delay = if startup {
                STARTUP_REFRESH_MS
            } else {
                MANUAL_LAUNCH_REFRESH_MS
            };
            SetTimer(Some(host_hwnd), TIMER_STARTUP_REFRESH_ID, delay, None);
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        hide_flyout(false);
        remove_tray_icon(host_hwnd);
        CTX.with(|cell| {
            if let Some(mut ctx) = cell.borrow_mut().take() {
                if let Some(h) = ctx.current_hicon.take() {
                    let _ = DestroyIcon(h);
                }
            }
        });
        if let Ok(mutex) = mutex {
            let _ = ReleaseMutex(mutex);
            let _ = CloseHandle(mutex);
        }
    }
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let (toggle_msg, taskbar_msg) = CTX.with(|cell| {
        cell.try_borrow().ok().and_then(|ctx| {
            ctx.as_ref().map(|ctx| (ctx.toggle_msg, ctx.taskbar_created_msg))
        }).unwrap_or_default()
    });
    if toggle_msg != 0 && msg == toggle_msg {
        if wparam.0 != 0 {
            show_flyout(None);
        } else {
            toggle_flyout();
        }
        return LRESULT(0);
    }
    if taskbar_msg != 0 && msg == taskbar_msg {
        let icon = CTX.with(|cell| cell.borrow().as_ref().map(|ctx| {
            (ctx.current_hicon, build_tooltip(&ctx.ui.snapshot, &ctx.ui.config))
        }));
        if let Some((icon, tooltip)) = icon {
            add_tray_icon(hwnd, icon, &tooltip);
            update_tray_visuals();
        }
        return LRESULT(0);
    }

    match msg {
        WM_TRAYICON => {
            let event = (lparam.0 & 0xFFFF) as u32;
            if accept_tray_event(event) {
                match event {
                    WM_LBUTTONUP | NIN_SELECT => {
                        if visible_flyout().is_some() {
                            hide_flyout(true);
                        } else {
                            show_flyout(None);
                        }
                    }
                    NIN_KEYSELECT => toggle_flyout(),
                    WM_RBUTTONUP | WM_CONTEXTMENU => show_context_menu(hwnd),
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_SNAPSHOT_READY => {
            apply_latest_snapshot();
            LRESULT(0)
        }
        WM_CACHE_CHANGED => {
            apply_cache_changes(wparam.0);
            LRESULT(0)
        }
        WM_DISMISS_FLYOUT | WM_OUTSIDE_CLICK => {
            let windows = CTX.with(|cell| {
                let ctx = cell.borrow();
                let ctx = ctx.as_ref()?;
                (ctx.flyout_open && ctx.flyout_generation == wparam.0)
                    .then_some((ctx.host_hwnd, ctx.flyout_hwnd))
            });
            if let Some((host, flyout)) = windows {
                let dismiss = if msg == WM_OUTSIDE_CLICK {
                    let point = POINT {
                        x: (lparam.0 as i16) as i32,
                        y: ((lparam.0 >> 16) as i16) as i32,
                    };
                    // The overflow popup can move the icon since the cached rect was read.
                    !tray_icon_rect(host).is_some_and(|rect| contains_point(rect, point))
                } else {
                    // Focus may have returned while this deactivation was queued.
                    GetForegroundWindow() != flyout && !cursor_in_tray(tray_icon_rect(host))
                };
                if dismiss {
                    hide_flyout(false);
                }
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_DWMCOMPOSITIONCHANGED | WM_SETTINGCHANGE | WM_THEMECHANGED => {
            update_tray_visuals();
            let _ = PostMessageW(Some(hwnd), WM_REPOSITION_FLYOUT, WPARAM(0), LPARAM(0));
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_REPOSITION_FLYOUT => {
            if let Some(flyout) = visible_flyout() {
                let dark_mode = is_dark_theme();
                CTX.with(|cell| {
                    if let Some(ctx) = cell.borrow_mut().as_mut() {
                        ctx.ui.dark_mode = dark_mode;
                    }
                });
                position_and_resize_flyout();
                refresh_visible_flyout_backdrop(flyout, dark_mode);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_TICK_ID {
                if let Some(flyout) = visible_flyout() {
                    let _ = InvalidateRect(Some(flyout), None, false);
                }
            } else if wparam.0 == TIMER_STARTUP_REFRESH_ID {
                refresh_if_initial_pending();
            } else if wparam.0 == TIMER_REFRESH_ID && !is_user_idle(600) {
                trigger_refresh(false);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as usize;
            match id {
                MENU_TOGGLE => toggle_flyout(),
                MENU_REFRESH => trigger_refresh(true),
                MENU_SETTINGS => show_flyout(Some(ViewMode::Settings)),
                MENU_DIAG => show_flyout(Some(ViewMode::Diagnostics)),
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
            let _ = KillTimer(Some(hwnd), TIMER_STARTUP_REFRESH_ID);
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
            let painted = CTX.with(|cell| {
                let Ok(mut ctx) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(ctx) = ctx.as_mut().filter(|ctx| ctx.flyout_open) else {
                    return false;
                };
                if ctx.renderer.is_none() {
                    ctx.renderer = Renderer::new().ok();
                }
                let Some(renderer) = ctx.renderer.as_mut() else {
                    return false;
                };
                ctx.ui.working_set_mb = current_working_set_mb();
                renderer.paint(hwnd, &mut ctx.ui, dpi);
                true
            });
            if painted { LRESULT(0) } else { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                let dismiss = CTX.with(|cell| {
                    let ctx = cell.try_borrow().ok()?;
                    let ctx = ctx.as_ref()?;
                    if !ctx.flyout_open || ctx.opening {
                        return None;
                    }
                    if cursor_in_tray(ctx.tray_rect) {
                        return None; // The tray callback will handle the click.
                    }
                    Some((ctx.host_hwnd, ctx.flyout_generation))
                });
                if let Some((host, generation)) = dismiss {
                    let _ = PostMessageW(Some(host), WM_DISMISS_FLYOUT, WPARAM(generation), LPARAM(0));
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DPICHANGED => {
            let host = CTX.with(|cell| cell.borrow().as_ref().map(|ctx| ctx.host_hwnd));
            if let Some(host) = host {
                let _ = PostMessageW(Some(host), WM_REPOSITION_FLYOUT, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 == 0x1B {
                // VK_ESCAPE
                hide_flyout(false);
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
                if over_btn {
                    let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        ..Default::default()
                    });
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let changed = CTX.with(|cell| {
                cell.borrow_mut().as_mut().and_then(|ctx| ctx.ui.hover_index.take()).is_some()
            });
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
                    let max_scroll = (ctx.ui.content_height - ctx.ui.viewport_height).max(0.0);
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
    let mut update_tray = false;
    let mut check_alerts = false;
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
                    ctx.ui.hover_index = None;
                    ctx.ui.status_banner = None;
                    should_resize = true;
                }
                HitAction::OpenDiagnostics => {
                    ctx.ui.view = ViewMode::Diagnostics;
                    ctx.ui.scroll_y = 0.0;
                    ctx.ui.hover_index = None;
                    should_resize = true;
                }
                HitAction::BackToMain => {
                    ctx.ui.view = ViewMode::Main;
                    ctx.ui.scroll_y = 0.0;
                    ctx.ui.hover_index = None;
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
                HitAction::ToggleLowQuotaAlerts => {
                    ctx.ui.config.notify_on_low_quota = !ctx.ui.config.notify_on_low_quota;
                    let _ = ctx.ui.config.save();
                    check_alerts = true;
                }
                HitAction::ToggleStartup => {
                    let next = !ctx.ui.config.start_with_windows;
                    match set_startup_enabled(next) {
                        Ok(()) => {
                            ctx.ui.config.start_with_windows = next;
                            let _ = ctx.ui.config.save();
                        }
                        Err(e) => {
                            ctx.ui.status_banner = Some(e);
                            should_resize = true;
                        }
                    }
                }
                HitAction::CycleRingProvider => {
                    ctx.ui.config.ring_provider = match ctx.ui.config.ring_provider.as_str() {
                        "codex" => "claude".to_string(),
                        "claude" => "antigravity".to_string(),
                        _ => "codex".to_string(),
                    };
                    let _ = ctx.ui.config.save();
                    update_tray = true;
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
                    update_tray = true;
                    check_alerts = true;
                }
                HitAction::ToggleLanguage => {
                    ctx.ui.config.language = if en { "tr" } else { "en" }.to_string();
                    let _ = ctx.ui.config.save();
                    update_tray = true;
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
            if let Some(ms) = new_timer_ms {
                SetTimer(Some(ctx.host_hwnd), TIMER_REFRESH_ID, ms, None);
            }
        }
    });
    if should_refresh {
        trigger_refresh(true);
    }
    if update_tray {
        update_tray_visuals();
    }
    if check_alerts {
        check_low_quota_alerts();
    }
    if let Some(flyout) = visible_flyout() {
        if should_resize {
            position_and_resize_flyout();
        }
        let _ = InvalidateRect(Some(flyout), None, false);
    }
}

unsafe fn accept_tray_event(event: u32) -> bool {
    let time = GetMessageTime() as u32;
    CTX.with(|cell| {
        let Ok(mut ctx) = cell.try_borrow_mut() else { return false };
        let Some(ctx) = ctx.as_mut() else { return false };
        match event {
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                // Explorer reports a double-click in place of its second button-down.
                ctx.last_left_event = None;
                ctx.closed_at = None;
                false
            }
            WM_LBUTTONUP | NIN_SELECT => {
                if let Some((_, when)) = ctx.last_left_event.filter(|(last, _)| *last != event) {
                    let paired = time.wrapping_sub(when) <= TRAY_PAIR_MS;
                    // A fresh press clears the pending pair, even during the reopen grace.
                    let delayed_close_pair = !paired
                        && ctx.closed_at.is_some_and(|closed| closed.elapsed() < TRAY_REOPEN_GRACE)
                        && cursor_in_tray(ctx.tray_rect);
                    if paired || delayed_close_pair {
                        ctx.last_left_event = None;
                        return false;
                    }
                }
                ctx.last_left_event = Some((event, time));
                true
            }
            WM_RBUTTONDOWN => {
                ctx.last_context_event = None;
                false
            }
            WM_RBUTTONUP | WM_CONTEXTMENU => {
                // A single right click may produce both notifications.
                if ctx.last_context_event.is_some_and(|(last, when)| {
                    last != event && time.wrapping_sub(when) <= TRAY_PAIR_MS
                }) {
                    ctx.last_context_event = None;
                    return false;
                }
                ctx.last_context_event = Some((event, time));
                true
            }
            NIN_KEYSELECT => true,
            _ => false,
        }
    })
}

unsafe fn visible_flyout() -> Option<HWND> {
    CTX.with(|cell| cell.borrow().as_ref().map(|ctx| ctx.flyout_hwnd))
        .filter(|hwnd| IsWindowVisible(*hwnd).as_bool())
}

unsafe fn toggle_flyout() {
    if visible_flyout().is_some() {
        hide_flyout(false);
    } else {
        show_flyout(None);
    }
}

unsafe fn apply_flyout_backdrop(hwnd: HWND, dark_mode: bool) {
    // Hiding the popup can discard Acrylic without clearing its DWM attribute.
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_SYSTEMBACKDROP_TYPE,
        std::ptr::from_ref(&DWMSBT_NONE).cast(),
        std::mem::size_of_val(&DWMSBT_NONE) as u32,
    );
    let dark_val = i32::from(dark_mode);
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        std::ptr::from_ref(&dark_val).cast(),
        std::mem::size_of_val(&dark_val) as u32,
    );
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        std::ptr::from_ref(&DWMWCP_ROUND).cast(),
        std::mem::size_of_val(&DWMWCP_ROUND) as u32,
    );
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_SYSTEMBACKDROP_TYPE,
        std::ptr::from_ref(&DWMSBT_TRANSIENTWINDOW).cast(),
        std::mem::size_of_val(&DWMSBT_TRANSIENTWINDOW) as u32,
    );
    let _ = DwmExtendFrameIntoClientArea(
        hwnd,
        &MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        },
    );
}

unsafe fn refresh_visible_flyout_backdrop(hwnd: HWND, dark_mode: bool) {
    apply_flyout_backdrop(hwnd, dark_mode);
    // DWM needs a frame change once the popup is visible to compose the backdrop.
    let _ = SetWindowPos(
        hwnd,
        Some(HWND_TOPMOST),
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
    );
    let _ = InvalidateRect(Some(hwnd), None, false);
    let _ = UpdateWindow(hwnd);
}

unsafe fn show_flyout(view: Option<ViewMode>) {
    let dark_mode = is_dark_theme();
    let windows = CTX.with(|cell| {
        let mut ctx = cell.borrow_mut();
        let ctx = ctx.as_mut()?;
        if let Some(view) = view {
            ctx.ui.view = view;
        }
        ctx.ui.dark_mode = dark_mode;
        ctx.ui.scroll_y = 0.0;
        ctx.ui.hover_index = None;
        ctx.anchor = None;
        ctx.flyout_generation = ctx.flyout_generation.wrapping_add(1);
        ctx.flyout_open = true;
        ctx.opening = true;
        ctx.closed_at = None;
        Some((ctx.host_hwnd, ctx.flyout_hwnd))
    });
    let Some((host, flyout)) = windows else { return };
    position_and_resize_flyout();
    let _ = SetForegroundWindow(host);
    let _ = ShowWindow(flyout, SW_SHOW);
    let _ = SetForegroundWindow(flyout);
    refresh_visible_flyout_backdrop(flyout, dark_mode);
    refresh_if_initial_pending();
    CTX.with(|cell| {
        if let Some(ctx) = cell.borrow_mut().as_mut() {
            ctx.opening = false;
        }
    });

    // An outside click can leave the foreground window unchanged, especially at startup.
    if CTX.with(|cell| cell.borrow().as_ref().is_some_and(|ctx| ctx.mouse_hook.is_none())) {
        if let Ok(module) = GetModuleHandleW(None) {
            let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(outside_click_hook), Some(module.into()), 0).ok();
            CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().as_mut() {
                    ctx.mouse_hook = hook;
                }
            });
        }
    }
}

unsafe fn hide_flyout(from_tray_click: bool) {
    let state = CTX.with(|cell| {
        let mut ctx = cell.borrow_mut();
        let ctx = ctx.as_mut()?;
        if !ctx.flyout_open {
            return None;
        }
        ctx.flyout_open = false;
        ctx.closed_at = Some(Instant::now());
        if !from_tray_click {
            ctx.last_left_event = None;
        }
        Some((ctx.flyout_hwnd, ctx.mouse_hook.take()))
    });
    if let Some((flyout, hook)) = state {
        if let Some(hook) = hook {
            let _ = UnhookWindowsHookEx(hook);
        }
        let _ = ShowWindow(flyout, SW_HIDE);
    }
}

unsafe extern "system" fn outside_click_hook(code: i32, event: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && matches!(event.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN) {
        let point = (*(data.0 as *const MSLLHOOKSTRUCT)).pt;
        let outside = CTX.with(|cell| {
            let ctx = cell.try_borrow().ok()?;
            let ctx = ctx.as_ref()?;
            let mut bounds = RECT::default();
            // Explorer's callback owns the toggle when the press lands on the tray icon.
            if !ctx.flyout_open
                || ctx.tray_rect.is_some_and(|rect| contains_point(rect, point))
                || (GetWindowRect(ctx.flyout_hwnd, &mut bounds).is_ok() && contains_point(bounds, point))
            {
                return None;
            }
            Some((ctx.host_hwnd, ctx.flyout_generation))
        });
        if let Some((host, generation)) = outside {
            let coords = (point.x as u16 as u32) | ((point.y as u16 as u32) << 16);
            let _ = PostMessageW(Some(host), WM_OUTSIDE_CLICK, WPARAM(generation), LPARAM(coords as isize));
        }
    }
    CallNextHookEx(None, code, event, data)
}

fn contains_point(rect: RECT, point: POINT) -> bool {
    point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom
}

unsafe fn cursor_in_tray(rect: Option<RECT>) -> bool {
    rect.is_some_and(|rect| {
        let mut cursor = POINT::default();
        GetCursorPos(&mut cursor).is_ok() && contains_point(rect, cursor)
    })
}

unsafe fn tray_icon_rect(host: HWND) -> Option<RECT> {
    Shell_NotifyIconGetRect(&NOTIFYICONIDENTIFIER {
        cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: host,
        uID: TRAY_ID,
        ..Default::default()
    }).ok().filter(|rect| rect.right > rect.left && rect.bottom > rect.top)
}

unsafe fn tray_icon_size(tray: Option<RECT>) -> u32 {
    let dpi = tray.and_then(|rect| {
        let monitor = MonitorFromPoint(
            POINT { x: rect.left, y: rect.top },
            MONITOR_DEFAULTTONEAREST,
        );
        let (mut x, mut y) = (0, 0);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y).ok()?;
        (x > 0).then_some(x)
    }).or_else(|| {
        let taskbar = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).ok()?;
        let dpi = GetDpiForWindow(taskbar);
        (dpi > 0).then_some(dpi)
    });
    dpi.map(|dpi| GetSystemMetricsForDpi(SM_CXSMICON, dpi))
        .filter(|size| *size > 0)
        .map_or(32, |size| size as u32)
}

unsafe fn position_and_resize_flyout() {
    let Some((host, flyout, height, previous_anchor)) = CTX.with(|cell| {
        let mut ctx = cell.borrow_mut();
        let ctx = ctx.as_mut()?;
        Some((ctx.host_hwnd, ctx.flyout_hwnd, Renderer::measure_height(&mut ctx.ui), ctx.anchor))
    }) else { return };

    let tray = tray_icon_rect(host);
    let mut cursor = POINT::default();
    let anchor = tray.map(|rect| POINT { x: rect.left + (rect.right - rect.left) / 2, y: rect.top })
        .or(previous_anchor)
        .or_else(|| GetCursorPos(&mut cursor).ok().map(|()| cursor));
    let mut work = RECT::default();
    let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some((&mut work as *mut RECT).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    let mut dpi = GetDpiForWindow(flyout).max(96);
    if let Some(anchor) = anchor {
        let monitor = MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            work = info.rcWork;
            let mut dpi_y = 0;
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
        }
    }
    if work.right <= work.left || work.bottom <= work.top { return; }

    let scale = dpi as f32 / 96.0;
    let margin = (10.0 * scale).round() as i32;
    let margin_x = margin.min((work.right - work.left - 1) / 2);
    let margin_y = margin.min((work.bottom - work.top - 1) / 2);
    let width = ((FLYOUT_WIDTH * scale).round() as i32).clamp(1, work.right - work.left - 2 * margin_x);
    let height = ((height * scale).round() as i32).clamp(1, work.bottom - work.top - 2 * margin_y);
    let latest_x = work.right - width - margin_x;
    let latest_y = work.bottom - height - margin_y;
    let x = anchor.map_or(latest_x, |pt| pt.x - width / 2).clamp(work.left + margin_x, latest_x);
    let y = anchor.map_or(latest_y, |pt| pt.y - height - margin_y).clamp(work.top + margin_y, latest_y);

    CTX.with(|cell| {
        if let Some(ctx) = cell.borrow_mut().as_mut() {
            ctx.tray_rect = tray.or(ctx.tray_rect);
            ctx.anchor = anchor;
        }
    });
    let _ = SetWindowPos(flyout, Some(HWND_TOPMOST), x, y, width, height, SWP_NOACTIVATE);
}

unsafe fn refresh_if_initial_pending() {
    if CTX.with(|cell| cell.borrow().as_ref().is_some_and(|ctx| ctx.initial_refresh_pending)) {
        trigger_refresh(false);
    }
}

unsafe fn trigger_refresh(force: bool) {
    CTX.with(|cell| {
        if let Some(ref mut ctx) = *cell.borrow_mut() {
            if std::mem::take(&mut ctx.initial_refresh_pending) {
                let _ = KillTimer(Some(ctx.host_hwnd), TIMER_STARTUP_REFRESH_ID);
                let refresh_ms = ctx.ui.config.refresh_minutes * 60_000;
                SetTimer(Some(ctx.host_hwnd), TIMER_REFRESH_ID, refresh_ms, None);
            }
            ctx.ui.loading = ctx
                .worker_tx
                .send(RefreshJob {
                    config: ctx.ui.config.clone(),
                    force,
                    cache_revisions: ctx.cache_revisions,
                })
                .is_ok();
            let _ = InvalidateRect(Some(ctx.flyout_hwnd), None, false);
        }
    });
}

unsafe fn apply_latest_snapshot() {
    let updated = CTX.with(|cell| {
        let mut ctx = cell.borrow_mut();
        let Some(ctx) = ctx.as_mut() else { return false };
        let Some((mut snapshot, revisions)) = ctx.latest_rx.try_iter().last() else { return false };
        snapshot.providers.retain(|p| provider_enabled(&ctx.ui.config, &p.id));
        ctx.ui.snapshot = snapshot;
        ctx.ui.loading = false;

        // A CLI job may have read a cache before a more recent watcher update.
        let mut changed = 0;
        if revisions[0] != ctx.cache_revisions[0] {
            changed |= cache_watch::CLAUDE;
        }
        if revisions[1] != ctx.cache_revisions[1] {
            changed |= cache_watch::ANTIGRAVITY;
        }
        reload_caches(ctx, changed);
        true
    });
    if updated {
        snapshot_changed();
    }
}

unsafe fn apply_cache_changes(changed: usize) {
    let updated = CTX.with(|cell| {
        let mut ctx = cell.borrow_mut();
        let Some(ctx) = ctx.as_mut() else { return false };
        if changed & cache_watch::CLAUDE != 0 {
            ctx.cache_revisions[0] += 1;
        }
        if changed & cache_watch::ANTIGRAVITY != 0 {
            ctx.cache_revisions[1] += 1;
        }
        reload_caches(ctx, changed)
    });
    if updated {
        snapshot_changed();
    }
}

fn reload_caches(ctx: &mut AppContext, changed: usize) -> bool {
    let en = ctx.ui.config.is_english();
    let mut updated = false;
    if changed & cache_watch::CLAUDE != 0 && ctx.ui.config.show_claude {
        updated |= replace_cached_provider(&mut ctx.ui.snapshot, claude::fetch(en));
    }
    if changed & cache_watch::ANTIGRAVITY != 0 && ctx.ui.config.show_antigravity {
        updated |= replace_cached_provider(&mut ctx.ui.snapshot, antigravity::fetch_cached(en));
    }
    if updated {
        ctx.ui.snapshot.updated_at = now_epoch();
    }
    updated
}

fn replace_cached_provider(snapshot: &mut Snapshot, next: ProviderSnapshot) -> bool {
    if let Some(current) = snapshot.providers.iter_mut().find(|p| p.id == next.id) {
        if current.updated_at == next.updated_at && current.windows == next.windows
            && (current.state == next.state || current.last_error.is_some())
        {
            // Keep CLI diagnostics when the watcher sees a write already represented in the UI.
            return false;
        }
        *current = next;
    } else {
        snapshot.providers.push(next);
        snapshot.providers.sort_by_key(|p| match p.id.as_str() {
            "codex" => 0, "claude" => 1, _ => 2,
        });
    }
    true
}

fn provider_enabled(config: &AppConfig, id: &str) -> bool {
    match id {
        "codex" => config.show_codex,
        "claude" => config.show_claude,
        "antigravity" => config.show_antigravity,
        _ => true,
    }
}

unsafe fn snapshot_changed() {
    update_tray_visuals();
    check_low_quota_alerts();
    if let Some(flyout) = visible_flyout() {
        position_and_resize_flyout();
        let _ = InvalidateRect(Some(flyout), None, false);
    }
}

unsafe fn update_tray_visuals() {
    let Some(host) = CTX.with(|cell| cell.borrow().as_ref().map(|ctx| ctx.host_hwnd)) else { return };
    let tray = tray_icon_rect(host);
    let size = tray_icon_size(tray);
    let update = CTX.with(|cell| {
        let mut ctx = cell.borrow_mut();
        let ctx = ctx.as_mut()?;
        ctx.tray_rect = tray.or(ctx.tray_rect);
        let remaining = ring_remaining(&ctx.ui.snapshot, &ctx.ui.config);
        let icon = create_ring_icon(remaining, ctx.ui.config.warning_threshold, size);
        let old = icon.and_then(|icon| ctx.current_hicon.replace(icon));
        Some((ctx.current_hicon, old, build_tooltip(&ctx.ui.snapshot, &ctx.ui.config)))
    });
    if let Some((icon, old, tip)) = update {
        modify_tray_icon(host, icon, &tip);
        if let Some(old) = old {
            let _ = DestroyIcon(old);
        }
    }
}

fn ring_remaining(snapshot: &Snapshot, config: &AppConfig) -> Option<u8> {
    let mut providers = snapshot.providers.iter().filter(|provider| {
        provider_enabled(config, &provider.id) && !provider.windows.is_empty()
    });
    providers
        .clone()
        .find(|provider| provider.id == config.ring_provider)
        .or_else(|| providers.next())?
        .windows
        .first()
        .map(|window| 100u8.saturating_sub(window.used_percent))
}

unsafe fn check_low_quota_alerts() {
    CTX.with(|cell| {
        let mut ctx = cell.borrow_mut();
        let Some(ctx) = ctx.as_mut() else { return };
        let config = &ctx.ui.config;
        let en = config.is_english();
        for provider in &ctx.ui.snapshot.providers {
            if !provider_enabled(config, &provider.id) {
                continue;
            }
            ctx.alerts.observe(provider, config.warning_threshold, config.notify_on_low_quota, |window, remaining| {
                let title = tr_en(en, "Düşük kota uyarısı", "Low quota warning");
                let body = format!("{}\n{} · {}", provider.name, window_label(en, &window.name), percent_remaining_label(en, remaining));
                show_tray_notification(ctx.host_hwnd, title, &body)
            });
        }
    });
}

fn build_tooltip(snap: &Snapshot, cfg: &AppConfig) -> String {
    let en = cfg.is_english();
    let mut lines = Vec::new();
    for p in &snap.providers {
        if !provider_enabled(cfg, &p.id) || p.windows.is_empty() {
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
    if let Some(rect) = tray_icon_rect(hwnd).filter(|rect| !contains_point(*rect, pt)) {
        pt = POINT { x: rect.left, y: rect.top };
    }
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
    let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
}

unsafe fn add_tray_icon(hwnd: HWND, icon: Option<HICON>, tip: &str) {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ID,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
        uCallbackMessage: WM_TRAYICON,
        hIcon: icon.unwrap_or_default(),
        ..Default::default()
    };
    write_wide(&mut nid.szTip, tip);
    if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
        nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
    }
}

unsafe fn modify_tray_icon(hwnd: HWND, icon: Option<HICON>, tip: &str) {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ID,
        uFlags: NIF_ICON | NIF_TIP | NIF_SHOWTIP,
        hIcon: icon.unwrap_or_default(),
        ..Default::default()
    };
    write_wide(&mut nid.szTip, tip);
    let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
}

unsafe fn show_tray_notification(hwnd: HWND, title: &str, body: &str) -> bool {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ID,
        uFlags: NIF_INFO,
        dwInfoFlags: NIIF_WARNING,
        ..Default::default()
    };
    write_wide(&mut nid.szInfoTitle, title);
    write_wide(&mut nid.szInfo, body);
    Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool()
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

fn write_wide(dest: &mut [u16], text: &str) {
    let mut offset = 0;
    for ch in text.chars() {
        let len = ch.len_utf16();
        if offset + len >= dest.len() || ch == '\0' {
            break;
        }
        ch.encode_utf16(&mut dest[offset..offset + len]);
        offset += len;
    }
    dest[offset] = 0;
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
