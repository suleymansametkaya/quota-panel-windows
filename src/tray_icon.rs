//! Pure-Rust anti-aliased RGBA ring icon generator -> Win32 HICON.

use std::f32::consts::PI;
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, ReleaseDC, HBITMAP,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};

/// Renders a crisp anti-aliased ring icon (`size x size`) for the system tray.
/// `remaining`: `Some(0..=100)` draws the colored arc; `None` draws a neutral gray ring.
pub fn create_ring_icon(remaining: Option<u8>, warning_threshold: u8, size: u32) -> Option<HICON> {
    let w = size.max(16) as i32;
    let h = w;
    let bgra = render_ring_bgra(remaining, warning_threshold, w as usize);

    unsafe {
        let hdc_screen = GetDC(None);
        let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
        let hbm_color: HBITMAP = CreateBitmap(w, h, 1, 32, Some(bgra.as_ptr() as *const _));
        let mask_bytes = vec![0u8; ((w as usize + 15) / 16) * 2 * (h as usize)];
        let hbm_mask: HBITMAP = CreateBitmap(w, h, 1, 1, Some(mask_bytes.as_ptr() as *const _));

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
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(None, hdc_screen);
        icon
    }
}

pub fn ring_color_rgb(remaining: Option<u8>, threshold: u8) -> (u8, u8, u8) {
    let Some(rem) = remaining else {
        return (142, 149, 162); // #8E95A2 gray
    };
    let thr = threshold.clamp(1, 90);
    if rem <= thr {
        (239, 120, 120) // #EF7878 red
    } else if rem <= thr.saturating_add(20) {
        (240, 184, 109) // #F0B86D amber
    } else {
        (116, 213, 187) // #74D5BB green
    }
}

fn render_ring_bgra(remaining: Option<u8>, threshold: u8, size: usize) -> Vec<u8> {
    let mut buf = vec![0u8; size * size * 4];
    let center = (size as f32) * 0.5;
    let outer_r = (size as f32) * 0.42;
    let thickness = (size as f32) * 0.145;
    let inner_r = outer_r - thickness;
    let mid_r = (outer_r + inner_r) * 0.5;
    let half_thick = thickness * 0.5;

    let (fg_r, fg_g, fg_b) = ring_color_rgb(remaining, threshold);
    let track_r = 120u8;
    let track_g = 128u8;
    let track_b = 142u8;
    let track_alpha_max = 0.34f32;

    let frac = remaining.map(|r| (r as f32 / 100.0).clamp(0.0, 1.0)).unwrap_or(0.0);
    let sweep_rad = frac * 2.0 * PI;

    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 + 0.5) - center;
            let dy = (y as f32 + 0.5) - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let ring_sdf = (dist - mid_r).abs() - half_thick;
            let ring_cov = (0.5 - ring_sdf).clamp(0.0, 1.0);
            if ring_cov <= 0.001 {
                continue;
            }

            // Angle clockwise starting at 12 o'clock (-Y axis).
            let mut angle = dx.atan2(-dy);
            if angle < 0.0 {
                angle += 2.0 * PI;
            }

            let fg_cov = if remaining.is_some() && frac > 0.0 {
                if frac >= 0.999 {
                    1.0
                } else {
                    // Anti-aliased arc edge along circumference
                    let arc_dist_px = if angle <= sweep_rad {
                        0.0
                    } else {
                        ((angle - sweep_rad).min(2.0 * PI - angle)) * mid_r
                    };
                    (0.7 - arc_dist_px).clamp(0.0, 1.0)
                }
            } else {
                0.0
            };

            let track_cov = ring_cov * track_alpha_max * (1.0 - fg_cov);
            let active_cov = ring_cov * fg_cov;
            let total_a = (track_cov + active_cov).clamp(0.0, 1.0);
            if total_a <= 0.001 {
                continue;
            }

            let r = (track_r as f32 * track_cov + fg_r as f32 * active_cov) / total_a;
            let g = (track_g as f32 * track_cov + fg_g as f32 * active_cov) / total_a;
            let b = (track_b as f32 * track_cov + fg_b as f32 * active_cov) / total_a;

            let idx = (y * size + x) * 4;
            // Premultiplied BGRA for 32-bit HICON
            buf[idx] = (b * total_a).round().clamp(0.0, 255.0) as u8;
            buf[idx + 1] = (g * total_a).round().clamp(0.0, 255.0) as u8;
            buf[idx + 2] = (r * total_a).round().clamp(0.0, 255.0) as u8;
            buf[idx + 3] = (total_a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    buf
}
