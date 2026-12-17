use super::*;
use crate::paint::{EDGE, Icon, PANEL};
use std::sync::OnceLock;
use tiny_skia::{ColorU8, FilterQuality, Pixmap, PixmapPaint, Transform};

pub(super) struct Page<'a> {
    pub c: &'a mut Canvas,
    pub hints: &'a mut Vec<(Area, String)>,
    pub hits: &'a mut Vec<(Area, Action)>,
    pub folded: &'a [bool; 5],
    pub now: u64,
    pub top: i32,
    pub x: i32,
    pub y: i32,
    pub w: i32,
}

impl Page<'_> {
    /// The tabs already identify the page. Keep all figures on one line when they fit.
    pub fn hero(&mut self, stats: &[Stat<'_>], reserve: i32) -> header::Hero {
        let top = self.y;
        let right = self.x + self.w - reserve;
        let mut x = self.x;
        let mut hits = Vec::with_capacity(stats.len());
        for stat in stats {
            let value = format!("{}{}", stat.value, stat.unit);
            let w = self.c.measure(17, &value) + 7 + self.c.measure(BODY, stat.label);
            if x > self.x && x + w > right {
                self.y += ROW;
                x = self.x;
            }
            let base = self.y + 26;
            let end = self.text(x, base, right - x, BODY, SUB, stat.label);
            self.text(end + 7, base, (right - end - 7).max(0), 17, stat.tone, &value);
            hits.push(Area { x, y: self.y + 8, w: w.min(right - x), h: ROW });
            x += w + 28;
        }
        if !stats.is_empty() {
            self.y += 44;
            self.line();
        }
        let aside = Area { x: right, y: top, w: reserve, h: self.y - top };
        self.y += 14;
        header::Hero { stats: hits, aside }
    }

    pub fn line(&mut self) {
        self.c.rect(self.x, self.y, self.w, 1, EDGE);
    }

    pub fn text(&mut self, x: i32, y: i32, w: i32, size: i32, ink: u32, s: &str) -> i32 {
        if y < -size || y > self.c.height() + size {
            return x + self.c.measure(size, s).min(w);
        }
        self.c.text(x, y, size, ink, s, w)
    }

    pub fn right(&mut self, end: i32, y: i32, w: i32, size: i32, ink: u32, s: &str) {
        self.text(end - self.c.measure(size, s).min(w), y, w + 1, size, ink, s);
    }

    pub fn wrap(&mut self, x: i32, mut y: i32, w: i32, ink: u32, s: &str) -> i32 {
        if !s.is_empty() && !s.contains('\n') && self.c.measure(BODY, s) <= w {
            self.text(x, y + 14, w, BODY, ink, s);
            return y + 17;
        }
        for line in lines(self.c, w, s) {
            self.text(x, y + 14, w, BODY, ink, &line);
            y += 18;
        }
        y
    }

    pub fn section(&mut self, section: Section, title: &str) -> bool {
        let folded = self.folded[section as usize];
        let end = self.text(self.x, self.y + 22, self.w, 20, WHITE, title);
        self.c.icon(if folded { Icon::Right } else { Icon::Down }, end + 15, self.y + 15, 16, DIM);
        self.control(Area { x: self.x, y: self.y, w: end + 28 - self.x, h: 30 }, 4, Action::Fold(section));
        !folded
    }

    pub fn note(&mut self, s: &str, ink: u32) {
        self.y = self.wrap(self.x, self.y, self.w, ink, s) + 5;
    }

    pub fn control(&mut self, mut a: Area, radius: i32, action: Action) {
        // Scrolled content cannot claim the sticky bar's pointer targets.
        let bottom = (a.y + a.h).min(self.c.height());
        a.y = a.y.max(self.top);
        a.h = bottom - a.y;
        if a.h > 0 {
            self.hits.push((a, action));
            self.c.control(a, radius);
        }
    }

    pub fn button(&mut self, x: i32, y: i32, w: i32, label: &str, action: Option<Action>) {
        self.c.rounded(x, y, w, 28, 6, mix(BG, WHITE, 0.17));
        self.c.rounded(x + 1, y + 1, w - 2, 26, 5, PANEL);
        let ink = if action.is_some() { WHITE } else { DIM };
        if let Some(action) = action {
            self.control(Area { x, y, w, h: 28 }, 5, action);
        }
        let start = x + ((w - self.c.measure(12, label)) / 2).max(3);
        self.text(start, baseline(y, 28, 12), w - 6, 12, ink, label);
    }

    pub fn switch(&mut self, x: i32, w: i32, labels: &[&str], current: usize, action: impl Fn(usize) -> Action) {
        let y = self.y;
        self.c.rounded(x, y, w, 28, 6, EDGE);
        self.c.rounded(x + 1, y + 1, w - 2, 26, 5, BG);
        let extra = w - 4 - labels.iter().map(|s| self.c.measure(12, s)).sum::<i32>();
        let mut left = x + 2;
        for (i, label) in labels.iter().enumerate() {
            let width = self.c.measure(12, label);
            let dx = |n: usize| extra * n as i32 / labels.len() as i32;
            let span = width + dx(i + 1) - dx(i);
            if i == current {
                self.c.rounded(left, y + 2, span, 24, 4, mix(BG, WHITE, 0.11));
            }
            self.control(Area { x: left, y: y + 1, w: span, h: 26 }, 4, action(i));
            self.text(
                left + ((span - width) / 2).max(0),
                baseline(y, 28, 12),
                span,
                12,
                if i == current { WHITE } else { SUB },
                label,
            );
            left += span;
        }
    }

    pub fn ticks(&mut self, x: i32, y: i32, w: i32, f: f64, ink: u32) {
        if y < -12 || y > self.c.height() {
            return;
        }
        for i in (0..w).step_by(4) {
            self.c.rect(x + i, y, 2, 10, if (i as f64) < f * w as f64 { ink } else { mix(BG, WHITE, 0.17) });
        }
    }

    pub fn icon(&mut self, provider: &str, x: i32, y: i32, ink: u32) {
        if y < -18 || y > self.c.height() {
            return;
        }
        // 64 px alpha masks exported from the Simple Icons paths in web/js/views/agents.js (CC0).
        static ICONS: OnceLock<[Pixmap; 6]> = OnceLock::new();
        let icons = ICONS.get_or_init(|| {
            [
                &include_bytes!("claude.png")[..],
                include_bytes!("openai.png"),
                include_bytes!("opencode.png"),
                include_bytes!("mistral.png"),
                include_bytes!("gemini.png"),
                include_bytes!("layers.png"),
            ]
            .map(|png| Pixmap::decode_png(png).unwrap())
        });
        let i = match provider.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" => 0,
            "codex" | "openai" => 1,
            "opencode" | "opencode-go" => 2,
            "mistral" | "mistral-api" => 3,
            "gemini" | "gemini-cli" => 4,
            _ => 5,
        };
        let ink = mix(BG, ink, 1.);
        let mut icon = icons[i].clone();
        for px in icon.pixels_mut() {
            *px = ColorU8::from_rgba((ink >> 16) as u8, (ink >> 8) as u8, ink as u8, px.alpha()).premultiply();
        }
        let s = self.c.scale * 16. / icon.width() as f32;
        let transform = Transform::from_scale(s, s).post_translate(x as f32 * self.c.scale, y as f32 * self.c.scale);
        let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() };
        self.c.frame.draw_pixmap(0, 0, icon.as_ref(), &paint, transform, None);
    }
}

pub(super) fn lines(c: &Canvas, w: i32, s: &str) -> Vec<String> {
    let mut out = Vec::new();
    for paragraph in s.lines() {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            if !line.is_empty() {
                if c.measure(BODY, &line) + c.measure(BODY, " ") + c.measure(BODY, word) >= w {
                    out.push(std::mem::take(&mut line));
                } else {
                    line.push(' ');
                }
            }
            if c.measure(BODY, word) <= w {
                line.push_str(word);
                continue;
            }
            for ch in word.chars() {
                line.push(ch);
                if c.measure(BODY, &line) > w && line.len() > ch.len_utf8() {
                    line.pop();
                    // Keep model and provider names readable at narrow widths.
                    let split = line.rfind(['-', '/', '_']).map_or(line.len(), |i| i + 1);
                    let rest = line.split_off(split);
                    out.push(std::mem::replace(&mut line, rest));
                    line.push(ch);
                }
            }
        }
        out.push(line);
    }
    out
}

// UTC civil date from Unix days, using the 400-year Gregorian cycle (Howard Hinnant).
fn civil(t: u64) -> (u64, u64, u64) {
    let z = t / 86400 + 719468;
    let d = z % 146097;
    let y = (d - d / 1460 + d / 36524 - d / 146096) / 365;
    let day = d - (365 * y + y / 4 - y / 100);
    let m = (5 * day + 2) / 153;
    (z / 146097 * 400 + y + u64::from(m >= 10), (m + 2) % 12 + 1, day - (153 * m + 2) / 5 + 1)
}

pub(super) fn date(t: u64) -> String {
    let (_, m, d) = civil(t);
    let month = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][(m - 1) as usize];
    format!("{month} {d}")
}

pub(super) fn stamp(t: u64) -> String {
    let (y, m, d) = civil(t);
    format!("{y}-{m:02}-{d:02} {:02}:{:02} UTC", t / 3600 % 24, t / 60 % 60)
}

pub(super) fn relative(t: u64, now: u64) -> String {
    let dt = now.abs_diff(t);
    let age = match dt {
        0..=2 => return "now".into(),
        3..=59 => format!("{dt}s"),
        60..=3599 => format!("{}m", dt / 60),
        3600..=86399 => format!("{}h {}m", dt / 3600, dt % 3600 / 60),
        _ => format!("{}d {}h", dt / 86400, dt % 86400 / 3600),
    };
    if t > now { format!("in {age}") } else { format!("{age} ago") }
}
