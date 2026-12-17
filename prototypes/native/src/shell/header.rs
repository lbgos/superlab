//! The strip and the hero that open every native page, so a title never moves between pages.
use super::chrome::head;
use crate::{paint::*, ui::Area};

/// Limit text columns to a readable width. Diagrams can use the full span.
const SPAN: i32 = 1360;

pub(crate) fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
}

pub(crate) fn age(at: u64) -> String {
    let Some(seconds) = now().checked_sub(at) else { return "Stale".into() };
    if seconds < 60 { format!("{seconds}s ago") } else { format!("{}m ago", seconds / 60) }
}

/// The content column of a page: its gutters, capped at the widest useful measure.
pub fn inset(a: Area) -> Area {
    let column = full_width(a);
    Area { w: column.w.min(SPAN), ..column }
}

pub fn full_width(a: Area) -> Area {
    let pad = if a.w >= 1000 {
        40
    } else if a.w >= 600 {
        24
    } else {
        16
    };
    Area { x: a.x + pad, w: a.w - 2 * pad, ..a }
}

/// Paints the strip across the top of `page` and returns its height.
pub fn strip(c: &mut Canvas, page: Area) -> i32 {
    let h = head(c.height());
    c.rect(page.x, page.y, page.w, h, BG);
    c.rect(page.x, page.y + h - 1, page.w, 1, EDGE);
    h
}

/// Where the strip's first label starts. Without a rail the menu button holds the corner.
pub fn lead(page: Area) -> i32 {
    let x = inset(page).x;
    if page.x == 0 { x.max(50) } else { x }
}

/// Draws the views of a page in its strip from `x`: label, whether it is the current one, and room
/// after it for a mark of the page's own. Returns each label's pointer target and where they end.
pub fn tabs(c: &mut Canvas, page: Area, mut x: i32, labels: &[(&str, bool, i32)]) -> (Vec<Area>, i32) {
    let h = head(c.height());
    let room = inset(page).x + inset(page).w - x;
    let widths: Vec<_> = labels.iter().map(|(label, _, mark)| c.measure(14, label) + mark).collect();
    // Labels keep their size; only the space between them gives way in a narrow window.
    let gap = ((room - widths.iter().sum::<i32>()) / labels.len().max(1) as i32).clamp(12, 28);
    let mut hits = vec![];
    for ((label, on, mark), w) in labels.iter().zip(widths) {
        hits.push(Area { x: x - gap / 2, y: page.y + h / 2 - 14, w: w + gap, h: 28 });
        c.text(x, baseline(page.y, h, 14), 14, if *on { WHITE } else { SUB }, label, w - mark + 2);
        if *on {
            c.rect(x, page.y + h - 2, w, 2, MINT);
        }
        x += w + gap;
    }
    (hits, x - gap)
}

/// Freshness and the refresh control at the right of the strip. `left` is where the strip's own
/// content ends. Returns the refresh target.
pub fn fresh(c: &mut Canvas, page: Area, left: i32, ink: u32, status: &str) -> Area {
    fresh_in(c, inset(page), left, ink, status)
}

pub fn fresh_in(c: &mut Canvas, a: Area, left: i32, ink: u32, status: &str) -> Area {
    let h = head(c.height());
    let mid = a.y + h / 2;
    let refresh = Area { x: a.x + a.w - 22, y: mid - 14, w: 28, h: 28 };
    c.icon(Icon::Reload, refresh.x + 14, mid, 16, SUB);
    let mut end = refresh.x - 4;
    let width = c.measure(13, status);
    if !status.is_empty() && end - width - 24 > left {
        end -= width;
        c.text(end, baseline(a.y, h, 13), 13, if ink == MINT { DIM } else { ink }, status, width + 2);
    }
    if ink != DIM {
        c.dot(end - 10, mid, ink);
    }
    refresh
}

pub fn hero_height(a: Area) -> i32 {
    if a.h < 592 || a.w < 600 { 88 } else { 124 }
}

/// One summary figure of a page.
pub struct Stat<'a> {
    pub label: &'a str,
    pub value: String,
    /// A dim denominator or unit after the value. A percent sign takes the value's tone.
    pub unit: String,
    /// Lit of total, as angled count marks.
    pub marks: Option<(usize, usize)>,
    pub tone: u32,
}

impl<'a> Stat<'a> {
    pub fn count(label: &'a str, n: usize, tone: u32) -> Self {
        Self { label, value: n.to_string(), unit: String::new(), marks: None, tone }
    }

    pub fn ratio(label: &'a str, n: usize, total: usize) -> Self {
        Self { label, value: n.to_string(), unit: format!("/ {total}"), marks: Some((n, total)), tone: WHITE }
    }

    pub fn figure(label: &'a str, value: impl Into<String>, unit: &str, tone: u32) -> Self {
        Self { label, value: value.into(), unit: unit.into(), marks: None, tone }
    }
}

/// The display face: tighter tracking than labels and table values.
pub fn display(c: &mut Canvas, mut x: i32, base: i32, size: i32, tone: u32, text: &str) -> i32 {
    let tracking = if size >= 34 { 2 } else { 1 };
    for ch in text.chars() {
        x = c.text(x, base, size, tone, ch.encode_utf8(&mut [0; 4]), size * 2) - tracking;
    }
    x + tracking
}

fn marks(c: &mut Canvas, a: Area, n: usize, total: usize) {
    if total == 0 || a.w < 16 {
        return;
    }
    let count = total.min(((a.w - 4) / 5) as usize) as i32;
    let lit = ((n as f64 / total as f64 * f64::from(count)).round() as i32)
        .max(i32::from(n > 0))
        .min(count - i32::from(n < total));
    let pitch = ((a.w - 4) / count).min(if total <= 6 { 11 } else { 6 });
    for i in 0..count {
        let tone = if i < lit { MINT } else { mix(BG, WHITE, 0.19) };
        for j in 0..pitch - 2 {
            c.line(a.x + i * pitch + j, a.y, &[(0, a.h), (a.h / 5, 0)], tone);
        }
    }
}

pub struct Hero {
    /// One pointer target per figure drawn.
    pub stats: Vec<Area>,
    /// The room kept free at the right for a page's own notices.
    pub aside: Area,
}

/// Title and summary figures at the top of `a`, the page column under the strip. `reserve` keeps
/// that much of the right free.
pub fn hero(c: &mut Canvas, a: Area, title: &str, numbers: &[Stat<'_>], reserve: i32) -> Hero {
    let h = hero_height(a);
    let compact = h == 88;
    let base = a.y + if compact { 38 } else { 61 };
    let end = display(c, a.x, base, if compact { 28 } else { 43 }, WHITE, title);
    let right = a.x + a.w - reserve;
    let start = (a.x + a.w * 29 / 100).max(end + if compact { 18 } else { 36 });
    let count = numbers.len().min(((right - start) / 102).max(0) as usize);
    let mut stats = vec![];
    for (i, stat) in numbers.iter().take(count).enumerate() {
        let width = ((right - start) / count as i32).min(320);
        let x = start + i as i32 * width;
        let size = if compact { 25 } else { 36 };
        let small = if compact { 17 } else { 25 };
        let mut end = display(c, x, base, size, stat.tone, &stat.value);
        if stat.unit == "%" {
            end = c.text(end + 1, base, small, stat.tone, "%", width);
        } else if !stat.unit.is_empty() {
            end = c.text(end + 6, base, small, DIM, &stat.unit, x + width - end - 8);
        }
        if let Some((n, total)) = stat.marks {
            let height = if compact { 14 } else { 20 };
            let left = end + if compact { 10 } else { 18 };
            marks(c, Area { x: left, y: base - height - 3, w: x + width - left - 14, h: height }, n, total);
        }
        c.text(x, base + if compact { 22 } else { 31 }, if compact { 13 } else { 15 }, SUB, stat.label, width - 4);
        stats.push(Area {
            x: x - 6,
            y: base - if compact { 24 } else { 36 },
            w: width.min(140),
            h: if compact { 54 } else { 78 },
        });
    }
    c.rect(a.x, a.y + h - 1, a.w, 1, EDGE);
    Hero { stats, aside: Area { x: right, y: a.y, w: reserve, h: h - 1 } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_starts_its_title_on_the_same_baseline_and_gutter() {
        let mut c = Canvas::new();
        for (w, h, rail) in [(1440, 900, 220), (898, 514, 220), (390, 844, 0)] {
            c.start(w, h, 1.);
            let page = Area { x: rail, y: 0, w: w as i32 - rail, h: h as i32 };
            let top = strip(&mut c, page);
            assert_eq!(top, head(h as i32));
            let a = inset(Area { y: top, h: page.h - top, ..page });
            let hero = hero(&mut c, a, "Maintenance", &[Stat::ratio("Hosts online", 5, 6)], 0);
            assert!(lead(page) >= a.x && hero.stats.iter().all(|s| s.x >= a.x && s.x + s.w <= a.x + a.w + 6));
            let (hits, end) =
                tabs(&mut c, page, lead(page), &[("Read", true, 0), ("Edit", false, 0), ("Split", false, 0)]);
            // Equal space between labels: each target is its label plus the same gap.
            let gaps: Vec<_> = hits.windows(2).map(|p| p[1].x - p[0].x - p[0].w).collect();
            assert!(gaps.iter().all(|g| *g == 0) && end <= a.x + a.w);
        }
    }
}

#[test]
fn cached_time_from_the_future_has_no_age() {
    assert_eq!(age(now() + 10000), "Stale");
}
