//! Pure-Rust anti-aliased RGBA ring icon generator -> Win32 HICON.

use std::f32::consts::TAU;
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};

pub const RING_OUTER_RADIUS: f32 = 0.485;
pub const RING_THICKNESS: f32 = 0.165;
pub const RING_TRACK_ALPHA: f32 = 0.28;
pub const RING_TRACK_RGB: (u8, u8, u8) = (148, 163, 184);

/// Renders a crisp anti-aliased ring icon (`size x size`) for the system tray.
/// `remaining`: `Some(0..=100)` draws the colored arc; `None` draws a neutral gray ring.
pub fn create_ring_icon(remaining: Option<u8>, warning_threshold: u8, size: u32) -> Option<HICON> {
    let side = size as i32;
    let bgra = render_ring_bgra(remaining, warning_threshold, size as usize);

    unsafe {
        let bitmap = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: side,
                biHeight: -side,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = std::ptr::null_mut();
        let hbm_color = CreateDIBSection(None, &bitmap, DIB_RGB_COLORS, &mut pixels, None, 0).ok()?;
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), pixels.cast::<u8>(), bgra.len());
        let mask_bytes = vec![0u8; (size as usize).div_ceil(16) * 2 * size as usize];
        let hbm_mask = CreateBitmap(side, side, 1, 1, Some(mask_bytes.as_ptr().cast()));

        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon = CreateIconIndirect(&info).ok();

        let _ = DeleteObject(hbm_color.into());
        let _ = DeleteObject(hbm_mask.into());
        icon
    }
}

pub fn ring_color_rgb(remaining: Option<u8>, threshold: u8) -> (u8, u8, u8) {
    let Some(rem) = remaining else {
        return RING_TRACK_RGB; // #94A3B8 gray
    };
    let thr = threshold.clamp(1, 90);
    if rem <= thr {
        (248, 113, 113) // #F87171 red
    } else if rem <= thr.saturating_add(20) {
        (251, 191, 36) // #FBBF24 amber
    } else {
        (74, 222, 128) // #4ADE80 green
    }
}

fn render_ring_bgra(remaining: Option<u8>, threshold: u8, size: usize) -> Vec<u8> {
    let mut buf = vec![0u8; size * size * 4];
    let center = (size as f32) * 0.5;
    let half_thick = size as f32 * RING_THICKNESS * 0.5;
    let mid_r = size as f32 * RING_OUTER_RADIUS - half_thick;

    let (fg_r, fg_g, fg_b) = ring_color_rgb(remaining, threshold);
    let (track_r, track_g, track_b) = RING_TRACK_RGB;

    let remaining_percent = remaining.unwrap_or(100).min(100);
    let sweep = remaining_percent as f32 * TAU / 100.0;
    let (sin, cos) = sweep.sin_cos();
    let end_x = mid_r * sin;
    let end_y = -mid_r * cos;

    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 + 0.5) - center;
            let dy = (y as f32 + 0.5) - center;
            let ring_distance = (dx.hypot(dy) - mid_r).abs();
            let ring_cov = (half_thick + 0.5 - ring_distance).clamp(0.0, 1.0);
            if ring_cov <= 0.001 {
                continue;
            }

            let active_cov = match remaining_percent {
                0 => 0.0,
                100 => ring_cov,
                _ => {
                    let angle = dx.atan2(-dy).rem_euclid(TAU);
                    if angle <= sweep {
                        ring_cov
                    } else {
                        // Outside the sweep, the nearest point lies on one of the two round caps.
                        let cap_distance = dx.hypot(dy + mid_r).min((dx - end_x).hypot(dy - end_y));
                        (half_thick + 0.5 - cap_distance).clamp(0.0, ring_cov)
                    }
                }
            };

            let track_cov = (ring_cov - active_cov) * RING_TRACK_ALPHA;

            let idx = (y * size + x) * 4;
            // Premultiplied BGRA for 32-bit HICON
            buf[idx] = (track_b as f32 * track_cov + fg_b as f32 * active_cov).round() as u8;
            buf[idx + 1] = (track_g as f32 * track_cov + fg_g as f32 * active_cov).round() as u8;
            buf[idx + 2] = (track_r as f32 * track_cov + fg_r as f32 * active_cov).round() as u8;
            buf[idx + 3] = ((track_cov + active_cov) * 255.0).round() as u8;
        }
    }
    buf
}
