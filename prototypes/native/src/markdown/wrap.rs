use crate::{
    paint::{Canvas, DIM, EDGE, Icon, SUB, TextStyle},
    ui::Area,
};

// Leave a word intact if it fits on a fresh line. Paths and identifiers
// longer than the measure can also break immediately after a separator.
pub(crate) fn prefix(c: &Canvas, font: (i32, TextStyle), text: &str, room: i32, measure: i32) -> usize {
    let (n, _) = c.fit_text(font, text, room);
    if n == text.len() {
        return n;
    }
    if text[n..].starts_with(char::is_whitespace) && n > 0 {
        return n;
    }
    if let Some(i) = text[..n].rfind(char::is_whitespace)
        && !text[..i].trim().is_empty()
    {
        return i;
    }
    if room < measure {
        return 0;
    }
    let start = text.len() - text.trim_start().len();
    let end = text[start..].find(char::is_whitespace).map_or(text.len(), |i| start + i);
    let mut first = None;
    let mut last = None;
    for (i, _) in text[..end].match_indices(['/', '_', '-', '.']) {
        if i <= start || i + 1 == end {
            continue;
        }
        first.get_or_insert(i + 1);
        if i + 1 > n {
            break;
        }
        last = Some(i + 1);
    }
    last.or(first).unwrap_or(end)
}

#[derive(Default)]
pub(crate) struct Overflow {
    pub pages: Vec<std::ops::Range<i32>>,
    pub top: i32,
    pub bottom: i32,
    pub offset: i32,
    pub max: i32,
}

impl Overflow {
    pub fn pan(&mut self, width: i32, dir: i32) {
        if self.pages.is_empty() {
            self.offset = (self.offset + dir * (width * 3 / 4)).clamp(0, self.max);
        } else {
            let index = self.pages.partition_point(|page| page.start < self.offset);
            let next = index.saturating_add_signed(dir as isize).min(self.pages.len() - 1);
            self.offset = self.pages[next].start;
        }
    }

    pub fn controls<A>(
        &self,
        c: &mut Canvas,
        a: Area,
        scroll: i32,
        action: impl Fn(i32) -> A,
        hits: &mut Vec<(Area, A)>,
    ) {
        let y = a.y + self.top - scroll - 24;
        if y < a.y || y + 24 > a.y + a.h {
            return;
        }
        let track = a.w - 56;
        let thumb = (track * a.w / (a.w + self.max)).max(10);
        c.rect(a.x + 28, y + 11, track, 2, EDGE);
        let left = ((track - thumb) as i64 * self.offset as i64 / self.max as i64) as i32;
        c.rounded(a.x + 28 + left, y + 10, thumb, 4, 2, DIM);
        for (x, dir, enabled) in [(a.x, -1, self.offset > 0), (a.x + a.w - 24, 1, self.offset < self.max)] {
            let hit = Area { x, y, w: 24, h: 24 };
            if enabled {
                c.control(hit, 4);
                hits.push((hit, action(dir)));
            }
            c.icon(
                if dir < 0 { Icon::Left } else { Icon::Right },
                x + 12,
                y + 12,
                16,
                if enabled { SUB } else { EDGE },
            );
        }
    }
}
