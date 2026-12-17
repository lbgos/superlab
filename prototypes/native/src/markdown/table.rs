use super::*;
use std::{borrow::Cow, iter::Peekable, str::Lines};

fn unescape(cell: &str) -> Cow<'_, str> {
    let cell = cell.trim();
    if cell.contains("\\|") { Cow::Owned(cell.replace("\\|", "|")) } else { Cow::Borrowed(cell) }
}

fn cells(line: &str) -> Option<Vec<Cow<'_, str>>> {
    let line = line.trim();
    let mut cells = Vec::new();
    let mut start = 0;
    let mut escaped = false;
    let mut wiki = false;
    for (i, b) in line.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' => escaped = true,
            b'[' if line[i..].starts_with("[[") => wiki = true,
            b']' => wiki = false,
            b'|' if !wiki => {
                if i > 0 {
                    cells.push(unescape(&line[start..i]));
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    if start == 0 {
        return None;
    }
    if start < line.len() {
        cells.push(unescape(&line[start..]));
    }
    Some(cells)
}

pub(super) struct Header<'a> {
    labels: Vec<Cow<'a, str>>,
    align: Vec<Option<Align>>,
}

pub(super) fn header<'a>(line: &'a str, divider: &str) -> Option<Header<'a>> {
    if !line.contains('|') || !divider.contains('|') || !divider.trim_start().starts_with(['|', ':', '-']) {
        return None;
    }
    let labels = cells(line)?;
    let markers = cells(divider)?;
    if labels.is_empty() || labels.len() != markers.len() {
        return None;
    }
    let mut align = Vec::new();
    for cell in markers {
        let left = cell.starts_with(':');
        let right = cell.ends_with(':');
        let bars = cell.strip_prefix(':').unwrap_or(&cell);
        let bars = bars.strip_suffix(':').unwrap_or(bars);
        if bars.is_empty() || !bars.bytes().all(|b| b == b'-') {
            return None;
        }
        align.push(match (left, right) {
            (true, true) => Some(Align::Center),
            (true, false) => Some(Align::Left),
            (false, true) => Some(Align::Right),
            _ => None,
        });
    }
    Some(Header { labels, align })
}

pub(super) struct Frame {
    top: i32,
    header: i32,
    bottom: i32,
}

impl Frame {
    pub(super) fn draw(&self, c: &mut Canvas, a: Area, scroll: i32) {
        let y = a.y - scroll;
        // Keep the rounded ends outside the clip when a long table scrolls.
        let top = (y + self.top).max(a.y - 10);
        let bottom = (y + self.bottom).min(a.y + a.h + 10);
        let header = (y + self.header).min(bottom);
        if header > top {
            let color = mix(PANEL, WHITE, 0.035);
            c.rounded(a.x, top, a.w, header - top, 8, color);
            c.rect(a.x, header - 8, a.w, 8, color);
        }
        c.outline(Area { x: a.x + 1, y: top + 1, w: a.w - 2, h: bottom - top - 2 }, 8, mix(BG, WHITE, 0.15));
    }
}

impl Layout {
    pub(crate) fn pan(&mut self, index: usize, dir: i32) {
        if let Some(t) = self.overflows.get_mut(index) {
            t.pan(self.width, dir);
        }
    }

    pub(crate) fn visible_overflow(&self, scroll: i32, height: i32) -> Option<usize> {
        self.overflows.iter().position(|t| t.top < scroll + height && t.bottom > scroll)
    }

    pub(super) fn table(
        &mut self,
        c: &Canvas,
        resolve: &Resolver<'_>,
        mut y: i32,
        header: Header,
        lines: &mut Peekable<Lines>,
    ) -> i32 {
        let n = header.labels.len();
        let mut rows = vec![header.labels];
        while let Some(line) = lines.peek() {
            let s = line.trim_start();
            if s.trim_start_matches('#').starts_with(' ')
                || s.starts_with('>')
                || s.starts_with("```")
                || s.starts_with("~~~")
                || list_item(s).is_some()
            {
                break;
            }
            let Some(row) = cells(line) else { break };
            if row.len() > n {
                break;
            }
            rows.push(row);
            lines.next();
        }
        // Short columns keep their intrinsic width. Grow longer columns toward
        // their measured widths, with a readable minimum before enabling pan.
        let mut ideal = vec![0; n];
        let mut widths = vec![0; n];
        let mut numeric = vec![None; n];
        let mut data = Vec::new();
        for (r, row) in rows.iter().enumerate() {
            let style = if r == 0 { Style::Header } else { Style::Cell };
            let mut values = Vec::new();
            for (i, cell) in row.iter().enumerate() {
                let runs = inline(resolve, cell);
                let mut w = 0;
                for run in &runs {
                    let font = style.font(run);
                    let pad = if run.code { 10 } else { 0 };
                    w += c.fit_text(font, run.text, i32::MAX).1 + pad;
                    for word in run.text.split_whitespace() {
                        widths[i] = widths[i].max(c.fit_text(font, word, i32::MAX).1 + pad);
                    }
                }
                ideal[i] = ideal[i].max(w.max(24));
                widths[i] = widths[i].max(w.min(24));
                if r > 0 && !cell.is_empty() {
                    let number =
                        runs.len() == 1 && runs[0].text.trim_end_matches('%').replace(',', "").parse::<f64>().is_ok();
                    numeric[i] = Some(numeric[i].unwrap_or(true) && number);
                }
                values.push(runs);
            }
            data.push(values);
        }
        let gutter = if self.width < 500 { 20 } else { 30 };
        let pad = gutter / 2;
        let space = self.width - gutter * n as i32;
        let pan = widths.iter().sum::<i32>() > space;
        if pan {
            // Once panning is necessary, don't squeeze the offscreen cells
            // into their longest word and let them set every row's height.
            for (w, &want) in widths.iter_mut().zip(&ideal) {
                *w = (*w).max(want.min(280));
            }
        }
        let mut extra = (space - widths.iter().sum::<i32>()).max(0);
        let mut demand = ideal.iter().sum::<i32>() - widths.iter().sum::<i32>();
        for (w, want) in widths.iter_mut().zip(ideal) {
            let need = want - *w;
            if need > 0 {
                let add = ((extra as i64 * need as i64 / demand as i64) as i32).min(need);
                *w += add;
                extra -= add;
                demand -= need;
            }
        }
        for (i, w) in widths.iter_mut().enumerate() {
            let add = extra / (n - i) as i32;
            *w += add;
            extra -= add;
        }
        if pan {
            y += 24
        }
        let top = y;
        let mut header_end = y;
        for (r, row) in data.into_iter().enumerate() {
            let style = if r == 0 { Style::Header } else { Style::Cell };
            let mut bottom = y + 6 + style.height();
            let mut x = pad;
            for (i, runs) in row.into_iter().enumerate() {
                let align =
                    header.align[i].unwrap_or(if numeric[i] == Some(true) { Align::Right } else { Align::Left });
                let area = Area { x, y: y + 6, w: widths[i], h: 0 };
                bottom = bottom.max(self.flow(c, area, style, align, runs));
                x += widths[i] + gutter;
            }
            y = bottom + 6;
            if r == 0 {
                header_end = y;
            }
            self.rule(y);
            y += 1;
        }
        self.anchors.last_mut().unwrap().table = Some(Frame { top, header: header_end, bottom: y });
        if pan {
            let pages = column_pages(&widths, gutter, self.width - 2 * pad)
                .into_iter()
                .map(|p| p.start..p.end + 2 * pad)
                .collect::<Vec<_>>();
            let max = pages.last().map_or_else(|| widths.iter().sum::<i32>() - space, |p| p.start);
            self.overflows.push(Overflow { top, bottom: y, offset: 0, max, pages });
        }
        y
    }
}

// Keep the header and its cells together at both viewport edges. Backfill
// the last page from the preceding columns when there is room.
fn column_pages(widths: &[i32], gutter: i32, width: i32) -> Vec<std::ops::Range<i32>> {
    if widths.iter().any(|&w| w > width) {
        return Vec::new(); // An individual cell itself needs continuous pan.
    }
    let mut pages = Vec::new();
    let mut start = 0;
    let mut x = 0;
    for &w in widths {
        if x + w - start > width {
            pages.push(start..x - gutter);
            start = x;
        }
        x += w + gutter;
    }
    let end = x - gutter;
    for &w in widths.iter().rev() {
        x -= w + gutter;
        if end - x > width {
            break;
        }
        start = x;
    }
    pages.push(start..end);
    pages
}

#[test]
fn pan_stops_expose_whole_columns_and_backfill_the_last_page() {
    assert_eq!(column_pages(&[100, 100, 100, 100, 100], 20, 350), [0..340, 240..580]);
    assert!(column_pages(&[360, 100], 20, 350).is_empty());
}
