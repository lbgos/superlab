use super::*;
use crate::shell::identity;

impl Band<'_> {
    /// A group's hue is its host's. An offline host has no readings to color.
    fn ink(&self) -> u32 {
        match self.key {
            Group::Shared => SERIES[1],
            Group::Network => SERIES[4],
            Group::Host(_) => self.host.map_or(DIM, |h| if h.up() { identity::face(&h.id).hue } else { DIM }),
        }
    }

    pub(super) fn face(&self, c: &mut Canvas, x: i32, mid: i32, size: i32) {
        if let Some(host) = self.host {
            identity::face(&host.id).draw(c, x, mid, size);
            return;
        }
        let icon = if self.key == Group::Network { Icon::Share } else { Icon::Layers };
        let width = match size {
            34 => 24,
            52 => 32,
            66 => 40,
            _ => 48,
        };
        c.icon(icon, x + size / 2, mid, width, self.ink());
    }

    pub(super) fn draw(&self, c: &mut Canvas, a: Area, open: bool) {
        let mid = a.y + a.h / 2;
        let small = a.w < 620;
        if !self.pools.is_empty() {
            disclosure(c, a.x + 10, mid, open);
        }
        let size = if small {
            52
        } else if a.h < 80 {
            66
        } else {
            78
        };
        self.face(c, a.x + 26, mid, size);
        let tx = a.x + size + 38;
        let name = self.key.name();
        let peak = self.pools.iter().copied().min_by(|a, b| Sort::Util.compare(a, b));
        let separate = a.w >= 960;
        let util = if small { a.x + a.w - 84 } else { col_positions(a)[1] };
        // The percentage is right-aligned from the column with a warning mark before it: leave both a gap.
        let limit = if separate {
            a.x + 296
        } else if small {
            util - 8
        } else {
            util - 32
        };
        let status = if let Some(host) = self.host.filter(|h| !h.up()) {
            Some((host.state(), if host.down() { critical() } else { WARN }))
        } else if !open {
            self.pools.iter().filter_map(|u| deviation(u)).min_by_key(|(_, ink)| *ink != critical())
        } else {
            None
        };
        let ink = self.ink();
        let stacked = !separate && !open && peak.is_some();
        let three_lines = stacked && status.is_some();
        let base = mid - if three_lines { 13 } else { 2 };
        let count = self.pools.len();
        let n = count.to_string();
        let cw = if separate || !stacked { 0 } else { c.measure(13, &n) + 10 };
        let font = if c.measure(20, &name) + cw > limit - tx { 17 } else { 20 };
        let end = c.text(tx, base, font, WHITE, &name, limit - tx - cw);
        if cw > 0 {
            c.text(end + 8, base, 13, DIM, &n, cw);
        }
        if let Some((text, tone)) = status {
            ellipsis(c, tx, base + 19, tone, &text, limit - tx);
        } else if !stacked {
            let kind = if self.key == Group::Network { "mount" } else { "pool" };
            let label = format!("{count} {kind}{}", if count == 1 { "" } else { "s" });
            c.text(tx, base + 21, 14, SUB, &label, limit - tx);
        }
        if !open && let Some(u) = peak {
            if separate {
                pool_name(c, a.x + 300, mid + 5, util - a.x - 308, &u.pool().name, SUB);
            } else {
                pool_name(c, tx, mid + if three_lines { 25 } else { 19 }, limit - tx, &u.pool().name, SUB);
            }
            capacity(c, a, u, ink);
        }
        if !open || self.pools.is_empty() {
            c.rect(a.x, a.y + a.h - 1, a.w, 1, EDGE);
        }
    }
}

fn deviation(u: &Unit) -> Option<(String, u32)> {
    let p = u.pool();
    match u.state {
        State::Unavailable => {
            Some((u.partial().map_or_else(|| "Unavailable".into(), |s| format!("Unavailable on {s}")), critical()))
        }
        State::Unknown => Some(("Status unknown".into(), WARN)),
        State::Available if p.stale => Some((u.stale_note(), WARN)),
        State::Available if p.fraction().is_none() => Some(("Usage unknown".into(), WARN)),
        _ => None,
    }
}

/// The reading of one pool. Its percentage is the row's one colored figure: the identity hue, or
/// amber and red once the pool fills or the hub raises it. Used, free and size stay neutral.
fn capacity(c: &mut Canvas, a: Area, u: &Unit, accent: u32) {
    let p = u.pool();
    let [_, util, used, free, size] = col_positions(a);
    let mid = a.y + a.h / 2;
    let small = a.w < 620;
    let alarm = u.alarm();
    let ink = if p.stale || p.fraction().is_none() { DIM } else { alarm.unwrap_or(accent) };
    let percent = p.percent();
    let number = percent.trim_end_matches('%');
    let font = if small || number.len() > 3 { 18 } else { 22 };
    let base = mid + if small { -1 } else { 7 };
    let x = if small { a.x + a.w - 20 } else { util + 45 };
    let width = c.measure(font, number);
    right(c, x, base, font, ink, number, 64);
    if percent.ends_with('%') {
        c.text(x + 1, base, 15, ink, "%", 18);
    }
    if let Some(tone) = alarm.filter(|_| u.risk != Risk::Ok) {
        warning(c, x - width - 14, base - 7, tone);
    }
    if let Some(fraction) = p.fraction() {
        let count = if small {
            18
        } else if a.w < 960 {
            20
        } else {
            ((used - util - 180) / 4).clamp(20, 52)
        };
        let ticks = disk_ticks(fraction, p.free, count);
        let start = if small { a.x + a.w - 74 } else { util + 72 };
        for i in 0..count {
            c.rect(
                start + i * 4,
                if small { mid + 9 } else { mid - 6 },
                2,
                if small { 8 } else { 13 },
                if i >= ticks { mix(BG, WHITE, 0.17) } else { ink },
            );
        }
    }
    if small {
        return;
    }
    for (i, (n, dx)) in [p.used, p.free, p.size].into_iter().zip([used, free, size]).enumerate() {
        if i == 0 && a.w < 820 {
            continue;
        }
        let text = bytes(n);
        let (number, unit) = text.split_once(' ').unwrap_or((&text, ""));
        let uw = c.measure(13, unit);
        let tone = if p.stale || dx == size { DIM } else { SUB };
        right(c, dx - uw - 4, mid + 6, if a.w >= 960 { 17 } else { 15 }, tone, number, 62);
        right(c, dx, mid + 6, 13, DIM, unit, uw);
    }
}

fn pool_name(c: &mut Canvas, x: i32, base: i32, width: i32, name: &str, ink: u32) {
    if c.measure(14, name) > width {
        let mut suffix_width = c.measure(14, "…");
        let mut start = name.len();
        for (i, ch) in name.char_indices().rev() {
            let next = suffix_width + c.measure(14, ch.encode_utf8(&mut [0; 4]));
            if next > width / 2 {
                break;
            }
            suffix_width = next;
            start = i;
        }
        let suffix = format!("…{}", &name[start..]);
        let end = c.text(x, base, 14, ink, name, width - c.measure(14, &suffix));
        c.text(end, base, 14, ink, &suffix, width + x - end);
    } else {
        c.text(x, base, 14, ink, name, width);
    }
}

pub(super) fn pool_row(c: &mut Canvas, a: Area, u: &Unit, list: bool) {
    let p = u.pool();
    let mid = a.y + a.h / 2;
    let small = a.w < 620;
    let left = a.x
        + if list {
            0
        } else if small {
            26
        } else {
            72
        };
    let x = left + 44;
    let limit = if small { a.x + a.w - 94 } else { col_positions(a)[1] - 14 };
    let host = if p.shared { "Shared".into() } else { display(&p.host) };
    let sub = deviation(u).unwrap_or_else(|| (if list || p.network { host } else { p.kind_name().into() }, DIM));
    let ink = u.ink();
    icon(c, left + 17, mid, ink, p);
    pool_name(c, x, mid - 2, limit - x, &p.name, WHITE);
    ellipsis(c, x, mid + 17, sub.1, &sub.0, limit - x);
    capacity(c, a, u, ink);
    if !small {
        c.chevron(a.x + a.w - 12, mid);
    }
    c.rect(left, a.y + a.h - 1, a.x + a.w - left, 1, EDGE);
}
