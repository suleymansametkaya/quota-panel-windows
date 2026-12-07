//! Direct2D + DirectWrite renderer and hit-testing for Main, Settings, and Diagnostics views.

use crate::config::{data_dir, AppConfig};
use crate::i18n::{
    app_title, percent_remaining_label, remaining_countdown, reset_date_label, state_label, tr_en,
    window_label,
};
use crate::model::{now_epoch, ProviderSnapshot, Snapshot};
use std::ffi::c_void;
use windows::core::{s, w, Error, Interface, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, D2DERR_RECREATE_TARGET, HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Factory, ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_FACTORY_OPTIONS, D2D1_FACTORY_TYPE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

pub const FLYOUT_WIDTH: f32 = 372.0;
const MAX_FLYOUT_HEIGHT: f32 = 540.0;
const PAD: f32 = 22.0;
const HEADER_BUTTON_SIZE: f32 = 28.0;
const HEADER_BOTTOM: f32 = PAD + HEADER_BUTTON_SIZE + 7.0;
const BODY_TOP: f32 = HEADER_BOTTOM + 5.0;
const PROVIDER_HEADER: f32 = 22.0;
const SECTION_GAP: f32 = 16.0;
const EMPTY_PROVIDER_ROW: f32 = 34.0;
const QUOTA_LINE: f32 = 18.0;
const BAR_HEIGHT: f32 = 5.0;
const RESET_ROW: f32 = 16.0;
const QUOTA_ROW: f32 = QUOTA_LINE + BAR_HEIGHT + 5.0;
const CREDIT_ROW: f32 = 16.0;
const COUNTDOWN_WIDTH: f32 = 152.0;
const PERCENT_WIDTH: f32 = 94.0;
const COLUMN_GAP: f32 = 6.0;
const SETTINGS_ROW: f32 = 30.0;
const SETTINGS_BANNER: f32 = 38.0;
const SETTINGS_TOGGLE_COUNT: usize = 8;
const SETTINGS_CYCLE_COUNT: usize = 4;
const DIAGNOSTIC_PROVIDER: f32 = 57.0;
const DIAGNOSTIC_SYSTEM: f32 = 39.0;
const FLYOUT_CORNER_RADIUS: f32 = 8.0;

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
    pub fn new(config: AppConfig, snapshot: Snapshot) -> Self {
        Self {
            view: ViewMode::Main,
            snapshot,
            config,
            loading: true,
            dark_mode: true,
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
    backdrop: D2D1_COLOR_F,
    border: D2D1_COLOR_F,
    hover: D2D1_COLOR_F,
    divider: D2D1_COLOR_F,
    text: D2D1_COLOR_F,
    muted: D2D1_COLOR_F,
    secondary: D2D1_COLOR_F,
    track: D2D1_COLOR_F,
    accent: D2D1_COLOR_F,
    knob: D2D1_COLOR_F,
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
            backdrop: rgba(24, 24, 24, 0.52),
            border: rgba(255, 255, 255, 0.08),
            hover: rgba(255, 255, 255, 0.10),
            divider: rgba(255, 255, 255, 0.12),
            text: rgba(248, 248, 248, 1.0),
            muted: rgba(166, 166, 166, 1.0),
            secondary: rgba(194, 194, 194, 1.0),
            track: rgba(255, 255, 255, 0.18),
            accent: rgba(116, 213, 187, 1.0),
            knob: rgba(248, 248, 248, 1.0),
        }
    } else {
        Theme {
            backdrop: rgba(246, 246, 246, 0.62),
            border: rgba(0, 0, 0, 0.08),
            hover: rgba(0, 0, 0, 0.08),
            divider: rgba(0, 0, 0, 0.10),
            text: rgba(29, 29, 29, 1.0),
            muted: rgba(102, 102, 102, 1.0),
            secondary: rgba(76, 76, 76, 1.0),
            track: rgba(0, 0, 0, 0.14),
            accent: rgba(34, 115, 94, 1.0),
            knob: rgba(255, 255, 255, 1.0),
        }
    }
}

struct FrameBrushes {
    border: ID2D1SolidColorBrush,
    hover: ID2D1SolidColorBrush,
    divider: ID2D1SolidColorBrush,
    text: ID2D1SolidColorBrush,
    muted: ID2D1SolidColorBrush,
    secondary: ID2D1SolidColorBrush,
    track: ID2D1SolidColorBrush,
    accent: ID2D1SolidColorBrush,
    knob: ID2D1SolidColorBrush,
    green: ID2D1SolidColorBrush,
    amber: ID2D1SolidColorBrush,
    red: ID2D1SolidColorBrush,
}

impl FrameBrushes {
    unsafe fn new(rt: &ID2D1HwndRenderTarget, th: &Theme) -> windows::core::Result<Self> {
        let solid = |color| rt.CreateSolidColorBrush(color, None);
        Ok(Self {
            border: solid(&th.border)?,
            hover: solid(&th.hover)?,
            divider: solid(&th.divider)?,
            text: solid(&th.text)?,
            muted: solid(&th.muted)?,
            secondary: solid(&th.secondary)?,
            track: solid(&th.track)?,
            accent: solid(&th.accent)?,
            knob: solid(&th.knob)?,
            green: solid(&rgba(116, 213, 187, 1.0))?,
            amber: solid(&rgba(240, 184, 109, 1.0))?,
            red: solid(&rgba(239, 120, 120, 1.0))?,
        })
    }
}

struct TargetResources {
    rt: ID2D1HwndRenderTarget,
    pixel_size: D2D_SIZE_U,
}

struct GraphicsModule(HMODULE);

impl GraphicsModule {
    fn load(name: PCWSTR) -> windows::core::Result<Self> {
        unsafe { LoadLibraryExW(name, None, LOAD_LIBRARY_SEARCH_SYSTEM32).map(Self) }
    }

    unsafe fn create_d2d_factory(&self) -> windows::core::Result<ID2D1Factory> {
        let address = GetProcAddress(self.0, s!("D2D1CreateFactory")).ok_or_else(Error::from_thread)?;
        let create: unsafe extern "system" fn(
            D2D1_FACTORY_TYPE,
            *const GUID,
            *const D2D1_FACTORY_OPTIONS,
            *mut *mut c_void,
        ) -> HRESULT = std::mem::transmute(address);
        let mut factory = std::ptr::null_mut();
        create(
            D2D1_FACTORY_TYPE_SINGLE_THREADED,
            &ID2D1Factory::IID,
            std::ptr::null(),
            &mut factory,
        )
        .ok()?;
        Ok(ID2D1Factory::from_raw(factory))
    }

    unsafe fn create_dwrite_factory(&self) -> windows::core::Result<IDWriteFactory> {
        let address = GetProcAddress(self.0, s!("DWriteCreateFactory")).ok_or_else(Error::from_thread)?;
        let create: unsafe extern "system" fn(
            DWRITE_FACTORY_TYPE,
            *const GUID,
            *mut *mut c_void,
        ) -> HRESULT = std::mem::transmute(address);
        let mut factory = std::ptr::null_mut();
        create(DWRITE_FACTORY_TYPE_SHARED, &IDWriteFactory::IID, &mut factory).ok()?;
        Ok(IDWriteFactory::from_raw(factory))
    }
}

impl Drop for GraphicsModule {
    fn drop(&mut self) {
        let _ = unsafe { FreeLibrary(self.0) };
    }
}

pub struct Renderer {
    d2d_factory: ID2D1Factory,
    target: Option<TargetResources>,
    fmt_title: IDWriteTextFormat,
    fmt_bold: IDWriteTextFormat,
    fmt_body: IDWriteTextFormat,
    fmt_quota: IDWriteTextFormat,
    fmt_small: IDWriteTextFormat,
    fmt_right: IDWriteTextFormat,
    fmt_countdown: IDWriteTextFormat,
    fmt_button: IDWriteTextFormat,
    fmt_icons: IDWriteTextFormat,
    // Fields drop in order, so the modules outlive all COM interfaces above.
    _d2d_module: GraphicsModule,
    _dwrite_module: GraphicsModule,
}

impl Renderer {
    pub fn new() -> windows::core::Result<Self> {
        unsafe {
            // Static imports would make the Windows loader load both DLLs at startup.
            let d2d_module = GraphicsModule::load(w!("d2d1.dll"))?;
            let dwrite_module = GraphicsModule::load(w!("dwrite.dll"))?;
            let d2d_factory = d2d_module.create_d2d_factory()?;
            let dwrite_factory = dwrite_module.create_dwrite_factory()?;
            let text = |size, weight, align| {
                make_format(&dwrite_factory, w!("Segoe UI"), size, weight, align)
            };
            let fmt_title = text(18.0, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?;
            let fmt_bold = text(14.0, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?;
            let fmt_body = text(
                13.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )?;
            let fmt_quota = text(
                13.0,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )?;
            let fmt_small = text(
                11.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )?;
            let fmt_right = text(
                12.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
            )?;
            let fmt_countdown = text(
                11.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
            )?;
            let fmt_button = text(
                12.0,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?;
            let fmt_icons = make_format(
                &dwrite_factory,
                w!("Segoe Fluent Icons"),
                16.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?;
            for fmt in [&fmt_title, &fmt_bold, &fmt_button, &fmt_icons] {
                fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            }
            for fmt in [&fmt_body, &fmt_small] {
                fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
            }
            Ok(Self {
                d2d_factory,
                target: None,
                fmt_title,
                fmt_bold,
                fmt_body,
                fmt_quota,
                fmt_small,
                fmt_right,
                fmt_countdown,
                fmt_button,
                fmt_icons,
                _d2d_module: d2d_module,
                _dwrite_module: dwrite_module,
            })
        }
    }

    fn ensure_target(
        &mut self,
        hwnd: HWND,
        size: D2D_SIZE_U,
        dpi: f32,
    ) -> windows::core::Result<()> {
        unsafe {
            if let Some(resources) = &mut self.target {
                let rt = &resources.rt;
                rt.SetDpi(dpi, dpi);
                if resources.pixel_size != size {
                    rt.Resize(&size)?;
                    resources.pixel_size = size;
                }
            } else {
                let props = D2D1_RENDER_TARGET_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: dpi,
                    dpiY: dpi,
                    ..Default::default()
                };
                let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                    hwnd,
                    pixelSize: size,
                    presentOptions: D2D1_PRESENT_OPTIONS_NONE,
                };
                let rt = self
                    .d2d_factory
                    .CreateHwndRenderTarget(&props, &hwnd_props)?;
                rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                self.target = Some(TargetResources {
                    rt,
                    pixel_size: size,
                });
            }
        }
        Ok(())
    }

    pub fn measure_height(ui: &mut UiState) -> f32 {
        let body = match ui.view {
            ViewMode::Main => {
                let visible = visible_providers(&ui.snapshot, &ui.config);
                if visible.is_empty() {
                    EMPTY_PROVIDER_ROW
                } else {
                    visible
                        .iter()
                        .map(|p| provider_height(p, &ui.config))
                        .sum::<f32>()
                        + (visible.len() - 1) as f32 * SECTION_GAP
                }
            }
            ViewMode::Settings => {
                let banner = if ui.status_banner.is_some() {
                    SETTINGS_BANNER
                } else {
                    0.0
                };
                banner
                    + (SETTINGS_TOGGLE_COUNT + SETTINGS_CYCLE_COUNT + 2) as f32 * SETTINGS_ROW
                    + SECTION_GAP
            }
            ViewMode::Diagnostics => {
                ui.snapshot.providers.len() as f32 * (DIAGNOSTIC_PROVIDER + SECTION_GAP)
                    + DIAGNOSTIC_SYSTEM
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
                let size = D2D_SIZE_U {
                    width: rc.right as u32,
                    height: rc.bottom as u32,
                };
                let pixel = 96.0 / dpi;
                let width = size.width as f32 * pixel;
                ui.viewport_height = size.height as f32 * pixel;
                ui.scroll_y = ui
                    .scroll_y
                    .min((ui.content_height - ui.viewport_height).max(0.0));

                for _ in 0..2 {
                    let result = self.ensure_target(hwnd, size, dpi).and_then(|()| {
                        self.draw_frame(self.target.as_ref().unwrap(), ui, width, pixel)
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
        target: &TargetResources,
        ui: &mut UiState,
        width: f32,
        pixel: f32,
    ) -> windows::core::Result<()> {
        let rt = &target.rt;
        ui.hit_regions.clear();
        unsafe {
            let theme = theme(ui.dark_mode);
            let b = FrameBrushes::new(rt, &theme)?;
            rt.BeginDraw();
            // Clear takes straight RGBA and premultiplies it for the target.
            rt.Clear(Some(&theme.backdrop));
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
                    ViewMode::Main => self.draw_main(rt, ui, &b, right, &mut y),
                    ViewMode::Settings => self.draw_settings(rt, ui, &b, right, &mut y),
                    ViewMode::Diagnostics => self.draw_diagnostics(rt, ui, &b, right, &mut y),
                }
                debug_assert!((y + ui.scroll_y + PAD - ui.content_height).abs() < 0.02);
                rt.PopAxisAlignedClip();
                for hit in &mut ui.hit_regions[first_body_hit..] {
                    hit.rect.top = hit.rect.top.max(HEADER_BOTTOM);
                    hit.rect.bottom = hit.rect.bottom.min(viewport);
                }
            }
            if width > pixel && viewport > pixel {
                let inset = pixel * 0.5;
                let radius = FLYOUT_CORNER_RADIUS - inset;
                let border = D2D1_ROUNDED_RECT {
                    rect: rect(inset, inset, width - inset, viewport - inset),
                    radiusX: radius,
                    radiusY: radius,
                };
                rt.DrawRoundedRectangle(&border, &b.border, pixel, None);
            }
            rt.EndDraw(None, None)
        }
    }

    unsafe fn draw_header(
        &self,
        rt: &ID2D1HwndRenderTarget,
        ui: &mut UiState,
        width: f32,
        b: &FrameBrushes,
    ) {
        let en = ui.config.is_english();
        let (title, buttons): (&str, &[(&str, HitAction)]) = match ui.view {
            ViewMode::Main => (
                app_title(en),
                &[
                    ("\u{E72C}", HitAction::Refresh),
                    ("\u{E713}", HitAction::OpenSettings),
                ],
            ),
            ViewMode::Settings => (
                tr_en(en, "Ayarlar", "Settings"),
                &[("\u{E72B}", HitAction::BackToMain)],
            ),
            ViewMode::Diagnostics => (
                tr_en(en, "Tanı", "Diagnostics"),
                &[("\u{E72B}", HitAction::BackToMain)],
            ),
        };
        let step = HEADER_BUTTON_SIZE + 6.0;
        let x = width - PAD + 6.0 - step * buttons.len() as f32;
        draw_text(
            rt,
            title,
            &self.fmt_title,
            rect(PAD, PAD, x - 8.0, PAD + HEADER_BUTTON_SIZE),
            &b.text,
        );
        for (i, (glyph, action)) in buttons.iter().enumerate() {
            let left = x + i as f32 * step;
            let bounds = rect(
                left,
                PAD,
                left + HEADER_BUTTON_SIZE,
                PAD + HEADER_BUTTON_SIZE,
            );
            let ink = if ui.loading && *action == HitAction::Refresh {
                &b.accent
            } else {
                &b.text
            };
            draw_button(
                rt,
                &self.fmt_icons,
                bounds,
                glyph,
                b,
                ink,
                HEADER_BUTTON_SIZE * 0.5,
                ui.hover_index == Some(ui.hit_regions.len()),
            );
            ui.hit_regions.push(HitRegion {
                rect: bounds,
                action: action.clone(),
            });
        }
    }

    unsafe fn draw_main(
        &self,
        rt: &ID2D1HwndRenderTarget,
        ui: &UiState,
        b: &FrameBrushes,
        right: f32,
        y: &mut f32,
    ) {
        let en = ui.config.is_english();
        let now = now_epoch();
        let visible = visible_providers(&ui.snapshot, &ui.config);
        if visible.is_empty() {
            let msg = if ui.loading {
                tr_en(en, "Limitler okunuyor…", "Loading quotas…")
            } else {
                tr_en(
                    en,
                    "Gösterilecek veri yok. Ayarlardan servis seç.",
                    "No data to show. Enable services in Settings.",
                )
            };
            draw_text(
                rt,
                msg,
                &self.fmt_body,
                rect(PAD, *y, right, *y + EMPTY_PROVIDER_ROW),
                &b.muted,
            );
            *y += EMPTY_PROVIDER_ROW;
        }
        for (i, provider) in visible.into_iter().enumerate() {
            if i > 0 {
                section_divider(rt, b, right, y);
            }
            self.draw_provider(rt, ui, provider, b, right, y, now);
        }
    }

    unsafe fn draw_provider(
        &self,
        rt: &ID2D1HwndRenderTarget,
        ui: &UiState,
        provider: &ProviderSnapshot,
        b: &FrameBrushes,
        right: f32,
        y: &mut f32,
        now: i64,
    ) {
        let en = ui.config.is_english();
        let percent_x = right - PERCENT_WIDTH;
        let name = if provider.id == "claude" {
            "Claude"
        } else {
            &provider.name
        };
        draw_text(
            rt,
            name,
            &self.fmt_bold,
            rect(PAD, *y, percent_x - COLUMN_GAP, *y + PROVIDER_HEADER),
            &b.text,
        );
        draw_text(
            rt,
            state_label(en, provider.state),
            &self.fmt_countdown,
            rect(percent_x, *y + 4.0, right, *y + PROVIDER_HEADER),
            &b.muted,
        );
        *y += PROVIDER_HEADER;

        if provider.windows.is_empty() {
            draw_text(
                rt,
                &provider.message,
                &self.fmt_body,
                rect(PAD, *y, right, *y + EMPTY_PROVIDER_ROW),
                &b.muted,
            );
            *y += EMPTY_PROVIDER_ROW;
        }
        let threshold = ui.config.warning_threshold.clamp(1, 90);
        for window in &provider.windows {
            let remaining = 100u8.saturating_sub(window.used_percent);
            let ink = if remaining <= threshold {
                &b.red
            } else if remaining <= threshold.saturating_add(20) {
                &b.amber
            } else {
                &b.green
            };

            draw_text(
                rt,
                &window_label(en, &window.name),
                &self.fmt_quota,
                rect(PAD, *y, percent_x - COLUMN_GAP, *y + QUOTA_LINE),
                &b.text,
            );
            draw_text(
                rt,
                &percent_remaining_label(en, remaining),
                &self.fmt_right,
                rect(percent_x, *y + 1.0, right, *y + QUOTA_LINE),
                ink,
            );

            let bar_top = *y + QUOTA_LINE;
            let bar_bottom = bar_top + BAR_HEIGHT;
            let radius = BAR_HEIGHT * 0.5;
            fill_round(rt, rect(PAD, bar_top, right, bar_bottom), radius, &b.track);
            if remaining > 0 {
                let filled_width = (right - PAD) * f32::from(remaining) / 100.0;
                fill_round(
                    rt,
                    rect(PAD, bar_top, PAD + filled_width, bar_bottom),
                    radius.min(filled_width * 0.5),
                    ink,
                );
            }

            if let Some(ts) = window.resets_at.filter(|_| ui.config.show_reset_time) {
                let reset_y = bar_bottom + 2.0;
                let countdown_x = right - COUNTDOWN_WIDTH;
                let date = format!(
                    "{}{}",
                    tr_en(en, "Yenilenme: ", "Resets: "),
                    reset_date_label(en, ts)
                );
                draw_text(
                    rt,
                    &date,
                    &self.fmt_small,
                    rect(PAD, reset_y, countdown_x - COLUMN_GAP, reset_y + RESET_ROW),
                    &b.muted,
                );
                draw_text(
                    rt,
                    &remaining_countdown(en, ts, now),
                    &self.fmt_countdown,
                    rect(countdown_x, reset_y, right, reset_y + RESET_ROW),
                    &b.secondary,
                );
                *y += RESET_ROW;
            }
            *y += QUOTA_ROW;
        }

        if let Some(credits) = visible_credits(provider, &ui.config) {
            let label = match (en, credits) {
                (true, 1) => "1 reset credit available".to_string(),
                (true, _) => format!("{credits} reset credits available"),
                (false, _) => format!("{credits} yenileme hakkı var"),
            };
            draw_text(
                rt,
                &label,
                &self.fmt_small,
                rect(PAD, *y, right, *y + CREDIT_ROW),
                &b.muted,
            );
            *y += CREDIT_ROW;
        }
    }

    unsafe fn draw_settings(
        &self,
        rt: &ID2D1HwndRenderTarget,
        ui: &mut UiState,
        b: &FrameBrushes,
        right: f32,
        y: &mut f32,
    ) {
        let en = ui.config.is_english();
        if let Some(banner) = &ui.status_banner {
            draw_text(
                rt,
                banner,
                &self.fmt_small,
                rect(PAD, *y, right, *y + SETTINGS_BANNER - 6.0),
                &b.secondary,
            );
            *y += SETTINGS_BANNER;
        }
        let cfg = &ui.config;
        let toggles: [(_, _, _); SETTINGS_TOGGLE_COUNT] = [
            ("Codex", cfg.show_codex, HitAction::ToggleShowCodex),
            ("Claude Code", cfg.show_claude, HitAction::ToggleShowClaude),
            (
                "Antigravity",
                cfg.show_antigravity,
                HitAction::ToggleShowAntigravity,
            ),
            (
                tr_en(en, "Verisiz servisleri gizle", "Hide unavailable services"),
                cfg.hide_unavailable,
                HitAction::ToggleHideUnavailable,
            ),
            (
                tr_en(en, "Yenilenme zamanını göster", "Show reset time"),
                cfg.show_reset_time,
                HitAction::ToggleShowResetTime,
            ),
            (
                tr_en(en, "Codex haklarını göster", "Show Codex credits"),
                cfg.show_credits,
                HitAction::ToggleShowCredits,
            ),
            (
                tr_en(en, "Uyarı bildirimleri", "Low-quota alerts"),
                cfg.notify_on_low_quota,
                HitAction::ToggleLowQuotaAlerts,
            ),
            (
                tr_en(en, "Windows ile başlat", "Start with Windows"),
                cfg.start_with_windows,
                HitAction::ToggleStartup,
            ),
        ];
        let cycles: [(_, _, _); SETTINGS_CYCLE_COUNT] = [
            (
                tr_en(en, "Halka servisi", "Ring service"),
                cfg.ring_provider.clone(),
                HitAction::CycleRingProvider,
            ),
            (
                tr_en(en, "Yenileme aralığı", "Refresh interval"),
                format!("{} {}", cfg.refresh_minutes, tr_en(en, "dk", "min")),
                HitAction::CycleRefreshInterval,
            ),
            (
                tr_en(en, "Uyarı eşiği", "Warning threshold"),
                if en {
                    format!("{}%", cfg.warning_threshold)
                } else {
                    format!("%{}", cfg.warning_threshold)
                },
                HitAction::CycleThreshold,
            ),
            (
                tr_en(en, "Dil / Language", "Language"),
                tr_en(en, "Türkçe", "English").to_string(),
                HitAction::ToggleLanguage,
            ),
        ];

        for (label, on, action) in toggles {
            let row = settings_row(rt, ui, b, right, *y, action);
            draw_text(
                rt,
                label,
                &self.fmt_body,
                rect(PAD + 10.0, *y + 6.0, right - 52.0, row.bottom),
                &b.text,
            );
            let switch = rect(right - 42.0, *y + 6.0, right - 10.0, *y + 22.0);
            fill_round(rt, switch, 8.0, if on { &b.accent } else { &b.track });
            let knob_x = if on {
                switch.right - 8.0
            } else {
                switch.left + 8.0
            };
            let knob = ellipse(knob_x, *y + 14.0, 5.5);
            rt.FillEllipse(&knob, if on { &b.knob } else { &b.secondary });
            *y += SETTINGS_ROW;
        }
        rt.FillRectangle(&rect(PAD, *y - 1.0, right, *y), &b.divider);
        for (label, value, action) in cycles {
            let row = settings_row(rt, ui, b, right, *y, action);
            draw_text(
                rt,
                label,
                &self.fmt_body,
                rect(PAD + 10.0, *y + 6.0, right - 110.0, row.bottom),
                &b.text,
            );
            draw_text(
                rt,
                &value,
                &self.fmt_right,
                rect(right - 110.0, *y + 7.0, right - 10.0, row.bottom),
                &b.secondary,
            );
            *y += SETTINGS_ROW;
        }

        section_divider(rt, b, right, y);
        let mid = (PAD + right) * 0.5;
        let setup = [
            (
                rect(PAD, *y, mid - 4.0, *y + SETTINGS_ROW),
                tr_en(en, "Claude Bağla", "Connect Claude"),
                HitAction::SetupClaude,
            ),
            (
                rect(mid + 4.0, *y, right, *y + SETTINGS_ROW),
                tr_en(en, "Antigravity Bağla", "Connect Antigravity"),
                HitAction::SetupAntigravity,
            ),
        ];
        for (bounds, label, action) in setup {
            draw_button(
                rt,
                &self.fmt_button,
                bounds,
                label,
                b,
                &b.accent,
                6.0,
                ui.hover_index == Some(ui.hit_regions.len()),
            );
            ui.hit_regions.push(HitRegion {
                rect: bounds,
                action,
            });
        }
        *y += SETTINGS_ROW;

        let bounds = rect(PAD, *y, PAD + 94.0, *y + SETTINGS_ROW);
        draw_button(
            rt,
            &self.fmt_button,
            bounds,
            tr_en(en, "Tanı", "Diagnostics"),
            b,
            &b.secondary,
            6.0,
            ui.hover_index == Some(ui.hit_regions.len()),
        );
        ui.hit_regions.push(HitRegion {
            rect: bounds,
            action: HitAction::OpenDiagnostics,
        });
        *y += SETTINGS_ROW;
    }

    unsafe fn draw_diagnostics(
        &self,
        rt: &ID2D1HwndRenderTarget,
        ui: &UiState,
        b: &FrameBrushes,
        right: f32,
        y: &mut f32,
    ) {
        let en = ui.config.is_english();
        for p in &ui.snapshot.providers {
            let latency = p
                .last_latency_ms
                .map(|ms| format!("{ms} ms"))
                .unwrap_or_else(|| "-".into());
            let header = format!("{} · {} ({latency})", p.name, state_label(en, p.state));
            draw_text(
                rt,
                &header,
                &self.fmt_bold,
                rect(PAD, *y, right, *y + 22.0),
                &b.text,
            );
            draw_text(
                rt,
                p.binary_path.as_deref().unwrap_or("-"),
                &self.fmt_small,
                rect(PAD, *y + 22.0, right, *y + 38.0),
                &b.muted,
            );
            let detail = p.last_error.as_deref().unwrap_or(if p.message.is_empty() {
                "OK"
            } else {
                &p.message
            });
            let ink = if p.last_error.is_some() {
                &b.amber
            } else {
                &b.secondary
            };
            draw_text(
                rt,
                detail,
                &self.fmt_small,
                rect(PAD, *y + 39.0, right, *y + DIAGNOSTIC_PROVIDER),
                ink,
            );
            *y += DIAGNOSTIC_PROVIDER;
            section_divider(rt, b, right, y);
        }

        let ram = format!("RAM · {:.1} MB", ui.working_set_mb);
        let path = data_dir();
        draw_text(
            rt,
            &ram,
            &self.fmt_bold,
            rect(PAD, *y, right, *y + 22.0),
            &b.text,
        );
        draw_text(
            rt,
            &path.to_string_lossy(),
            &self.fmt_small,
            rect(PAD, *y + 22.0, right, *y + DIAGNOSTIC_SYSTEM),
            &b.muted,
        );
        *y += DIAGNOSTIC_SYSTEM;
    }
}

fn visible_credits(provider: &ProviderSnapshot, config: &AppConfig) -> Option<u32> {
    provider
        .reset_credits
        .filter(|credits| config.show_credits && provider.id == "codex" && *credits > 0)
}

fn provider_height(provider: &ProviderSnapshot, config: &AppConfig) -> f32 {
    let body = if provider.windows.is_empty() {
        EMPTY_PROVIDER_ROW
    } else {
        let resets = if config.show_reset_time {
            provider
                .windows
                .iter()
                .filter(|window| window.resets_at.is_some())
                .count()
        } else {
            0
        };
        provider.windows.len() as f32 * QUOTA_ROW + resets as f32 * RESET_ROW
    };
    let credits = if visible_credits(provider, config).is_some() {
        CREDIT_ROW
    } else {
        0.0
    };
    PROVIDER_HEADER + body + credits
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

fn ellipse(x: f32, y: f32, radius: f32) -> D2D1_ELLIPSE {
    let mut shape = D2D1_ELLIPSE {
        radiusX: radius,
        radiusY: radius,
        ..Default::default()
    };
    shape.point.X = x;
    shape.point.Y = y;
    shape
}

unsafe fn fill_round(
    rt: &ID2D1HwndRenderTarget,
    r: D2D_RECT_F,
    radius: f32,
    fill: &ID2D1SolidColorBrush,
) {
    let rr = D2D1_ROUNDED_RECT {
        rect: r,
        radiusX: radius,
        radiusY: radius,
    };
    rt.FillRoundedRectangle(&rr, fill);
}

unsafe fn section_divider(rt: &ID2D1HwndRenderTarget, b: &FrameBrushes, right: f32, y: &mut f32) {
    let line_y = *y + SECTION_GAP * 0.5;
    rt.FillRectangle(&rect(PAD, line_y, right, line_y + 1.0), &b.divider);
    *y += SECTION_GAP;
}

unsafe fn draw_button(
    rt: &ID2D1HwndRenderTarget,
    fmt: &IDWriteTextFormat,
    r: D2D_RECT_F,
    label: &str,
    b: &FrameBrushes,
    text: &ID2D1SolidColorBrush,
    radius: f32,
    hovered: bool,
) {
    if hovered {
        fill_round(rt, r, radius, &b.hover);
    }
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
    if hovered {
        fill_round(rt, row, 6.0, &b.hover);
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS;

    #[test]
    fn quota_columns_fit_long_turkish_and_english_labels() {
        let renderer = Renderer::new().unwrap();
        let factory = unsafe { renderer._dwrite_module.create_dwrite_factory().unwrap() };
        let quota_width = FLYOUT_WIDTH - 2.0 * PAD - PERCENT_WIDTH - COLUMN_GAP;
        let reset_width = FLYOUT_WIDTH - 2.0 * PAD - COUNTDOWN_WIDTH - COLUMN_GAP;
        let now = 1_700_000_000;
        let reset = now + (6 * 24 + 20) * 3600 + 43 * 60;
        let tr_countdown = remaining_countdown(false, reset, now);
        assert_eq!(tr_countdown, "6 Gün 20 Saat 43 Dakika Kaldı");
        let measurements = [
            (tr_countdown, &renderer.fmt_countdown, COUNTDOWN_WIDTH),
            (
                remaining_countdown(true, reset, now),
                &renderer.fmt_countdown,
                COUNTDOWN_WIDTH,
            ),
            (
                window_label(false, "Claude ve OpenAI Modelleri · Haftalık"),
                &renderer.fmt_quota,
                quota_width,
            ),
            (
                window_label(true, "Claude ve OpenAI Modelleri · 5 Saat"),
                &renderer.fmt_quota,
                quota_width,
            ),
            (
                percent_remaining_label(true, 100),
                &renderer.fmt_right,
                PERCENT_WIDTH,
            ),
            (
                "Yenilenme: 30 Ağustos 23:59".to_string(),
                &renderer.fmt_small,
                reset_width,
            ),
        ];
        for (label, format, width) in measurements {
            let wide: Vec<u16> = label.encode_utf16().collect();
            let mut metrics = DWRITE_TEXT_METRICS::default();
            unsafe {
                let layout = factory
                    .CreateTextLayout(&wide, format, width, QUOTA_LINE)
                    .unwrap();
                layout.GetMetrics(&mut metrics).unwrap();
            }
            assert_eq!(metrics.lineCount, 1, "{label:?} wrapped");
            assert!(
                metrics.width < width,
                "{label:?} needs {} DIPs, has {width}",
                metrics.width
            );
        }
    }
}
