use super::*;
use crate::{notes::magnifier, paint::*, shell::identity};

fn marked(c: &mut Canvas, a: Area, text: &str, size: i32, ink: u32, tokens: &[String]) {
    let fit = |w| c.fit_text((size, TextStyle::Normal), text, w).0;
    let text = if fit(a.w) < text.len() {
        let end = fit(a.w - c.measure(size, "…"));
        c.text(a.x + c.measure(size, &text[..end]), a.y, size, ink, "…", a.w);
        &text[..end]
    } else {
        text
    };
    if tokens.is_empty() {
        c.text(a.x, a.y, size, ink, text, a.w);
        return;
    }
    let mut normalized = String::new();
    let mut offsets = vec![];
    for (i, ch) in text.char_indices() {
        let part = fold(ch.encode_utf8(&mut [0; 4]));
        normalized.push_str(&part);
        offsets.resize(normalized.len(), i);
    }
    offsets.push(text.len());
    let mut ranges = vec![];
    for token in tokens {
        if normalized.contains(token) {
            for (i, _) in normalized.match_indices(token) {
                if token.chars().count() > 1 || rank::boundary(&normalized, i) {
                    ranges.push((offsets[i], offsets[i + token.len()]))
                }
            }
        } else if token.chars().count() >= 3
            && let Some((_, positions)) = rank::fuzzy(token, &normalized)
        {
            for i in positions {
                let start = offsets[i];
                let end = start + text[start..].chars().next().unwrap().len_utf8();
                ranges.push((start, end))
            }
        }
    }
    ranges.sort_unstable();
    let mut pen = a.x;
    let mut previous = 0;
    for (start, end) in ranges {
        if end <= previous {
            continue;
        }
        if previous < start {
            pen = c.text(pen, a.y, size, ink, &text[previous..start], a.x + a.w - pen)
        }
        pen = c.text(pen, a.y, size, MINT, &text[start.max(previous)..end], a.x + a.w - pen);
        previous = end;
    }
    c.text(pen, a.y, size, ink, &text[previous..], a.x + a.w - pen);
}

const INPUT: i32 = 52;
const ITEM: i32 = 52;

fn bot_icon<'a>(bots: Option<&'a serde_json::Value>, target: &str) -> Option<&'a str> {
    let bots = bots?.get("bots")?.as_array()?;
    let icon = bots.iter().find_map(|bot| {
        let id = bot.get("id")?.as_str()?;
        (crate::notes::query("#/bots", &[("bot", id)]) == target).then(|| bot.get("icon")?.as_str()).flatten()
    })?;
    crate::bots::has_icon(icon).then_some(icon)
}

impl Row {
    fn secondary(&self) -> &str {
        match self.kind {
            Kind::Note => {
                // Prefer the folder when most of the snippet just repeats the title.
                let repeats = self.sub.len() < self.label.len() * 2 && self.sub.contains(&self.label);
                if self.sub.is_empty() || repeats {
                    self.detail.rsplit_once('/').map_or("", |(folder, _)| folder)
                } else {
                    &self.sub
                }
            }
            Kind::View if self.extra => &self.detail,
            Kind::View | Kind::Setting | Kind::Code | Kind::Tab | Kind::Space => "",
            _ if self.detail == self.label => "",
            _ => &self.detail,
        }
    }

    fn face(&self, c: &mut Canvas, x: i32, y: i32, bots: Option<&serde_json::Value>) {
        use Kind::*;
        let hue = identity::hue(&self.label);
        let ink = match self.tone {
            index::CRIT if light() => mix(index::CRIT, WHITE, 0.45),
            DIM => match self.kind {
                Bot | Storage | Agent | Space | Workload => hue,
                _ => SUB,
            },
            tone => tone,
        };
        let (l, t) = (x - 8, y - 8);
        let line = |c: &mut Canvas, points: &[(i32, i32)]| c.line(l, t, points, ink);
        match self.kind {
            Host => {
                let face = identity::face(self.machine.as_deref().unwrap_or(&self.label));
                face.draw(c, x - 17, y, 34);
                c.circle(x + 14, y + 11, 3., if self.tone == DIM { face.hue } else { ink });
            }
            Guest => {
                identity::lookup(self.machine.as_deref().unwrap_or("guest/"), &self.label).1.draw(c, x - 17, y, 34)
            }
            Storage => c.icon(Icon::Database, x, y, 16, ink),
            Pin | Bookmark => {
                crate::browser::site_mark(c, &self.detail, &self.label, x, y, 22);
            }
            View => c.icon(Icon::Forward, x, y, 16, ink),
            Alert => c.icon(Icon::Warning, x, y, 16, ink),
            Note => c.icon(Icon::Document, x, y, 16, ink),
            Job => c.icon(Icon::Play, x, y, 16, ink),
            Workload => c.icon(Icon::Layers, x, y, 16, ink),
            Bot => match bot_icon(bots, &self.target) {
                Some(icon) => crate::bots::draw_icon(c, icon, x, y, 16, ink),
                None => c.icon(Icon::Agent, x, y, 16, ink),
            },
            Agent => c.icon(Icon::Agent, x, y, 16, ink),
            Backup => c.icon(Icon::Clock, x, y, 16, ink),
            Session => c.icon(Icon::Activity, x, y, 16, ink),
            Code | Repo => c.icon(Icon::Code, x, y, 16, ink),
            Tab => line(c, &[(1, 6), (15, 6), (15, 14), (1, 14), (1, 2), (15, 2), (15, 6)]),
            Space => {
                c.outline(Area { x: l, y: t, w: 16, h: 16 }, 4, ink);
                line(c, &[(0, 12), (6, 6), (11, 11), (14, 8)]);
            }
            Setting => c.icon(Icon::Settings, x, y, 16, ink),
        }
    }
}

impl Search {
    fn draw_input(&mut self, c: &mut Canvas, a: Area) {
        let Area { x, y, w, h } = a;
        let mid = y + h / 2;
        let close = Area { x: x + w - 40, y: mid - 16, w: 32, h: 32 };
        c.control(close, 5);
        c.icon(Icon::Close, close.x + 16, mid, 16, SUB);
        self.hits.push((close, Action::Close));
        let mut right = close.x;
        if self.ask.enabled && !self.field.text.trim().is_empty() && self.ask.visible.is_none() {
            let label = "Ask  Ctrl I";
            let width = c.measure(13, label) + 18;
            let button = Area { x: right - width, y: mid - 15, w: width - 4, h: 30 };
            c.control(button, 4);
            c.text(button.x + 6, mid + 5, 13, MINT, label, width - 10);
            self.hits.push((button, Action::Ask));
            right = button.x;
        }
        if let Some(kind) = self.chip.filter(|_| self.query.kind.is_none() && self.ask.visible.is_none()) {
            let width = c.measure(13, kind.label()) + 32;
            let filter = Area { x: right - width, y: mid - 14, w: width, h: 28 };
            c.control(filter, 4);
            self.hits.push((filter, Action::Filter(None)));
            c.text(filter.x + 6, mid + 5, 13, MINT, kind.label(), width - 24);
            c.icon(Icon::Close, right - 13, mid, 16, MINT);
            right = filter.x;
        }
        let query = Area { x: x + 6, y: y + 6, w: right - x - 8, h: h - 12 };
        self.hits.push((query, Action::Query));
        magnifier(c, x + 19, mid - 7);
        self.field.field(c, Area { x: x + 48, w: right - x - 56, ..query }, 16, true, "Search…");
    }

    pub(super) fn render(&mut self, c: &mut Canvas, a: Area) {
        self.hits.clear();
        let phone = a.w < 540;
        let w = (a.w - if phone { 16 } else { 40 }).min(640);
        let x = a.x + (a.w - w) / 2;
        let y = a.y + if phone { 12 } else { a.h / 8 };
        let count = if self.idle() { 0 } else { self.count() as i32 };
        let error = self.errors.values().copied().collect::<Vec<_>>().join(" · ");
        let asking = self.ask.visible.is_some();
        let lines = self.lines(c, w - 40);
        let answer_h = if asking { 20 + lines.len() as i32 * 21 } else { 0 };
        let info = if asking || error.is_empty() { 0 } else { 32 };
        // The field and first result stay at the same coordinates while sources reply.
        let slots = ((a.y + a.h - y - INPUT - answer_h - 28 - info) / ITEM).clamp(1, 10);
        let visible = count.min(slots);
        let list_h = if self.idle() || asking && count == 0 {
            0
        } else if count == 0 {
            ITEM
        } else {
            visible * ITEM + 12
        };
        let h = INPUT + answer_h + list_h + info;
        let dialog = Area { x, y, w, h };
        self.dialog = Some(dialog);
        crate::popup::surround(c, dialog);
        self.draw_input(c, Area { h: INPUT, ..dialog });
        let top = y + INPUT + answer_h;
        for (i, line) in lines.iter().enumerate() {
            marked(
                c,
                Area { x: x + 20, y: y + INPUT + 25 + i as i32 * 21, w: w - 40, h: 21 },
                line,
                15,
                if self.ask.pending { DIM } else { WHITE },
                &[],
            );
        }
        if asking {
            c.rect(x + 1, y + INPUT, w - 2, 1, EDGE);
        } else if list_h > 0 {
            c.rect(x + 1, top, w - 2, 1, EDGE);
        }
        if count == 0 && list_h > 0 {
            let msg = if !self.pending.is_empty() { "Searching…" } else { "No matches" };
            c.text(x + 20, baseline(top, ITEM, 14), 14, DIM, msg, w - 40);
        }
        let max = (count - visible) * ITEM;
        if self.reveal && visible > 0 {
            let pos = self.active as i32 * ITEM;
            self.scroll = self.scroll.clamp(pos - (visible - 1) * ITEM, pos);
        }
        self.reveal = false;
        self.scroll = self.scroll.clamp(0, max);
        let first = (self.scroll + ITEM / 2) / ITEM;
        for n in 0..visible {
            let i = (first + n) as usize;
            let row = Area { x: x + 7, y: top + 6 + n * ITEM, w: w - 14, h: ITEM };
            let Some(r) = self.row(i) else { continue };
            let heading = !asking && (n == 0 || self.rows[self.ranked.shown[i - 1]].kind != r.kind);
            let selected = i == self.active;
            let mid = row.y + ITEM / 2;
            if selected {
                c.rounded(row.x, row.y, row.w, row.h, 6, mix(PANEL, MINT, 0.12));
                c.rounded(row.x, row.y + 11, 3, ITEM - 22, 1, MINT);
            } else if heading && n > 0 && i != self.active + 1 {
                c.rect(x + 18, row.y, w - 36, 1, EDGE);
            }
            let mut right = x + w - 18;
            if heading && self.kind().is_none() {
                let total = self.ranked.counts[&r.kind];
                let label = if total > 1 { format!("{}  {total}", r.kind.label()) } else { r.kind.label().into() };
                let width = c.measure(12, &label);
                let filter = Area { x: right - width - 8, y: mid - 15, w: width + 14, h: 30 };
                let hover = c.control(filter, 4) != Feedback::Idle;
                let hit = (filter, Action::Filter(Some(r.kind)));
                c.text(right - width, mid + 4, 12, if hover { MINT } else { DIM }, &label, width + 1);
                right = filter.x - 6;
                self.hits.push(hit);
            }
            let Some(r) = self.row(i) else { continue };
            r.face(c, x + 34, mid, self.bots.as_ref());
            let detail = r.secondary();
            let tx = x + 62;
            let line = Area { x: tx, y: mid + if detail.is_empty() { 5 } else { -3 }, w: right - tx, h: ITEM };
            marked(c, line, &r.label, 15, WHITE, if asking { &[] } else { &self.query.tokens });
            if !detail.is_empty() {
                marked(c, Area { y: mid + 15, ..line }, detail, 13, DIM, &[]);
            }
            self.hits.push((row, Action::Choose(i)));
        }
        if max > 0 {
            let track = list_h - 12;
            let thumb = (track * visible / count).max(12);
            c.rounded(x + w - 5, top + 6 + (track - thumb) * self.scroll / max, 2, thumb, 1, mix(PANEL, DIM, 0.55));
        }
        if info > 0 {
            c.rect(x + 1, top + list_h, w - 2, 1, EDGE);
            c.text(x + 18, top + list_h + 21, 12, WARN, &error, w - 36);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paint::Icon;
    use serde_json::json;

    fn render(row: &Row, bots: Option<&serde_json::Value>) -> Vec<u8> {
        let mut c = Canvas::new();
        c.start(48, 48, 1.);
        row.face(&mut c, 24, 24, bots);
        c.frame.data().to_vec()
    }

    fn render_agent(label: &str) -> Vec<u8> {
        let mut c = Canvas::new();
        c.start(48, 48, 1.);
        c.icon(Icon::Agent, 24, 24, 16, crate::shell::identity::hue(label));
        c.frame.data().to_vec()
    }

    #[test]
    fn bot_rows_use_bundled_icons_and_fall_back_to_agent() {
        let bots = json!({"bots": [
            {"id": "compass:1", "name": "Compass", "icon": "compass"},
            {"id": "plain", "name": "Plain"},
            {"id": "unknown", "name": "Unknown", "icon": "not-a-lucide-icon"}
        ]});
        let rows = super::super::index::bots(&bots, "bot");
        let row = |name: &str| rows.iter().find(|r| r.label == name).unwrap();
        assert_ne!(render(row("Compass"), Some(&bots)), render_agent("Compass"));
        assert_eq!(render(row("Plain"), Some(&bots)), render_agent("Plain"));
        assert_eq!(render(row("Unknown"), Some(&bots)), render_agent("Unknown"));
        assert_eq!(render(row("Compass"), None), render_agent("Compass"));
    }
}
