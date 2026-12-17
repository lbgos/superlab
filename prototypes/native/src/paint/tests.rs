use super::*;
use crate::ui::Area;
use std::time::Instant;

const BUTTON: Area = Area { x: 10, y: 10, w: 40, h: 28 };
const OTHER: Area = Area { x: 60, y: 10, w: 40, h: 28 };

fn frame(c: &mut Canvas, draw: impl FnOnce(&mut Canvas)) {
    c.start(120, 60, 1.);
    draw(c);
}

fn buttons(c: &mut Canvas) -> [Feedback; 2] {
    [c.control(BUTTON, 6), c.control(OTHER, 0)]
}

fn pixel(c: &Canvas, x: u32, y: u32) -> [u8; 3] {
    let p = c.frame.pixel(x, y).unwrap();
    [p.red(), p.green(), p.blue()]
}

#[test]
fn hover_only_reports_changes_between_targets() {
    let mut c = Canvas::new();
    frame(&mut c, |c| assert_eq!(buttons(c), [Feedback::Idle; 2]));
    assert!(c.hover(Some((20, 20))));
    assert!(!c.hover(Some((30, 24))), "moving inside one control needs no frame");
    frame(&mut c, |c| assert_eq!(buttons(c), [Feedback::Hover, Feedback::Idle]));
    assert!(c.hover(Some((70, 20))));
    assert!(c.hover(Some((5, 50))));
    assert!(!c.hover(Some((6, 51))), "dead space needs no frame");
    assert!(!c.hot());
    c.hover(Some((20, 20)));
    assert!(c.hot());
    assert!(c.hover(None));
}

#[test]
fn press_belongs_to_the_control_hot_at_button_down() {
    let mut c = Canvas::new();
    frame(&mut c, |c| _ = buttons(c));
    assert!(!c.press(true), "pressing dead space changes nothing");
    c.press(false);
    c.hover(Some((20, 20)));
    assert!(c.press(true));
    frame(&mut c, |c| assert_eq!(buttons(c), [Feedback::Press, Feedback::Idle]));
    c.hover(Some((70, 20)));
    frame(&mut c, |c| assert_eq!(buttons(c), [Feedback::Idle, Feedback::Hover]));
    assert!(!c.press(false), "releasing away from the pressed control changes nothing");
    c.hover(Some((20, 20)));
    c.press(true);
    assert!(c.press(false));
}

#[test]
fn modal_and_rewind_retire_targets() {
    let mut c = Canvas::new();
    frame(&mut c, |c| {
        c.control(BUTTON, 6);
        c.modal();
        c.control(OTHER, 0);
    });
    assert!(!c.hover(Some((20, 20))), "a backdrop blocks the control under it");
    assert!(c.hover(Some((70, 20))));
    frame(&mut c, |c| {
        let mark = c.mark();
        c.target(OTHER);
        c.rewind(mark);
        c.target(BUTTON);
    });
    assert!(c.hover(Some((20, 20))));
    c.hover(Some((70, 20)));
    assert!(!c.hot(), "a discarded pass leaves no target");
}

#[test]
fn layout_change_under_resting_pointer_settles_once_without_spinning() {
    let mut c = Canvas::new();
    frame(&mut c, |c| _ = c.target(BUTTON));
    c.hover(Some((20, 20)));
    frame(&mut c, |c| assert_eq!(c.target(BUTTON), Feedback::Hover));
    assert_eq!(c.deadline(), None, "a resting pointer over stable layout is idle");
    // A refresh slides another control under the pointer.
    let moved = Area { y: 12, ..BUTTON };
    frame(&mut c, |c| assert_eq!(c.target(moved), Feedback::Idle));
    assert!(c.deadline().is_some_and(|t| t <= Instant::now()));
    assert_eq!(c.deadline(), None, "a held-back redraw must not spin the event loop");
    frame(&mut c, |c| assert_eq!(c.target(moved), Feedback::Hover));
    assert_eq!(c.deadline(), None);
    // Layout that keeps moving under the pointer gets one settle frame, never a loop.
    frame(&mut c, |c| _ = c.target(BUTTON));
    assert!(c.deadline().is_some());
    frame(&mut c, |c| _ = c.target(moved));
    assert_eq!(c.deadline(), None);
}

#[test]
fn wash_uses_rune_feedback_alpha() {
    let mut c = Canvas::new();
    apply(Config::default().appearance);
    frame(&mut c, |c| _ = buttons(c));
    let bg = pixel(&c, 1, 1);
    c.hover(Some((70, 20)));
    frame(&mut c, |c| _ = buttons(c));
    let lift = |v: u8, a: f32| (v as f32 + (255. - v as f32) * a).round() as i16;
    let hover = pixel(&c, 70, 20);
    assert!((hover[0] as i16 - lift(bg[0], 0.06)).abs() <= 1, "{hover:?} over {bg:?}");
    c.press(true);
    frame(&mut c, |c| _ = buttons(c));
    let press = pixel(&c, 70, 20);
    assert!((press[0] as i16 - lift(bg[0], 0.10)).abs() <= 1, "{press:?} over {bg:?}");
    assert_eq!(pixel(&c, 20, 20), bg, "the other control stays idle");
}

#[test]
fn reveal_fades_first_appearance_then_stops_asking_for_frames() {
    let mut c = Canvas::new();
    apply(Config::default().appearance);
    let popup = Area { x: 0, y: 0, w: 60, h: 30 };
    frame(&mut c, |c| c.reveal("menu", popup, |c| c.rect(0, 0, 60, 30, WHITE)));
    let bg = pixel(&c, 100, 50);
    let first = pixel(&c, 5, 5);
    assert!(first[0] > bg[0] && first[0] < pixel_of(WHITE)[0], "first frame is partly transparent: {first:?}");
    assert!(c.deadline().is_some());
    std::thread::sleep(std::time::Duration::from_millis(130));
    frame(&mut c, |c| c.reveal("menu", popup, |c| c.rect(0, 0, 60, 30, WHITE)));
    assert_eq!(pixel(&c, 5, 5), pixel_of(WHITE));
    assert_eq!(c.deadline(), None);
    frame(&mut c, |_| {});
    frame(&mut c, |c| c.reveal("menu", popup, |c| c.rect(0, 0, 60, 30, WHITE)));
    assert_ne!(pixel(&c, 5, 5), pixel_of(WHITE), "a popup that closed fades in again");
}

fn pixel_of(token: u32) -> [u8; 3] {
    let c = resolve(token);
    [(c >> 16) as u8, (c >> 8) as u8, c as u8]
}

#[test]
fn baseline_centres_body_text_in_rows() {
    assert_eq!(baseline(0, ROW, BODY), 19);
    assert_eq!(baseline(100, BAR, BODY), 123);
}

/// The renderer before glyph caching, rasterizing every call. `snap` moves each pen to the
/// nearest quarter pixel like the cache does.
#[allow(clippy::too_many_arguments)]
fn reference(
    c: &Canvas,
    frame: &mut Pixmap,
    snap: bool,
    x: i32,
    y: i32,
    size: i32,
    ink: u32,
    text: &str,
    max: i32,
) -> i32 {
    use ab_glyph::{Font, ScaleFont};
    let fonts = c.text.borrow();
    let faces = fonts.faces();
    let index = usize::from(size >= 17);
    let system = faces[2 + index].as_ref().or(faces[2].as_ref());
    let mut order = [faces[index].as_ref(), system, faces[4].as_ref()];
    if STYLE.get().appearance.font == crate::settings::config::Face::System && system.is_some() {
        order.swap(0, 1);
    }
    let scaled = order.map(|f| f.map(|f| f.as_scaled(f.pt_to_px_scale(size as f32 * c.scale * 0.75).unwrap())));
    let ink = resolve(ink);
    let width = frame.width() as i32;
    let height = frame.height() as i32;
    let mut pen = 0.;
    for ch in text.chars() {
        let mut font = scaled[0].unwrap();
        let mut glyph = font.scaled_glyph(ch);
        if glyph.id.0 == 0 {
            for fallback in scaled[1..].iter().flatten() {
                let candidate = fallback.scaled_glyph(ch);
                if candidate.id.0 != 0 {
                    font = *fallback;
                    glyph = candidate;
                    break;
                }
            }
        }
        let advance = font.h_advance(glyph.id);
        if ((pen + advance) / c.scale).round() > max as f32 {
            break;
        }
        let mut at = x as f32 * c.scale + pen;
        if snap {
            at = at.floor() + ((at - at.floor()) * 4.).round() / 4.;
        }
        glyph.position = ab_glyph::point(at, (y as f32 * c.scale).round());
        pen += advance;
        if let Some(outline) = font.outline_glyph(glyph) {
            let min = outline.px_bounds().min;
            let pixels = frame.pixels_mut();
            outline.draw(|dx, dy, a| {
                let px = min.x as i32 + dx as i32;
                let py = min.y as i32 + dy as i32;
                if (0..width).contains(&px) && (0..height).contains(&py) {
                    blend(&mut pixels[(py * width + px) as usize], ink, a.min(1.));
                }
            });
        }
    }
    x + (pen / c.scale).round() as i32
}

const SAMPLES: [&str; 5] = [
    "Workloads · hvx3 / 128 cores",
    "jellyfin  sonarr  qbittorrent 42%",
    "Ctrl K → Search… ✓ ⏻ ü é ß",
    "0123456789 MiB/s GiB TiB",
    "AVAWAY Tô ffi fl 日本",
];

#[test]
fn cached_text_matches_the_exact_renderer_at_every_scale() {
    let mut c = Canvas::new();
    apply(Config::default().appearance);
    for scale in [1., 1.25, 1.37, 2.] {
        for size in [11, 13, 15, 17, 35] {
            for (i, sample) in SAMPLES.iter().enumerate() {
                c.start(900, 90, scale);
                let (mut exact, mut snapped) = (c.frame.clone(), c.frame.clone());
                let x = 7 + i as i32;
                let want = reference(&c, &mut exact, false, x, 50, size, WHITE, sample, 600);
                assert_eq!(reference(&c, &mut snapped, true, x, 50, size, WHITE, sample, 600), want);
                assert_eq!(c.measure(size, sample), want - x, "measure {sample:?} {size}px at {scale}");
                assert_eq!(c.text(x, 50, size, WHITE, sample, 600), want, "width {sample:?} {size}px at {scale}");
                let delta = |other: &Pixmap| {
                    c.frame
                        .pixels()
                        .iter()
                        .zip(other.pixels())
                        .map(|(a, b)| (a.red() as i32 - b.red() as i32).abs())
                        .max()
                };
                // Same glyphs at the same quarter-pixel pens: only coverage rounding may differ.
                assert!(delta(&snapped) <= Some(2), "{sample:?} {size}px at {scale}: {:?}", delta(&snapped));
                // Against exact pens, a glyph moves at most 1/8 px, so only edge coverage changes.
                assert!(delta(&exact) <= Some(48), "{sample:?} {size}px at {scale}: {:?}", delta(&exact));
            }
        }
    }
}

#[test]
fn cache_hits_draw_the_same_pixels_as_misses_and_faces_never_mix() {
    let mut c = Canvas::new();
    apply(Config::default().appearance);
    let draw = |c: &mut Canvas, size: i32| {
        c.start(700, 60, 1.25);
        c.text(3, 40, size, SUB, SAMPLES[2], 680);
        c.frame.clone()
    };
    let first = draw(&mut c, 13);
    let bold = draw(&mut c, 17);
    assert_eq!(draw(&mut c, 13).data(), first.data(), "a cached glyph redraws identically");
    assert_ne!(bold.data(), first.data());
    let mut system = Config::default().appearance;
    system.font = crate::settings::config::Face::System;
    apply(system);
    let other = draw(&mut c, 13);
    apply(Config::default().appearance);
    if c.text.borrow().faces()[2].is_some() {
        assert_ne!(other.data(), first.data(), "the system face never reuses Inter glyphs");
    }
    assert_eq!(draw(&mut c, 13).data(), first.data());
}

#[test]
fn clipped_and_offscreen_text_keeps_its_width_and_stays_inside_the_clip() {
    let mut c = Canvas::new();
    apply(Config::default().appearance);
    c.start(300, 200, 1.37);
    let bg = c.frame.clone();
    let width = c.measure(15, SAMPLES[0]);
    assert_eq!(c.text(4, -400, 15, WHITE, SAMPLES[0], 999), 4 + width);
    assert_eq!(c.text(4, 900, 15, WHITE, SAMPLES[0], 999), 4 + width);
    assert_eq!(c.frame.data(), bg.data(), "offscreen lines paint nothing");
    let area = Area { x: 20, y: 30, w: 60, h: 12 };
    c.set_clip(Some(area));
    c.text(4, 40, 15, WHITE, SAMPLES[0], 999);
    c.set_clip(None);
    let inside = |x: u32, y: u32| {
        let (x, y) = (x as f32 / 1.37, y as f32 / 1.37);
        (19.5..80.5).contains(&x) && (29.5..42.5).contains(&y)
    };
    let mut painted = 0;
    for (i, (a, b)) in c.frame.pixels().iter().zip(bg.pixels()).enumerate() {
        if a != b {
            painted += 1;
            assert!(inside(i as u32 % 300, i as u32 / 300), "pixel {} outside the clip", i);
        }
    }
    assert!(painted > 0);
}

#[test]
fn dialog_bounds_defer_the_mask_and_clip_crossing_paths_identically() {
    let mut c = Canvas::new();
    let draw = |c: &mut Canvas, defer: bool| {
        c.start(210, 150, 1.333);
        let bounds = Some(Area { x: 10, y: 15, w: 120, h: 80 });
        // The reference renders contained paths normally, then eagerly
        // masks every path that touches the edge. Both must match byte for byte.
        if defer {
            c.set_bounds(bounds);
        }
        c.circle(71, 65, 8., WHITE);
        c.outline(Area { x: 50, y: 48, w: 52, h: 39 }, 6, WHITE);
        assert!(c.clip.is_none());
        if !defer {
            c.set_clip(bounds);
        }
        c.rounded(0, 8, 145, 35, 8, PANEL);
        c.text(0, 40, 14, WHITE, "Clipped at both edges", 175);
        assert_eq!(c.clip.is_none(), defer);
        c.circle(10, 95, 14., WHITE);
        assert!(c.clip.is_some());
        c.line(0, 0, &[(0, 50), (142, 104)], WHITE);
        c.set_clip(None);
        c.frame.clone()
    };
    let lazy = draw(&mut c, true);
    assert!(lazy.data() == draw(&mut c, false).data());
}

#[test]
fn glyph_cache_stays_bounded() {
    let mut c = Canvas::new();
    let text: String = (0x21u32..0x2400).filter_map(char::from_u32).collect();
    for size in (9..60).step_by(3) {
        c.start(64, 64, 1.37);
        c.text(0, 40, size, WHITE, &text, i32::MAX);
    }
    let bytes = c.text.borrow().cached_bytes();
    assert!(bytes <= 9 << 20, "{bytes} cached bytes");
}

#[test]
fn fast_rects_cover_exactly_the_pixels_tiny_skia_does() {
    let mut c = Canvas::new();
    let mut seed = 0x2545_f491u32;
    let mut next = |n: i32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed % n as u32) as i32
    };
    for scale in [1., 1.25, 1.37, 1.5, 1.75, 2., 0.8, 1.1] {
        for clip in [None, Some(Area { x: 13, y: 7, w: 61, h: 33 })] {
            c.start(160, 90, scale);
            c.set_clip(clip);
            let mut expected = c.frame.clone();
            for i in 0..400 {
                let (x, y, w, h) = (next(140) - 20, next(90) - 20, next(30), next(20));
                let ink = SERIES[i % 6];
                c.rect(x, y, w, h, ink);
                if let Some(rect) = Rect::from_xywh(x as f32, y as f32, w as f32, h as f32) {
                    let mut paint = Paint::default();
                    paint.set_color(color(ink));
                    paint.anti_alias = false;
                    expected.fill_rect(rect, &paint, Transform::from_scale(scale, scale), c.clip.as_ref());
                }
            }
            c.set_clip(None);
            assert!(c.frame.data() == expected.data(), "rects differ at {scale} clip {clip:?}");
        }
    }
}

fn max_delta(a: &Pixmap, b: &Pixmap) -> (i32, usize) {
    let mut worst = 0;
    let mut over_two = 0;
    for (p, q) in a.pixels().iter().zip(b.pixels()) {
        let d = [(p.red(), q.red()), (p.green(), q.green()), (p.blue(), q.blue())]
            .iter()
            .map(|&(x, y)| (x as i32 - y as i32).abs())
            .max()
            .unwrap();
        worst = worst.max(d);
        over_two += usize::from(d > 2);
    }
    (worst, over_two)
}

#[test]
fn cached_rounded_shapes_match_tiny_skia() {
    let mut c = Canvas::new();
    for scale in [1., 1.25, 1.37, 1.5, 2.] {
        for clip in [None, Some(Area { x: 20, y: 10, w: 150, h: 70 })] {
            c.start(260, 140, scale);
            c.set_clip(clip);
            let mut expected = c.frame.clone();
            for (i, (x, y, w, h, r)) in [
                (3, 4, 120, 70, 8),
                (40, 30, 36, 20, 10),
                (101, 7, 61, 33, 7),
                (-10, 90, 90, 40, 12),
                (150, 60, 9, 9, 4),
            ]
            .into_iter()
            .enumerate()
            {
                let ink = SERIES[i];
                c.rounded(x, y, w, h, r, ink);
                let mut paint = Paint::default();
                paint.set_color(color(ink));
                let path = rounded_path(x, y, w, h, r).unwrap();
                let mask = c.clip.as_ref();
                expected.fill_path(
                    &path,
                    &paint,
                    tiny_skia::FillRule::Winding,
                    Transform::from_scale(scale, scale),
                    mask,
                );
            }
            c.set_clip(None);
            // tiny-skia clips a path at the frame edge before rasterizing, so the shape that
            // crosses x = 0 may shade that one column differently.
            for row in 0..140 {
                for frame in [&mut c.frame, &mut expected] {
                    frame.pixels_mut()[row * 260] = PremultipliedColorU8::from_rgba(0, 0, 0, 255).unwrap();
                }
            }
            let (worst, rough) = max_delta(&c.frame, &expected);
            // The cached shape is built at the origin, so float rounding may move an antialiased
            // edge pixel by a fraction of its coverage. Interiors and corners otherwise match.
            assert!(worst <= 40 && rough <= 8, "rounded at {scale} clip {clip:?}: worst {worst}, {rough} px over 2");
        }
    }
    c.start(260, 140, 1.25);
    c.rounded(3, 4, 120, 70, 8, WHITE);
    let first = c.frame.clone();
    c.start(260, 140, 1.25);
    c.rounded(3, 4, 120, 70, 8, WHITE);
    assert_eq!(c.frame.data(), first.data(), "a cached shape redraws identically");
}

#[test]
fn sky_matches_direct_bilinear_draws() {
    let mut c = Canvas::new();
    for scale in [1., 1.25, 1.37, 1.5, 2.] {
        c.start(300, 200, scale);
        let mut expected = c.frame.clone();
        for (x, y, width) in [(3, 5, 100), (120, 40, 70), (10, 90, 180), (200, 7, 54)] {
            c.sky(x, y, width);
            let image = &c.sky;
            let edge = |v: i32| (v as f32 * scale).round();
            let wide = edge(x + width) - edge(x);
            let tall = (wide * image.height() as f32 / image.width() as f32).round();
            let transform = Transform::from_scale(wide / image.width() as f32, tall / image.height() as f32)
                .post_translate(edge(x), edge(y));
            let paint = tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bilinear, ..Default::default() };
            expected.draw_pixmap(0, 0, image.as_ref(), &paint, transform, None);
        }
        let (worst, rough) = max_delta(&c.frame, &expected);
        // The kept copy is blended a second time, one rounding step from the direct draw.
        assert!(worst <= 1, "sky at {scale}: worst {worst}, {rough} px over 2");
    }
}

#[test]
fn dim_keeps_three_fifths_of_every_channel() {
    for v in 0..=255u8 {
        let want = (u16::from(v) * 3 / 5) as u8;
        assert_eq!(raster::dim_channel(v), want, "{v}");
        assert_eq!(
            raster::dim_pixel([v, 255 - v, v / 2, 255]),
            [want, (u16::from(255 - v) * 3 / 5) as u8, (u16::from(v / 2) * 3 / 5) as u8, 255]
        );
    }
}

#[test]
fn copy_to_writes_softbuffer_words() {
    let mut c = Canvas::new();
    c.start(3, 2, 1.);
    c.frame.pixels_mut()[4] = PremultipliedColorU8::from_rgba(0x12, 0x34, 0x56, 255).unwrap();
    let mut words = [0u32; 6];
    c.copy_to(&mut words);
    assert_eq!(words[4], 0x123456);
    let bg = resolve(BG);
    assert_eq!(words[0], bg);
}

/// The strand renderer before caching: per-column math and a float blend per hairline.
fn reference_strands(
    frame: &mut Pixmap,
    scale: f32,
    from: (i32, i32),
    to: (i32, i32),
    ink: u32,
    count: usize,
    dashed: bool,
) {
    use std::f32::consts::PI;
    let n = if dashed { (count * 2).min(8) } else { (3 + count * 3).min(14) };
    let spread = if dashed { 6. } else { (9. + 3.4 * count as f32).min(30.) };
    let (width, height) = (frame.width() as i32, frame.height() as i32);
    let pixels = frame.pixels_mut();
    let strand_color = resolve(ink);
    let x0 = (from.0 as f32 * scale).round() as i32;
    let x1 = (to.0 as f32 * scale).round() as i32;
    for x in x0.max(0)..x1.min(width) {
        let dx = (x - x0) as f32;
        if dashed && (dx / scale) % 6. >= 2. {
            continue;
        }
        let t = dx / (x1 - x0) as f32;
        let eased = t * t * (3. - 2. * t);
        let center = from.1 as f32 + (to.1 - from.1) as f32 * eased;
        let twist = spread * (PI * t).sin() * (2. * PI * (t + 0.12)).sin();
        for i in 0..n {
            let y = (center + twist * (i as f32 / (n - 1) as f32 - 0.5)) * scale;
            let half = 0.45 * scale;
            let lo = y - half;
            let hi = y + half;
            for row in (lo.floor() as i32).max(0)..(hi.ceil() as i32).min(height) {
                let a = hi.min(row as f32 + 1.) - lo.max(row as f32);
                blend(&mut pixels[(row * width + x) as usize], strand_color, a * 0.72);
            }
        }
    }
}

#[test]
fn cached_strands_match_the_per_column_renderer() {
    let mut c = Canvas::new();
    for scale in [1., 1.25, 1.37, 2.] {
        c.start(420, 260, scale);
        let mut expected = c.frame.clone();
        for (from, to, count, dashed, ink) in [
            ((10, 30), (300, 200), 3, false, SERIES[0]),
            ((10, 120), (300, 40), 0, true, SERIES[1]),
            ((40, 220), (290, 210), 6, false, SERIES[2]),
            ((5, 20), (310, 20), 1, true, DIM),
        ] {
            c.strands(from, to, ink, count, dashed);
            reference_strands(&mut expected, scale, from, to, ink, count, dashed);
            for p in [from, to] {
                let (x, y) = p;
                let mut paint = Paint::default();
                paint.set_color(color(ink));
                let path = PathBuilder::from_circle(x as f32, y as f32, 3.6).unwrap();
                expected.fill_path(&path, &paint, Default::default(), Transform::from_scale(scale, scale), None);
            }
        }
        let (worst, rough) = max_delta(&c.frame, &expected);
        // The old renderer truncated after every overlapping blend, so crossings drift by a few levels.
        assert!(worst <= 8, "strands at {scale}: worst {worst}, {rough} px over 2");
    }
}

#[test]
fn shape_and_icon_caches_stay_bounded() {
    let mut c = Canvas::new();
    for i in 0..400 {
        c.start(400, 300, 1.37);
        c.rounded(i % 7, i % 5, 300 + i, 200, 8, WHITE);
        c.sky(i % 9, i % 4, 60 + i);
        c.icon(Icon::Fleet, i % 9, i % 4, 60 + i, SUB);
    }
    assert!(c.shapes.bytes() <= 4 << 20, "{} shape bytes", c.shapes.bytes());
    assert!(c.icons.bytes() <= 8 << 20, "{} icon bytes", c.icons.bytes());
}
