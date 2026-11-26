use std::f32::consts::PI;

use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, Path, PathBuilder,
    Pixmap, PixmapPaint, Point, Rect, SpreadMode, Stroke, StrokeDash, Transform,
};

pub const CURSOR_SIZE: f32 = 128.0;

#[inline]
pub fn google_blue() -> Color {
    Color::from_rgba8(0x42, 0x85, 0xF4, 255)
}
#[inline]
pub fn google_red() -> Color {
    Color::from_rgba8(0xEA, 0x43, 0x35, 255)
}
#[inline]
pub fn google_yellow() -> Color {
    Color::from_rgba8(0xFB, 0xBC, 0x05, 255)
}
#[inline]
pub fn google_green() -> Color {
    Color::from_rgba8(0x34, 0xA8, 0x53, 255)
}
#[inline]
pub fn vivid_blue() -> Color {
    Color::from_rgba8(0x25, 0x63, 0xEB, 255)
}
#[inline]
pub fn royal_indigo() -> Color {
    Color::from_rgba8(0x63, 0x66, 0xF1, 255)
}
#[inline]
pub fn emerald() -> Color {
    Color::from_rgba8(0x10, 0xB9, 0x81, 255)
}
#[inline]
pub fn amber() -> Color {
    Color::from_rgba8(0xF5, 0x9E, 0x0B, 255)
}

pub fn with_alpha(color: Color, alpha: f32) -> Color {
    let mut color = color;
    color.set_alpha((color.alpha() * alpha).clamp(0.0, 1.0));
    color
}

pub fn mix_color(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color::from_rgba(
        a.red() + (b.red() - a.red()) * t,
        a.green() + (b.green() - a.green()) * t,
        a.blue() + (b.blue() - a.blue()) * t,
        a.alpha() + (b.alpha() - a.alpha()) * t,
    )
    .unwrap_or(a)
}

pub fn google_color_at(t: f32) -> Color {
    let palette = [google_blue(), google_red(), google_yellow(), google_green()];
    let wrapped = t.rem_euclid(1.0) * palette.len() as f32;
    let idx = (wrapped.floor() as usize) % palette.len();
    let next = (idx + 1) % palette.len();
    let frac = wrapped - wrapped.floor();
    mix_color(palette[idx], palette[next], frac)
}

pub fn draw_cursor_pixmap(
    pixmap: &mut Pixmap,
    cursor_pm: &Pixmap,
    hotspot: (f32, f32),
    scale: f32,
    tip: (f32, f32),
    rotation_deg: f32,
    size_factor: f32,
    opacity: f32,
) {
    let transform = Transform::from_translate(tip.0 * scale, tip.1 * scale)
        .pre_rotate(rotation_deg)
        .pre_scale(size_factor, size_factor)
        .pre_translate(-hotspot.0, -hotspot.1);
    let paint = PixmapPaint {
        opacity,
        quality: tiny_skia::FilterQuality::Bilinear,
        ..PixmapPaint::default()
    };
    pixmap.draw_pixmap(0, 0, cursor_pm.as_ref(), &paint, transform, None);
}

pub fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = r.min(w / 2.0).min(h / 2.0);
    let k = r * 0.552_284_8;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

pub fn solid(color: Color) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color(color);
    paint.anti_alias = true;
    paint
}

pub fn panel(
    pixmap: &mut Pixmap,
    scale: f32,
    rect: (f32, f32, f32, f32),
    radius: f32,
    fill: Color,
    border: Color,
    shadow_alpha: f32,
) {
    let transform = Transform::from_scale(scale, scale);
    let (x, y, w, h) = rect;
    for step in 1..=3 {
        let grow = step as f32 * 1.4;
        if let Some(path) = rounded_rect(
            x - grow * 0.6,
            y - grow * 0.3 + 2.5,
            w + grow * 1.2,
            h + grow * 1.1,
            radius + grow * 0.6,
        ) {
            let paint = solid(
                Color::from_rgba(0.0, 0.0, 0.0, shadow_alpha / (step as f32 * 3.8))
                    .unwrap_or(Color::TRANSPARENT),
            );
            pixmap.fill_path(&path, &paint, FillRule::Winding, transform, None);
        }
    }
    if let Some(path) = rounded_rect(x, y, w, h, radius) {
        pixmap.fill_path(&path, &solid(fill), FillRule::Winding, transform, None);
        let stroke = Stroke {
            width: 1.0,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &solid(border), &stroke, transform, None);
    }
}

pub fn fill_rounded(
    pixmap: &mut Pixmap,
    scale: f32,
    rect: (f32, f32, f32, f32),
    radius: f32,
    color: Color,
) {
    let (x, y, w, h) = rect;
    if let Some(path) = rounded_rect(x, y, w, h, radius) {
        pixmap.fill_path(
            &path,
            &solid(color),
            FillRule::Winding,
            Transform::from_scale(scale, scale),
            None,
        );
    }
}

pub fn stroke_rounded(
    pixmap: &mut Pixmap,
    scale: f32,
    rect: (f32, f32, f32, f32),
    radius: f32,
    width: f32,
    color: Color,
) {
    let (x, y, w, h) = rect;
    if let Some(path) = rounded_rect(x, y, w, h, radius) {
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        pixmap.stroke_path(
            &path,
            &solid(color),
            &stroke,
            Transform::from_scale(scale, scale),
            None,
        );
    }
}

pub fn circle(pixmap: &mut Pixmap, scale: f32, center: (f32, f32), radius: f32, color: Color) {
    if radius <= 0.0 {
        return;
    }
    if let Some(path) = PathBuilder::from_circle(center.0, center.1, radius) {
        pixmap.fill_path(
            &path,
            &solid(color),
            FillRule::Winding,
            Transform::from_scale(scale, scale),
            None,
        );
    }
}

pub fn ring(
    pixmap: &mut Pixmap,
    scale: f32,
    center: (f32, f32),
    radius: f32,
    width: f32,
    color: Color,
) {
    if radius <= 0.0 {
        return;
    }
    if let Some(path) = PathBuilder::from_circle(center.0, center.1, radius) {
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        pixmap.stroke_path(
            &path,
            &solid(color),
            &stroke,
            Transform::from_scale(scale, scale),
            None,
        );
    }
}

pub fn trail_ribbon(
    pixmap: &mut Pixmap,
    scale: f32,
    points: &[((f32, f32), f32)],
    color: Color,
    alpha: f32,
) {
    if points.len() < 2 {
        return;
    }
    let transform = Transform::from_scale(scale, scale);
    let n = points.len();
    for i in 1..n {
        let (p0, fade0) = points[i - 1];
        let (p1, fade1) = points[i];
        let frac = i as f32 / (n - 1).max(1) as f32;
        let fade = ((fade0 + fade1) * 0.5).clamp(0.0, 1.0);
        let mut pb = PathBuilder::new();
        pb.move_to(p0.0, p0.1);
        pb.line_to(p1.0, p1.1);
        if let Some(path) = pb.finish() {
            let stroke = Stroke {
                width: 0.9 + 1.5 * frac,
                line_cap: LineCap::Round,
                ..Stroke::default()
            };
            pixmap.stroke_path(
                &path,
                &solid(with_alpha(color, 0.36 * frac * fade * alpha)),
                &stroke,
                transform,
                None,
            );
        }
    }
}

pub fn spinner_arc(
    pixmap: &mut Pixmap,
    scale: f32,
    center: (f32, f32),
    radius: f32,
    width: f32,
    start_rad: f32,
    sweep_rad: f32,
    color: Color,
) {
    let steps = 16;
    let mut pb = PathBuilder::new();
    for i in 0..=steps {
        let a = start_rad + sweep_rad * (i as f32 / steps as f32);
        let px = center.0 + radius * a.cos();
        let py = center.1 + radius * a.sin();
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    if let Some(path) = pb.finish() {
        let stroke = Stroke {
            width,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(
            &path,
            &solid(color),
            &stroke,
            Transform::from_scale(scale, scale),
            None,
        );
    }
}

pub fn zoom_reticle(
    pixmap: &mut Pixmap,
    scale: f32,
    center: (f32, f32),
    radius: f32,
    color: Color,
) {
    let arm = (radius * 0.45).clamp(4.0, 10.0);
    let mut pb = PathBuilder::new();
    for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
        let cx = center.0 + sx * radius;
        let cy = center.1 + sy * radius;
        pb.move_to(cx - sx * arm, cy);
        pb.line_to(cx, cy);
        pb.line_to(cx, cy - sy * arm);
    }
    if let Some(path) = pb.finish() {
        let stroke = Stroke {
            width: 1.7,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(
            &path,
            &solid(color),
            &stroke,
            Transform::from_scale(scale, scale),
            None,
        );
    }
}

pub fn scroll_chevrons(
    pixmap: &mut Pixmap,
    scale: f32,
    origin: (f32, f32),
    dir: (f32, f32),
    phase: f32,
    color: Color,
) {
    let len = dir.0.hypot(dir.1);
    if len <= 1e-3 {
        return;
    }
    let (ux, uy) = (dir.0 / len, dir.1 / len);
    let (px, py) = (-uy, ux);
    for idx in 0..3 {
        let offset = ((phase + idx as f32 * 0.33) % 1.0) * 14.0;
        let fade = (1.0 - (offset / 14.0)).clamp(0.0, 1.0);
        let cx = origin.0 + ux * (offset - 3.0);
        let cy = origin.1 + uy * (offset - 3.0);
        let mut pb = PathBuilder::new();
        pb.move_to(cx - px * 5.0 - ux * 3.8, cy - py * 5.0 - uy * 3.8);
        pb.line_to(cx, cy);
        pb.line_to(cx + px * 5.0 - ux * 3.8, cy + py * 5.0 - uy * 3.8);
        if let Some(path) = pb.finish() {
            let stroke = Stroke {
                width: 1.8,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Stroke::default()
            };
            pixmap.stroke_path(
                &path,
                &solid(with_alpha(color, fade)),
                &stroke,
                Transform::from_scale(scale, scale),
                None,
            );
        }
    }
}

pub fn drag_tether(
    pixmap: &mut Pixmap,
    scale: f32,
    from: (f32, f32),
    to: (f32, f32),
    phase: f32,
    color: Color,
    alpha: f32,
) {
    let mut pb = PathBuilder::new();
    pb.move_to(from.0, from.1);
    pb.line_to(to.0, to.1);
    if let Some(path) = pb.finish() {
        let soft_stroke = Stroke {
            width: 3.5,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(
            &path,
            &solid(with_alpha(color, 0.16 * alpha)),
            &soft_stroke,
            Transform::from_scale(scale, scale),
            None,
        );
        let dash = StrokeDash::new(vec![6.0, 5.0], -(phase * 22.0) % 11.0);
        let core_stroke = Stroke {
            width: 1.8,
            line_cap: LineCap::Round,
            dash,
            ..Stroke::default()
        };
        pixmap.stroke_path(
            &path,
            &solid(with_alpha(color, 0.90 * alpha)),
            &core_stroke,
            Transform::from_scale(scale, scale),
            None,
        );
    }
    ring(pixmap, scale, from, 5.0, 1.5, with_alpha(Color::WHITE, 0.75 * alpha));
    circle(pixmap, scale, from, 3.0, with_alpha(color, 0.95 * alpha));
}

pub fn highlight_box(
    pixmap: &mut Pixmap,
    scale: f32,
    rect: (f32, f32, f32, f32),
    color: Color,
    alpha: f32,
) {
    let (x, y, w, h) = rect;
    let radius = 7.0_f32.min(w / 3.0).min(h / 3.0);
    fill_rounded(pixmap, scale, rect, radius, with_alpha(color, 0.08 * alpha));
    stroke_rounded(
        pixmap,
        scale,
        rect,
        radius,
        1.6,
        with_alpha(color, 0.85 * alpha),
    );
    let b = 8.0_f32.min(w * 0.25).min(h * 0.25);
    if b >= 3.5 {
        let mut pb = PathBuilder::new();
        pb.move_to(x, y + b);
        pb.line_to(x, y);
        pb.line_to(x + b, y);
        pb.move_to(x + w - b, y);
        pb.line_to(x + w, y);
        pb.line_to(x + w, y + b);
        pb.move_to(x + w, y + h - b);
        pb.line_to(x + w, y + h);
        pb.line_to(x + w - b, y + h);
        pb.move_to(x + b, y + h);
        pb.line_to(x, y + h);
        pb.line_to(x, y + h - b);
        if let Some(path) = pb.finish() {
            let stroke = Stroke {
                width: 2.2,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Stroke::default()
            };
            pixmap.stroke_path(
                &path,
                &solid(with_alpha(Color::WHITE, 0.88 * alpha)),
                &stroke,
                Transform::from_scale(scale, scale),
                None,
            );
        }
    }
}

pub fn inset_rect(rect: (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
    let (x, y, w, h) = rect;
    let inset: f32 = if w > 300.0 && h > 200.0 {
        16.0
    } else if w > 110.0 && h > 70.0 {
        8.0
    } else {
        2.0
    };
    let ix = inset.min(w * 0.2);
    let iy = inset.min(h * 0.2);
    (
        x + ix,
        y + iy,
        (w - 2.0 * ix).max(4.0),
        (h - 2.0 * iy).max(4.0),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn inspection_trace(
    pixmap: &mut Pixmap,
    scale: f32,
    rect: (f32, f32, f32, f32),
    trace_progress: f32,
    _scan_progress: f32,
    phase: f32,
    primary: Color,
    google_mode: bool,
    alpha: f32,
) {
    let (_, _, w, h) = rect;
    if w <= 6.0 || h <= 6.0 {
        return;
    }
    let transform = Transform::from_scale(scale, scale);
    let total_len = 2.0 * (w + h);
    let head_dist = total_len * trace_progress.clamp(0.0, 1.0);
    if head_dist <= 1.0 {
        return;
    }

    let tail_span = total_len * 0.45;
    let tail_dist = (head_dist - tail_span).max(0.0);
    let span = head_dist - tail_dist;
    if span <= 1.0 {
        return;
    }

    let end_fade = if trace_progress > 0.88 {
        ((1.0 - trace_progress) / 0.12).clamp(0.0, 1.0)
    } else {
        1.0
    };

    let segs = 36;
    let step_len = span / segs as f32;
    for i in 0..segs {
        let d0 = tail_dist + i as f32 * step_len;
        let d1 = tail_dist + (i + 1) as f32 * step_len;
        let p0 = rect_perimeter_point(rect, d0);
        let p1 = rect_perimeter_point(rect, d1);
        let frac = (i as f32 + 0.5) / segs as f32;
        let seg_color = if google_mode {
            google_color_at(phase + (d0 / total_len) * 1.0)
        } else {
            mix_color(primary, google_blue(), frac)
        };
        let mut pb = PathBuilder::new();
        pb.move_to(p0.0, p0.1);
        pb.line_to(p1.0, p1.1);
        if let Some(path) = pb.finish() {
            let stroke = Stroke {
                width: 1.0 + 1.8 * frac,
                line_cap: LineCap::Round,
                ..Stroke::default()
            };
            pixmap.stroke_path(
                &path,
                &solid(with_alpha(seg_color, frac * 0.94 * end_fade * alpha)),
                &stroke,
                transform,
                None,
            );
        }
    }
}

pub fn rect_perimeter_point(rect: (f32, f32, f32, f32), dist: f32) -> (f32, f32) {
    let (x, y, w, h) = rect;
    let total = 2.0 * (w + h);
    if total <= 0.0 {
        return (x, y);
    }
    let d = dist.rem_euclid(total);
    if d <= w {
        (x + d, y)
    } else if d <= w + h {
        (x + w, y + (d - w))
    } else if d <= 2.0 * w + h {
        (x + w - (d - w - h), y + h)
    } else {
        (x, y + h - (d - 2.0 * w - h))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

pub fn edge_google_border(pixmap: &mut Pixmap, edge: Edge, phase: f32, alpha: f32) {
    let (w, h) = (pixmap.width() as f32, pixmap.height() as f32);
    if w <= 0.0 || h <= 0.0 || alpha <= 0.004 {
        return;
    }

    let (start, end, t0, t1) = match edge {
        Edge::Top => (Point::from_xy(0.0, 0.0), Point::from_xy(w, 0.0), 0.00, 0.32),
        Edge::Right => (Point::from_xy(0.0, 0.0), Point::from_xy(0.0, h), 0.32, 0.50),
        Edge::Bottom => (Point::from_xy(w, 0.0), Point::from_xy(0.0, 0.0), 0.50, 0.82),
        Edge::Left => (Point::from_xy(0.0, h), Point::from_xy(0.0, 0.0), 0.82, 1.00),
    };

    let base_colors: Vec<(f32, Color)> = (0..=8)
        .map(|i| {
            let u = i as f32 / 8.0;
            (u, google_color_at(phase + t0 + (t1 - t0) * u))
        })
        .collect();

    let steps = 14usize;
    for k in 0..steps {
        let f0 = k as f32 / steps as f32;
        let f1 = (k + 1) as f32 / steps as f32;
        let d = (f0 + f1) * 0.5;
        let strip_alpha = 0.58 * (1.0 - d).powf(2.2) * alpha;
        if strip_alpha <= 0.003 {
            continue;
        }
        let layer_stops: Vec<GradientStop> = base_colors
            .iter()
            .map(|&(u, col)| GradientStop::new(u, with_alpha(col, strip_alpha)))
            .collect();
        let Some(shader) = LinearGradient::new(
            start,
            end,
            layer_stops,
            SpreadMode::Pad,
            Transform::identity(),
        ) else {
            continue;
        };
        let paint = Paint {
            shader,
            ..Paint::default()
        };
        let rect = match edge {
            Edge::Top => Rect::from_xywh(0.0, h * f0, w, h * (f1 - f0) + 0.5),
            Edge::Bottom => Rect::from_xywh(0.0, h * (1.0 - f1), w, h * (f1 - f0) + 0.5),
            Edge::Left => Rect::from_xywh(w * f0, 0.0, w * (f1 - f0) + 0.5, h),
            Edge::Right => Rect::from_xywh(w * (1.0 - f1), 0.0, w * (f1 - f0) + 0.5, h),
        };
        if let Some(r) = rect {
            pixmap.fill_rect(r, &paint, Transform::identity(), None);
        }
    }
}

pub fn to_argb8888(pixmap: &Pixmap, canvas: &mut [u8]) {
    let (src, _) = pixmap.data().as_chunks::<4>();
    let (dst, _) = canvas.as_chunks_mut::<4>();
    for (src, dst) in src.iter().zip(dst) {
        *dst = [src[2], src[1], src[0], src[3]];
    }
}

pub fn spinner_angles(elapsed: f32) -> (f32, f32) {
    let start = elapsed * 5.4;
    let sweep = PI * (0.65 + 0.45 * (elapsed * 2.8).sin().abs());
    (start, sweep)
}
