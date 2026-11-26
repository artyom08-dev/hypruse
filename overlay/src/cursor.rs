use std::{env, fs, path::PathBuf};

use tiny_skia::{Color, Pixmap, PremultipliedColorU8};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CursorKind {
    Arrow,
    Hand,
    Text,
    Grab,
    Cross,
}

impl CursorKind {
    fn xcursor_names(self) -> &'static [&'static str] {
        match self {
            Self::Arrow => &["left_ptr", "arrow", "default"],
            Self::Hand => &["hand2", "pointer", "hand1", "left_ptr"],
            Self::Text => &["xterm", "text", "ibeam", "left_ptr"],
            Self::Grab => &["grabbing", "closedhand", "fleur", "left_ptr"],
            Self::Cross => &["cross", "tcross", "plus", "left_ptr"],
        }
    }
}

pub struct LoadedCursor {
    pub pixmap: Pixmap,
    pub hotspot: (f32, f32),
}

struct XcurImage {
    width: u32,
    height: u32,
    hotspot_x: u32,
    hotspot_y: u32,
    argb: Vec<u8>,
}

fn read_u32_le(data: &[u8], offset: usize) -> Option<u32> {
    let slice = data.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn parse_xcursor(bytes: &[u8], target_px: u32) -> Option<XcurImage> {
    if bytes.len() < 16 || &bytes[0..4] != b"Xcur" {
        return None;
    }
    let header_size = read_u32_le(bytes, 4)? as usize;
    let ntoc = read_u32_le(bytes, 12)? as usize;
    const TYPE_IMAGE: u32 = 0xfffd_0002;

    let mut best: Option<(u32, usize)> = None;
    for i in 0..ntoc {
        let entry = header_size + i * 12;
        let chunk_type = read_u32_le(bytes, entry)?;
        let subtype = read_u32_le(bytes, entry + 4)?;
        let pos = read_u32_le(bytes, entry + 8)? as usize;
        if chunk_type != TYPE_IMAGE {
            continue;
        }
        let diff = subtype.abs_diff(target_px);
        let prefer = match best {
            None => true,
            Some((best_diff, _)) => diff < best_diff,
        };
        if prefer {
            best = Some((diff, pos));
        }
    }

    let (_, pos) = best?;
    let width = read_u32_le(bytes, pos + 16)?;
    let height = read_u32_le(bytes, pos + 20)?;
    let hotspot_x = read_u32_le(bytes, pos + 24)?;
    let hotspot_y = read_u32_le(bytes, pos + 28)?;
    if width == 0 || height == 0 || width > 512 || height > 512 {
        return None;
    }
    let pixel_bytes = (width as usize) * (height as usize) * 4;
    let argb = bytes.get(pos + 36..pos + 36 + pixel_bytes)?.to_vec();

    Some(XcurImage {
        width,
        height,
        hotspot_x,
        hotspot_y,
        argb,
    })
}

fn cursor_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(path_env) = env::var("XCURSOR_PATH") {
        for part in path_env.split(':').filter(|s| !s.is_empty()) {
            let expanded = if let Some(rest) = part.strip_prefix("~/") {
                env::var_os("HOME").map(|h| PathBuf::from(h).join(rest))
            } else {
                Some(PathBuf::from(part))
            };
            if let Some(p) = expanded {
                dirs.push(p);
            }
        }
    }
    if let Some(home) = env::var_os("HOME") {
        let h = PathBuf::from(home);
        dirs.push(h.join(".local/share/icons"));
        dirs.push(h.join(".icons"));
    }
    dirs.push(PathBuf::from("/usr/share/icons"));
    dirs.push(PathBuf::from("/usr/local/share/icons"));
    dirs
}

fn find_bibata_file(kind: CursorKind) -> Option<PathBuf> {
    let mut themes = vec!["Bibata-Modern-Ice"];
    let env_theme = env::var("XCURSOR_THEME").ok();
    if let Some(ref t) = env_theme {
        if t.to_ascii_lowercase().contains("bibata") && !themes.contains(&t.as_str()) {
            themes.push(t.as_str());
        }
    }
    let dirs = cursor_search_dirs();
    for theme in themes {
        for dir in &dirs {
            let cursors_dir = dir.join(theme).join("cursors");
            if !cursors_dir.is_dir() {
                continue;
            }
            for name in kind.xcursor_names() {
                let candidate = cursors_dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn load_raw_xcursor(kind: CursorKind, target_px: u32) -> Option<XcurImage> {
    let path = find_bibata_file(kind)?;
    let bytes = fs::read(path).ok()?;
    parse_xcursor(&bytes, target_px)
}

fn clamp_u8(v: f32) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

fn style_xcursor(img: &XcurImage, tint: Color, target_logical: f32, scale: f32) -> Option<LoadedCursor> {
    let pad_px = (3.0 * scale).ceil() as u32;
    let src_w = img.width;
    let src_h = img.height;

    let mut straight_lum = vec![0.0f32; (src_w * src_h) as usize];
    let mut alphas = vec![0.0f32; (src_w * src_h) as usize];
    for i in 0..(src_w * src_h) as usize {
        let b = img.argb[i * 4] as f32 / 255.0;
        let g = img.argb[i * 4 + 1] as f32 / 255.0;
        let r = img.argb[i * 4 + 2] as f32 / 255.0;
        let a = img.argb[i * 4 + 3] as f32 / 255.0;
        alphas[i] = a;
        if a > 0.02 {
            let sr = (r / a).clamp(0.0, 1.0);
            let sg = (g / a).clamp(0.0, 1.0);
            let sb = (b / a).clamp(0.0, 1.0);
            straight_lum[i] = 0.2126 * sr + 0.7152 * sg + 0.0722 * sb;
        }
    }

    let styled_w = src_w + pad_px * 2;
    let styled_h = src_h + pad_px * 2;
    let mut styled = Pixmap::new(styled_w, styled_h)?;

    let tr = tint.red();
    let tg = tint.green();
    let tb = tint.blue();

    let body_hi = [mix(tr, 1.0, 0.28), mix(tg, 1.0, 0.28), mix(tb, 1.0, 0.28)];
    let body_lo = [tr * 0.86, tg * 0.86, tb * 0.86];
    let rim_rgb = [0.97, 0.98, 1.0];

    let sample_alpha = |x: i32, y: i32| -> f32 {
        if x < 0 || y < 0 || x >= src_w as i32 || y >= src_h as i32 {
            0.0
        } else {
            alphas[(y as u32 * src_w + x as u32) as usize]
        }
    };

    for sy in 0..styled_h {
        for sx in 0..styled_w {
            let ix = sx as i32 - pad_px as i32;
            let iy = sy as i32 - pad_px as i32;

            let mut max_neighbor_a = 0.0f32;
            for (dx, dy, w) in [
                (-1, 0, 1.0),
                (1, 0, 1.0),
                (0, -1, 1.0),
                (0, 1, 1.0),
                (-1, -1, 0.7),
                (1, -1, 0.7),
                (-1, 1, 0.7),
                (1, 1, 0.7),
            ] {
                max_neighbor_a = max_neighbor_a.max(sample_alpha(ix + dx, iy + dy) * w);
            }

            let grad_t = (iy as f32 / src_h.max(1) as f32).clamp(0.0, 1.0);
            let fill = [
                mix(body_hi[0], body_lo[0], grad_t),
                mix(body_hi[1], body_lo[1], grad_t),
                mix(body_hi[2], body_lo[2], grad_t),
            ];

            let (out_r, out_g, out_b, out_a) = if ix >= 0
                && iy >= 0
                && ix < src_w as i32
                && iy < src_h as i32
            {
                let idx = (iy as u32 * src_w + ix as u32) as usize;
                let a = alphas[idx];
                let lum = straight_lum[idx];

                if a >= 0.62 {
                    let body_weight = ((lum - 0.18) / 0.65).clamp(0.0, 1.0);
                    let r = mix(rim_rgb[0], fill[0], body_weight);
                    let g = mix(rim_rgb[1], fill[1], body_weight);
                    let b = mix(rim_rgb[2], fill[2], body_weight);
                    (r, g, b, a)
                } else if a > 0.02 {
                    let shadow_a = a * 0.75;
                    (0.04, 0.05, 0.09, shadow_a)
                } else if max_neighbor_a > 0.55 {
                    let halo_a = ((max_neighbor_a - 0.55) / 0.45) * 0.34;
                    (tr, tg, tb, halo_a)
                } else {
                    (0.0, 0.0, 0.0, 0.0)
                }
            } else if max_neighbor_a > 0.55 {
                let halo_a = ((max_neighbor_a - 0.55) / 0.45) * 0.34;
                (tr, tg, tb, halo_a)
            } else {
                (0.0, 0.0, 0.0, 0.0)
            };

            if out_a > 0.004 {
                let a_u8 = clamp_u8(out_a * 255.0);
                let pr = clamp_u8(out_r * out_a * 255.0).min(a_u8);
                let pg = clamp_u8(out_g * out_a * 255.0).min(a_u8);
                let pb = clamp_u8(out_b * out_a * 255.0).min(a_u8);
                if let Some(px) = PremultipliedColorU8::from_rgba(pr, pg, pb, a_u8) {
                    styled.pixels_mut()[(sy * styled_w + sx) as usize] = px;
                }
            }
        }
    }

    let desired_body_px = (target_logical * scale).max(12.0);
    let ratio = desired_body_px / src_w.max(1) as f32;
    let pad_out = (pad_px as f32 * ratio).ceil();
    let final_w = (styled_w as f32 * ratio).round().max(1.0) as u32;
    let final_h = (styled_h as f32 * ratio).round().max(1.0) as u32;

    if (ratio - 1.0).abs() < 0.02 {
        return Some(LoadedCursor {
            pixmap: styled,
            hotspot: (
                (img.hotspot_x + pad_px) as f32,
                (img.hotspot_y + pad_px) as f32,
            ),
        });
    }

    let mut final_pm = Pixmap::new(final_w, final_h)?;
    let paint = tiny_skia::PixmapPaint {
        quality: tiny_skia::FilterQuality::Bilinear,
        ..Default::default()
    };
    final_pm.draw_pixmap(
        0,
        0,
        styled.as_ref(),
        &paint,
        tiny_skia::Transform::from_scale(ratio, ratio),
        None,
    );
    Some(LoadedCursor {
        pixmap: final_pm,
        hotspot: (
            img.hotspot_x as f32 * ratio + pad_out,
            img.hotspot_y as f32 * ratio + pad_out,
        ),
    })
}

pub fn build_cursor(kind: CursorKind, tint: Color, scale: f32) -> Option<LoadedCursor> {
    let target_logical = 24.0;
    let target_px = (target_logical * scale).round().max(16.0) as u32;
    if let Some(raw) = load_raw_xcursor(kind, target_px) {
        if let Some(styled) = style_xcursor(&raw, tint, target_logical, scale) {
            return Some(styled);
        }
    }
    fallback_vector_cursor(tint, target_logical, scale)
}

fn fallback_vector_cursor(tint: Color, logical: f32, scale: f32) -> Option<LoadedCursor> {
    let sprite_logical = logical + 6.0;
    let px = (sprite_logical * scale).ceil() as u32;
    let mut pixmap = Pixmap::new(px, px)?;
    let arrow: [(f32, f32); 4] = [(0.0, 0.0), (14.8, 5.2), (8.6, 8.4), (5.6, 15.2)];
    let pad = 3.0;
    let tr = tint.red();
    let tg = tint.green();
    let tb = tint.blue();
    let body_hi = [mix(tr, 1.0, 0.28), mix(tg, 1.0, 0.28), mix(tb, 1.0, 0.28)];
    let body_lo = [tr * 0.86, tg * 0.86, tb * 0.86];

    for (i, pixel) in pixmap.pixels_mut().iter_mut().enumerate() {
        let (x, y) = ((i as u32 % px) as f32, (i as u32 / px) as f32);
        let p = ((x + 0.5) / scale - pad, (y + 0.5) / scale - pad);
        let shadow_d = sd_polygon((p.0 - 0.4, p.1 - 1.1), &arrow) - 1.5;
        let d = sd_polygon(p, &arrow) - 1.5;

        let mut c = [0.0f32; 4];
        let sh_a = 0.28 * (1.0 - smoothstep(-0.5, 2.6, shadow_d));
        c = over(c, [0.03, 0.04, 0.08], sh_a);

        let halo = ((1.0 - smoothstep(0.0, 1.4, d)) * 0.34).clamp(0.0, 0.34);
        c = over(c, [tr, tg, tb], halo);

        let outer = (0.5 - d * scale).clamp(0.0, 1.0);
        let inner = (0.5 - (d + 1.5) * scale).clamp(0.0, 1.0);
        c = over(c, [0.97, 0.98, 1.0], outer);

        let grad_t = ((p.0 + p.1) / 16.0).clamp(0.0, 1.0);
        let fill = [
            mix(body_hi[0], body_lo[0], grad_t),
            mix(body_hi[1], body_lo[1], grad_t),
            mix(body_hi[2], body_lo[2], grad_t),
        ];
        c = over(c, fill, inner);

        let a_u8 = clamp_u8(c[3] * 255.0);
        let ch = |v: f32| clamp_u8(v * 255.0).min(a_u8);
        if let Some(col) = PremultipliedColorU8::from_rgba(ch(c[0]), ch(c[1]), ch(c[2]), a_u8) {
            *pixel = col;
        }
    }

    Some(LoadedCursor {
        pixmap,
        hotspot: (pad * scale, pad * scale),
    })
}

fn sd_polygon(p: (f32, f32), v: &[(f32, f32)]) -> f32 {
    let dot = |a: (f32, f32), b: (f32, f32)| a.0 * b.0 + a.1 * b.1;
    let sub = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0, a.1 - b.1);
    let mut d = dot(sub(p, v[0]), sub(p, v[0]));
    let mut sign = 1.0;
    for i in 0..v.len() {
        let j = (i + v.len() - 1) % v.len();
        let e = sub(v[j], v[i]);
        let w = sub(p, v[i]);
        let denom = dot(e, e);
        let t = if denom > 0.0 {
            (dot(w, e) / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let b = (w.0 - e.0 * t, w.1 - e.1 * t);
        d = d.min(dot(b, b));
        let c = [p.1 >= v[i].1, p.1 < v[j].1, e.0 * w.1 > e.1 * w.0];
        if c.iter().all(|&x| x) || c.iter().all(|&x| !x) {
            sign = -sign;
        }
    }
    sign * d.sqrt()
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn over(dst: [f32; 4], rgb: [f32; 3], a: f32) -> [f32; 4] {
    [
        rgb[0] * a + dst[0] * (1.0 - a),
        rgb[1] * a + dst[1] * (1.0 - a),
        rgb[2] * a + dst[2] * (1.0 - a),
        a + dst[3] * (1.0 - a),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xcursor_parser_rejects_invalid_bytes() {
        assert!(parse_xcursor(b"not-xcur", 24).is_none());
    }

    #[test]
    fn build_cursor_produces_compact_24_logical_sprite() {
        let tint = Color::from_rgba8(0x42, 0x85, 0xF4, 255);
        let cur = build_cursor(CursorKind::Arrow, tint, 1.0).expect("cursor built");
        assert!(cur.pixmap.width() <= 40);
        assert!(cur.pixmap.height() <= 40);
    }
}
