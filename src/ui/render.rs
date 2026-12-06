//! Direct2D + DirectWrite renderer and hit-testing for Main, Settings, and Diagnostics views.

use crate::config::{data_dir, AppConfig};
use crate::i18n::{
    app_title, format_clock, percent_remaining_label, remaining_countdown, reset_date_label,
    state_label, tr_en, window_label,
};
use crate::model::{now_epoch, ProviderSnapshot, ProviderState, Snapshot};
use crate::tray_icon::{
    ring_color_rgb, RING_OUTER_RADIUS, RING_THICKNESS, RING_TRACK_ALPHA, RING_TRACK_RGB,
};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN,
    D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Brush, ID2D1Factory, ID2D1HwndRenderTarget,
    ID2D1LinearGradientBrush, ID2D1PathGeometry, ID2D1SolidColorBrush, ID2D1StrokeStyle,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_ROUND,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
    D2D1_SWEEP_DIRECTION_CLOCKWISE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

pub const FLYOUT_WIDTH: f32 = 388.0;
const MAX_FLYOUT_HEIGHT: f32 = 540.0;
const PAD: f32 = 14.0;
const HEADER_BUTTON_SIZE: f32 = 28.0;
const HEADER_BOTTOM: f32 = PAD + HEADER_BUTTON_SIZE + 7.0;
const BODY_TOP: f32 = HEADER_BOTTOM + 5.0;
const CARD_PAD: f32 = 12.0;
const CARD_HEADER: f32 = 32.0;
const CARD_GAP: f32 = 9.0;
const EMPTY_CARD_HEIGHT: f32 = 60.0;
const EMPTY_PROVIDER_ROW: f32 = 28.0;
const QUOTA_ROW: f32 = 35.0;
const RESET_ROW: f32 = 16.0;
const CREDIT_ROW: f32 = 18.0;
const FOOTER_HEIGHT: f32 = 30.0;
const COUNTDOWN_WIDTH: f32 = 158.0;
const SETTINGS_ROW: f32 = 28.0;
const SETTINGS_ROW_STEP: f32 = 32.0;
const SETTINGS_BANNER: f32 = 34.0;
const SETTINGS_SETUP_GAP: f32 = 4.0;
const SETTINGS_TOGGLE_COUNT: usize = 8;
const SETTINGS_CYCLE_COUNT: usize = 4;
const DIAGNOSTIC_CARD: f32 = 70.0;
const DIAGNOSTIC_SYSTEM_CARD: f32 = 46.0;
const ICON_SIDE: u32 = 48;
const ICON_BYTES: [&[u8; (ICON_SIDE * ICON_SIDE * 4) as usize]; 3] = [
    include_bytes!("../../assets/codex.bgra"),
    include_bytes!("../../assets/antigravity.bgra"),
    include_bytes!("../../assets/claude.bgra"),
];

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
    hover: D2D1_COLOR_F,
    border: D2D1_COLOR_F,
    highlight: D2D1_COLOR_F,
    text: D2D1_COLOR_F,
    muted: D2D1_COLOR_F,
    track: D2D1_COLOR_F,
    accent: D2D1_COLOR_F,
    green: D2D1_COLOR_F,
    amber: D2D1_COLOR_F,
    red: D2D1_COLOR_F,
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
            bg: rgba(18, 22, 30, 1.0),
            card: rgba(27, 33, 44, 1.0),
            hover: rgba(38, 46, 60, 1.0),
            border: rgba(45, 54, 69, 1.0),
            highlight: rgba(222, 232, 255, 0.09),
            text: rgba(244, 247, 252, 1.0),
            muted: rgba(166, 177, 197, 1.0),
            track: rgba(202, 215, 240, 0.14),
            accent: rgba(141, 187, 255, 1.0),
            green: rgba(110, 231, 163, 1.0),
            amber: rgba(251, 191, 65, 1.0),
            red: rgba(255, 139, 150, 1.0),
        }
    } else {
        Theme {
            bg: rgba(238, 242, 249, 1.0),
            card: rgba(252, 253, 255, 1.0),
            hover: rgba(228, 237, 249, 1.0),
            border: rgba(211, 220, 234, 1.0),
            highlight: rgba(255, 255, 255, 1.0),
            text: rgba(22, 32, 49, 1.0),
            muted: rgba(81, 96, 120, 1.0),
            track: rgba(89, 111, 144, 0.16),
            accent: rgba(34, 91, 172, 1.0),
            green: rgba(13, 113, 68, 1.0),
            amber: rgba(139, 84, 6, 1.0),
            red: rgba(175, 50, 69, 1.0),
        }
    }
}

struct FrameBrushes {
    theme: Theme,
    card: ID2D1SolidColorBrush,
    hover: ID2D1SolidColorBrush,
    border: ID2D1SolidColorBrush,
    highlight: ID2D1SolidColorBrush,
    text: ID2D1SolidColorBrush,
    muted: ID2D1SolidColorBrush,
    track: ID2D1SolidColorBrush,
    accent: ID2D1SolidColorBrush,
    green: ID2D1SolidColorBrush,
    amber: ID2D1SolidColorBrush,
    red: ID2D1SolidColorBrush,
    tint: ID2D1SolidColorBrush,
}

impl FrameBrushes {
    unsafe fn new(rt: &ID2D1HwndRenderTarget, th: Theme) -> windows::core::Result<Self> {
        let solid = |color| rt.CreateSolidColorBrush(color, None);
        Ok(Self {
            card: solid(&th.card)?,
            hover: solid(&th.hover)?,
            border: solid(&th.border)?,
            highlight: solid(&th.highlight)?,
            text: solid(&th.text)?,
            muted: solid(&th.muted)?,
            track: solid(&th.track)?,
            accent: solid(&th.accent)?,
            green: solid(&th.green)?,
            amber: solid(&th.amber)?,
            red: solid(&th.red)?,
            tint: solid(&th.accent)?,
            theme: th,
        })
    }
}

struct TargetResources {
    rt: ID2D1HwndRenderTarget,
    pixel_size: D2D_SIZE_U,
    provider_icons: [ID2D1Bitmap; 3],
    green_bar: ID2D1LinearGradientBrush,
    amber_bar: ID2D1LinearGradientBrush,
    red_bar: ID2D1LinearGradientBrush,
}

impl TargetResources {
    unsafe fn new(rt: ID2D1HwndRenderTarget, pixel_size: D2D_SIZE_U) -> windows::core::Result<Self> {
        let bitmap = |bytes: &[u8]| {
            rt.CreateBitmap(
                D2D_SIZE_U { width: ICON_SIDE, height: ICON_SIDE },
                Some(bytes.as_ptr().cast()),
                ICON_SIDE * 4,
                &D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                },
            )
        };
        Ok(Self {
            provider_icons: [bitmap(ICON_BYTES[0])?, bitmap(ICON_BYTES[1])?, bitmap(ICON_BYTES[2])?],
            green_bar: gradient(&rt, rgba(94, 234, 212, 1.0), rgba(16, 185, 129, 1.0))?,
            amber_bar: gradient(&rt, rgba(253, 224, 71, 1.0), rgba(245, 158, 11, 1.0))?,
            red_bar: gradient(&rt, rgba(255, 148, 131, 1.0), rgba(244, 63, 94, 1.0))?,
            rt,
            pixel_size,
        })
    }

    unsafe fn draw_provider_icon(&self, id: &str, x: f32, y: f32) {
        let index = match id {
            "codex" => 0,
            "antigravity" => 1,
            "claude" => 2,
            _ => return,
        };
        self.rt.DrawBitmap(
            &self.provider_icons[index],
            Some(&rect(x, y, x + 22.0, y + 22.0)),
            1.0,
            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            None,
        );
    }
}

pub struct Renderer {
    d2d_factory: ID2D1Factory,
    dwrite_factory: IDWriteFactory,
    target: Option<TargetResources>,
    ring_stroke: ID2D1StrokeStyle,
    fmt_title: IDWriteTextFormat,
    fmt_bold: IDWriteTextFormat,
    fmt_body: IDWriteTextFormat,
    fmt_small: IDWriteTextFormat,
    fmt_right: IDWriteTextFormat,
    fmt_countdown: IDWriteTextFormat,
    fmt_pill: IDWriteTextFormat,
    fmt_button: IDWriteTextFormat,
    fmt_icons: IDWriteTextFormat,
}

impl Renderer {
    pub fn new() -> windows::core::Result<Self> {
        unsafe {
            let d2d_factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite_factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let ring_stroke = d2d_factory.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    miterLimit: 10.0,
                    ..Default::default()
                },
                None,
            )?;
            let text = |size, weight, align| make_format(&dwrite_factory, w!("Segoe UI"), size, weight, align);
            let fmt_title = text(16.5, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?;
            let fmt_bold = text(13.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?;
            let fmt_body = text(12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?;
            let fmt_small = text(10.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?;
            let fmt_right = text(12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_TRAILING)?;
            let fmt_countdown = text(10.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING)?;
            let fmt_pill = text(10.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER)?;
            let fmt_button = text(12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER)?;
            let fmt_icons = make_format(
                &dwrite_factory, w!("Segoe Fluent Icons"), 13.0, DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?;
            for fmt in [&fmt_title, &fmt_bold, &fmt_pill, &fmt_button, &fmt_icons] {
                fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            }
            for fmt in [&fmt_body, &fmt_small] {
                fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
            }
            Ok(Self {
                d2d_factory,
                dwrite_factory,
                target: None,
                ring_stroke,
                fmt_title,
                fmt_bold,
                fmt_body,
                fmt_small,
                fmt_right,
                fmt_countdown,
                fmt_pill,
                fmt_button,
                fmt_icons,
            })
        }
    }

    fn ensure_target(&mut self, hwnd: HWND, size: D2D_SIZE_U, dpi: f32) -> windows::core::Result<()> {
        unsafe {
            if let Some(resources) = &mut self.target {
                let rt = &resources.rt;
                rt.SetDpi(dpi, dpi);
                if resources.pixel_size != size {
                    rt.Resize(&size)?;
                    resources.pixel_size = size;
                }
            } else {
                let props = D2D1_RENDER_TARGET_PROPERTIES { dpiX: dpi, dpiY: dpi, ..Default::default() };
                let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                    hwnd,
                    pixelSize: size,
                    presentOptions: D2D1_PRESENT_OPTIONS_NONE,
                };
                let rt = self.d2d_factory.CreateHwndRenderTarget(&props, &hwnd_props)?;
                self.target = Some(TargetResources::new(rt, size)?);
            }
        }
        Ok(())
    }

    pub fn measure_height(ui: &mut UiState) -> f32 {
        let body = match ui.view {
            ViewMode::Main => {
                let visible = visible_providers(&ui.snapshot, &ui.config);
                let cards = if visible.is_empty() {
                    EMPTY_CARD_HEIGHT + CARD_GAP
                } else {
                    visible.iter().map(|p| provider_card_height(p, &ui.config) + CARD_GAP).sum()
                };
                cards + FOOTER_HEIGHT
            }
            ViewMode::Settings => {
                let banner = if ui.status_banner.is_some() { SETTINGS_BANNER } else { 0.0 };
                banner
                    + (SETTINGS_TOGGLE_COUNT + SETTINGS_CYCLE_COUNT) as f32 * SETTINGS_ROW_STEP
                    + SETTINGS_SETUP_GAP + SETTINGS_ROW
            }
            ViewMode::Diagnostics => {
                ui.snapshot.providers.len() as f32 * (DIAGNOSTIC_CARD + CARD_GAP)
                    + DIAGNOSTIC_SYSTEM_CARD
            }
        };
        ui.content_height = BODY_TOP + body + PAD;
        ui.content_height.clamp(180.0, MAX_FLYOUT_HEIGHT)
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

    fn draw_frame(&self, target: &TargetResources, ui: &mut UiState, width: f32) -> windows::core::Result<()> {
        let rt = &target.rt;
        ui.hit_regions.clear();
        unsafe {
            let b = FrameBrushes::new(rt, theme(ui.dark_mode))?;
            let remaining = super::ring_remaining(&ui.snapshot, &ui.config);
            let sweep = remaining.unwrap_or(100);
            let gauge = ellipse(PAD + 11.0, PAD + 14.0, 22.0 * (RING_OUTER_RADIUS - RING_THICKNESS * 0.5));
            let arc = self.ring_arc(&gauge, sweep)?;
            rt.BeginDraw();
            rt.Clear(Some(&b.theme.bg));

            let (r, g, blue) = RING_TRACK_RGB;
            let stroke = 22.0 * RING_THICKNESS;
            b.tint.SetColor(&rgba(r, g, blue, RING_TRACK_ALPHA));
            rt.DrawEllipse(&gauge, &b.tint, stroke, None);
            let (r, g, blue) = ring_color_rgb(remaining, ui.config.warning_threshold);
            b.tint.SetColor(&rgba(r, g, blue, 1.0));
            if let Some(arc) = arc {
                rt.DrawGeometry(&arc, &b.tint, stroke, &self.ring_stroke);
            } else if sweep == 100 {
                rt.DrawEllipse(&gauge, &b.tint, stroke, None);
            }
            self.draw_header(rt, ui, width, &b);

            let first_body_hit = ui.hit_regions.len();
            let viewport = ui.viewport_height;
            if viewport > HEADER_BOTTOM {
                rt.PushAxisAlignedClip(
                    &rect(0.0, HEADER_BOTTOM, width, viewport),
                    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                );
                let mut y = BODY_TOP - ui.scroll_y;
                let right = width - PAD;
                match ui.view {
                    ViewMode::Main => self.draw_main(target, ui, &b, right, &mut y),
                    ViewMode::Settings => self.draw_settings(rt, ui, &b, right, &mut y),
                    ViewMode::Diagnostics => self.draw_diagnostics(target, ui, &b, right, &mut y),
                }
                debug_assert!((y + ui.scroll_y + PAD - ui.content_height).abs() < 0.02);
                rt.PopAxisAlignedClip();
                for hit in &mut ui.hit_regions[first_body_hit..] {
                    hit.rect.top = hit.rect.top.max(HEADER_BOTTOM);
                    hit.rect.bottom = hit.rect.bottom.min(viewport);
                }
            }
            rt.EndDraw(None, None)
        }
    }

    unsafe fn ring_arc(&self, gauge: &D2D1_ELLIPSE, remaining: u8) -> windows::core::Result<Option<ID2D1PathGeometry>> {
        if remaining == 0 || remaining >= 100 {
            return Ok(None);
        }
        let path = self.d2d_factory.CreatePathGeometry()?;
        let sink = path.Open()?;
        let center = gauge.point;
        let radius = gauge.radiusX;
        let mut start = center;
        start.Y -= radius;
        let (sin, cos) = (remaining as f32 * std::f32::consts::TAU / 100.0).sin_cos();
        let mut end = center;
        end.X += radius * sin;
        end.Y -= radius * cos;
        sink.BeginFigure(start, D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddArc(&D2D1_ARC_SEGMENT {
            point: end,
            size: D2D_SIZE_F { width: radius, height: radius },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: if remaining > 50 { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL },
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        sink.Close()?;
        Ok(Some(path))
    }

    unsafe fn draw_header(&self, rt: &ID2D1HwndRenderTarget, ui: &mut UiState, width: f32, b: &FrameBrushes) {
        let en = ui.config.is_english();
        let (title, buttons): (&str, &[(&str, HitAction)]) = match ui.view {
            ViewMode::Main => (app_title(en), &[
                ("\u{E72C}", HitAction::Refresh),
                ("\u{E946}", HitAction::OpenDiagnostics),
                ("\u{E713}", HitAction::OpenSettings),
            ]),
            ViewMode::Settings => (tr_en(en, "Ayarlar", "Settings"), &[("\u{E72B}", HitAction::BackToMain)]),
            ViewMode::Diagnostics => (tr_en(en, "Tanı", "Diagnostics"), &[("\u{E72B}", HitAction::BackToMain)]),
        };
        let step = HEADER_BUTTON_SIZE + 6.0;
        let x = width - PAD + 6.0 - step * buttons.len() as f32;
        draw_text(rt, title, &self.fmt_title, rect(PAD + 32.0, PAD, x - 8.0, PAD + HEADER_BUTTON_SIZE), &b.text);
        for (i, (glyph, action)) in buttons.iter().enumerate() {
            let left = x + i as f32 * step;
            let bounds = rect(left, PAD, left + HEADER_BUTTON_SIZE, PAD + HEADER_BUTTON_SIZE);
            let ink = if ui.loading && *action == HitAction::Refresh { &b.accent } else { &b.text };
            draw_button(rt, &self.fmt_icons, bounds, glyph, b, ink, ui.hover_index == Some(ui.hit_regions.len()));
            ui.hit_regions.push(HitRegion { rect: bounds, action: action.clone() });
        }
    }

    unsafe fn draw_main(&self, target: &TargetResources, ui: &UiState, b: &FrameBrushes, right: f32, y: &mut f32) {
        let rt = &target.rt;
        let en = ui.config.is_english();
        let now = now_epoch();
        let visible = visible_providers(&ui.snapshot, &ui.config);
        if visible.is_empty() {
            draw_card(rt, rect(PAD, *y, right, *y + EMPTY_CARD_HEIGHT), b);
            let msg = if ui.loading {
                tr_en(en, "Limitler okunuyor…", "Loading quotas…")
            } else {
                tr_en(en, "Gösterilecek veri yok. Ayarlardan servis seç.", "No data to show. Enable services in Settings.")
            };
            draw_text(rt, msg, &self.fmt_body, rect(PAD + CARD_PAD, *y + 18.0, right - CARD_PAD, *y + 48.0), &b.muted);
            *y += EMPTY_CARD_HEIGHT + CARD_GAP;
        }
        for p in visible {
            let height = provider_card_height(p, &ui.config);
            let card = rect(PAD, *y, right, *y + height);
            draw_card(rt, card, b);
            self.draw_provider(target, ui, p, b, card, now);
            *y += height + CARD_GAP;
        }

        rt.FillRectangle(&rect(PAD, *y + 1.0, right, *y + 2.0), &b.border);
        let caption = if ui.snapshot.updated_at > 0 {
            format!("{}: {}", tr_en(en, "Son kontrol", "Last check"), format_clock(ui.snapshot.updated_at))
        } else {
            tr_en(en, "Henüz yenilenmedi", "Not refreshed yet").to_string()
        };
        let (dot, color) = if ui.loading {
            (&b.amber, b.theme.amber)
        } else if ui.snapshot.updated_at > 0 {
            (&b.green, b.theme.green)
        } else {
            (&b.muted, b.theme.muted)
        };
        draw_dot(rt, b, PAD + 5.0, *y + 18.0, dot, color);
        draw_text(rt, &caption, &self.fmt_small, rect(PAD + 16.0, *y + 11.0, right, *y + FOOTER_HEIGHT), &b.muted);
        *y += FOOTER_HEIGHT;
    }

    unsafe fn draw_provider(
        &self, target: &TargetResources, ui: &UiState, p: &ProviderSnapshot,
        b: &FrameBrushes, card: D2D_RECT_F, now: i64,
    ) {
        let rt = &target.rt;
        let en = ui.config.is_english();
        let left = card.left + CARD_PAD;
        let right = card.right - CARD_PAD;
        let top = card.top + CARD_PAD;
        target.draw_provider_icon(&p.id, left, top);

        let status = state_label(en, p.state);
        let (state, color) = match p.state {
            ProviderState::Ok => (&b.green, b.theme.green),
            ProviderState::Stale => (&b.amber, b.theme.amber),
            ProviderState::Error | ProviderState::CliMissing => (&b.red, b.theme.red),
            ProviderState::Unavailable => (&b.muted, b.theme.muted),
        };
        let status_width = self.text_width(status, &self.fmt_pill) + 28.0;
        let st = rect(right - status_width, top + 1.0, right, top + 21.0);
        draw_pill(rt, st, b, color);
        draw_dot(rt, b, st.left + 11.0, top + 11.0, state, color);
        draw_text(rt, status, &self.fmt_pill, rect(st.left + 19.0, st.top, st.right - 7.0, st.bottom), state);

        let name_x = left + 31.0;
        let mut name_right = st.left - 8.0;
        if let Some(plan) = p.plan_type.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let plan = plan.to_uppercase();
            let badge_width = (self.text_width(&plan, &self.fmt_pill) + 14.0).clamp(38.0, 112.0);
            let badge_x = (name_x + self.text_width(&p.name, &self.fmt_bold) + 9.0)
                .min(name_right - badge_width);
            if badge_x >= name_x + 30.0 {
                let badge = rect(badge_x, top + 2.0, badge_x + badge_width, top + 20.0);
                draw_pill(rt, badge, b, b.theme.accent);
                draw_text(rt, &plan, &self.fmt_pill, badge, &b.accent);
                name_right = badge_x - 8.0;
            }
        }
        draw_text(rt, &p.name, &self.fmt_bold, rect(name_x, top, name_right, top + 22.0), &b.text);

        let mut y = top + CARD_HEADER;
        if p.windows.is_empty() {
            draw_text(rt, &p.message, &self.fmt_body, rect(left, y, right, y + EMPTY_PROVIDER_ROW), &b.muted);
            y += EMPTY_PROVIDER_ROW;
        }
        for w in &p.windows {
            let remaining = 100u8.saturating_sub(w.used_percent);
            let threshold = ui.config.warning_threshold.clamp(1, 90);
            let (ink, bar) = if remaining <= threshold {
                (&b.red, &target.red_bar)
            } else if remaining <= threshold.saturating_add(20) {
                (&b.amber, &target.amber_bar)
            } else {
                (&b.green, &target.green_bar)
            };

            let label_x = right - 76.0;
            draw_text(rt, &window_label(en, &w.name), &self.fmt_body, rect(left, y, label_x - 6.0, y + 18.0), &b.text);
            draw_text(rt, &percent_remaining_label(en, remaining), &self.fmt_right, rect(label_x, y, right, y + 18.0), ink);

            let track = rect(left, y + 20.0, right, y + 27.0);
            fill_round(rt, track, 3.5, &b.track, None);
            if remaining > 0 {
                let filled = rect(left, track.top, left + (right - left) * f32::from(remaining) / 100.0, track.bottom);
                let mut points = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES::default();
                points.startPoint.X = filled.left;
                points.endPoint.X = filled.right;
                bar.SetStartPoint(points.startPoint);
                bar.SetEndPoint(points.endPoint);
                fill_round(rt, filled, 3.5_f32.min((filled.right - filled.left) * 0.5), bar, None);
            }

            if let Some(ts) = w.resets_at.filter(|_| ui.config.show_reset_time) {
                let reset_y = y + 31.0;
                let countdown_x = right - COUNTDOWN_WIDTH;
                let left_text = format!("{}{}", tr_en(en, "Yenilenme: ", "Resets: "), reset_date_label(en, ts));
                draw_text(rt, &left_text, &self.fmt_small, rect(left, reset_y, countdown_x - 8.0, reset_y + RESET_ROW), &b.muted);
                draw_text(rt, &remaining_countdown(en, ts, now), &self.fmt_countdown, rect(countdown_x, reset_y, right, reset_y + RESET_ROW), &b.muted);
                y += RESET_ROW;
            }
            y += QUOTA_ROW;
        }

        if let Some(credits) = visible_credits(p, &ui.config) {
            let label = if en {
                format!("{credits} reset credit(s) available")
            } else {
                format!("{credits} yenileme hakkı var")
            };
            draw_text(rt, &label, &self.fmt_small, rect(left, y, right, y + CREDIT_ROW), &b.accent);
            y += CREDIT_ROW;
        }
        debug_assert!((y + CARD_PAD - card.bottom).abs() < 0.02);
    }

    unsafe fn draw_settings(&self, rt: &ID2D1HwndRenderTarget, ui: &mut UiState, b: &FrameBrushes, right: f32, y: &mut f32) {
        let en = ui.config.is_english();
        if let Some(banner) = &ui.status_banner {
            let bounds = rect(PAD, *y, right, *y + SETTINGS_ROW);
            draw_pill(rt, bounds, b, b.theme.accent);
            draw_text(rt, banner, &self.fmt_small, rect(PAD + 10.0, *y + 6.0, right - 10.0, *y + 24.0), &b.text);
            *y += SETTINGS_BANNER;
        }
        let cfg = &ui.config;
        let toggles: [(_, _, _); SETTINGS_TOGGLE_COUNT] = [
            ("Codex", cfg.show_codex, HitAction::ToggleShowCodex),
            ("Claude Code", cfg.show_claude, HitAction::ToggleShowClaude),
            ("Antigravity", cfg.show_antigravity, HitAction::ToggleShowAntigravity),
            (tr_en(en, "Verisiz servisleri gizle", "Hide unavailable services"), cfg.hide_unavailable, HitAction::ToggleHideUnavailable),
            (tr_en(en, "Yenilenme zamanını göster", "Show reset time"), cfg.show_reset_time, HitAction::ToggleShowResetTime),
            (tr_en(en, "Codex haklarını göster", "Show Codex credits"), cfg.show_credits, HitAction::ToggleShowCredits),
            (tr_en(en, "Uyarı bildirimleri", "Low-quota alerts"), cfg.notify_on_low_quota, HitAction::ToggleLowQuotaAlerts),
            (tr_en(en, "Windows ile başlat", "Start with Windows"), cfg.start_with_windows, HitAction::ToggleStartup),
        ];
        let cycles: [(_, _, _); SETTINGS_CYCLE_COUNT] = [
            (tr_en(en, "Halka servisi", "Ring service"), cfg.ring_provider.clone(), HitAction::CycleRingProvider),
            (tr_en(en, "Yenileme aralığı", "Refresh interval"), format!("{} {}", cfg.refresh_minutes, tr_en(en, "dk", "min")), HitAction::CycleRefreshInterval),
            (tr_en(en, "Uyarı eşiği", "Warning threshold"), if en { format!("{}%", cfg.warning_threshold) } else { format!("%{}", cfg.warning_threshold) }, HitAction::CycleThreshold),
            (tr_en(en, "Dil / Language", "Language"), tr_en(en, "Türkçe", "English").to_string(), HitAction::ToggleLanguage),
        ];

        for (label, on, action) in toggles {
            let row = settings_row(rt, ui, b, right, *y, action);
            draw_text(rt, label, &self.fmt_body, rect(PAD + 10.0, *y + 6.0, right - 52.0, row.bottom), &b.text);
            let switch = rect(right - 42.0, *y + 6.0, right - 10.0, *y + 22.0);
            fill_round(rt, switch, 8.0, if on { &b.accent } else { &b.track }, None);
            let knob_x = if on { switch.right - 8.0 } else { switch.left + 8.0 };
            let knob = ellipse(knob_x, *y + 14.0, 5.5);
            b.tint.SetColor(&rgba(251, 253, 255, 1.0));
            rt.FillEllipse(&knob, &b.tint);
            *y += SETTINGS_ROW_STEP;
        }
        for (label, value, action) in cycles {
            let row = settings_row(rt, ui, b, right, *y, action);
            draw_text(rt, label, &self.fmt_body, rect(PAD + 10.0, *y + 6.0, right - 110.0, row.bottom), &b.text);
            draw_text(rt, &value, &self.fmt_right, rect(right - 110.0, *y + 6.0, right - 10.0, row.bottom), &b.accent);
            *y += SETTINGS_ROW_STEP;
        }

        *y += SETTINGS_SETUP_GAP;
        let mid = (PAD + right) * 0.5;
        let setup = [
            (rect(PAD, *y, mid - 4.0, *y + SETTINGS_ROW), tr_en(en, "Claude Bağla", "Connect Claude"), HitAction::SetupClaude),
            (rect(mid + 4.0, *y, right, *y + SETTINGS_ROW), tr_en(en, "Antigravity Bağla", "Connect Antigravity"), HitAction::SetupAntigravity),
        ];
        for (bounds, label, action) in setup {
            draw_button(rt, &self.fmt_button, bounds, label, b, &b.text, ui.hover_index == Some(ui.hit_regions.len()));
            ui.hit_regions.push(HitRegion { rect: bounds, action });
        }
        *y += SETTINGS_ROW;
    }

    unsafe fn draw_diagnostics(&self, target: &TargetResources, ui: &UiState, b: &FrameBrushes, right: f32, y: &mut f32) {
        let rt = &target.rt;
        let en = ui.config.is_english();
        let left = PAD + CARD_PAD;
        let right_text = right - CARD_PAD;
        for p in &ui.snapshot.providers {
            draw_card(rt, rect(PAD, *y, right, *y + DIAGNOSTIC_CARD), b);
            target.draw_provider_icon(&p.id, left, *y + 8.0);
            let latency = p.last_latency_ms.map(|ms| format!("{ms} ms")).unwrap_or_else(|| "-".into());
            let header = format!("{} · {} ({latency})", p.name, state_label(en, p.state));
            draw_text(rt, &header, &self.fmt_bold, rect(left + 31.0, *y + 8.0, right_text, *y + 30.0), &b.text);
            draw_text(rt, p.binary_path.as_deref().unwrap_or("-"), &self.fmt_small, rect(left, *y + 33.0, right_text, *y + 47.0), &b.muted);
            let detail = p.last_error.as_deref().unwrap_or(if p.message.is_empty() { "OK" } else { &p.message });
            let ink = if p.last_error.is_some() { &b.amber } else { &b.muted };
            draw_text(rt, detail, &self.fmt_small, rect(left, *y + 49.0, right_text, *y + 65.0), ink);
            *y += DIAGNOSTIC_CARD + CARD_GAP;
        }

        draw_card(rt, rect(PAD, *y, right, *y + DIAGNOSTIC_SYSTEM_CARD), b);
        let ram = format!("RAM · {:.1} MB", ui.working_set_mb);
        let path = data_dir();
        draw_text(rt, &ram, &self.fmt_bold, rect(left, *y + 5.0, right_text, *y + 24.0), &b.text);
        draw_text(rt, &path.to_string_lossy(), &self.fmt_small, rect(left, *y + 25.0, right_text, *y + 42.0), &b.muted);
        *y += DIAGNOSTIC_SYSTEM_CARD;
    }

    unsafe fn text_width(&self, text: &str, fmt: &IDWriteTextFormat) -> f32 {
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut metrics = DWRITE_TEXT_METRICS::default();
        self.dwrite_factory.CreateTextLayout(&wide, fmt, FLYOUT_WIDTH, 24.0)
            .and_then(|layout| layout.GetMetrics(&mut metrics))
            .ok();
        metrics.width.ceil()
    }
}

fn visible_credits(provider: &ProviderSnapshot, config: &AppConfig) -> Option<u32> {
    provider.reset_credits.filter(|credits| config.show_credits && provider.id == "codex" && *credits > 0)
}

fn provider_card_height(provider: &ProviderSnapshot, config: &AppConfig) -> f32 {
    let body = if provider.windows.is_empty() {
        EMPTY_PROVIDER_ROW
    } else {
        let resets = if config.show_reset_time {
            provider.windows.iter().filter(|window| window.resets_at.is_some()).count()
        } else {
            0
        };
        provider.windows.len() as f32 * QUOTA_ROW + resets as f32 * RESET_ROW
    };
    let credits = if visible_credits(provider, config).is_some() { CREDIT_ROW } else { 0.0 };
    CARD_PAD * 2.0 + CARD_HEADER + body + credits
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
    family: PCWSTR,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
    align: DWRITE_TEXT_ALIGNMENT,
) -> windows::core::Result<IDWriteTextFormat> {
    let fmt = factory.CreateTextFormat(
        family,
        None,
        weight,
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        size,
        w!(""),
    )?;
    fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
    fmt.SetTextAlignment(align)?;
    Ok(fmt)
}

unsafe fn gradient(
    rt: &ID2D1HwndRenderTarget,
    start: D2D1_COLOR_F,
    end: D2D1_COLOR_F,
) -> windows::core::Result<ID2D1LinearGradientBrush> {
    let stops = rt.CreateGradientStopCollection(
        &[
            D2D1_GRADIENT_STOP { position: 0.0, color: start },
            D2D1_GRADIENT_STOP { position: 1.0, color: end },
        ],
        D2D1_GAMMA_2_2,
        D2D1_EXTEND_MODE_CLAMP,
    )?;
    let mut props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES::default();
    props.endPoint.X = 1.0;
    rt.CreateLinearGradientBrush(&props, None, &stops)
}

fn ellipse(x: f32, y: f32, radius: f32) -> D2D1_ELLIPSE {
    let mut shape = D2D1_ELLIPSE { radiusX: radius, radiusY: radius, ..Default::default() };
    shape.point.X = x;
    shape.point.Y = y;
    shape
}

unsafe fn fill_round(
    rt: &ID2D1HwndRenderTarget,
    r: D2D_RECT_F,
    radius: f32,
    fill: &ID2D1Brush,
    border: Option<&ID2D1SolidColorBrush>,
) {
    let rr = D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius };
    rt.FillRoundedRectangle(&rr, fill);
    if let Some(b) = border {
        rt.DrawRoundedRectangle(&rr, b, 1.0, None);
    }
}

unsafe fn draw_card(rt: &ID2D1HwndRenderTarget, bounds: D2D_RECT_F, b: &FrameBrushes) {
    fill_round(rt, bounds, 12.0, &b.card, Some(&b.border));
    let highlight = rect(bounds.left + 11.0, bounds.top + 1.0, bounds.right - 11.0, bounds.top + 2.0);
    fill_round(rt, highlight, 0.5, &b.highlight, None);
}

unsafe fn draw_pill(rt: &ID2D1HwndRenderTarget, r: D2D_RECT_F, b: &FrameBrushes, color: D2D1_COLOR_F) {
    b.tint.SetColor(&D2D1_COLOR_F { a: 0.13, ..color });
    fill_round(rt, r, (r.bottom - r.top) * 0.5, &b.tint, None);
}

unsafe fn draw_dot(
    rt: &ID2D1HwndRenderTarget, b: &FrameBrushes, x: f32, y: f32,
    ink: &ID2D1SolidColorBrush, color: D2D1_COLOR_F,
) {
    b.tint.SetColor(&D2D1_COLOR_F { a: 0.19, ..color });
    rt.FillEllipse(&ellipse(x, y, 4.5), &b.tint);
    rt.FillEllipse(&ellipse(x, y, 2.5), ink);
}

unsafe fn draw_button(
    rt: &ID2D1HwndRenderTarget,
    fmt: &IDWriteTextFormat,
    r: D2D_RECT_F,
    label: &str,
    b: &FrameBrushes,
    text: &ID2D1SolidColorBrush,
    hovered: bool,
) {
    let bg = if hovered { &b.hover } else { &b.card };
    fill_round(rt, r, 8.0, bg, Some(&b.border));
    draw_text(rt, label, fmt, r, text);
}

unsafe fn settings_row(
    rt: &ID2D1HwndRenderTarget,
    ui: &mut UiState,
    b: &FrameBrushes,
    right: f32,
    y: f32,
    action: HitAction,
) -> D2D_RECT_F {
    let row = rect(PAD, y, right, y + SETTINGS_ROW);
    let hovered = ui.hover_index == Some(ui.hit_regions.len());
    fill_round(rt, row, 7.0, if hovered { &b.hover } else { &b.card }, Some(&b.border));
    ui.hit_regions.push(HitRegion { rect: row, action });
    row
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
