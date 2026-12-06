//! Direct2D + DirectWrite renderer and hit-testing for Main, Settings, and Diagnostics views.

use crate::config::{data_dir, AppConfig};
use crate::i18n::{
    app_title, format_clock, percent_remaining_label, remaining_countdown, reset_date_label,
    state_label, tr_en, window_label,
};
use crate::model::{now_epoch, ProviderSnapshot, ProviderState, Snapshot};
use windows::core::w;
use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F, D2D_SIZE_U};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

pub const FLYOUT_WIDTH: f32 = 368.0;
pub const MAX_FLYOUT_HEIGHT: f32 = 540.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Main,
    Settings,
    Diagnostics,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HitAction {
    Refresh,
    OpenSettings,
    OpenDiagnostics,
    BackToMain,
    ToggleShowCodex,
    ToggleShowClaude,
    ToggleShowAntigravity,
    ToggleHideUnavailable,
    ToggleShowResetTime,
    ToggleShowCredits,
    ToggleLowQuotaAlerts,
    ToggleStartup,
    CycleRingProvider,
    CycleRefreshInterval,
    CycleThreshold,
    ToggleLanguage,
    SetupClaude,
    SetupAntigravity,
}

#[derive(Debug, Clone)]
pub struct HitRegion {
    pub rect: D2D_RECT_F,
    pub action: HitAction,
}

pub struct UiState {
    pub view: ViewMode,
    pub snapshot: Snapshot,
    pub config: AppConfig,
    pub loading: bool,
    pub dark_mode: bool,
    pub scroll_y: f32,
    pub content_height: f32,
    pub viewport_height: f32,
    pub hover_index: Option<usize>,
    pub hit_regions: Vec<HitRegion>,
    pub status_banner: Option<String>,
    pub working_set_mb: f64,
}

impl UiState {
    pub fn new(config: AppConfig, dark_mode: bool) -> Self {
        Self {
            view: ViewMode::Main,
            snapshot: Snapshot::default(),
            config,
            loading: true,
            dark_mode,
            scroll_y: 0.0,
            content_height: 300.0,
            viewport_height: 300.0,
            hover_index: None,
            hit_regions: Vec::new(),
            status_banner: None,
            working_set_mb: 0.0,
        }
    }
}

struct Theme {
    bg: D2D1_COLOR_F,
    card: D2D1_COLOR_F,
    card_hover: D2D1_COLOR_F,
    border: D2D1_COLOR_F,
    text_primary: D2D1_COLOR_F,
    text_muted: D2D1_COLOR_F,
    track: D2D1_COLOR_F,
    accent: D2D1_COLOR_F,
    green: D2D1_COLOR_F,
    amber: D2D1_COLOR_F,
    red: D2D1_COLOR_F,
    gray: D2D1_COLOR_F,
}

fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

fn theme(dark: bool) -> Theme {
    if dark {
        Theme {
            bg: rgba(24, 27, 34, 1.0),
            card: rgba(34, 38, 48, 1.0),
            card_hover: rgba(46, 52, 66, 1.0),
            border: rgba(54, 60, 76, 1.0),
            text_primary: rgba(241, 244, 249, 1.0),
            text_muted: rgba(154, 163, 180, 1.0),
            track: rgba(255, 255, 255, 0.12),
            accent: rgba(100, 181, 246, 1.0),
            green: rgba(116, 213, 187, 1.0),
            amber: rgba(240, 184, 109, 1.0),
            red: rgba(239, 120, 120, 1.0),
            gray: rgba(142, 149, 162, 1.0),
        }
    } else {
        Theme {
            bg: rgba(246, 247, 250, 1.0),
            card: rgba(255, 255, 255, 1.0),
            card_hover: rgba(236, 240, 247, 1.0),
            border: rgba(218, 223, 232, 1.0),
            text_primary: rgba(24, 28, 36, 1.0),
            text_muted: rgba(102, 110, 126, 1.0),
            track: rgba(0, 0, 0, 0.09),
            accent: rgba(25, 118, 210, 1.0),
            green: rgba(24, 154, 118, 1.0),
            amber: rgba(204, 132, 24, 1.0),
            red: rgba(210, 62, 62, 1.0),
            gray: rgba(120, 126, 138, 1.0),
        }
    }
}

pub struct Renderer {
    d2d_factory: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    fmt_title: IDWriteTextFormat,
    fmt_bold: IDWriteTextFormat,
    fmt_body: IDWriteTextFormat,
    fmt_small: IDWriteTextFormat,
    fmt_right: IDWriteTextFormat,
    fmt_small_right: IDWriteTextFormat,
}

impl Renderer {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let d2d_factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                    .map_err(|e| format!("D2D1CreateFactory failed: {e}"))?;
            let dwrite_factory: IDWriteFactory =
                DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                    .map_err(|e| format!("DWriteCreateFactory failed: {e}"))?;

            let fmt_title = make_format(&dwrite_factory, 15.5, DWRITE_FONT_WEIGHT_BOLD, false)?;
            let fmt_bold = make_format(&dwrite_factory, 13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, false)?;
            let fmt_body = make_format(&dwrite_factory, 12.0, DWRITE_FONT_WEIGHT_NORMAL, false)?;
            let fmt_small = make_format(&dwrite_factory, 10.5, DWRITE_FONT_WEIGHT_NORMAL, false)?;
            let fmt_right = make_format(&dwrite_factory, 12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, true)?;
            let fmt_small_right =
                make_format(&dwrite_factory, 10.5, DWRITE_FONT_WEIGHT_NORMAL, true)?;

            Ok(Self {
                d2d_factory,
                target: None,
                fmt_title,
                fmt_bold,
                fmt_body,
                fmt_small,
                fmt_right,
                fmt_small_right,
            })
        }
    }

    fn ensure_target(&mut self, hwnd: HWND, size: D2D_SIZE_U, dpi: f32) -> windows::core::Result<()> {
        if let Some(ref rt) = self.target {
            unsafe {
                rt.SetDpi(dpi, dpi);
                let current = rt.GetPixelSize();
                if current.width != size.width || current.height != size.height {
                    rt.Resize(&size)?;
                }
            }
            return Ok(());
        }
        unsafe {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                dpiX: dpi,
                dpiY: dpi,
                ..Default::default()
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: size,
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            self.target = Some(self.d2d_factory.CreateHwndRenderTarget(&props, &hwnd_props)?);
        }
        Ok(())
    }

    /// Computes desired DIP height for the current view and updates `ui.content_height`.
    pub fn measure_height(ui: &mut UiState) -> f32 {
        let pad = 14.0;
        let header_h = 36.0;
        let mut h = pad + header_h + 10.0;

        match ui.view {
            ViewMode::Main => {
                let visible = visible_providers(&ui.snapshot, &ui.config);
                if visible.is_empty() {
                    h += 76.0;
                } else {
                    for p in &visible {
                        h += 14.0 + 20.0 + 8.0; // card padding + header
                        if p.windows.is_empty() {
                            h += 28.0;
                        } else {
                            for w in &p.windows {
                                h += 32.0; // label + bar
                                if ui.config.show_reset_time && w.resets_at.is_some() {
                                    h += 16.0;
                                }
                                h += 6.0;
                            }
                        }
                        if ui.config.show_credits && p.id == "codex" && p.reset_credits.unwrap_or(0) > 0 {
                            h += 18.0;
                        }
                        h += 10.0 + 10.0; // bottom pad + gap
                    }
                }
                h += 24.0; // footer
            }
            ViewMode::Settings => {
                if ui.status_banner.is_some() {
                    h += 34.0;
                }
                h += 12.0 * 32.0 + 8.0 + 34.0 + pad;
            }
            ViewMode::Diagnostics => {
                h += 3.0 * 78.0 + 52.0 + pad;
            }
        }

        ui.content_height = h;
        h.clamp(180.0, MAX_FLYOUT_HEIGHT)
    }

    pub fn paint(&mut self, hwnd: HWND, ui: &mut UiState, dpi: f32) {
        let mut ps = PAINTSTRUCT::default();
        unsafe {
            BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            if GetClientRect(hwnd, &mut rc).is_ok() && rc.right > 0 && rc.bottom > 0 {
                let size = D2D_SIZE_U { width: rc.right as u32, height: rc.bottom as u32 };
                let width = size.width as f32 * 96.0 / dpi;
                ui.viewport_height = size.height as f32 * 96.0 / dpi;
                ui.scroll_y = ui.scroll_y.min((ui.content_height - ui.viewport_height).max(0.0));

                // Retry the first frame immediately if Direct2D loses its device.
                for _ in 0..2 {
                    let result = self.ensure_target(hwnd, size, dpi).and_then(|()| {
                        self.draw_frame(self.target.as_ref().unwrap(), ui, width)
                    });
                    if result.is_ok() {
                        break;
                    }
                    self.target = None;
                    ui.hit_regions.clear();
                    if !result.is_err_and(|err| err.code() == D2DERR_RECREATE_TARGET) {
                        break;
                    }
                }
            }
            let _ = EndPaint(hwnd, &ps);
        }
    }

    fn draw_frame(
        &self,
        target: &ID2D1HwndRenderTarget,
        ui: &mut UiState,
        width: f32,
    ) -> windows::core::Result<()> {
        let rt = target.clone();
        let th = theme(ui.dark_mode);
        let en = ui.config.is_english();
        ui.hit_regions.clear();

        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&th.bg));

            let brush_card = rt.CreateSolidColorBrush(&th.card, None).ok();
            let brush_hover = rt.CreateSolidColorBrush(&th.card_hover, None).ok();
            let brush_border = rt.CreateSolidColorBrush(&th.border, None).ok();
            let brush_text = rt.CreateSolidColorBrush(&th.text_primary, None).ok();
            let brush_muted = rt.CreateSolidColorBrush(&th.text_muted, None).ok();
            let brush_track = rt.CreateSolidColorBrush(&th.track, None).ok();
            let brush_accent = rt.CreateSolidColorBrush(&th.accent, None).ok();
            let brush_green = rt.CreateSolidColorBrush(&th.green, None).ok();
            let brush_amber = rt.CreateSolidColorBrush(&th.amber, None).ok();
            let brush_red = rt.CreateSolidColorBrush(&th.red, None).ok();
            let brush_gray = rt.CreateSolidColorBrush(&th.gray, None).ok();

            if let (
                Some(b_card),
                Some(b_hover),
                Some(b_border),
                Some(b_text),
                Some(b_muted),
                Some(b_track),
                Some(b_accent),
                Some(b_green),
                Some(b_amber),
                Some(b_red),
                Some(b_gray),
            ) = (
                brush_card,
                brush_hover,
                brush_border,
                brush_text,
                brush_muted,
                brush_track,
                brush_accent,
                brush_green,
                brush_amber,
                brush_red,
                brush_gray,
            ) {
                let pad = 14.0f32;
                let inner_w = (width - pad * 2.0).max(0.0);

                // Header (fixed at top, not scrolled)
                let title_str = match ui.view {
                    ViewMode::Main => app_title(en),
                    ViewMode::Settings => tr_en(en, "Ayarlar", "Settings"),
                    ViewMode::Diagnostics => tr_en(en, "Tanı", "Diagnostics"),
                };
                draw_text(
                    &rt,
                    title_str,
                    &self.fmt_title,
                    rect(pad, pad, width - 120.0, pad + 26.0),
                    &b_text,
                );

                match ui.view {
                    ViewMode::Main => {
                        let btn_size = 26.0;
                        let y_btn = pad;
                        let r_set = rect(width - pad - btn_size, y_btn, width - pad, y_btn + btn_size);
                        let r_diag = rect(r_set.left - btn_size - 6.0, y_btn, r_set.left - 6.0, y_btn + btn_size);
                        let r_ref = rect(r_diag.left - btn_size - 6.0, y_btn, r_diag.left - 6.0, y_btn + btn_size);

                        draw_icon_btn(&rt, &self.fmt_bold, r_ref, if ui.loading { "…" } else { "↻" }, &b_card, &b_hover, &b_border, &b_text, ui.hover_index == Some(ui.hit_regions.len()));
                        ui.hit_regions.push(HitRegion { rect: r_ref, action: HitAction::Refresh });

                        draw_icon_btn(&rt, &self.fmt_bold, r_diag, "ⓘ", &b_card, &b_hover, &b_border, &b_text, ui.hover_index == Some(ui.hit_regions.len()));
                        ui.hit_regions.push(HitRegion { rect: r_diag, action: HitAction::OpenDiagnostics });

                        draw_icon_btn(&rt, &self.fmt_bold, r_set, "⚙", &b_card, &b_hover, &b_border, &b_text, ui.hover_index == Some(ui.hit_regions.len()));
                        ui.hit_regions.push(HitRegion { rect: r_set, action: HitAction::OpenSettings });
                    }
                    ViewMode::Settings | ViewMode::Diagnostics => {
                        let btn_w = 66.0;
                        let r_back = rect(width - pad - btn_w, pad, width - pad, pad + 26.0);
                        draw_icon_btn(&rt, &self.fmt_body, r_back, tr_en(en, "← Geri", "← Back"), &b_card, &b_hover, &b_border, &b_text, ui.hover_index == Some(ui.hit_regions.len()));
                        ui.hit_regions.push(HitRegion { rect: r_back, action: HitAction::BackToMain });
                    }
                }

                // Clip scrollable body below header
                let body_top = pad + 34.0;
                let first_body_hit = ui.hit_regions.len();
                let win_h_dip = ui.viewport_height;
                rt.PushAxisAlignedClip(
                    &rect(0.0, body_top, width, win_h_dip),
                    windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                );

                let mut y = body_top + 4.0 - ui.scroll_y;
                let now = now_epoch();

                match ui.view {
                    ViewMode::Main => {
                        let visible = visible_providers(&ui.snapshot, &ui.config);
                        if visible.is_empty() {
                            let r_empty = rect(pad, y, pad + inner_w, y + 60.0);
                            fill_round(&rt, r_empty, 8.0, &b_card, Some(&b_border));
                            let msg = if ui.loading {
                                tr_en(en, "Limitler okunuyor…", "Loading quotas…")
                            } else {
                                tr_en(en, "Gösterilecek veri yok. Ayarlardan servis seç.", "No data to show. Enable services in Settings.")
                            };
                            draw_text(&rt, msg, &self.fmt_body, rect(pad + 12.0, y + 18.0, pad + inner_w - 12.0, y + 48.0), &b_muted);
                            y += 70.0;
                        } else {
                            for p in &visible {
                                let card_start = y;
                                // Precompute card height
                                let mut ch = 12.0 + 22.0 + 6.0;
                                if p.windows.is_empty() {
                                    ch += 26.0;
                                } else {
                                    for w in &p.windows {
                                        ch += 32.0;
                                        if ui.config.show_reset_time && w.resets_at.is_some() {
                                            ch += 16.0;
                                        }
                                        ch += 6.0;
                                    }
                                }
                                if ui.config.show_credits && p.id == "codex" && p.reset_credits.unwrap_or(0) > 0 {
                                    ch += 18.0;
                                }
                                ch += 8.0;

                                let r_card = rect(pad, card_start, pad + inner_w, card_start + ch);
                                fill_round(&rt, r_card, 10.0, &b_card, Some(&b_border));

                                let mut cy = card_start + 10.0;
                                let mut title = p.name.clone();
                                if let Some(ref plan) = p.plan_type {
                                    title.push_str(&format!(" ({plan})"));
                                }
                                draw_text(&rt, &title, &self.fmt_bold, rect(pad + 12.0, cy, pad + inner_w - 95.0, cy + 20.0), &b_text);

                                let st_color = match p.state {
                                    ProviderState::Ok => &b_green,
                                    ProviderState::Stale => &b_amber,
                                    ProviderState::Error | ProviderState::CliMissing => &b_red,
                                    ProviderState::Unavailable => &b_muted,
                                };
                                draw_text(&rt, state_label(en, p.state), &self.fmt_small_right, rect(pad + inner_w - 95.0, cy + 2.0, pad + inner_w - 12.0, cy + 18.0), st_color);
                                cy += 26.0;

                                if p.windows.is_empty() {
                                    draw_text(&rt, &p.message, &self.fmt_body, rect(pad + 12.0, cy, pad + inner_w - 12.0, cy + 24.0), &b_muted);
                                    cy += 26.0;
                                } else {
                                    for w in &p.windows {
                                        let rem = 100u8.saturating_sub(w.used_percent);
                                        let bar_brush = if rem <= ui.config.warning_threshold {
                                            &b_red
                                        } else if rem <= ui.config.warning_threshold.saturating_add(20) {
                                            &b_amber
                                        } else {
                                            &b_green
                                        };
                                        let w_label = window_label(en, &w.name);
                                        draw_text(&rt, &w_label, &self.fmt_body, rect(pad + 12.0, cy, pad + inner_w - 86.0, cy + 18.0), &b_text);
                                        draw_text(&rt, &percent_remaining_label(en, rem), &self.fmt_right, rect(pad + inner_w - 86.0, cy, pad + inner_w - 12.0, cy + 18.0), bar_brush);
                                        cy += 20.0;

                                        let track_r = rect(pad + 12.0, cy, pad + inner_w - 12.0, cy + 6.0);
                                        fill_round(&rt, track_r, 3.0, &b_track, None);
                                        let fill_w = (inner_w - 24.0) * (rem as f32 / 100.0);
                                        if fill_w > 1.0 {
                                            let fill_r = rect(pad + 12.0, cy, pad + 12.0 + fill_w, cy + 6.0);
                                            fill_round(&rt, fill_r, 3.0, bar_brush, None);
                                        }
                                        cy += 11.0;

                                        if ui.config.show_reset_time {
                                            if let Some(ts) = w.resets_at {
                                                let left_txt = format!("{}{}", tr_en(en, "Yenilenme: ", "Resets: "), reset_date_label(en, ts));
                                                let right_txt = remaining_countdown(en, ts, now);
                                                draw_text(&rt, &left_txt, &self.fmt_small, rect(pad + 12.0, cy, pad + inner_w - 110.0, cy + 15.0), &b_muted);
                                                draw_text(&rt, &right_txt, &self.fmt_small_right, rect(pad + inner_w - 110.0, cy, pad + inner_w - 12.0, cy + 15.0), &b_muted);
                                                cy += 16.0;
                                            }
                                        }
                                        cy += 6.0;
                                    }
                                }

                                if ui.config.show_credits && p.id == "codex" {
                                    if let Some(credits) = p.reset_credits {
                                        if credits > 0 {
                                            let ctxt = if en {
                                                format!("{credits} reset credit(s) available")
                                            } else {
                                                format!("{credits} yenileme hakkı var")
                                            };
                                            draw_text(&rt, &ctxt, &self.fmt_small, rect(pad + 12.0, cy, pad + inner_w - 12.0, cy + 16.0), &b_accent);
                                        }
                                    }
                                }

                                y = card_start + ch + 10.0;
                            }
                        }

                        // Footer
                        let updated_str = if ui.snapshot.updated_at > 0 {
                            format!(
                                "{}: {}",
                                tr_en(en, "Son kontrol", "Last check"),
                                format_clock(ui.snapshot.updated_at)
                            )
                        } else {
                            tr_en(en, "Henüz yenilenmedi", "Not refreshed yet").to_string()
                        };
                        draw_text(&rt, &updated_str, &self.fmt_small, rect(pad, y, pad + inner_w, y + 18.0), &b_muted);
                    }

                    ViewMode::Settings => {
                        if let Some(ref banner) = ui.status_banner {
                            let rb = rect(pad, y, pad + inner_w, y + 28.0);
                            fill_round(&rt, rb, 6.0, &b_card, Some(&b_accent));
                            draw_text(&rt, banner, &self.fmt_small, rect(pad + 8.0, y + 6.0, pad + inner_w - 8.0, y + 24.0), &b_text);
                            y += 34.0;
                        }

                        let toggles = [
                            ("Codex", ui.config.show_codex, HitAction::ToggleShowCodex),
                            ("Claude Code", ui.config.show_claude, HitAction::ToggleShowClaude),
                            ("Antigravity", ui.config.show_antigravity, HitAction::ToggleShowAntigravity),
                            (tr_en(en, "Verisiz servisleri gizle", "Hide unavailable services"), ui.config.hide_unavailable, HitAction::ToggleHideUnavailable),
                            (tr_en(en, "Yenilenme zamanını göster", "Show reset time"), ui.config.show_reset_time, HitAction::ToggleShowResetTime),
                            (tr_en(en, "Codex haklarını göster", "Show Codex credits"), ui.config.show_credits, HitAction::ToggleShowCredits),
                            (tr_en(en, "Uyarı bildirimleri", "Low-quota alerts"), ui.config.notify_on_low_quota, HitAction::ToggleLowQuotaAlerts),
                            (tr_en(en, "Windows ile başlat", "Start with Windows"), ui.config.start_with_windows, HitAction::ToggleStartup),
                        ];

                        for (label, on, action) in toggles {
                            let row = rect(pad, y, pad + inner_w, y + 28.0);
                            let idx = ui.hit_regions.len();
                            let hovered = ui.hover_index == Some(idx);
                            fill_round(&rt, row, 6.0, if hovered { &b_hover } else { &b_card }, Some(&b_border));
                            draw_text(&rt, label, &self.fmt_body, rect(pad + 10.0, y + 6.0, pad + inner_w - 52.0, y + 24.0), &b_text);
                            // Pill switch
                            let sw_r = rect(pad + inner_w - 42.0, y + 6.0, pad + inner_w - 10.0, y + 22.0);
                            fill_round(&rt, sw_r, 8.0, if on { &b_green } else { &b_track }, None);
                            let knob_x = if on { sw_r.right - 14.0 } else { sw_r.left + 2.0 };
                            fill_round(&rt, rect(knob_x, sw_r.top + 2.0, knob_x + 12.0, sw_r.bottom - 2.0), 6.0, &b_text, None);
                            ui.hit_regions.push(HitRegion { rect: row, action });
                            y += 32.0;
                        }

                        let cycles: [(&str, String, HitAction); 4] = [
                            (tr_en(en, "Halka servisi", "Ring service"), ui.config.ring_provider.clone(), HitAction::CycleRingProvider),
                            (tr_en(en, "Yenileme aralığı", "Refresh interval"), format!("{} dk", ui.config.refresh_minutes), HitAction::CycleRefreshInterval),
                            (tr_en(en, "Uyarı eşiği", "Warning threshold"), format!("%{}", ui.config.warning_threshold), HitAction::CycleThreshold),
                            (tr_en(en, "Dil / Language", "Language"), if en { "English" } else { "Türkçe" }.to_string(), HitAction::ToggleLanguage),
                        ];

                        for (label, val, action) in cycles {
                            let row = rect(pad, y, pad + inner_w, y + 28.0);
                            let idx = ui.hit_regions.len();
                            let hovered = ui.hover_index == Some(idx);
                            fill_round(&rt, row, 6.0, if hovered { &b_hover } else { &b_card }, Some(&b_border));
                            draw_text(&rt, label, &self.fmt_body, rect(pad + 10.0, y + 6.0, pad + inner_w - 110.0, y + 24.0), &b_text);
                            draw_text(&rt, &val, &self.fmt_right, rect(pad + inner_w - 110.0, y + 6.0, pad + inner_w - 10.0, y + 24.0), &b_accent);
                            ui.hit_regions.push(HitRegion { rect: row, action });
                            y += 32.0;
                        }

                        y += 4.0;
                        let half = (inner_w - 8.0) * 0.5;
                        let r_claude = rect(pad, y, pad + half, y + 28.0);
                        let r_agy = rect(pad + half + 8.0, y, pad + inner_w, y + 28.0);
                        draw_icon_btn(&rt, &self.fmt_body, r_claude, tr_en(en, "Claude Bağla", "Connect Claude"), &b_card, &b_hover, &b_border, &b_text, ui.hover_index == Some(ui.hit_regions.len()));
                        ui.hit_regions.push(HitRegion { rect: r_claude, action: HitAction::SetupClaude });

                        draw_icon_btn(&rt, &self.fmt_body, r_agy, tr_en(en, "Antigravity Bağla", "Connect AGY"), &b_card, &b_hover, &b_border, &b_text, ui.hover_index == Some(ui.hit_regions.len()));
                        ui.hit_regions.push(HitRegion { rect: r_agy, action: HitAction::SetupAntigravity });
                    }

                    ViewMode::Diagnostics => {
                        for p in &ui.snapshot.providers {
                            let r_card = rect(pad, y, pad + inner_w, y + 70.0);
                            fill_round(&rt, r_card, 8.0, &b_card, Some(&b_border));
                            let lat = p.last_latency_ms.map(|m| format!("{m} ms")).unwrap_or_else(|| "-".into());
                            let header = format!("{} · {} ({lat})", p.name, state_label(en, p.state));
                            draw_text(&rt, &header, &self.fmt_bold, rect(pad + 10.0, y + 8.0, pad + inner_w - 10.0, y + 26.0), &b_text);
                            let bin = p.binary_path.as_deref().unwrap_or("-");
                            draw_text(&rt, bin, &self.fmt_small, rect(pad + 10.0, y + 28.0, pad + inner_w - 10.0, y + 44.0), &b_muted);
                            let err = p.last_error.as_deref().unwrap_or(if p.message.is_empty() { "OK" } else { &p.message });
                            draw_text(&rt, err, &self.fmt_small, rect(pad + 10.0, y + 46.0, pad + inner_w - 10.0, y + 64.0), if p.last_error.is_some() { &b_amber } else { &b_gray });
                            y += 76.0;
                        }

                        let r_sys = rect(pad, y, pad + inner_w, y + 46.0);
                        fill_round(&rt, r_sys, 8.0, &b_card, Some(&b_border));
                        let mem_txt = format!("RAM: {:.1} MB · {}", ui.working_set_mb, data_dir().display());
                        draw_text(&rt, &mem_txt, &self.fmt_small, rect(pad + 10.0, y + 14.0, pad + inner_w - 10.0, y + 36.0), &b_muted);
                    }
                }

                rt.PopAxisAlignedClip();
                for hit in &mut ui.hit_regions[first_body_hit..] {
                    hit.rect.top = hit.rect.top.max(body_top);
                    hit.rect.bottom = hit.rect.bottom.min(win_h_dip);
                }
            }

            rt.EndDraw(None, None)
        }
    }
}

pub fn visible_providers<'a>(snapshot: &'a Snapshot, cfg: &AppConfig) -> Vec<&'a ProviderSnapshot> {
    snapshot
        .providers
        .iter()
        .filter(|p| match p.id.as_str() {
            "codex" if !cfg.show_codex => false,
            "claude" if !cfg.show_claude => false,
            "antigravity" if !cfg.show_antigravity => false,
            _ => !cfg.hide_unavailable || !p.windows.is_empty(),
        })
        .collect()
}

fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

unsafe fn make_format(
    factory: &IDWriteFactory,
    size: f32,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    right_align: bool,
) -> Result<IDWriteTextFormat, String> {
    let fmt = factory
        .CreateTextFormat(
            w!("Segoe UI"),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            windows::Win32::Graphics::DirectWrite::DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!(""),
        )
        .map_err(|e| format!("CreateTextFormat failed: {e}"))?;
    let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
    let _ = fmt.SetTextAlignment(if right_align {
        DWRITE_TEXT_ALIGNMENT_TRAILING
    } else {
        DWRITE_TEXT_ALIGNMENT_LEADING
    });
    Ok(fmt)
}

unsafe fn fill_round(
    rt: &ID2D1HwndRenderTarget,
    r: D2D_RECT_F,
    radius: f32,
    fill: &ID2D1SolidColorBrush,
    border: Option<&ID2D1SolidColorBrush>,
) {
    let rr = D2D1_ROUNDED_RECT {
        rect: r,
        radiusX: radius,
        radiusY: radius,
    };
    rt.FillRoundedRectangle(&rr, fill);
    if let Some(b) = border {
        rt.DrawRoundedRectangle(&rr, b, 1.0, None);
    }
}

unsafe fn draw_icon_btn(
    rt: &ID2D1HwndRenderTarget,
    fmt: &IDWriteTextFormat,
    r: D2D_RECT_F,
    label: &str,
    bg: &ID2D1SolidColorBrush,
    hover: &ID2D1SolidColorBrush,
    border: &ID2D1SolidColorBrush,
    text: &ID2D1SolidColorBrush,
    is_hover: bool,
) {
    fill_round(rt, r, 6.0, if is_hover { hover } else { bg }, Some(border));
    let wide: Vec<u16> = label.encode_utf16().collect();
    let _ = fmt.SetTextAlignment(windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT_CENTER);
    let tr = rect(r.left, r.top + 4.0, r.right, r.bottom);
    rt.DrawText(&wide, fmt, &tr, text, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
    let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
}

unsafe fn draw_text(
    rt: &ID2D1HwndRenderTarget,
    text: &str,
    fmt: &IDWriteTextFormat,
    r: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
) {
    let wide: Vec<u16> = text.encode_utf16().collect();
    rt.DrawText(
        &wide,
        fmt,
        &r,
        brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );
}

pub fn point_in_rect(x: f32, y: f32, r: &D2D_RECT_F) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}
