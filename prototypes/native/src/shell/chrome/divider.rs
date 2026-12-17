//! The area above Browser scrolls independently. Store its height in logical pixels,
//! so changing the window scale or folding the sidebar preserves the split.
use super::{ICONS, TAB, WIDE, rect};
use crate::{paint::*, ui::Area};

#[derive(Default)]
pub(crate) struct Divider {
    saved: Option<u16>,
    bar: Option<Area>,
    drag: Option<Drag>,
    top: i32,
    width: i32,
    height: i32,
    row: i32,
    count: i32,
    scroll: i32,
    limit: i32,
    last: Option<(Option<usize>, i32)>,
}

struct Drag {
    start_y: i32,
    initial: i32,
    height: i32,
}

impl Divider {
    pub(super) fn prepare(&mut self, saved: Option<u16>) {
        self.saved = saved;
        self.bar = None;
    }

    pub fn hit(&self, (x, y): (i32, i32)) -> bool {
        self.bar.is_some_and(|area| area.contains(x, y))
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn begin(&mut self, y: i32) {
        self.drag = Some(Drag { start_y: y, initial: self.height, height: self.height });
    }

    pub fn cancel(&mut self) {
        self.drag = None;
    }

    pub fn resize(&mut self, y: i32) {
        if let Some(drag) = &mut self.drag {
            let height = drag.initial + (y - drag.start_y);
            drag.height = height.clamp((self.count.min(2) * self.row).min(self.limit), self.limit);
        }
    }

    pub fn finish(&mut self) -> Option<u16> {
        let drag = self.drag.take()?;
        (drag.height != drag.initial).then_some(drag.height as u16)
    }

    pub(super) fn layout(
        &mut self,
        c: &mut Canvas,
        area: Area,
        row: i32,
        stride: i32,
        count: i32,
        browser: bool,
    ) -> i32 {
        self.top = area.y;
        self.width = area.w;
        self.row = row;
        self.count = count;
        if !browser || count == 0 {
            self.bar = None;
            self.cancel();
            self.height = if browser {
                0
            } else if count * row > area.h {
                (area.h - row).max(row)
            } else {
                area.h
            };
            return self.controls_bottom();
        }
        // Leave the Browser header and at least two whole rows for its controls
        // and tabs. Preserve existing destinations on short, high-DPI screens.
        let tabs = if area.h >= 3 * row + 14 + 2 * stride { 2 } else { 1 };
        let available = area.h - row - tabs * stride;
        let spare = available - count * row;
        let remainder = if spare > 0 { spare } else { available % row };
        let gap = if row == TAB && remainder > 0 { remainder.min(14) } else { 14 };
        // A saved divider can outgrow its pages when groups close. Reclaim
        // that space for tabs without rewriting the owner's preferred height.
        self.limit = (available - gap).clamp(0, count * WIDE);
        // The preference describes page space alone. Put the overflow control
        // below it, reducing capacity only if the window itself is too short.
        if self.limit < count * row {
            self.limit = (self.limit - row).max(0);
        }
        let requested = self.drag.as_ref().map_or_else(|| self.saved.map_or(count * row, i32::from), |d| d.height);
        self.height = requested.clamp((count.min(2) * row).min(self.limit), self.limit);
        if self.height < count * row {
            self.height = self.height.min((count - 1) * row);
        }
        self.row = row.max(self.height / count);
        let bar = rect(0, self.controls_bottom(), area.w, gap);
        self.bar = Some(bar);
        let hot = c.target(bar) != Feedback::Idle || self.dragging();
        let y = bar.y + gap / 2;
        c.rect(12, y, area.w - 24, 1, if hot { MINT } else { EDGE });
        if gap >= 6 {
            let w = (area.w - 30).min(26);
            c.rounded((area.w - w) / 2, y - 1, w, 3, 1, if hot { MINT } else { mix(EDGE, DIM, 0.45) });
        }
        bar.y + gap
    }

    pub(super) fn bottom(&self) -> i32 {
        self.top + self.height
    }

    fn controls_bottom(&self) -> i32 {
        self.bottom() + if self.count > self.slots() { self.row } else { 0 }
    }

    pub(super) fn row(&self) -> i32 {
        self.row
    }

    pub(super) fn overflow(&self, down: bool) -> Option<(Area, i32)> {
        let first = self.scroll / self.row.max(1);
        let below = self.count - self.slots() - first;
        let count = if down { below } else { first };
        if count <= 0 {
            return None;
        }
        let both = below > 0 && first > 0;
        let margin = if both && self.width == ICONS { 3 } else { 6 };
        let w = if both { self.width / 2 - margin - 1 } else { self.width - 2 * margin };
        let x = if down { self.width - margin - w } else { margin };
        Some((rect(x, self.bottom(), w, self.row), count))
    }

    pub fn page(&mut self, down: bool) {
        let step = (self.slots() - 1).max(1) * self.row;
        self.scroll += if down { step } else { -step };
    }

    pub(super) fn slots(&self) -> i32 {
        (self.height / self.row.max(1)).max(1)
    }

    pub(super) fn scroll(&mut self, y: i32, delta: i32) -> bool {
        if y >= self.controls_bottom() {
            return false;
        }
        let step = ((self.slots() + 1) / 2) * self.row;
        self.scroll = self.scroll.saturating_add(delta.clamp(-step, step));
        true
    }

    pub(super) fn offset(&mut self, c: &mut Canvas, selected: Option<usize>, focused: Option<usize>) -> i32 {
        let slots = self.slots();
        let changed = self.last.replace((selected, slots)) != Some((selected, slots));
        if let Some(index) = focused.or(selected.filter(|_| changed)) {
            let i = index as i32;
            self.scroll = self.scroll.clamp((i + 1 - slots) * self.row, i * self.row);
        }
        let limit = (self.count - slots).max(0) * self.row;
        self.scroll = self.scroll.clamp(0, limit);
        let offset = self.scroll / self.row * self.row;
        if limit > 0 {
            let thumb = (self.height * slots / self.count).max(8);
            let y = self.top + (self.height - thumb) * offset / limit;
            c.rounded(self.width - 4, y, 3, thumb, 1, mix(EDGE, DIM, 0.55));
        }
        offset
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::chrome::OPEN;

    #[test]
    fn drag_saves_only_on_release_and_clamps_without_losing_the_preference() {
        let mut c = Canvas::new();
        c.start(1440, 900, 1.);
        let mut split = Divider::default();
        let area = rect(0, 118, OPEN, 706);
        let initial = split.layout(&mut c, area, ROW, WIDE, 9, true);
        assert_eq!(initial, area.y + 9 * ROW + 14);
        assert!(split.hit((110, initial - 7)));
        assert!(!split.hit((OPEN, initial - 7)));
        split.begin(initial - 7);
        split.resize(initial + 63);
        assert_eq!(split.layout(&mut c, area, ROW, WIDE, 9, true), area.y + 9 * WIDE + 14);
        let saved = split.finish();
        assert_eq!(saved, Some((9 * WIDE) as u16));
        split.prepare(saved);
        let short = rect(0, 37, ICONS, 315);
        let y = split.layout(&mut c, short, TAB, TAB, 9, true);
        assert!(y + 3 * TAB <= short.y + short.h);
        assert_eq!(split.layout(&mut c, area, ROW, WIDE, 9, true), area.y + 9 * WIDE + 14);
        split.begin(initial + 63);
        split.resize(-100);
        assert_eq!(split.layout(&mut c, area, ROW, WIDE, 9, true), area.y + 2 * WIDE + ROW + 14);
        split.cancel();
        assert_eq!(split.finish(), None);
        assert_eq!(split.layout(&mut c, area, ROW, WIDE, 9, false), area.y + area.h);
        assert!(!split.hit((110, initial + 63)));
    }

    #[test]
    fn only_the_upper_list_scrolls_above_the_divider_and_focus_reveals_hidden_pages() {
        let mut c = Canvas::new();
        c.start(1440, 900, 1.);
        let mut split = Divider::default();
        split.prepare(Some(4 * ROW as u16));
        split.layout(&mut c, rect(0, 118, OPEN, 706), ROW, WIDE, 9, true);
        assert_eq!(split.offset(&mut c, Some(0), None), 0);
        assert!(split.scroll(140, 66));
        assert_eq!(split.offset(&mut c, Some(0), None), 2 * ROW);
        assert!(!split.scroll(600, 66));
        assert_eq!(split.offset(&mut c, Some(0), None), 2 * ROW);
        assert_eq!(split.offset(&mut c, Some(0), Some(8)), 5 * ROW);
        assert_eq!(split.offset(&mut c, Some(1), None), ROW);
    }

    #[test]
    fn overflow_arrows_count_offscreen_pages_and_page_down_and_up() {
        let mut c = Canvas::new();
        c.start(1440, 900, 1.);
        assert_eq!((ROW, TAB), (28, 26));
        let area = rect(0, 118, OPEN, 706);
        let mut regular = Divider::default();
        assert_eq!(regular.layout(&mut c, area, ROW, WIDE, 9, true), area.y + 9 * ROW + 14);
        assert_eq!(regular.row(), ROW);
        assert_eq!(regular.slots(), 9);
        assert_eq!(regular.overflow(false), None);
        assert_eq!(regular.overflow(true), None);

        let short = rect(0, 37, OPEN, 315);
        let mut compact = Divider::default();
        compact.layout(&mut c, short, TAB, TAB, 9, true);
        assert_eq!(compact.row(), TAB);
        assert_eq!(compact.slots(), 9);

        let mut split = Divider::default();
        split.prepare(Some(227));
        split.layout(&mut c, area, ROW, WIDE, 12, true);
        assert_eq!(split.row(), ROW);
        assert_eq!(split.slots(), 8);
        assert_eq!(split.overflow(false), None);
        let (down, count) = split.overflow(true).expect("four pages below");
        assert_eq!(count, 4);
        assert_eq!(down.y, split.bottom());
        assert_eq!(down.h, ROW);
        assert!(down.x >= 0 && down.x + down.w <= OPEN);
        assert!(!split.hit((0, split.bottom() + 1)));
        assert!(!split.hit((down.x + 1, split.bottom() + 1)));
        assert!(split.hit((90, split.bottom() + ROW + 7)));
        split.page(true);
        assert_eq!(split.offset(&mut c, None, None), (12 - 8) * ROW);
        assert_eq!(split.overflow(true), None);
        let (up, count) = split.overflow(false).expect("four pages above");
        assert_eq!(count, 4);
        assert_eq!(up.y, split.bottom());
        assert_eq!(up.h, ROW);
        assert!(!split.hit((90, split.bottom() + 7)));
        assert!(split.hit((90, split.bottom() + ROW + 7)));
        split.page(false);
        assert_eq!(split.offset(&mut c, None, None), 0);
        assert_eq!(split.overflow(false), None);
        assert_eq!(split.overflow(true).map(|(_, count)| count), Some(4));
    }
}
