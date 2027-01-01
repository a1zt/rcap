#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayTheme {
    DarkTaskbar,
    LightTaskbar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayVisualState {
    Buffering,
    Paused,
    Error,
}

include!(concat!(env!("OUT_DIR"), "/tray_masks.rs"));

pub fn render_tray_bgra(size: u32, theme: TrayTheme, state: TrayVisualState) -> Vec<u8> {
    let sz = size.max(16);
    let mask = select_or_resample_mask(sz);

    let (ring_r, ring_g, ring_b) = match theme {
        TrayTheme::DarkTaskbar => (255.0f32, 255.0, 255.0),
        TrayTheme::LightTaskbar => (30.0f32, 30.0, 30.0),
    };

    let (dot_r, dot_g, dot_b) = match state {
        TrayVisualState::Buffering => (240.0f32, 78.0, 31.0), // #F04E1F
        TrayVisualState::Paused => (138.0f32, 143.0, 152.0),  // #8A8F98
        TrayVisualState::Error => (229.0f32, 57.0, 53.0),     // #E53935
    };

    let mut bgra = vec![0u8; (sz * sz * 4) as usize];
    for y in 0..sz {
        for x in 0..sz {
            let idx = (y * sz + x) as usize;
            let ra = mask.0[idx] as f32 / 255.0;
            let da = mask.1[idx] as f32 / 255.0;

            let mut r = ring_r * ra;
            let mut g = ring_g * ra;
            let mut b = ring_b * ra;
            let mut a = ra;

            r = dot_r * da + r * (1.0 - da);
            g = dot_g * da + g * (1.0 - da);
            b = dot_b * da + b * (1.0 - da);
            a = da + a * (1.0 - da);

            // Overlay amber warning indicator badge in bottom-right corner on Error state
            if state == TrayVisualState::Error {
                let bx = sz as f32 * 0.78;
                let by = sz as f32 * 0.78;
                let br = (sz as f32 * 0.17).max(2.2);
                let dx = x as f32 + 0.5 - bx;
                let dy = y as f32 + 0.5 - by;
                let dist = (dx * dx + dy * dy).sqrt();
                let badge_a = (br + 0.5 - dist).clamp(0.0, 1.0);
                if badge_a > 0.0 {
                    r = 255.0 * badge_a + r * (1.0 - badge_a);
                    g = 179.0 * badge_a + g * (1.0 - badge_a);
                    b = 0.0 * badge_a + b * (1.0 - badge_a);
                    a = badge_a + a * (1.0 - badge_a);
                }
            }

            let out = &mut bgra[idx * 4..idx * 4 + 4];
            if a > 0.001 {
                out[0] = (b / a).round().clamp(0.0, 255.0) as u8;
                out[1] = (g / a).round().clamp(0.0, 255.0) as u8;
                out[2] = (r / a).round().clamp(0.0, 255.0) as u8;
                out[3] = (a * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    bgra
}

fn select_or_resample_mask(target: u32) -> (Vec<u8>, Vec<u8>) {
    if let Some(exact) = ICON_MASKS.iter().find(|m| m.size == target) {
        return (exact.ring_alpha.to_vec(), exact.dot_alpha.to_vec());
    }
    // Pick smallest mask >= target, or largest available mask (64x64)
    let src = ICON_MASKS
        .iter()
        .find(|m| m.size >= target)
        .unwrap_or_else(|| ICON_MASKS.last().expect("ICON_MASKS non-empty"));

    let s = src.size;
    let mut ring = Vec::with_capacity((target * target) as usize);
    let mut dot = Vec::with_capacity((target * target) as usize);
    for dy in 0..target {
        let fy = ((dy as f32 + 0.5) * s as f32 / target as f32 - 0.5).clamp(0.0, (s - 1) as f32);
        let y0 = fy.floor() as u32;
        let y1 = (y0 + 1).min(s - 1);
        let wy = fy - y0 as f32;
        for dx in 0..target {
            let fx = ((dx as f32 + 0.5) * s as f32 / target as f32 - 0.5).clamp(0.0, (s - 1) as f32);
            let x0 = fx.floor() as u32;
            let x1 = (x0 + 1).min(s - 1);
            let wx = fx - x0 as f32;

            let bilerp = |plane: &[u8]| -> u8 {
                let p00 = plane[(y0 * s + x0) as usize] as f32;
                let p10 = plane[(y0 * s + x1) as usize] as f32;
                let p01 = plane[(y1 * s + x0) as usize] as f32;
                let p11 = plane[(y1 * s + x1) as usize] as f32;
                let top = p00 + (p10 - p00) * wx;
                let bot = p01 + (p11 - p01) * wx;
                (top + (bot - top) * wy).round().clamp(0.0, 255.0) as u8
            };
            ring.push(bilerp(src.ring_alpha));
            dot.push(bilerp(src.dot_alpha));
        }
    }
    (ring, dot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_theme_adaptive_ring_and_state_dot_in_bgra() {
        let dark_buf = render_tray_bgra(32, TrayTheme::DarkTaskbar, TrayVisualState::Buffering);
        let light_buf = render_tray_bgra(32, TrayTheme::LightTaskbar, TrayVisualState::Buffering);
        let paused_buf = render_tray_bgra(32, TrayTheme::DarkTaskbar, TrayVisualState::Paused);

        assert_eq!(dark_buf.len(), 32 * 32 * 4);
        assert_eq!(light_buf.len(), 32 * 32 * 4);

        let center_idx = (16 * 32 + 16) * 4;
        assert!(dark_buf[center_idx + 3] > 200, "center alpha should be opaque");
        assert!(
            dark_buf[center_idx + 2] > 200 && dark_buf[center_idx] < 60,
            "buffering center dot should be orange-red in BGRA"
        );

        let pr = paused_buf[center_idx + 2] as i32;
        let pb = paused_buf[center_idx] as i32;
        assert!((pr - pb).abs() <= 15, "paused center dot should be gray, got R={pr}, B={pb}");

        let any_ring_contrasts = dark_buf
            .chunks_exact(4)
            .zip(light_buf.chunks_exact(4))
            .any(|(d, l)| d[3] > 128 && d[2] > 200 && l[2] < 60);
        assert!(any_ring_contrasts, "expected high-contrast ring pixels between dark & light themes");
    }
}
