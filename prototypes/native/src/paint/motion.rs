use super::{Canvas, WHITE, interpolate, resolve, transition::Transition};
use crate::ui::Area;
use softbuffer::Rect;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Instant;

pub enum Flow {
    Inbound(f64),
    Outbound(f64),
}

impl Flow {
    fn strength(&self) -> f32 {
        match *self {
            // Compress the span between background packets and gigabit transfers.
            // A true zero never schedules a frame.
            Self::Inbound(bytes) | Self::Outbound(bytes) if bytes > 0. => {
                ((1. + (bytes / 10240.).log10()).clamp(1., 7.) / 7.) as f32
            }
            _ => 0.,
        }
    }
}

struct Stream {
    incoming: bool,
    lane: f32,
    from: f32,
    to: f32,
    load: f32,
    bytes: f64,
    seed: usize,
    ink: u32,
}

struct Phase {
    head: f64,
    speed: f64,
    last: Instant,
}

impl Phase {
    // Integrate an exponential approach to the new velocity. Updating the
    // target never changes the distance already travelled.
    fn advance(&mut self, target: f64, now: Instant, previous: Option<Instant>) -> f32 {
        let dt = now.saturating_duration_since(self.last).as_secs_f64();
        if previous == Some(self.last) && dt <= 0.15 {
            let change = (target - self.speed) * (1. - (-dt / 0.045).exp());
            self.head = (self.head + target * dt - change * 0.045).rem_euclid(1.);
            self.speed += change;
        }
        self.last = now;
        self.head as f32
    }
}

#[derive(Default)]
pub struct Motion {
    streams: Vec<Stream>,
    incumbents: Vec<usize>,
    bounds: [i32; 4],
    pub(super) due: Option<Instant>,
    previous: Option<Instant>,
    phases: super::cache::Map<(usize, bool), Phase>,
    age: u8,
    damage: Vec<Rect>,
    retired: usize,
    suppress_lists: bool,
    list: Option<(u64, usize)>,
    pub(super) transition: Transition,
    pub paused: bool,
    pub grouped: bool,
    ports: Vec<(Rect, Vec<u8>)>,
}

impl Canvas {
    // A running strand has exactly one centre per column. Cover it and
    // its separator in one pass, using the same curve as the moving head.
    pub fn running_strand(&mut self, from: (i32, i32), to: (i32, i32), width: f32, ink: u32) {
        let [l, t, r, b] = self.bounds();
        let scale = self.scale;
        let x0 = from.0 as f32 * scale;
        let y0 = from.1 as f32 * scale;
        let dx = (to.0 - from.0) as f32 * scale;
        let dy = (to.1 - from.1) as f32 * scale;
        let stride = self.frame.width() as usize;
        let pixels = self.frame.pixels_mut();
        let pixel =
            |c: u32| tiny_skia::PremultipliedColorU8::from_rgba((c >> 16) as u8, (c >> 8) as u8, c as u8, 255).unwrap();
        let base = resolve(super::BG);
        let bg = pixel(base);
        let solid = pixel(ink);
        for x in (x0.round() as i32).max(l)..((x0 + dx).round() as i32).min(r) {
            let u = (x as f32 + 0.5 - x0) / dx;
            let y = y0 + dy * u * u * (3. - 2. * u);
            let slope = 6. * dy / dx * u * (1. - u);
            let normal = scale * (1. + slope * slope).sqrt();
            let outer = 2.25 * normal;
            let inner = 0.5 * width * normal;
            for row in ((y - outer).floor() as i32).max(t)..((y + outer).ceil() as i32).min(b) {
                let dist = (row as f32 + 0.5 - y).abs();
                let p = &mut pixels[row as usize * stride + x as usize];
                if dist <= inner - 0.5 {
                    *p = solid;
                } else if dist < inner + 0.5 {
                    *p = bg;
                    super::blend8(p, ink, ((inner + 0.5 - dist) * 255.) as u8);
                } else if dist <= outer - 0.5 {
                    *p = bg;
                } else {
                    super::blend8(p, base, ((outer + 0.5 - dist) * 255.) as u8);
                }
            }
        }
    }

    // Save just the two narrow strips under the static rate marks. They
    // include actual curve pixels, so a missing/zero rate erases cleanly.
    pub fn remember_ports(&mut self, left: i32, right: i32, top: i32) {
        self.motion.ports.clear();
        let stride = self.frame.width() as usize * 4;
        for x in [left, right - 50] {
            let Some(rect) = self.device_area(Area { x, y: top, w: 50, h: self.height() - top }) else { continue };
            let mut saved = Vec::with_capacity(rect.width.get() as usize * rect.height.get() as usize * 4);
            for y in rect.y..rect.y + rect.height.get() {
                let start = y as usize * stride + rect.x as usize * 4;
                saved.extend_from_slice(&self.frame.data()[start..start + rect.width.get() as usize * 4]);
            }
            self.motion.ports.push((rect, saved));
        }
    }

    pub(super) fn device_area(&self, a: Area) -> Option<Rect> {
        let px = |v: i32, limit: u32| ((v as f32 * self.scale).round() as u32).min(limit);
        let x = px(a.x, self.frame.width());
        let y = px(a.y, self.frame.height());
        Some(Rect {
            x,
            y,
            width: (px(a.x + a.w, self.frame.width()) - x).try_into().ok()?,
            height: (px(a.y + a.h, self.frame.height()) - y).try_into().ok()?,
        })
    }

    // Endpoints sit wholly inside the first or last band. Paint each
    // once without a mask, matching the ordinary antialiasing exactly.
    pub fn link_dot(&mut self, x: i32, y: i32, radius: f32, ink: u32) {
        let [l, _, r, _] = self.bounds();
        if (l..r).contains(&((x as f32 * self.scale).round() as i32)) {
            let mask = self.clip.take();
            let bounds = self.clip_rect.take();
            self.circle(x, y, radius, ink);
            self.clip = mask;
            self.clip_rect = bounds;
        }
    }

    pub fn clear_links(&mut self, area: Area) {
        if let Some(rect) = self.device_area(area) {
            self.rect(area.x, area.y, area.w, area.h, super::BG);
            self.motion.damage.push(rect);
        }
    }

    pub fn restore_ports(&mut self, stamp: Area) -> bool {
        if self.motion.ports.len() != 2 || self.motion.sliding() {
            return false;
        }
        let stride = self.frame.width() as usize * 4;
        let frame = self.frame.data_mut();
        for (rect, saved) in &self.motion.ports {
            let w = rect.width.get() as usize * 4;
            for (i, row) in saved.chunks_exact(w).enumerate() {
                let start = (rect.y as usize + i) * stride + rect.x as usize * 4;
                frame[start..start + w].copy_from_slice(row);
            }
            self.motion.damage.push(*rect);
        }
        if let Some(rect) = self.device_area(stamp) {
            self.motion.damage.push(rect);
        }
        self.motion.streams.clear();
        self.motion.age = 1;
        true
    }

    pub fn stream(&mut self, from: (i32, i32), to: (i32, i32), top: i32, flow: Flow, seed: usize, ink: u32) {
        let load = flow.strength();
        if load == 0. || to.0 <= from.0 {
            return;
        }
        let px = |v: i32| (v as f32 * self.scale).round() as i32;
        let (left, right) = (px(from.0).max(0), px(to.0).min(self.frame.width() as i32));
        let (y, z) = (px(from.1), px(to.1));
        let t = (y.min(z) - 8).max(px(top)).max(0);
        let b = (y.max(z) + 9).min(self.frame.height() as i32);
        if b <= t || right <= left {
            return;
        }
        let stream = Stream {
            incoming: matches!(flow, Flow::Inbound(_)),
            lane: match flow {
                Flow::Inbound(_) => -0.95,
                Flow::Outbound(_) => 0.95,
            },
            from: y as f32,
            to: z as f32,
            load,
            bytes: match flow {
                Flow::Inbound(n) | Flow::Outbound(n) => n,
            },
            seed,
            ink: resolve(ink),
        };
        if !self.motion.grouped {
            self.port_rate(&stream, left, right);
        }
        if self.motion.disabled() {
            return;
        }
        let m = &mut self.motion;
        if m.streams.is_empty() {
            m.bounds = [left, t, right, b];
        } else {
            m.bounds[1] = m.bounds[1].min(t);
            m.bounds[3] = m.bounds[3].max(b);
        }
        m.streams.push(stream);
    }

    // Keep a directional gauge on the receiving end even when the pulse is
    // elsewhere, paused, or below the moving set. Follow the strand through
    // steep bends so the gauge cannot point at a neighbouring port.
    fn port_rate(&mut self, s: &Stream, left: i32, right: i32) {
        let [l, t, r, b] = self.bounds();
        let width = (right - left) as f32;
        let scale = self.scale;
        // One open chevron per decade. A repeated, hard-edged mark
        // stays distinct from the soft moving tail at every rate.
        let count = (s.load * 7.).floor();
        let pitch = 6.;
        let length = (scale * (5. + pitch * count)).min(width * 0.48);
        let stride = self.frame.width() as usize;
        let pixels = self.frame.pixels_mut();
        let paper = resolve(WHITE);
        let bg = resolve(super::BG);
        for i in (4. * scale) as i32..length as i32 {
            let x = if s.incoming { left + i } else { right - 1 - i };
            if !(l..r).contains(&x) {
                continue;
            }
            let u = (x - left) as f32 / width;
            let y = s.from + (s.to - s.from) * u * u * (3. - 2. * u);
            let d = (i as f32 + 0.5) / scale - 5.;
            let ink = interpolate(s.ink, paper, 0.18 + 0.63 * s.load);
            let pad = (3.4 * scale).ceil() as i32;
            for j in (y as i32 - pad).max(t)..(y as i32 + pad + 1).min(b) {
                let dist = (j as f32 + 0.5 - y).abs();
                let pixel = &mut pixels[j as usize * stride + x as usize];
                super::blend8(pixel, bg, ((3. * scale + 0.5 - dist) * 255.) as u8);
                if d >= 0. {
                    let edge = ((d % pitch - 1.) * scale - dist).abs();
                    let strength = ((0.98 * scale + 0.5 - edge).min(2.85 * scale + 0.5 - dist) * 255.) as u8;
                    super::blend8(pixel, ink, strength);
                }
            }
        }
    }

    // The canvas always holds the unmodified scene. Only the presentation buffer
    // gets the live overlay. A newly allocated or older buffer needs a full copy.
    pub fn compose(&mut self, buf: &mut [u32], age: u8, tick: bool, now: Instant) -> Option<&[Rect]> {
        if tick && !self.motion.sliding() && !self.layer.damage.is_empty() {
            if age != 1 {
                self.copy_to(buf);
                return None;
            }
            let stride = self.frame.width() as usize;
            let data = self.frame.data().as_chunks::<4>().0;
            for rect in &self.layer.damage {
                for y in rect.y..rect.y + rect.height.get() {
                    let start = y as usize * stride + rect.x as usize;
                    let span = start..start + rect.width.get() as usize;
                    super::copy_pixels(&mut buf[span.clone()], &data[span]);
                }
            }
            return Some(&self.layer.damage);
        }
        if !tick {
            self.motion.prioritize();
        }
        let slide = self.motion.sliding();
        let sample = self.motion.transition.sample(now, self.scale);
        let mut damage = self.motion.bounds;
        let px = |v: i32, max: u32| ((v as f32 * self.scale).round() as i32).clamp(0, max as i32);
        let region = sample.map(|s| {
            let a = s.area;
            let (w, h) = (self.frame.width(), self.frame.height());
            let rect = [px(a.x, w), px(a.y, h), px(a.x + a.w, w), px(a.y + a.h, h)];
            if self.motion.streams.is_empty() {
                damage = rect;
            } else {
                damage =
                    [damage[0].min(rect[0]), damage[1].min(rect[1]), damage[2].max(rect[2]), damage[3].max(rect[3])];
            }
            rect
        });
        let [left, top, right, bottom] = damage;
        let stride = self.frame.width() as usize;
        let partial = left < right && top < bottom && tick && age != 0 && age <= self.motion.age;
        if slide && !self.motion.sliding() {
            self.motion.age = 0;
        }
        // With the last presented buffer, only the old pulse footprints
        // need restoring. Present both the erased and the new footprints.
        let sparse = partial && age == 1 && !slide;
        let m = &mut self.motion;
        if sparse {
            m.damage.drain(..m.retired);
            m.retired = m.damage.len();
            let data = self.frame.data().as_chunks::<4>().0;
            for rect in &m.damage {
                for y in rect.y..rect.y + rect.height.get() {
                    let start = y as usize * stride + rect.x as usize;
                    let span = start..start + rect.width.get() as usize;
                    super::copy_pixels(&mut buf[span.clone()], &data[span]);
                }
            }
        } else if !partial && sample.is_none() {
            self.copy_to(buf);
        } else {
            let data = self.frame.data().as_chunks::<4>().0;
            let [l, t, r, b] = if partial { damage } else { [0, 0, stride as i32, self.frame.height() as i32] };
            let [x, y, end, limit] = region.unwrap_or_default();
            for row in t..b {
                let base = row as usize * stride;
                let span = |l: i32, r: i32| base + l as usize..base + r as usize;
                if let Some(s) = sample
                    && (y..limit).contains(&row)
                    && x < end
                {
                    super::copy_pixels(&mut buf[span(l, x)], &data[span(l, x)]);
                    super::copy_pixels(&mut buf[span(end, r)], &data[span(end, r)]);
                    let src = (row - s.dy).clamp(y, limit - 1) as usize * stride;
                    let range = span(x, end);
                    self.motion.transition.copy(
                        &mut buf[range.clone()],
                        &data[src + x as usize..src + end as usize],
                        range,
                        s,
                    );
                } else {
                    super::copy_pixels(&mut buf[span(l, r)], &data[span(l, r)]);
                }
            }
        }
        let m = &mut self.motion;
        if !sparse {
            m.damage.clear();
            m.retired = 0;
        }
        if !m.streams.is_empty() && !m.sliding() {
            m.render_streams(buf, stride, self.scale, now);
            if m.phases.len() > 2048 {
                m.phases.retain(|_, p| p.last == now);
            }
        } else {
            m.previous = None;
        }
        m.due = (!m.streams.is_empty() || m.sliding()).then_some(now);
        m.age = m.age.saturating_add(1);
        if partial && !sparse {
            m.damage.clear();
            m.damage.push(Rect {
                x: left as u32,
                y: top as u32,
                width: ((right - left) as u32).try_into().unwrap(),
                height: ((bottom - top) as u32).try_into().unwrap(),
            });
        }
        partial.then_some(&m.damage)
    }
}

impl Motion {
    // A guest contributes consecutive RX and TX streams. Rank the visible
    // guests by total traffic; every other link keeps its two static markers.
    fn prioritize(&mut self) {
        const LIMIT: usize = 12;
        let mut guests: Vec<_> = self
            .streams
            .chunk_by(|a, b| a.seed == b.seed)
            .map(|pair| {
                let seed = pair[0].seed;
                let sum = pair.iter().map(|s| s.bytes).sum::<f64>();
                // A challenger must lead by 20% to displace a moving guest.
                // Only the selection uses hysteresis; the display uses raw rates.
                (seed, if self.incumbents.contains(&seed) { sum * 1.2 } else { sum })
            })
            .collect();
        if guests.len() > LIMIT {
            guests.sort_by(|a, b| b.1.total_cmp(&a.1));
            guests.truncate(LIMIT);
            self.streams.retain(|s| guests.iter().any(|&(id, _)| id == s.seed));
        }
        self.incumbents.clear();
        self.incumbents.extend(guests.into_iter().map(|(seed, _)| seed));
    }

    fn render_streams(&mut self, buf: &mut [u32], stride: usize, scale: f32, now: Instant) {
        let [left, top, right, bottom] = self.bounds;
        let previous = self.previous.replace(now);
        let width = (right - left) as f32;
        let paper = resolve(WHITE);
        for s in &self.streams {
            let rate = 0.021 + 0.61 * s.load.powf(1.8);
            let phase = self.phases.entry((s.seed, s.incoming)).or_insert_with(|| Phase {
                head: ((s.seed ^ if s.incoming { 503 } else { 0 }) % 997) as f64 / 997.,
                speed: f64::from(rate),
                last: now,
            });
            let head = phase.advance(f64::from(rate), now, previous) * width;
            let length = (18. + 140. * s.load.powi(2)) * scale;
            let radius = 1.1 + 1.8 * s.load.powi(2);
            let radius = radius * scale;
            for end in [head, head + width] {
                let first = (end - length).max(0.) as i32;
                let last = ((end + radius).ceil() as i32).min(right - left);
                if first >= last {
                    continue;
                }
                let column = |pos| if s.incoming { right - left - 1 - pos } else { pos };
                let centre = |i: i32| {
                    let u = i as f32 / width;
                    s.lane * scale + s.from + (s.to - s.from) * u * u * (3. - 2. * u)
                };
                // Smoothstep is monotone, so the endpoints bound every row.
                let (x0, x1) = (column(first), column(last - 1));
                let (y0, y1) = (centre(x0), centre(x1));
                let first_row = ((y0.min(y1) - radius - 1.) as i32).max(top);
                let end_row = ((y0.max(y1) + radius + 1.).ceil() as i32).min(bottom);
                if first_row >= end_row {
                    continue;
                }
                self.damage.push(Rect {
                    x: (left + x0.min(x1)) as u32,
                    y: first_row as u32,
                    width: ((last - first) as u32).try_into().unwrap(),
                    height: ((end_row - first_row) as u32).try_into().unwrap(),
                });
                for pos in first..last {
                    let i = column(pos);
                    let y = centre(i);
                    let d = end - pos as f32;
                    let peak = end.round().min(width - 1.);
                    let tail = (1. - d.abs() / length).clamp(0., 1.);
                    let r = radius * tail;
                    let ink = interpolate(
                        s.ink,
                        paper,
                        if pos as f32 == peak && end < width { 1. } else { tail.powi(4) * 0.86 },
                    );
                    for j in ((y - r - 1.) as i32).max(top)..((y + r + 1.).ceil() as i32).min(bottom) {
                        let dy = (j as f32 + 0.5 - y).abs();
                        let dist = if d < 0. { (dy * dy + d * d).sqrt() } else { dy };
                        let a = (r + 0.5 - dist).clamp(0., 1.) * tail;
                        let p = &mut buf[j as usize * stride + (left + i) as usize];
                        *p = interpolate(*p, ink, a);
                    }
                }
            }
        }
    }

    pub fn disabled(&self) -> bool {
        self.paused || super::appearance().reduce_motion
    }

    pub fn lists(&mut self, enabled: bool) {
        self.suppress_lists = !enabled;
        if !enabled || self.sliding() {
            self.list = None;
        }
    }

    // Compare model identities, not the visible slice. Scrolling and changing
    // metric values must never restart a list transition.
    pub fn rows(&mut self, area: Area, keys: impl Iterator<Item = impl Hash>) {
        if self.suppress_lists || self.disabled() {
            return;
        }
        let mut hash = DefaultHasher::new();
        let mut count = 0;
        for key in keys {
            key.hash(&mut hash);
            count += 1;
        }
        let next = (hash.finish(), count);
        if let Some(old) = self.list.replace(next)
            && old != next
            && !self.transition.navigating()
        {
            self.transition.rows(area, count < old.1);
        }
    }

    pub fn interrupt(&mut self) -> bool {
        self.transition.stop()
    }

    pub fn sliding(&self) -> bool {
        self.transition.active()
    }

    pub fn clear(&mut self) {
        self.ports.clear();
        self.streams.clear();
        self.age = 0;
        self.due = None;
    }

    pub fn prepared(&mut self) {
        self.prioritize();
        // The replacement scene needs one presentation even if the last
        // active transfer just finished.
        self.due = Some(Instant::now());
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.due
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paint::{BG, MINT, appearance, apply};
    use std::time::Duration;

    #[test]
    fn every_traffic_decade_is_distinct_in_pixels_and_velocity() {
        let mut c = Canvas::new();
        let mut previous = (0., 0);
        for bytes in [10240., 102400., 1048576., 10485760., 104857600., 1073741824., 10737418240.] {
            c.start(800, 40, 1.);
            let rate = Flow::Inbound(bytes);
            let load = rate.strength();
            c.stream((0, 20), (800, 20), 0, rate, 1, MINT);
            let mut picture = vec![0; 800 * 40];
            c.copy_to(&mut picture);
            let columns = (0..800).filter(|&x| (0..40).any(|y| picture[800 * y + x] != resolve(BG))).count();
            println!("rate {bytes} load {load} columns {columns}");
            assert!(load > previous.0 && columns > previous.1);
            previous = (load, columns);
        }
    }

    #[test]
    fn close_challengers_do_not_evict_incumbents_but_large_transfers_do() {
        let mut c = Canvas::new();
        let mut selected = |reverse: bool, surge: bool| {
            c.start(800, 280, 1.);
            for i in 0..20 {
                let n = if reverse { 19 - i } else { i };
                let rx = if surge && i == 0 { 1e9 } else { 1e6 + 1e4 * n as f64 };
                c.stream((0, 10 * i), (800, 10 * i), 0, Flow::Inbound(rx), i as usize, MINT);
            }
            c.motion.prioritize();
            c.motion.streams.iter().map(|s| s.seed).collect::<Vec<_>>()
        };
        let first = selected(false, false);
        assert_eq!(first, (8..20).collect::<Vec<_>>());
        for i in 0..16 {
            assert_eq!(first, selected(i % 2 == 0, false));
        }
        assert!(selected(true, true).contains(&0));
    }

    #[test]
    fn pulse_head_survives_rate_changes_and_suspension() {
        let mut c = Canvas::new();
        let mut buf = vec![0; 724 * 25];
        let mut now = Instant::now();
        let mut previous: Option<i32> = None;
        let mut steps = vec![];
        let mut resumes = vec![];
        for i in 0..=100 {
            let speed = if i % 2 == 0 { 1048576. } else { 104857600. };
            if i % 10 == 0 {
                c.start(724, 25, 1.);
                c.motion.paused = true;
                c.compose(&mut buf, 0, false, now);
                now += Duration::from_secs(89);
                c.motion.paused = false;
            }
            c.start(724, 25, 1.);
            c.stream((0, 12), (724, 12), 0, Flow::Outbound(speed), 811, MINT);
            for j in 0..20 {
                c.compose(&mut buf, 0, false, now);
                let head = (0..724).max_by_key(|&x| buf[13 * 724 + x] >> 16).unwrap() as i32;
                if let Some(last) = previous {
                    let dx = (head - last + 362i32).rem_euclid(724) - 362;
                    steps.push(dx);
                    if i % 10 == 0 && j == 0 {
                        resumes.push(dx);
                    }
                }
                previous = Some(head);
                now += Duration::from_millis(10);
            }
        }
        let (min, max) = (steps.iter().min().unwrap(), steps.iter().max().unwrap());
        let errors = steps.iter().filter(|&&v| !(0..=6).contains(&v)).count();
        println!(
            "100 changes, {} steps, displacement {min}..{max}px, {errors} errors, resume {resumes:?}",
            steps.len()
        );
        assert_eq!(errors, 0);
        assert_eq!(resumes, [0; 10]);
        assert!(steps.windows(2).all(|w| (w[0] - w[1]).abs() <= 2 || w.contains(&0)));
    }

    #[test]
    fn dense_maps_bound_the_number_of_moving_guests() {
        let mut c = Canvas::new();
        c.start(800, 400, 1.);
        for i in 0..300 {
            for flow in [Flow::Inbound((i + 1) as f64), Flow::Outbound((i + 1) as f64)] {
                c.stream((0, i), (800, i), 0, flow, i as usize, MINT);
            }
        }
        c.compose(&mut vec![0; 800 * 400], 0, false, Instant::now());
        assert_eq!(c.motion.streams.len(), 24);
        assert!(c.motion.streams.iter().all(|s| s.from >= 288.));
    }

    #[test]
    fn no_fixed_frame_deadlines() {
        let mut c = Canvas::new();
        c.start(800, 400, 1.);
        let now = Instant::now();
        c.stream((0, 100), (800, 100), 0, Flow::Inbound(1024.), 0, MINT);
        c.compose(&mut vec![0; 800 * 400], 0, false, now);
        // An unpaced canvas asks the platform for the next frame immediately.
        assert_eq!(c.motion.deadline(), Some(now));
    }

    #[test]
    fn pulse_damage_includes_both_footprints_through_wrap_and_buffer_changes() {
        let mut c = Canvas::new();
        c.start(1024, 512, 1.5);
        c.stream((0, 30), (680, 315), 0, Flow::Inbound(104857600.), 490, MINT);
        c.stream((0, 275), (680, 16), 0, Flow::Outbound(104857600.), 990, MINT);
        let now = Instant::now();
        let mut buf = vec![0; 1024 * 512];
        c.compose(&mut buf, 0, false, now);
        let mut screen = buf.clone();
        for i in 1..30 {
            let at = now + Duration::from_millis(10 * i);
            let age = if i == 12 { 2 } else { 1 };
            let rects = c.compose(&mut buf, age, true, at).unwrap();
            if i == 3 {
                assert!(rects.iter().all(|r| r.width.get() < 280));
            }
            for rect in rects {
                for y in rect.y..rect.y + rect.height.get() {
                    let start = (y * 1024 + rect.x) as usize;
                    let span = start..start + rect.width.get() as usize;
                    screen[span.clone()].copy_from_slice(&buf[span]);
                }
            }
            assert!(screen == buf, "missed damage on frame {i}");
        }
        let mut fresh = vec![0; 1024 * 512];
        c.compose(&mut fresh, 0, true, now + Duration::from_millis(290));
        assert!(screen == fresh, "an old pulse was left on the canvas");
    }

    #[test]
    fn partial_copy_erases_the_old_pulse_and_rebuilds_unknown_buffers() {
        let mut c = Canvas::new();
        let mut buf = vec![0; 320 * 120];
        c.start(320, 120, 1.3333);
        c.stream((15, 20), (210, 62), 8, Flow::Outbound(104857600.), 554, MINT);
        let start = Instant::now();
        assert!(c.compose(&mut buf, 0, false, start).is_none());
        assert!(c.motion.deadline().is_some());
        let first = buf.clone();
        for i in 1..25 {
            let now = start + Duration::from_millis(i * 10);
            assert!(c.compose(&mut buf, 1, true, now).is_some());
            let mut fresh = vec![0; buf.len()];
            assert!(c.compose(&mut fresh, 0, true, now).is_none());
            assert_eq!(buf, fresh);
        }
        assert_ne!(first, buf);
        assert!(buf[..320 * 8].iter().all(|&p| p == resolve(BG)));
    }

    #[test]
    fn reduced_motion_disables_streams_transitions_and_popups() {
        let mut c = Canvas::new();
        let mut buf = vec![0; 320 * 120];
        let mut style = appearance();
        style.reduce_motion = true;
        apply(style);
        let panel = Area { x: 0, y: 0, w: 100, h: 50 };
        c.start(320, 120, 1.);
        c.stream((0, 10), (240, 18), 0, Flow::Inbound(2e6), 12, MINT);
        c.crossfade(panel, false);
        c.motion.tab(panel, true);
        c.crossfade(panel, true);
        c.reveal("popup", panel, |c| c.rect(0, 0, 100, 50, MINT));
        c.compose(&mut buf, 0, false, Instant::now());
        assert_eq!(buf[10], resolve(MINT));
        assert_eq!(c.motion.deadline(), None);
        assert_eq!(c.deadline(), None);
    }

    #[test]
    fn reversing_a_list_change_replaces_its_transition_and_settles_exactly() {
        let mut c = Canvas::new();
        let mut buf = vec![0; 320 * 120];
        let area = Area { x: 8, y: 8, w: 400, h: 120 };
        c.start(320, 120, 1.);
        c.motion.rows(area, 0..3);
        assert!(!c.motion.sliding());
        c.motion.rows(area, 0..1);
        c.rect(12, 30, 100, 1, MINT);
        c.compose(&mut buf, 0, false, Instant::now());
        assert_eq!(buf[25 * 320 + 12], resolve(MINT));
        c.motion.rows(area, 0..3);
        c.compose(&mut buf, 1, true, Instant::now());
        assert_eq!(buf[35 * 320 + 12], resolve(MINT));
        c.compose(&mut buf, 1, true, Instant::now() + Duration::from_millis(100));
        assert_eq!(buf[30 * 320 + 12], resolve(MINT));
        assert_eq!(c.motion.deadline(), None);
    }
}
