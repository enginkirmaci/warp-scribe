//! Rasterizes Warp Scribe's T08 monochrome tray SVGs to `ksni` ARGB32
//! pixmaps.
//!
//! The four sources are `assets/icons/scribe-tray-{idle,listening,
//! transcribing,error}.svg` (T08). They share the studio-mic geometry and
//! differ only in the second voice's opacity and the live dot / quiet
//! exclamation. No image/SVG crate is a direct dependency of the app, so this
//! small, dependency-free reader understands just the subset those assets use:
//! `g` transforms/opacity/fill/stroke, rounded `rect`, `circle` and stroked
//! `path`s with `M`/`V`/`C` commands, drawn into a supersampled 32×32 ARGB
//! buffer and tinted with the live palette's phase colour.

use crate::tray::TrayPhase;

/// The four T08 tray icon assets.
const IDLE_SVG: &str = include_str!("../assets/icons/scribe-tray-idle.svg");
const LISTENING_SVG: &str = include_str!("../assets/icons/scribe-tray-listening.svg");
const TRANSCRIBING_SVG: &str = include_str!("../assets/icons/scribe-tray-transcribing.svg");
const ERROR_SVG: &str = include_str!("../assets/icons/scribe-tray-error.svg");

/// The monochrome source behind one tray phase.
pub fn source(phase: TrayPhase) -> &'static str {
    match phase {
        TrayPhase::Idle => IDLE_SVG,
        TrayPhase::Recording => LISTENING_SVG,
        TrayPhase::Transcribing => TRANSCRIBING_SVG,
        TrayPhase::Error => ERROR_SVG,
    }
}

/// The ARGB32 network-order pixels for one tray phase at `size` square.
pub fn pixmap(phase: TrayPhase, size: usize, rgb: [u8; 3]) -> Vec<u8> {
    rasterize(source(phase), size, rgb)
}

#[derive(Clone, Copy, Debug)]
struct Matrix {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    e: f32,
    f: f32,
}

impl Matrix {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    fn mul(self, other: Self) -> Self {
        Self {
            a: self.a * other.a + self.c * other.b,
            b: self.b * other.a + self.d * other.b,
            c: self.a * other.c + self.c * other.d,
            d: self.b * other.c + self.d * other.d,
            e: self.a * other.e + self.c * other.f + self.e,
            f: self.b * other.e + self.d * other.f + self.f,
        }
    }

    fn apply(self, x: f32, y: f32) -> (f32, f32) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    fn inverse_apply(self, x: f32, y: f32) -> Option<(f32, f32)> {
        let det = self.a * self.d - self.b * self.c;
        if det.abs() < f32::EPSILON {
            return None;
        }
        let dx = x - self.e;
        let dy = y - self.f;
        Some((
            (self.d * dx - self.c * dy) / det,
            (self.a * dy - self.b * dx) / det,
        ))
    }

    fn scale_factor(self) -> f32 {
        (self.a * self.d - self.b * self.c).abs().sqrt()
    }
}

#[derive(Clone, Copy, Debug)]
struct State {
    transform: Matrix,
    opacity: f32,
    fill: bool,
    stroke: bool,
    stroke_width: f32,
}

impl Default for State {
    fn default() -> Self {
        Self {
            transform: Matrix::IDENTITY,
            opacity: 1.0,
            fill: true,
            stroke: false,
            stroke_width: 1.0,
        }
    }
}

#[derive(Clone, Debug)]
enum Shape {
    FillRoundRect {
        matrix: Matrix,
        opacity: f32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        rx: f32,
    },
    FillCircle {
        matrix: Matrix,
        opacity: f32,
        cx: f32,
        cy: f32,
        r: f32,
    },
    StrokePolyline {
        opacity: f32,
        points: Vec<(f32, f32)>,
        half_width: f32,
    },
}

fn attr(tag: &str, name: &str) -> Option<String> {
    // The assets use double-quoted attributes only; scan for `name="`.
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let rest = &tag[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn parse_number(value: &str) -> Option<f32> {
    value.trim().parse::<f32>().ok()
}

fn parse_transform(value: &str) -> Matrix {
    let mut matrix = Matrix::IDENTITY;
    let mut rest = value.trim();
    while let Some(open) = rest.find('(') {
        let name = rest[..open].trim();
        let Some(close) = rest[open..].find(')') else {
            break;
        };
        let args: Vec<f32> = rest[open + 1..open + close]
            .split(|ch: char| ch == ',' || ch.is_whitespace())
            .filter(|part| !part.is_empty())
            .filter_map(parse_number)
            .collect();
        let next = match name {
            "translate" => {
                let x = args.first().copied().unwrap_or(0.0);
                let y = args.get(1).copied().unwrap_or(0.0);
                Matrix {
                    e: x,
                    f: y,
                    ..Matrix::IDENTITY
                }
            }
            "scale" => {
                let x = args.first().copied().unwrap_or(1.0);
                let y = args.get(1).copied().unwrap_or(x);
                Matrix {
                    a: x,
                    d: y,
                    ..Matrix::IDENTITY
                }
            }
            _ => Matrix::IDENTITY,
        };
        matrix = matrix.mul(next);
        rest = &rest[open + close + 1..];
    }
    matrix
}

fn apply_group(state: &State, tag: &str) -> State {
    let mut next = *state;
    if let Some(transform) = attr(tag, "transform") {
        next.transform = next.transform.mul(parse_transform(&transform));
    }
    if let Some(opacity) = attr(tag, "opacity").and_then(|value| parse_number(&value)) {
        next.opacity *= opacity.clamp(0.0, 1.0);
    }
    if let Some(fill) = attr(tag, "fill") {
        next.fill = fill != "none";
    }
    if let Some(stroke) = attr(tag, "stroke") {
        next.stroke = stroke != "none";
    }
    if let Some(width) = attr(tag, "stroke-width").and_then(|value| parse_number(&value)) {
        next.stroke_width = width;
    }
    next
}

fn parse_path_points(d: &str) -> Vec<(f32, f32)> {
    // Walk the original string so each command's numbers are read in order.
    let mut points = Vec::new();
    let mut cursor = (0.0_f32, 0.0_f32);
    let mut chars = d.char_indices().peekable();
    let mut parts: Vec<(char, Vec<f32>)> = Vec::new();
    while let Some((_, ch)) = chars.next() {
        if !ch.is_ascii_alphabetic() {
            continue;
        }
        let start = chars.peek().map_or(d.len(), |(index, _)| *index);
        let mut end = start;
        while end < d.len() {
            let next = d[end..].chars().next().unwrap();
            if next.is_ascii_alphabetic() {
                break;
            }
            end += next.len_utf8();
        }
        let numbers: Vec<f32> = d[start..end]
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|part| !part.is_empty())
            .filter_map(parse_number)
            .collect();
        parts.push((ch, numbers));
    }
    for (command, numbers) in parts {
        match command {
            'M' => {
                if numbers.len() >= 2 {
                    cursor = (numbers[0], numbers[1]);
                    points.push(cursor);
                    let mut index = 2;
                    while index + 1 < numbers.len() {
                        cursor = (numbers[index], numbers[index + 1]);
                        points.push(cursor);
                        index += 2;
                    }
                }
            }
            'V' => {
                for value in numbers {
                    cursor.1 = value;
                    points.push(cursor);
                }
            }
            'H' => {
                for value in numbers {
                    cursor.0 = value;
                    points.push(cursor);
                }
            }
            'C' => {
                let mut index = 0;
                while index + 5 < numbers.len() {
                    let from = cursor;
                    let control1 = (numbers[index], numbers[index + 1]);
                    let control2 = (numbers[index + 2], numbers[index + 3]);
                    let to = (numbers[index + 4], numbers[index + 5]);
                    for step in 1..=24 {
                        let t = step as f32 / 24.0;
                        let u = 1.0 - t;
                        let x = u * u * u * from.0
                            + 3.0 * u * u * t * control1.0
                            + 3.0 * u * t * t * control2.0
                            + t * t * t * to.0;
                        let y = u * u * u * from.1
                            + 3.0 * u * u * t * control1.1
                            + 3.0 * u * t * t * control2.1
                            + t * t * t * to.1;
                        points.push((x, y));
                    }
                    cursor = to;
                    index += 6;
                }
            }
            _ => {}
        }
    }
    points
}

fn parse_svg(svg: &str) -> Vec<Shape> {
    let mut shapes = Vec::new();
    let mut stack = vec![State::default()];
    let mut rest = svg;
    while let Some(open) = rest.find('<') {
        let Some(close) = rest[open..].find('>') else {
            break;
        };
        let tag = &rest[open + 1..open + close];
        rest = &rest[open + close + 1..];
        if tag.starts_with('!') || tag.starts_with('?') {
            continue;
        }
        if let Some(name) = tag.strip_prefix('/') {
            if name.trim() == "g" && stack.len() > 1 {
                stack.pop();
            }
            continue;
        }
        let name = tag
            .split(|ch: char| ch.is_whitespace() || ch == '/')
            .next()
            .unwrap_or("");
        let state = *stack.last().unwrap();
        match name {
            "g" => stack.push(apply_group(&state, tag)),
            "rect" => {
                let mut shape_state = apply_group(&state, tag);
                shape_state.fill = attr(tag, "fill").map_or(state.fill, |fill| fill != "none");
                if !shape_state.fill {
                    continue;
                }
                let x = attr(tag, "x").and_then(|v| parse_number(&v)).unwrap_or(0.0);
                let y = attr(tag, "y").and_then(|v| parse_number(&v)).unwrap_or(0.0);
                let w = attr(tag, "width")
                    .and_then(|v| parse_number(&v))
                    .unwrap_or(0.0);
                let h = attr(tag, "height")
                    .and_then(|v| parse_number(&v))
                    .unwrap_or(0.0);
                let rx = attr(tag, "rx")
                    .and_then(|v| parse_number(&v))
                    .unwrap_or(0.0)
                    .min(w.min(h) / 2.0);
                shapes.push(Shape::FillRoundRect {
                    matrix: shape_state.transform,
                    opacity: shape_state.opacity,
                    x,
                    y,
                    w,
                    h,
                    rx,
                });
            }
            "circle" => {
                let mut shape_state = apply_group(&state, tag);
                shape_state.fill = attr(tag, "fill").map_or(state.fill, |fill| fill != "none");
                if !shape_state.fill {
                    continue;
                }
                let cx = attr(tag, "cx")
                    .and_then(|v| parse_number(&v))
                    .unwrap_or(0.0);
                let cy = attr(tag, "cy")
                    .and_then(|v| parse_number(&v))
                    .unwrap_or(0.0);
                let r = attr(tag, "r").and_then(|v| parse_number(&v)).unwrap_or(0.0);
                shapes.push(Shape::FillCircle {
                    matrix: shape_state.transform,
                    opacity: shape_state.opacity,
                    cx,
                    cy,
                    r,
                });
            }
            "path" => {
                let shape_state = apply_group(&state, tag);
                if !shape_state.stroke {
                    continue;
                }
                let Some(d) = attr(tag, "d") else {
                    continue;
                };
                let points = parse_path_points(&d)
                    .into_iter()
                    .map(|(x, y)| shape_state.transform.apply(x, y))
                    .collect::<Vec<_>>();
                if points.len() < 2 {
                    continue;
                }
                shapes.push(Shape::StrokePolyline {
                    opacity: shape_state.opacity,
                    points,
                    half_width: shape_state.stroke_width * shape_state.transform.scale_factor()
                        / 2.0,
                });
            }
            _ => {}
        }
    }
    shapes
}

fn inside_round_rect(x: f32, y: f32, rx0: f32, ry0: f32, w: f32, h: f32, r: f32) -> bool {
    if x < rx0 || x > rx0 + w || y < ry0 || y > ry0 + h {
        return false;
    }
    if r <= 0.0 {
        return true;
    }
    let cx = x.clamp(rx0 + r, rx0 + w - r);
    let cy = y.clamp(ry0 + r, ry0 + h - r);
    let dx = x - cx;
    let dy = y - cy;
    dx * dx + dy * dy <= r * r
}

fn distance_to_segment(point: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let vx = b.0 - a.0;
    let vy = b.1 - a.1;
    let wx = point.0 - a.0;
    let wy = point.1 - a.1;
    let len2 = vx * vx + vy * vy;
    let t = if len2 <= f32::EPSILON {
        0.0
    } else {
        ((wx * vx + wy * vy) / len2).clamp(0.0, 1.0)
    };
    let px = a.0 + t * vx;
    let py = a.1 + t * vy;
    ((point.0 - px).powi(2) + (point.1 - py).powi(2)).sqrt()
}

fn coverage(shapes: &[Shape], x: f32, y: f32) -> f32 {
    let mut alpha = 0.0_f32;
    for shape in shapes {
        let hit = match shape {
            Shape::FillRoundRect {
                matrix,
                x: rx0,
                y: ry0,
                w,
                h,
                rx,
                ..
            } => matrix
                .inverse_apply(x, y)
                .is_some_and(|(lx, ly)| inside_round_rect(lx, ly, *rx0, *ry0, *w, *h, *rx)),
            Shape::FillCircle {
                matrix, cx, cy, r, ..
            } => matrix
                .inverse_apply(x, y)
                .is_some_and(|(lx, ly)| ((lx - cx).powi(2) + (ly - cy).powi(2)) <= r * r),
            Shape::StrokePolyline {
                points, half_width, ..
            } => points
                .windows(2)
                .any(|pair| distance_to_segment((x, y), pair[0], pair[1]) <= *half_width),
        };
        if hit {
            let shape_alpha = match shape {
                Shape::FillRoundRect { opacity, .. }
                | Shape::FillCircle { opacity, .. }
                | Shape::StrokePolyline { opacity, .. } => *opacity,
            };
            alpha += shape_alpha * (1.0 - alpha);
        }
    }
    alpha.clamp(0.0, 1.0)
}

fn rasterize(svg: &str, size: usize, rgb: [u8; 3]) -> Vec<u8> {
    let shapes = parse_svg(svg);
    let samples_per_pixel = 4usize;
    let view = 24.0_f32;
    let mut data = Vec::with_capacity(size * size * 4);
    let step = 1.0 / samples_per_pixel as f32;
    for py in 0..size {
        for px in 0..size {
            let mut alpha = 0.0_f32;
            for sy in 0..samples_per_pixel {
                for sx in 0..samples_per_pixel {
                    let x = (px as f32 + (sx as f32 + 0.5) * step) * view / size as f32;
                    let y = (py as f32 + (sy as f32 + 0.5) * step) * view / size as f32;
                    alpha += coverage(&shapes, x, y);
                }
            }
            alpha /= (samples_per_pixel * samples_per_pixel) as f32;
            let a = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
            data.extend_from_slice(&[a, rgb[0], rgb[1], rgb[2]]);
        }
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_phase_rasterizes_its_own_non_empty_pixmap() {
        let phases = [
            TrayPhase::Idle,
            TrayPhase::Recording,
            TrayPhase::Transcribing,
            TrayPhase::Error,
        ];
        let pixmaps: Vec<Vec<u8>> = phases
            .iter()
            .map(|phase| pixmap(*phase, 32, [255, 255, 255]))
            .collect();
        for data in &pixmaps {
            assert_eq!(data.len(), 32 * 32 * 4);
            let opaque = data
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|pixel| pixel[0] > 0)
                .count();
            assert!(opaque > 80, "the mic glyph draws pixels: {opaque}");
        }
        for (index, first) in pixmaps.iter().enumerate() {
            for second in pixmaps.iter().skip(index + 1) {
                assert_ne!(first, second, "each phase has its own asset");
            }
        }
    }

    #[test]
    fn the_pixmap_takes_the_requested_tint() {
        let data = pixmap(TrayPhase::Error, 32, [230, 90, 90]);
        assert!(
            data.as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[0] > 0 && pixel[1] == 230 && pixel[2] == 90)
        );
    }

    #[test]
    fn the_assets_are_the_t08_tray_sources() {
        for phase in [
            TrayPhase::Idle,
            TrayPhase::Recording,
            TrayPhase::Transcribing,
            TrayPhase::Error,
        ] {
            assert!(source(phase).contains("viewBox"));
            assert!(source(phase).contains("translate(12 12)"));
        }
    }
}
