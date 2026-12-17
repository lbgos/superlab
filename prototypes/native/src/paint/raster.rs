use super::cache::Weigh;
use tiny_skia::{FillRule, Mask, Pixmap, PremultipliedColorU8, Transform};

/// Antialiased coverage of a shape whose device origin was floored to whole pixels.
pub(super) struct Coverage {
    pub width: usize,
    pub data: Box<[u8]>,
    /// Per row, the fully covered span [start, end) that fills without blending.
    solid: Box<[(u32, u32)]>,
}

impl Coverage {
    fn new(width: usize, data: Box<[u8]>) -> Self {
        let solid = data
            .chunks_exact(width.max(1))
            .map(|row| {
                let start = row.iter().position(|&a| a == 255).unwrap_or(row.len());
                let end = start + row[start..].iter().take_while(|&&a| a == 255).count();
                (start as u32, end as u32)
            })
            .collect();
        Self { width, data, solid }
    }
}

impl Weigh for Coverage {
    fn bytes(&self) -> usize {
        self.data.len()
    }
}

impl Weigh for Pixmap {
    fn bytes(&self) -> usize {
        self.data().len()
    }
}

/// A rounded rectangle in logical units, at a scale and a fractional device offset.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Shape {
    pub w: i32,
    pub h: i32,
    pub r: i32,
    pub scale: u32,
    pub fx: u32,
    pub fy: u32,
}

impl Shape {
    /// tiny-skia rasterizes the path, so corners match its antialiasing.
    pub fn coverage(self) -> Coverage {
        let scale = f32::from_bits(self.scale);
        let (fx, fy) = (f32::from_bits(self.fx), f32::from_bits(self.fy));
        let width = (fx + self.w as f32 * scale).ceil() as u32 + 1;
        let height = (fy + self.h as f32 * scale).ceil() as u32 + 1;
        let path = super::rounded_path(0, 0, self.w, self.h, self.r);
        let mask = path.zip(Mask::new(width, height)).map(|(path, mut mask)| {
            mask.fill_path(&path, FillRule::Winding, true, Transform::from_scale(scale, scale).post_translate(fx, fy));
            mask
        });
        match mask {
            Some(mask) => Coverage::new(width as usize, mask.data().into()),
            None => Coverage::new(0, Box::new([])),
        }
    }
}

/// Visible device rectangle [left, top, right, bottom] for a `width`×`height` block at (x, y).
pub(super) fn visible(x: i32, y: i32, width: usize, height: usize, bounds: [i32; 4]) -> Option<[i32; 4]> {
    let [cl, ct, cr, cb] = bounds;
    let area = [x.max(cl), y.max(ct), (x + width as i32).min(cr), (y + height as i32).min(cb)];
    (area[0] < area[2] && area[1] < area[3]).then_some(area)
}

/// Fills an opaque color through 8-bit coverage.
pub(super) fn fill_coverage(
    pixels: &mut [PremultipliedColorU8],
    stride: usize,
    (x, y): (i32, i32),
    coverage: &Coverage,
    bounds: [i32; 4],
    c: u32,
) {
    let height = coverage.data.len().checked_div(coverage.width).unwrap_or(0);
    let Some([left, top, right, bottom]) = visible(x, y, coverage.width, height, bounds) else { return };
    let solid = PremultipliedColorU8::from_rgba((c >> 16) as u8, (c >> 8) as u8, c as u8, 255).unwrap();
    for py in top..bottom {
        let line = (py - y) as usize;
        let source = &coverage.data[line * coverage.width..][(left - x) as usize..(right - x) as usize];
        let row = &mut pixels[py as usize * stride..][left as usize..right as usize];
        let (start, end) = coverage.solid[line];
        let span = |v: u32| (v as i32 + x - left).clamp(0, right - left) as usize;
        let (start, end) = (span(start), span(end).max(span(start)));
        let (head, rest) = row.split_at_mut(start);
        let (body, tail) = rest.split_at_mut(end - start);
        body.fill(solid);
        for (pixel, &a) in head.iter_mut().zip(&source[..start]).chain(tail.iter_mut().zip(&source[end..])) {
            match a {
                0 => {}
                255 => *pixel = solid,
                a => super::blend8(pixel, c, a),
            }
        }
    }
}

/// Draws a premultiplied image with source-over.
pub(super) fn draw_over(
    pixels: &mut [PremultipliedColorU8],
    stride: usize,
    (x, y): (i32, i32),
    image: &Pixmap,
    bounds: [i32; 4],
) {
    let width = image.width() as usize;
    let Some([left, top, right, bottom]) = visible(x, y, width, image.height() as usize, bounds) else { return };
    for py in top..bottom {
        let source = &image.pixels()[(py - y) as usize * width..][(left - x) as usize..(right - x) as usize];
        let row = &mut pixels[py as usize * stride..][left as usize..right as usize];
        for (pixel, src) in row.iter_mut().zip(source) {
            let a = src.alpha();
            if a == 255 {
                *pixel = *src;
            } else if a != 0 {
                let keep = 255 - u32::from(a);
                let over = |s: u8, d: u8| (u32::from(s) + (u32::from(d) * keep + 127) / 255).min(255) as u8;
                *pixel = PremultipliedColorU8::from_rgba(
                    over(src.red(), pixel.red()),
                    over(src.green(), pixel.green()),
                    over(src.blue(), pixel.blue()),
                    255,
                )
                .unwrap();
            }
        }
    }
}

/// 3/5 of a channel, rounded down, exactly as `c * 3 / 5` for every byte.
pub(super) fn dim_channel(c: u8) -> u8 {
    ((u32::from(c) * 39_322) >> 16) as u8
}

/// Dims the red, green and blue bytes of one RGBA pixel word, keeping alpha.
pub(super) fn dim_pixel(rgba: [u8; 4]) -> [u8; 4] {
    let w = u32::from_le_bytes(rgba);
    let third = |shift: u32| u32::from(dim_channel((w >> shift) as u8)) << shift;
    (third(0) | third(8) | third(16) | (w & 0xff00_0000)).to_le_bytes()
}

/// A ribbon of hairline strands between two logical points.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Bundle {
    pub from: (i32, i32),
    pub to: (i32, i32),
    pub count: usize,
    pub dashed: bool,
    pub scale: u32,
}

/// Column-sparse coverage of a bundle: per device column its top row, data offset and length.
pub(super) struct Strands {
    x0: i32,
    columns: Box<[(i32, u32, u32)]>,
    data: Box<[u8]>,
}

impl Weigh for Strands {
    fn bytes(&self) -> usize {
        self.data.len() + self.columns.len() * 12
    }
}

impl Bundle {
    /// Each strand has exactly one y per x. Sample the bundle once per physical column and use
    /// fractional coverage on the two edges of each hairline; overlaps composite like repeated blends.
    pub fn coverage(self) -> Strands {
        use std::f32::consts::PI;
        let Self { from, to, count, dashed, .. } = self;
        let scale = f32::from_bits(self.scale);
        let n = if dashed { (count * 2).min(8) } else { (3 + count * 3).min(14) };
        let spread = if dashed { 6. } else { (9. + 3.4 * count as f32).min(30.) };
        let x0 = (from.0 as f32 * scale).round() as i32;
        let x1 = (to.0 as f32 * scale).round() as i32;
        let half = 0.45 * scale;
        let (mut columns, mut data, mut sum) = (Vec::new(), Vec::new(), Vec::new());
        for x in x0..x1 {
            let dx = (x - x0) as f32;
            if n == 0 || dashed && (dx / scale) % 6. >= 2. {
                columns.push((0, data.len() as u32, 0));
                continue;
            }
            let t = dx / (x1 - x0) as f32;
            let eased = t * t * (3. - 2. * t);
            let center = from.1 as f32 + (to.1 - from.1) as f32 * eased;
            let twist = spread * (PI * t).sin() * (2. * PI * (t + 0.12)).sin();
            let ys: Vec<f32> = (0..n).map(|i| (center + twist * (i as f32 / (n - 1) as f32 - 0.5)) * scale).collect();
            let top = ys.iter().map(|y| (y - half).floor() as i32).min().unwrap();
            let bottom = ys.iter().map(|y| (y + half).ceil() as i32).max().unwrap();
            sum.clear();
            sum.resize((bottom - top) as usize, 0f32);
            for y in ys {
                let (lo, hi) = (y - half, y + half);
                for row in lo.floor() as i32..hi.ceil() as i32 {
                    let a = (hi.min(row as f32 + 1.) - lo.max(row as f32)) * 0.72;
                    let v = &mut sum[(row - top) as usize];
                    *v += a * (1. - *v);
                }
            }
            columns.push((top, data.len() as u32, sum.len() as u32));
            data.extend(sum.iter().map(|v| (v * 255. + 0.5) as u8));
        }
        Strands { x0, columns: columns.into(), data: data.into() }
    }
}

/// Blends a bundle's coverage in one color.
pub(super) fn blend_strands(
    pixels: &mut [PremultipliedColorU8],
    stride: usize,
    strands: &Strands,
    bounds: [i32; 4],
    c: u32,
) {
    let [left, top, right, bottom] = bounds;
    for (k, &(y0, start, len)) in strands.columns.iter().enumerate() {
        let x = strands.x0 + k as i32;
        if x < left || x >= right {
            continue;
        }
        let rows = (top - y0).max(0)..(bottom - y0).clamp(0, len as i32);
        for j in rows {
            let a = strands.data[start as usize + j as usize];
            if a != 0 {
                super::blend8(&mut pixels[(y0 + j) as usize * stride + x as usize], c, a);
            }
        }
    }
}
