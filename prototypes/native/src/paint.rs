use crate::settings::config::{Appearance, Config, Mode};
use std::cell::{Cell, RefCell};
use tiny_skia::{Color, Paint, PathBuilder, Pixmap, PremultipliedColorU8, Rect, Transform};
use winit::window::Theme;

mod backdrop;
mod cache;
mod feedback;
mod icons;
mod motion;
mod raster;
mod readout;
mod text;
mod transition;
pub use feedback::Feedback;
pub use icons::Icon;
pub use motion::Flow;
pub(crate) use text::TextStyle;

pub const BG: u32 = 0x0d0f11;
pub const PANEL: u32 = 0x14171a;
pub const EDGE: u32 = 0x282b2e;
pub const WHITE: u32 = 0xf3f5f8;
pub const SUB: u32 = 0xb3bfce;
pub const DIM: u32 = 0x919dac;
pub const MINT: u32 = 0x64edc6;
pub const WARN: u32 = 0xffb457;
pub const SERIES: [u32; 6] = [0x65edc6, 0x9ca7ff, 0xffac66, 0x72c9ff, 0xe29bff, 0xa6db85];

/// Stable FNV-1a seed for illustrations that must survive sorting and filtering.
pub fn identity_seed(key: &str) -> usize {
    key.bytes().fold(0x811c9dc5u32, |hash, b| (hash ^ u32::from(b)).wrapping_mul(0x01000193)) as usize
}

/// Body text, list rows and contextual page bars.
pub const BODY: i32 = 13;
pub const ROW: i32 = 28;
pub const BAR: i32 = 36;

/// Baseline that centres one line of `size` px text in a box, like a CSS line box with Inter metrics.
pub fn baseline(top: i32, height: i32, size: i32) -> i32 {
    let (ascent, descent) = (0.96875, 0.2421875);
    top + ((height as f32 - (ascent + descent) * size as f32) / 2. + ascent * size as f32).round() as i32
}

// One event thread paints every screen. Resolve tokens before blending, including
// the free mix() used by the Fleet chart. Keep literal preview colors intact.
#[derive(Clone, Copy)]
struct Style {
    appearance: Appearance,
    system_light: bool,
    light: bool,
    swatch: [u32; 6],
}

impl Style {
    fn new(appearance: Appearance, system_light: bool) -> Self {
        let light = appearance.mode == Mode::Light || appearance.mode == Mode::System && system_light;
        Self { appearance, system_light, light, swatch: appearance.swatch(light) }
    }

    fn resolve(self, token: u32) -> u32 {
        let [bg, panel, ink, tint, second, third] = self.swatch;
        let shade = |ratio| interpolate(bg, ink, ratio);
        let day = |dark, light| if self.light { light } else { dark };
        match token {
            BG => bg,
            PANEL => panel,
            EDGE => shade(0.11),
            WHITE => ink,
            SUB => shade(if self.light { 0.80 } else { 0.73 }),
            DIM => shade(if self.light { 0.68 } else { 0.60 }),
            MINT => self.appearance.accent.color(self.light, tint),
            WARN => day(0xffb566, 0x8a4800),
            0x65edc6 => tint,
            0x9ca7ff => second,
            0xffac66 => third,
            0x72c9ff => day(0xf59ace, 0xa22b65),
            0xe29bff => day(0x7bd8eb, 0x05657e),
            0xa6db85 => day(0xe2d471, 0x766000),
            0x101215 => interpolate(bg, panel, 0.48),
            0x15181c => shade(0.035),
            0x17191c => shade(0.045),
            0x48505b => shade(0.42),
            // Workload categories have their own colors.
            0xf2b96a | 0x86bcff | 0xf49165 | 0xb29df2 | 0xe1d27c | 0x9bd798 | 0xf489aa | 0x5bd7ea | 0xff9588
            | 0xabb8ff
                if self.light =>
            {
                interpolate(token, 0, 0.48)
            }
            _ => token,
        }
    }
}

#[cfg(not(test))]
fn startup_appearance() -> Appearance {
    Config::load().appearance
}

#[cfg(test)]
fn startup_appearance() -> Appearance {
    Config::default().appearance
}

thread_local! {
    static STYLE: Cell<Style> = Cell::new(Style::new(startup_appearance(), false));
}

pub fn apply(appearance: Appearance) {
    STYLE.set(Style::new(appearance, STYLE.get().system_light));
}

pub fn appearance() -> Appearance {
    STYLE.get().appearance
}

pub fn light() -> bool {
    STYLE.get().light
}

fn resolve(token: u32) -> u32 {
    STYLE.get().resolve(token)
}

pub fn mix(a: u32, b: u32, ratio: f32) -> u32 {
    interpolate(resolve(a), resolve(b), ratio)
}

pub(crate) fn interpolate(a: u32, b: u32, ratio: f32) -> u32 {
    let channel = |shift: u32| {
        let x = ((a >> shift) & 255) as f32;
        let y = ((b >> shift) & 255) as f32;
        ((x + (y - x) * ratio).round() as u32) << shift
    };
    channel(16) | channel(8) | channel(0)
}

fn color(c: u32) -> Color {
    let c = resolve(c);
    Color::from_rgba8((c >> 16) as u8, (c >> 8) as u8, c as u8, 255)
}

// Let LLVM use a single byte shuffle for RGBA -> 0RGB on wide x86
// vectors, including translated spans on the first frame of a page change.
fn copy_pixels(dst: &mut [u32], src: &[[u8; 4]]) {
    #[inline(always)]
    fn convert(dst: &mut [u32], src: &[[u8; 4]]) {
        for (pixel, rgba) in dst.iter_mut().zip(src) {
            *pixel = u32::from_be_bytes(*rgba) >> 8;
        }
    }
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        #[target_feature(enable = "avx2")]
        fn wide(dst: &mut [u32], src: &[[u8; 4]]) {
            convert(dst, src);
        }
        // SAFETY: the CPU feature was checked above. Both paths use the same slices.
        return unsafe { wide(dst, src) };
    }
    convert(dst, src);
}

pub struct Canvas {
    pub guest: Option<crate::guest_surface::Target>,
    pub companion: Option<crate::guest_surface::Target>,
    pub frame: Pixmap,
    pub motion: motion::Motion,
    pub scale: f32,
    pane: Option<crate::ui::Area>,
    text: RefCell<text::Text>,
    sky: Pixmap,
    /// The landscape at the device size it was last drawn.
    scaled_sky: Option<Pixmap>,
    pub(crate) clip: Option<tiny_skia::Mask>,
    /// Physical clip rectangle [left, top, right, bottom] while a clip is set.
    clip_rect: Option<[usize; 4]>,
    /// The last clip mask and its rectangle, kept so a per-frame clip doesn't rebuild a frame-sized mask.
    spare: Option<(tiny_skia::Mask, [usize; 4])>,
    shapes: cache::Cache<raster::Shape, raster::Coverage>,
    icons: cache::Cache<(Icon, u32, u32), Pixmap>,
    bundles: cache::Cache<raster::Bundle, raster::Strands>,
    feedback: feedback::State,
    backdrop: backdrop::Backdrop,
    layer: readout::Layer,
}

impl Canvas {
    pub fn new() -> Self {
        let ttf =
            woff2_patched::convert_woff2_to_ttf(&mut &include_bytes!("../../../web/fonts/inter.woff2")[..]).unwrap();
        let sky = Pixmap::decode_png(include_bytes!("../assets/sky.png")).unwrap();
        let mut frame = Pixmap::new(1, 1).unwrap();
        frame.fill(color(BG));
        let text = RefCell::new(text::Text::new(&ttf));
        Self {
            frame,
            guest: None,
            pane: None,
            companion: None,
            scale: 1.,
            text,
            sky,
            scaled_sky: None,
            clip: None,
            clip_rect: None,
            spare: None,
            shapes: cache::Cache::new(2 << 20),
            icons: cache::Cache::new(4 << 20),
            bundles: cache::Cache::new(1 << 20),
            feedback: Default::default(),
            backdrop: Default::default(),
            layer: Default::default(),
            motion: Default::default(),
        }
    }

    pub fn set_system_theme(&mut self, theme: Option<Theme>) {
        STYLE.set(Style::new(STYLE.get().appearance, theme == Some(Theme::Light)));
    }

    pub fn pane(&mut self, area: Option<crate::ui::Area>) {
        self.pane = area;
        self.set_bounds(None);
    }

    pub fn set_clip(&mut self, area: Option<crate::ui::Area>) {
        self.set_bounds(area);
        self.prepare_mask();
    }

    /// Text, icons, rectangles and cached shapes clip by bounds alone.
    /// Defer the full device-sized path mask until a path crosses an edge.
    pub fn set_bounds(&mut self, area: Option<crate::ui::Area>) {
        let (width, height) = (self.frame.width(), self.frame.height());
        if let Some(mask) = self.clip.take() {
            self.spare = self.clip_rect.take().map(|rect| (mask, rect));
        }
        self.clip_rect = None;
        let area = match (area, self.pane) {
            (Some(a), Some(b)) => {
                let x = a.x.max(b.x);
                let y = a.y.max(b.y);
                crate::ui::Area { x, y, w: (a.x + a.w).min(b.x + b.w) - x, h: (a.y + a.h).min(b.y + b.h) - y }
            }
            (Some(a), None) | (None, Some(a)) => a,
            _ => return,
        };
        let px = |v: i32, max: u32| ((v as f32 * self.scale).round().max(0.) as u32).min(max) as usize;
        let rect = [
            px(area.x, width),
            px(area.y, height),
            px(area.x + area.w.max(0), width),
            px(area.y + area.h.max(0), height),
        ];
        self.clip_rect = Some(rect);
    }

    fn path_clip(&mut self, a: crate::ui::Area) {
        if self.clip.is_some() {
            return;
        }
        let Some([left, top, right, bottom]) = self.clip_rect else { return };
        let device = |x: i32| x as f32 * self.scale;
        if device(a.x - 2) < left as f32
            || device(a.y - 2) < top as f32
            || device(a.x + a.w + 2) > right as f32
            || device(a.y + a.h + 2) > bottom as f32
        {
            self.prepare_mask();
        }
    }

    fn prepare_mask(&mut self) {
        if self.clip.is_some() {
            return;
        }
        let Some(rect) = self.clip_rect else { return };
        let (width, height) = (self.frame.width(), self.frame.height());
        let reuse = self.spare.take().filter(|(mask, _)| mask.width() == width && mask.height() == height);
        let mask = match reuse {
            Some((mask, old)) if old == rect => mask,
            reuse => {
                let Some(mut mask) = reuse.map(|(mask, _)| mask).or_else(|| tiny_skia::Mask::new(width, height)) else {
                    return;
                };
                let [left, top, right, bottom] = rect;
                let data = mask.data_mut();
                data.fill(0);
                for row in top..bottom {
                    data[row * width as usize + left..row * width as usize + right.max(left)].fill(255);
                }
                mask
            }
        };
        self.clip = Some(mask);
    }

    pub fn measure(&self, size: i32, text: &str) -> i32 {
        let mut fonts = self.text.borrow_mut();
        let run = fonts.run(self.scale, size, TextStyle::Normal);
        let width: f32 = fonts.advances(&run, text).sum();
        (width / self.scale).round() as i32
    }

    /// UTF-8 prefix and logical advance, with the same rounding and fallback as painting.
    pub(crate) fn fit_text(&self, (size, style): (i32, TextStyle), text: &str, max: i32) -> (usize, i32) {
        let mut fonts = self.text.borrow_mut();
        let run = fonts.run(self.scale, size, style);
        let mut pen = 0.;
        for (i, ch) in text.char_indices() {
            let (_, advance) = fonts.layout(&run, ch);
            if ((pen + advance) / self.scale).round() > max as f32 {
                return (i, (pen / self.scale).round() as i32);
            }
            pen += advance;
        }
        (text.len(), (pen / self.scale).round() as i32)
    }

    pub fn start(&mut self, width: u32, height: u32, scale: f32) {
        self.guest = None;
        self.companion = None;
        if self.scale != scale || self.frame.width() != width || self.frame.height() != height {
            self.motion.reset_transition();
        }
        self.scale = scale;
        if self.frame.width() != width || self.frame.height() != height {
            self.frame = Pixmap::new(width, height).unwrap();
        }
        self.frame.fill(color(BG));
        self.layer = Default::default();
        self.feedback.start();
        if !std::mem::take(&mut self.backdrop.seen) {
            self.backdrop = Default::default();
        }
        self.motion.clear();
    }

    /// Visible device bounds [left, top, right, bottom]: the clip, else the frame.
    fn bounds(&self) -> [i32; 4] {
        let full = [0, 0, self.frame.width() as usize, self.frame.height() as usize];
        self.clip_rect.unwrap_or(full).map(|v| v as i32)
    }

    /// The landscape behind the browser space name. It sits on whole device pixels and is
    /// scaled once for a size, so a still page only blends it.
    pub fn sky(&mut self, x: i32, y: i32, width: i32) {
        let edge = |v: i32| (v as f32 * self.scale).round() as i32;
        let (left, top) = (edge(x), edge(y));
        let wide = (edge(x + width) - left).max(0) as u32;
        let tall = (wide as f32 * self.sky.height() as f32 / self.sky.width() as f32).round() as u32;
        if self.scaled_sky.as_ref().is_none_or(|image| image.width() != wide) {
            let Some(mut image) = Pixmap::new(wide, tall) else { return };
            let paint = tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bilinear, ..Default::default() };
            let (sx, sy) = (wide as f32 / self.sky.width() as f32, tall as f32 / self.sky.height() as f32);
            image.draw_pixmap(0, 0, self.sky.as_ref(), &paint, Transform::from_scale(sx, sy), None);
            self.scaled_sky = Some(image);
        }
        let bounds = self.bounds();
        let stride = self.frame.width() as usize;
        let image = self.scaled_sky.as_ref().unwrap();
        raster::draw_over(self.frame.pixels_mut(), stride, (left, top), image, bounds);
    }

    /// Fills an opaque rectangle. Charts paint thousands per frame, so this writes pixels
    /// directly with tiny-skia's exact non-antialiased coverage instead of building a pipeline.
    pub fn draw_raster(&mut self, left: i32, top: i32, image: &Pixmap) {
        let bounds = self.bounds();
        let stride = self.frame.width() as usize;
        raster::draw_over(self.frame.pixels_mut(), stride, (left, top), image, bounds);
    }

    pub fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: u32) {
        let Some(rect) = Rect::from_xywh(x as f32, y as f32, w as f32, h as f32) else { return };
        let (width, height) = (self.frame.width() as i32, self.frame.height() as i32);
        let [left, top, right, bottom] = device_rect(rect, self.scale);
        let [cl, ct, cr, cb] = self.clip_rect.map_or([0, 0, width, height], |r| r.map(|v| v as i32));
        let (left, right) = (left.max(cl).max(0), right.min(cr).min(width));
        let (top, bottom) = (top.max(ct).max(0), bottom.min(cb).min(height));
        if left >= right || top >= bottom {
            return;
        }
        let c = resolve(c);
        let pixel = PremultipliedColorU8::from_rgba((c >> 16) as u8, (c >> 8) as u8, c as u8, 255).unwrap();
        let pixels = self.frame.pixels_mut();
        for row in top..bottom {
            let start = (row * width) as usize;
            pixels[start + left as usize..start + right as usize].fill(pixel);
        }
    }

    pub fn line(&mut self, x: i32, y: i32, points: &[(i32, i32)], c: u32) {
        let mut path = PathBuilder::new();
        path.move_to(points[0].0 as f32, points[0].1 as f32);
        for &(dx, dy) in &points[1..] {
            path.line_to(dx as f32, dy as f32);
        }
        let mut paint = Paint::default();
        paint.set_color(color(c));
        let transform = Transform::from_translate(x as f32, y as f32).post_scale(self.scale, self.scale);
        let stroke = tiny_skia::Stroke { width: 1.4, ..Default::default() };
        self.prepare_mask();
        self.frame.stroke_path(&path.finish().unwrap(), &paint, &stroke, transform, self.clip.as_ref());
    }

    /// Four-pixel pitch. Keep a visible remainder on both sides of a partial reading.
    pub fn meter(&mut self, area: crate::ui::Area, fraction: f64, ink: u32) {
        let count = area.w / 4;
        let filled = (fraction * f64::from(count)).round() as i32;
        let filled = filled.max(i32::from(fraction > 0.)).min(count - i32::from(fraction < 1.));
        for i in 0..count {
            self.rect(area.x + i * 4, area.y, 2, area.h, if i < filled { ink } else { mix(BG, WHITE, 0.17) });
        }
    }

    pub fn dot(&mut self, x: i32, y: i32, c: u32) {
        self.circle(x, y, 3.6, c);
    }

    pub fn circle(&mut self, x: i32, y: i32, radius: f32, c: u32) {
        let Some(path) = PathBuilder::from_circle(x as f32, y as f32, radius) else { return };
        let r = radius.ceil() as i32;
        self.path_clip(crate::ui::Area { x: x - r, y: y - r, w: r * 2, h: r * 2 });
        let mut paint = Paint::default();
        paint.set_color(color(c));
        self.frame.fill_path(
            &path,
            &paint,
            Default::default(),
            Transform::from_scale(self.scale, self.scale),
            self.clip.as_ref(),
        );
    }

    pub fn text(&mut self, x: i32, y: i32, size: i32, c: u32, text: &str, max: i32) -> i32 {
        self.styled_text(x, y, (size, TextStyle::Normal), c, text, max)
    }

    pub(crate) fn styled_text(
        &mut self,
        x: i32,
        y: i32,
        (size, style): (i32, TextStyle),
        c: u32,
        text: &str,
        max: i32,
    ) -> i32 {
        let c = resolve(c);
        let scale = self.scale;
        let mut fonts = self.text.borrow_mut();
        let run = fonts.run(scale, size, style);
        let (width, height) = (self.frame.width() as usize, self.frame.height() as usize);
        let [left, top, right, bottom] = self.clip_rect.unwrap_or([0, 0, width, height]).map(|v| v as i32);
        let origin = x as f32 * scale;
        let baseline = (y as f32 * scale).round() as i32;
        // Lines outside the visible rows still lay out, so the returned width stays exact.
        let reach = (size as f32 * scale * 2.) as i32 + 2;
        let visible = baseline + reach > top && baseline - reach < bottom;
        let pixels = self.frame.pixels_mut();
        let mut pen = 0.;
        for ch in text.chars() {
            let (glyph, advance) = fonts.layout(&run, ch);
            if ((pen + advance) / scale).round() > max as f32 {
                break;
            }
            if visible && let Some((gx, bitmap)) = fonts.bitmap(&run, glyph, origin + pen) {
                let x0 = gx + bitmap.left;
                let y0 = baseline + bitmap.top;
                let columns = (left - x0).max(0) as usize..(right - x0).clamp(0, bitmap.width as i32) as usize;
                for (row, line) in bitmap.coverage.chunks_exact(bitmap.width).enumerate() {
                    let py = y0 + row as i32;
                    if py < top || py >= bottom || columns.is_empty() {
                        continue;
                    }
                    let offset = (py as usize * width).wrapping_add(x0 as isize as usize);
                    for col in columns.clone() {
                        let a = line[col];
                        if a != 0 {
                            blend8(&mut pixels[offset.wrapping_add(col)], c, a);
                        }
                    }
                }
            }
            pen += advance;
        }
        x + (pen / scale).round() as i32
    }

    /// Fills a rounded rectangle through its cached antialiased coverage, so large cards and
    /// pills cost a blend instead of a full path rasterization every frame.
    pub fn rounded(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, c: u32) {
        if w > 0 && h > 0 {
            let (dx, dy) = (x as f32 * self.scale, y as f32 * self.scale);
            let (ox, oy) = (dx.floor(), dy.floor());
            let key = raster::Shape {
                w,
                h,
                r,
                scale: self.scale.to_bits(),
                fx: (dx - ox).to_bits(),
                fy: (dy - oy).to_bits(),
            };
            let bounds = self.bounds();
            let stride = self.frame.width() as usize;
            let coverage = self.shapes.get(key, || key.coverage());
            raster::fill_coverage(
                self.frame.pixels_mut(),
                stride,
                (ox as i32, oy as i32),
                coverage,
                bounds,
                resolve(c),
            );
            return;
        }
        let Some(path) = rounded_path(x, y, w, h, r) else { return };
        self.prepare_mask();
        let mut paint = Paint::default();
        paint.set_color(color(c));
        self.frame.fill_path(
            &path,
            &paint,
            Default::default(),
            Transform::from_scale(self.scale, self.scale),
            self.clip.as_ref(),
        );
    }

    pub fn outline(&mut self, area: crate::ui::Area, radius: i32, ink: u32) {
        let Some(path) = rounded_path(area.x, area.y, area.w, area.h, radius) else { return };
        self.path_clip(area);
        let mut paint = Paint::default();
        paint.set_color(color(ink));
        self.frame.stroke_path(
            &path,
            &paint,
            &tiny_skia::Stroke::default(),
            Transform::from_scale(self.scale, self.scale),
            self.clip.as_ref(),
        );
    }

    pub fn chevron(&mut self, x: i32, y: i32) {
        self.icon(Icon::Right, x + 2, y, 16, DIM);
    }

    pub fn arrow(&mut self, x: i32, y: i32, c: u32) {
        self.icon(Icon::External, x + 4, y + 4, 16, c);
    }

    pub fn disconnected(&mut self, x: i32, y: i32, c: u32) {
        self.line(x, y, &[(0, 0), (12, 12)], c);
        self.line(x, y, &[(1, 4), (6, 2), (12, 4)], c);
        self.line(x, y, &[(3, 7), (6, 5), (9, 7)], c);
        self.rect(x + 5, y + 9, 2, 2, c);
    }

    pub fn guest_surface(&mut self, id: u64, area: [i32; 4]) -> bool {
        let Some(target) = crate::guest_surface::target(id, area) else {
            return false;
        };
        self.companion = self.guest.replace(target);
        let [x, y, w, h] = area.map(|v| v.max(0) as usize);
        let stride = self.frame.width() as usize;
        for row in self.frame.pixels_mut().chunks_exact_mut(stride).skip(y).take(h) {
            row[x.min(stride)..(x + w).min(stride)].fill(PremultipliedColorU8::TRANSPARENT);
        }
        true
    }

    /// Writes the frame as 0RGB words, the layout softbuffer presents.
    pub fn copy_to(&self, buffer: &mut [u32]) {
        copy_pixels(buffer, self.frame.data().as_chunks::<4>().0);
    }

    pub fn height(&self) -> i32 {
        (self.frame.height() as f32 / self.scale) as i32
    }
    pub fn width(&self) -> i32 {
        (self.frame.width() as f32 / self.scale) as i32
    }

    pub fn ring(&mut self, x: i32, y: i32, ink: u32) {
        self.prepare_mask();
        let path = PathBuilder::from_circle(x as f32, y as f32, 12.5).unwrap();
        let mut paint = Paint::default();
        paint.set_color(color(ink));
        let stroke = tiny_skia::Stroke { width: 3.6, ..Default::default() };
        self.frame.stroke_path(
            &path,
            &paint,
            &stroke,
            Transform::from_scale(self.scale, self.scale),
            self.clip.as_ref(),
        );
    }

    pub fn strands(&mut self, from: (i32, i32), to: (i32, i32), ink: u32, count: usize, dashed: bool) {
        let key = raster::Bundle { from, to, count, dashed, scale: self.scale.to_bits() };
        let bounds = self.bounds();
        let stride = self.frame.width() as usize;
        let strands = self.bundles.get(key, || key.coverage());
        raster::blend_strands(self.frame.pixels_mut(), stride, strands, bounds, resolve(ink));
        self.dot(from.0, from.1, ink);
        self.dot(to.0, to.1, ink);
    }
}

#[cfg(test)]
mod tests;

/// The pixels tiny-skia covers for a non-antialiased rect. An identity transform rounds the
/// edges and keeps at least one pixel; a scale goes through the path scan converter, which
/// truncates to 26.6 fixed point and rounds to the nearest pixel centre.
fn device_rect(rect: Rect, scale: f32) -> [i32; 4] {
    if scale == 1. {
        let round = |v: f32| (v.floor() + 0.5) as i32;
        let (left, top) = (round(rect.left()), round(rect.top()));
        [left, top, left + (round(rect.right()) - left).max(1), top + (round(rect.bottom()) - top).max(1)]
    } else {
        let round = |v: f32| (((v * scale * 64.) as i32) + 32) >> 6;
        [round(rect.left()), round(rect.top()), round(rect.right()), round(rect.bottom())]
    }
}

fn rounded_path(x: i32, y: i32, w: i32, h: i32, r: i32) -> Option<tiny_skia::Path> {
    let (x, y, u, v, r) = (x as f32, y as f32, (x + w) as f32, (y + h) as f32, r as f32);
    let mut path = PathBuilder::new();
    path.move_to(x + r, y);
    path.line_to(u - r, y);
    path.quad_to(u, y, u, y + r);
    path.line_to(u, v - r);
    path.quad_to(u, v, u - r, v);
    path.line_to(x + r, v);
    path.quad_to(x, v, x, v - r);
    path.line_to(x, y + r);
    path.quad_to(x, y, x + r, y);
    path.close();
    path.finish()
}

fn blend8(pixel: &mut PremultipliedColorU8, c: u32, a: u8) {
    let a = u32::from(a);
    let channel = |bg: u8, fg: u32| ((u32::from(bg) * (255 - a) + fg * a + 127) / 255) as u8;
    *pixel = PremultipliedColorU8::from_rgba(
        channel(pixel.red(), (c >> 16) & 255),
        channel(pixel.green(), (c >> 8) & 255),
        channel(pixel.blue(), c & 255),
        255,
    )
    .unwrap();
}

#[cfg(test)]
fn blend(pixel: &mut PremultipliedColorU8, c: u32, a: f32) {
    let channel = |bg: u8, fg: u8| (bg as f32 + (fg as f32 - bg as f32) * a) as u8;
    *pixel = PremultipliedColorU8::from_rgba(
        channel(pixel.red(), (c >> 16) as u8),
        channel(pixel.green(), (c >> 8) as u8),
        channel(pixel.blue(), c as u8),
        255,
    )
    .unwrap();
}
