//! A full-resolution separable tent filter. Two width-n box filters have
//! variance (n² - 1) / 6, so n=10 approximates CSS blur(4px) at 1x.
use super::*;
use std::time::Instant;

#[derive(Default)]
pub(super) struct Backdrop {
    bands: Vec<Band>,
    key: Option<(usize, usize, usize)>,
    pub(super) seen: bool,
    pub(super) pending: bool,
}

#[derive(Default)]
struct Band {
    source: Vec<[u8; 4]>,
    filtered: Vec<[u8; 4]>,
}

impl Canvas {
    pub fn backdrop(&mut self, frame: crate::ui::Area) {
        self.modal();
        self.behind_popup(false);
        let width = self.frame.width() as usize;
        let height = self.frame.height() as usize;
        let radius = ((96. * self.scale * self.scale + 1.).sqrt().round() as usize).clamp(2, 32);
        let key = (width, height, radius);
        let cache = &mut self.backdrop;
        cache.seen = true;
        // Present the complete dialog immediately. Its opaque interior
        // hides most of the page, so only dim the exposed margins here.
        if cache.key.is_none() && !cache.pending {
            cache.pending = true;
            self.veil(frame);
            return;
        }
        cache.pending = false;
        let data = self.frame.data_mut().as_chunks_mut::<4>().0;
        // Compare the actual page pixels. A timer, network reply or selection
        // may change them even while the dialog has exclusive input.
        let mut at = 0;
        let unchanged = cache.key == Some(key)
            && cache.bands.iter().all(|band| {
                let start = at;
                at += band.source.len();
                band.source == data[start..at]
            });
        if !unchanged {
            let start = Instant::now();
            cache.key = Some(key);
            let threads = std::thread::available_parallelism().map_or(1, usize::from).min(8);
            let stripe = height.div_ceil(threads).max(64);
            cache.bands.resize_with(height.div_ceil(stripe), Band::default);
            let input = &*data;
            std::thread::scope(|scope| {
                for (index, band) in cache.bands.iter_mut().enumerate() {
                    scope.spawn(move || {
                        let first = index * stripe;
                        let last = (first + stripe).min(height);
                        band.source.clear();
                        band.source.extend_from_slice(&input[first * width..last * width]);
                        band.filtered.resize(band.source.len(), [0; 4]);
                        blur(input, &mut band.filtered, first, width, radius);
                    });
                }
            });
            trace!("backdrop {width}x{height} {:.2}ms", start.elapsed().as_secs_f64() * 1000.);
        }
        let mut at = 0;
        for band in &cache.bands {
            let next = at + band.filtered.len();
            data[at..next].copy_from_slice(&band.filtered);
            at = next;
        }
    }
    fn veil(&mut self, frame: crate::ui::Area) {
        let width = self.frame.width() as usize;
        let px = |v: i32| (v as f32 * self.scale).round() as usize;
        let left = px(frame.x + 16).min(width);
        let right = px(frame.x + frame.w - 16).clamp(left, width);
        let inside = px(frame.y + 16)..px(frame.y + frame.h - 16);
        let dim = |row: &mut [u8]| {
            for p in row.as_chunks_mut::<4>().0 {
                *p = if p[3] == 0 { [0, 0, 0, 102] } else { raster::dim_pixel(*p) };
            }
        };
        let rows = (self.frame.height() as usize).div_ceil(4).max(256);
        std::thread::scope(|scope| {
            for (band, output) in self.frame.data_mut().chunks_mut(rows * width * 4).enumerate() {
                let inside = &inside;
                scope.spawn(move || {
                    for (i, row) in output.chunks_exact_mut(width * 4).enumerate() {
                        if inside.contains(&(band * rows + i)) {
                            dim(&mut row[..left * 4]);
                            dim(&mut row[right * 4..]);
                        } else {
                            dim(row);
                        }
                    }
                });
            }
        });
    }
}

// Three independent 21-bit lanes hold weighted RGB sums, including the
// fixed-point normalizer. Wrapping differences cancel before each read.
const MASK: u64 = 255 | 255 << 21 | 255 << 42;
const HALF: u64 = (1 | 1 << 21 | 1 << 42) << 11;

fn pack([r, g, b, _]: [u8; 4]) -> u64 {
    u64::from(r) | u64::from(g) << 21 | u64::from(b) << 42
}

fn blur(src: &[[u8; 4]], output: &mut [[u8; 4]], first: usize, w: usize, n: usize) {
    let h = src.len() / w;
    let area = (n * n) as u64;
    let horizontal = 4096 / area;
    let vertical = (0.60 * 4096. / area as f64).round() as u64;
    let rows = output.len() / w;
    // Keep the intermediate rows local to a small strip. The extended
    // source on either side gives exactly the same samples at every seam.
    const TILE: usize = 128;
    let mut tmp = vec![0; TILE * (rows + 2 * n)];
    let mut line = [0u64; TILE + 64];
    for left in (0..w).step_by(TILE) {
        let len = (w - left).min(TILE);
        let start = left.saturating_sub(n);
        let end = (left + len + n).min(w);
        // Large stretches of the backdrop are flat. When the whole filter
        // footprint is identical, evaluate both passes once, with the same
        // per-pass rounding as the sliding sums below.
        let top = first.saturating_sub(n);
        let bottom = (first + rows + n).min(h);
        let sample = &src[top * w + start..top * w + end];
        if sample[1..] == sample[..sample.len() - 1]
            && (top + 1..bottom).all(|y| &src[y * w + start..y * w + end] == sample)
        {
            let row = ((pack(sample[0]) * area * horizontal + HALF) >> 12) & MASK;
            let v = (row * area * vertical + HALF) >> 12;
            let pixel =
                if sample[0][3] == 0 { [0, 0, 0, 102] } else { [v as u8, (v >> 21) as u8, (v >> 42) as u8, 255] };
            for row in output.chunks_exact_mut(w) {
                row[left..left + len].fill(pixel);
            }
            continue;
        }
        let pad = n - (left - start);
        let mut previous = None;
        for i in 0..rows + 2 * n {
            let y = (first + i).saturating_sub(n).min(h - 1);
            let row = &src[y * w + start..y * w + end];
            let at = i * len;
            if previous == Some(row) {
                tmp.copy_within(at - len..at, at);
                continue;
            }
            previous = Some(row);
            line[..pad].fill(pack(row[0]));
            line[pad + row.len()..len + 2 * n].fill(pack(row[row.len() - 1]));
            for (slot, &p) in line[pad..].iter_mut().zip(row) {
                *slot = pack(p);
            }
            let mut diff = 0u64;
            let mut sum = 0;
            for j in 0..n {
                diff = diff.wrapping_add(line[n + j]).wrapping_sub(line[j]);
                sum += line[n + j] * (n - j) as u64 + line[j] * j as u64;
            }
            for (x, v) in tmp[at..at + len].iter_mut().enumerate() {
                *v = ((sum * horizontal + HALF) >> 12) & MASK;
                diff = diff.wrapping_add(line[x] + line[x + 2 * n]).wrapping_sub(2 * line[x + n]);
                sum = sum.wrapping_add(diff);
            }
        }
        let mut sums = [0u64; TILE];
        let mut slopes = [0u64; TILE];
        for j in 0..n {
            for x in 0..len {
                let a = tmp[j * len + x];
                let b = tmp[(n + j) * len + x];
                slopes[x] = slopes[x].wrapping_add(b).wrapping_sub(a);
                sums[x] += b * (n - j) as u64 + a * j as u64;
            }
        }
        for (i, row) in output.chunks_exact_mut(w).enumerate() {
            let a = &tmp[i * len..];
            let b = &a[n * len..];
            let c = &b[n * len..];
            let original = &src[(first + i) * w + left..];
            for (x, pixel) in row[left..left + len].iter_mut().enumerate() {
                let v = (sums[x] * vertical + HALF) >> 12;
                // A direct Wayland guest lives below the native surface. Its
                // transparent pixels get only the same neutral dim as on entry.
                *pixel =
                    if original[x][3] == 0 { [0, 0, 0, 102] } else { [v as u8, (v >> 21) as u8, (v >> 42) as u8, 255] };
                slopes[x] = slopes[x].wrapping_add(a[x] + c[x]).wrapping_sub(2 * b[x]);
                sums[x] = sums[x].wrapping_add(slopes[x]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uniform_tiles_match_the_full_filter_including_at_the_edges() {
        for n in [2, 10, 13, 32] {
            let mut src = vec![[245, 164, 89, 255]; 257 * 100];
            let mut flat = src.clone();
            blur(&src, &mut flat, 0, 257, n);
            // The centre seam now needs the general filter. Its distant
            // corners still have precisely the original filter footprint.
            src[50 * 257 + 127] = [0; 4];
            let mut mixed = src.clone();
            blur(&src, &mut mixed, 0, 257, n);
            assert_eq!(flat[..257], mixed[..257]);
            assert_eq!(flat[257 * 99..], mixed[257 * 99..]);
            assert_eq!(mixed[50 * 257 + 127], [0, 0, 0, 102]);
        }
    }

    #[test]
    fn blur_is_symmetric_across_band_and_tile_boundaries() {
        let w = 257;
        let mut src = vec![[0, 0, 0, 255]; w * 90];
        for y in 40..50 {
            src[y * w + 124..y * w + 133].fill([255, 0, 0, 255]);
        }
        for n in [10, 13] {
            let mut dst = vec![[0; 4]; src.len()];
            let (a, b) = dst.split_at_mut(w * 45);
            blur(&src, a, 0, w, n);
            blur(&src, b, 45, w, n);
            assert!(dst.iter().eq(dst.iter().rev()));
            assert!(dst[45 * w + 133][0] > 0 && dst[45 * w + 128][0] > dst[45 * w + 133][0]);
            assert!(dst.iter().all(|p| p[1..] == [0, 0, 255]));
        }
    }

    #[test]
    fn neither_opening_nor_blurred_backdrop_adds_color() {
        let mut c = Canvas::new();
        for pass in 0..3 {
            c.start(360, 240, 1.333);
            c.rect(0, 0, 270, 180, 0x808080);
            c.rect(0, 0, 32, 180, 0x900000);
            c.backdrop(crate::ui::Area { x: 100, y: 30, w: 130, h: 80 });
            assert_eq!(c.backdrop.pending, pass == 0);
            let gray = c.frame.pixel(80, 40).unwrap();
            assert_eq!(gray.red(), gray.green());
            assert_eq!(gray.green(), gray.blue());
            assert!((70..=82).contains(&gray.red()));
            let red = c.frame.pixel(8, 40).unwrap();
            assert_eq!((red.green(), red.blue()), (0, 0));
        }
    }

    #[test]
    fn backdrop_tracks_page_pixels_and_never_blurs_dialog_text_into_itself() {
        let mut c = Canvas::new();
        let frame = |c: &mut Canvas, ink| {
            c.start(300, 140, 1.);
            c.rect(0, 0, 300, 140, ink);
            let bounds = crate::ui::Area { x: 40, y: 30, w: 220, h: 80 };
            c.backdrop(bounds);
            if c.backdrop.pending {
                assert!(c.deadline().is_some());
                c.start(300, 140, 1.);
                c.rect(0, 0, 300, 140, ink);
                c.backdrop(bounds);
            }
            let color = c.frame.pixel(100, 72).unwrap();
            c.text(68, 72, 14, WHITE, "Dialog", 150);
            color
        };
        let dark = frame(&mut c, BG);
        assert_eq!(frame(&mut c, BG), dark);
        assert_ne!(frame(&mut c, WHITE), dark);
    }
}
