use super::*;
use crate::paint::{BAR, BG, BODY, DIM, EDGE, Feedback, Icon, MINT, PANEL, ROW, SUB, WARN, WHITE, baseline, mix};
use tiny_skia::{FilterQuality, PixmapPaint, Transform};

mod panels;
mod review;

struct Layout<'a> {
    c: &'a mut Canvas,
    area: Area,
    hits: Vec<(Area, Control)>,
    scroll: i32,
    limit: i32,
}

impl Layout<'_> {
    fn mobile(&self) -> bool {
        self.area.x == 0 && self.area.w < 620
    }

    fn hit(&mut self, area: Area, ctl: Control) -> bool {
        self.hits.push((area, ctl));
        self.c.control(area, 5) != Feedback::Idle
    }

    fn button(&mut self, x: i32, y: i32, w: i32, ctl: Control, active: bool) {
        let hover = self.hit(Area { x, y, w, h: ROW }, ctl.clone());
        let ink = if active {
            MINT
        } else if hover {
            WHITE
        } else {
            SUB
        };
        self.icon(x + w / 2, y + ROW / 2, &ctl, ink, active);
    }

    fn icon(&mut self, x: i32, y: i32, ctl: &Control, ink: u32, active: bool) {
        use Control::*;
        let icon = match ctl {
            BlockSite => {
                self.c.line(
                    x,
                    y,
                    &[(0, -7), (6, -5), (6, 0), (5, 3), (3, 5), (0, 7), (-3, 5), (-5, 3), (-6, 0), (-6, -5), (0, -7)],
                    ink,
                );
                if active {
                    self.c.line(x, y, &[(-3, 0), (-1, 2), (3, -2)], ink);
                } else {
                    self.c.line(x, y, &[(-7, -7), (7, 7)], WARN);
                }
                return;
            }
            Pin(_) => Icon::Pin,
            Star(_) if active => Icon::Starred,
            Star(_) => Icon::Star,
            Stop => Icon::Stop,
            Close(_) | Forget(_) => Icon::Close,
            Back => Icon::Back,
            Forward => Icon::Forward,
            Reload => Icon::Reload,
            Ext(extensions::Ext::Store) if !crate::engine::WEB_STORE_INSTALLS => Icon::External,
            New | Ext(extensions::Ext::Store) => Icon::Plus,
            Extensions | Ext(extensions::Ext::Installed) => Icon::Extensions,
            Menu => Icon::Menu,
            _ => return,
        };
        let width = if icon == Icon::Extensions { 20 } else { 16 };
        self.c.icon(icon, x, y, width, ink);
    }

    fn link(&mut self, area: Area, label: &str, ctl: Control) {
        let hover = self.hit(area, ctl);
        let Area { x, y, w, h } = area;
        self.c.text(x + 7, baseline(y, h, BODY), BODY, if hover { WHITE } else { SUB }, label, w - 12);
    }

    fn body(&self) -> Area {
        let margin = if self.area.w < 620 { 18 } else { 46 };
        let w = (self.area.w - margin * 2).clamp(1, 760);
        Area {
            x: self.area.x + (self.area.w - w) / 2,
            y: self.area.y + BAR + if self.area.h < 360 { 8 } else { 22 },
            w,
            h: self.area.h,
        }
    }

    fn bottom(&self) -> i32 {
        self.area.y + self.area.h - 8
    }

    fn field(&mut self, area: Area, edit: Option<&Editor>, fallback: &str, placeholder: &str, size: i32) {
        let Area { x, y, w, h } = area;
        let baseline = y + h / 2 + size / 3;
        let c = &mut self.c;
        let text = edit.map_or(fallback, |e| &e.text);
        if text.is_empty() {
            c.text(x, baseline, size, DIM, placeholder, w);
        }
        if let Some(e) = edit {
            let mut start = 0;
            if !e.all {
                // Measure offscreen to keep the insertion point visible, including for UTF-8.
                let before = &text[..e.cursor];
                let mut lo = 0;
                let mut hi = e.cursor;
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    let next = before.ceil_char_boundary(mid);
                    if c.text(0, -40, size, WHITE, &before[next..], i32::MAX / 2) <= w - 3 {
                        hi = mid;
                    } else {
                        lo = mid + 1;
                    }
                }
                start = before.ceil_char_boundary(lo);
            }
            let width = c.text(0, -40, size, WHITE, &text[start..e.cursor], w);
            if e.all && !text.is_empty() {
                c.rect(x, baseline - size, width, size + 4, mix(PANEL, MINT, 0.32));
            } else {
                c.rect(x + width, baseline - size, 1, size + 4, MINT);
            }
            c.text(x, baseline, size, WHITE, &text[start..], w);
        } else if c.measure(size, text) > w {
            let end = c.text(x, baseline, size, WHITE, text, w - c.measure(size, "…"));
            c.text(end, baseline, size, DIM, "…", w);
        } else {
            c.text(x, baseline, size, WHITE, text, w);
        }
    }

    fn omni(&mut self, b: &Browser, field: Area) {
        let Area { x, y, w, h } = field;
        let small = w < 580;
        let editing = b.chrome.editor.as_ref().is_some_and(|e| e.dirty && !e.text.trim().is_empty());
        let items = if editing { b.suggestions() } else { Ok(vec![]) };
        let row_h = if small { 54 } else { 44 };
        let footer = if small { 0 } else { 39 };
        let n = items.as_ref().map_or(0, |items| items.len());
        let max_rows = ((self.bottom() - y - h - footer - 23) / row_h).max(1) as usize;
        let shown = n.min(max_rows);
        let selected = b.chrome.editor.as_ref().map_or(0, |e| e.selected.min(n.saturating_sub(1)));
        let start = (selected + 1).min(n).saturating_sub(shown);
        let rows = &items.as_deref().unwrap_or_default()[start..start + shown];
        let actions = rows.iter().take_while(|o| matches!(o, Suggestion::Typed(_))).count();
        let sep = if actions > 0 && actions < shown { 11 } else { 0 };
        let extra = if items.is_err() {
            48
        } else if n == 0 {
            0
        } else {
            11 + row_h * shown as i32 + sep + footer
        };
        let c = &mut self.c;
        c.rounded(x, y, w, h + extra, 11, if b.chrome.editor.is_some() { MINT } else { mix(EDGE, WHITE, 0.08) });
        c.rounded(x + 1, y + 1, w - 2, h + extra - 2, 10, PANEL);
        if let Err(message) = items {
            self.c.text(x + 16, y + h + 28, 13, WARN, message, w - 32);
            return;
        }
        if n == 0 {
            return;
        }
        self.c.rect(x + 1, y + h - 1, w - 2, 1, EDGE);
        let mut top = y + h + 5;
        for (i, option) in rows.iter().enumerate() {
            if i == actions && sep > 0 {
                self.c.rect(x + 12, top + 5, w - 24, 1, EDGE);
                top += sep;
            }
            let index = i + start;
            let hover = self.hit(Area { x: x + 6, y: top, w: w - 12, h: row_h }, Control::Pick(index));
            let c = &mut self.c;
            let cy = top + row_h / 2;
            if selected == index {
                c.rounded(x + 6, top, w - 12, row_h, 7, mix(PANEL, MINT, if hover { 0.19 } else { 0.13 }));
            }
            let (title, sub, what) = match option {
                Suggestion::Extensions => ("Manage extensions".to_owned(), "chrome://extensions/", "Open"),
                Suggestion::Typed(Choice::Search(url, q)) => {
                    glass(c, x + 27, cy, if selected == index { MINT } else { DIM });
                    let host = url.host_str().unwrap_or_default();
                    (format!("Search the web for “{q}”"), host.strip_prefix("html.").unwrap_or(host), "Search")
                }
                Suggestion::Typed(Choice::Open(url)) => {
                    c.arrow(x + 22, cy - 4, MINT);
                    (address::safe(url).to_string(), "", "Open")
                }
                Suggestion::Tab(_, p) | Suggestion::Saved(_, p) => {
                    site_mark(c, &p.url, &p.title, x + 26, cy, 18);
                    let kind = if let Suggestion::Saved(name, _) = option { *name } else { "Switch to tab" };
                    (p.title.clone(), address::short(&p.url), kind)
                }
            };
            let mut right = x + w - 17;
            if !small {
                let label = if selected == index && i < actions { "Enter" } else { what };
                let width = c.text(0, -40, 13, DIM, label, 120);
                c.text(right - width, cy + 5, 13, DIM, label, width + 1);
                right -= width + 16;
            }
            let baseline = if small && !sub.is_empty() { cy - 5 } else { cy + 5 };
            let edit = b.chrome.editor.as_ref().unwrap();
            let end = highlight(c, x + 50, baseline, &title, &edit.text, right - x - 50);
            let (tx, ty) = if small { (x + 50, cy + 15) } else { (end + 10, baseline) };
            c.text(tx, ty, 13, DIM, sub, right - tx);
            top += row_h;
        }
        if !small {
            let c = &mut self.c;
            c.rect(x + 1, top + 5, w - 2, 1, EDGE);
            let mut left = x + 17;
            for (key, desc, width) in [("↑", "", 21), ("↓", "Choose", 21), ("Enter", "Open", 39), ("Esc", "Cancel", 30)]
            {
                c.rounded(left, top + 15, width, 20, 4, mix(EDGE, WHITE, 0.08));
                c.rounded(left + 1, top + 16, width - 2, 18, 3, PANEL);
                c.text(left + 5, top + 29, 11, DIM, key, width - 6);
                left += width + 7;
                if !desc.is_empty() {
                    left = c.text(left, top + 29, 13, DIM, desc, 110) + 18;
                }
            }
        }
    }

    fn banner(&mut self, box_: Area, name: &str) {
        let Area { x, y, w, h } = box_;
        use std::sync::OnceLock;
        use tiny_skia::{Paint, PathBuilder, Pattern, Pixmap, SpreadMode};
        // Dusk from web/js/visuals.js, exported at 5x for the wide banner.
        // Keep the sun above the ridgeline even in short windows.
        static SKY: OnceLock<Pixmap> = OnceLock::new();
        let sky = SKY.get_or_init(|| Pixmap::decode_png(include_bytes!("draw/dusk.png")).unwrap());
        let scale = (w as f32 / sky.width() as f32).max(h as f32 / sky.height() as f32);
        let transform = Transform::from_scale(scale, scale).post_translate(
            (x + w) as f32 - sky.width() as f32 * scale,
            y as f32 + (h as f32 - sky.height() as f32 * scale) / 3.,
        );
        let paint = Paint {
            shader: Pattern::new(sky.as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, 1., transform),
            ..Paint::default()
        };
        let (l, t, r, b) = (x as f32, y as f32, (x + w) as f32, (y + h) as f32);
        let mut path = PathBuilder::new();
        path.move_to(l + 11., t);
        path.line_to(r - 11., t);
        path.quad_to(r, t, r, t + 11.);
        path.line_to(r, b - 11.);
        path.quad_to(r, b, r - 11., b);
        path.line_to(l + 11., b);
        path.quad_to(l, b, l, b - 11.);
        path.line_to(l, t + 11.);
        path.quad_to(l, t, l + 11., t);
        path.close();
        let c = &mut self.c;
        c.frame.fill_path(
            &path.finish().unwrap(),
            &paint,
            Default::default(),
            Transform::from_scale(c.scale, c.scale),
            None,
        );
        self.hit(box_, Control::Manage);
        let size = (h / 4).clamp(18, 34);
        let pad = if w < 480 { 18 } else { 28 };
        let font = (size, crate::paint::TextStyle::Display);
        let room = w * 2 / 3 - pad;
        let label = elide(self.c, name, font, room);
        self.c.styled_text(x + pad, baseline(y, h, size), font, 0xffffff, &label, room);
    }
    fn home(&mut self, b: &Browser, top: i32) {
        let space = b.space();
        let Area { x, w, .. } = self.body();
        let room = self.bottom() - top;
        let compact = room < 350;
        let y = top + ((room - 380) / 5).clamp(12, 100);
        let height = if compact { 52 } else { (w / 5).clamp(98, 152).min(room / 4) };
        let banner = Area { x, y, w, h: height };
        self.banner(banner, &space.name);
        let field = Area { x, y: y + height + if compact { 10 } else { 16 }, w, h: if compact { 36 } else { 48 } };
        self.c.rounded(x, field.y, w, field.h, 8, mix(PANEL, DIM, 0.29));
        self.c.rounded(x + 1, field.y + 1, w - 2, field.h - 2, 7, PANEL);
        self.hit(field, Control::Field);
        let mid = field.y + field.h / 2;
        glass(self.c, x + 22, mid, SUB);
        let hint = if w < 380 { "Search tabs and the web" } else { "Search tabs, bookmarks and the web" };
        self.c.text(x + 43, mid + 5, 15, DIM, hint, w - 108);
        self.c.text(x + w - 49, mid + 4, 12, DIM, "Ctrl L", 40);
        let top = field.y + field.h + if compact { 10 } else { 20 };
        let capacity = (w / 96).clamp(2, 6) as usize;
        let rows = b.store.pins.len().div_ceil(capacity);
        let cols = if rows > 1 { b.store.pins.len().div_ceil(rows) } else { capacity };
        let tile = if compact { 38 } else { 80 };
        let pins = rows as i32 * tile;
        let recent = space
            .history
            .iter()
            .filter(|p| !space.bookmarks.iter().chain(&b.store.pins).any(|item| item.same(p)))
            .take(8)
            .collect::<Vec<_>>();
        let bookmarks = space.bookmarks.iter().collect::<Vec<_>>();
        let sections = [("Recent", recent), ("Bookmarks", bookmarks)];
        let total = pins
            + sections
                .iter()
                .filter(|(_, pages)| !pages.is_empty())
                .map(|(_, pages)| 38 + ROW * pages.len() as i32)
                .sum::<i32>();
        self.limit = (top + total - self.bottom()).max(0);
        let mut y = top - self.scroll.min(self.limit);
        for (i, p) in b.store.pins.iter().enumerate() {
            let ty = y + (i / cols) as i32 * tile;
            if ty < top || ty + tile > self.bottom() {
                continue;
            }
            let width = w / cols as i32;
            let left = x + width * (i % cols) as i32;
            let cx = left + width / 2;
            let target = Area { x: left + 2, y: ty, w: width - 4, h: tile - 4 };
            self.hit(target, Control::VisitPin(p.clone()));
            if !compact {
                site_mark(self.c, &p.url, &p.title, cx, ty + 23, 34);
            }
            let font = (BODY, crate::paint::TextStyle::Normal);
            let title = elide(self.c, &p.title, font, width - 8);
            let label_w = self.c.measure(BODY, &title);
            self.c.text(cx - label_w / 2, ty + if compact { 22 } else { 62 }, BODY, WHITE, &title, width - 8);
        }
        y += pins;
        for (heading, pages) in sections {
            if pages.is_empty() {
                continue;
            }
            let history = heading == "Recent";
            if y >= top && y + 38 <= self.bottom() {
                self.c.rect(x, y, w, 1, EDGE);
                self.c.styled_text(x, y + 26, (15, crate::paint::TextStyle::Strong), WHITE, heading, w - 64);
                if history {
                    self.link(Area { x: x + w - 50, y: y + 7, w: 50, h: ROW }, "Clear", Control::Clear);
                }
            }
            y += 38;
            for page in pages {
                let row = y;
                y += ROW;
                if row < top || y > self.bottom() {
                    continue;
                }
                let right = x + w - 2 * ROW;
                self.hit(Area { x, y: row, w: right - x, h: ROW }, Control::Visit((*page).clone()));
                site_mark(self.c, &page.url, &page.title, x + 12, row + 14, 20);
                let detail = address::short(&page.url).split('/').next().unwrap_or("");
                let size = self.c.measure(12, detail).min(w / 3);
                let text_right = if w > 480 {
                    self.c.text(right - size - 8, row + 18, 12, DIM, detail, size);
                    right - size - 18
                } else {
                    right - 4
                };
                self.c.text(x + 30, row + 19, BODY, WHITE, &page.title, text_right - x - 30);
                self.button(right, row, ROW, Control::Pin((*page).clone()), b.store.pins.iter().any(|p| p.same(page)));
                let ctl = if history { Control::Forget((*page).clone()) } else { Control::Star((*page).clone()) };
                self.button(right + ROW, row, ROW, ctl, !history);
            }
        }
    }

    fn bar(&mut self, b: &Browser) -> Option<(u64, Area)> {
        let Area { x, y, w, h } = self.area;
        let t = b.space().current();
        let guest = t.filter(|t| t.runtime.live);
        let mobile = self.mobile();
        let row = y + 4;
        let mut left = x + if mobile { BAR } else { 6 };
        let mut right = x + w - if mobile { BAR } else { 6 };
        if b.single {
            right -= ROW;
        }
        self.c.rect(x, y, w, BAR, BG);
        self.c.rect(x, y + BAR - 1, w, 1, EDGE);
        for (ctl, enabled) in [
            (Control::Back, guest.is_some_and(|t| t.runtime.back)),
            (Control::Forward, guest.is_some_and(|t| t.runtime.forward)),
            (if guest.is_some_and(|t| t.runtime.loading) { Control::Stop } else { Control::Reload }, guest.is_some()),
        ] {
            if mobile && matches!(ctl, Control::Forward) {
                continue;
            }
            if enabled || matches!(ctl, Control::Reload) {
                if enabled {
                    self.button(left, row, ROW, ctl, false);
                } else {
                    self.c.icon(Icon::Reload, left + 14, row + 14, 16, DIM);
                }
            } else {
                let arrow = if matches!(ctl, Control::Back) { Icon::Left } else { Icon::Right };
                self.c.icon(arrow, left + 14, row + 14, 16, mix(DIM, PANEL, 0.55));
            }
            left += ROW;
        }
        // Lay out from the right. On mobile the shell's tab count sits just beyond Close.
        let close = t.filter(|_| x <= 44).map(|t| Control::Close(t.id));
        let mut buttons = [Some(Control::Menu), Some(Control::Extensions), close];
        if mobile {
            buttons.rotate_right(1);
        }
        for ctl in buttons.into_iter().flatten() {
            right -= ROW;
            self.button(right, row, ROW, ctl, false);
        }
        left += 4;
        right -= 4;
        let width = right - left;
        let edit = b.chrome.editor.as_ref();
        let field = Area { x: left, y: row, w: width, h: ROW };
        if edit.is_some() {
            self.c.rounded(left, row, width, ROW, 7, MINT);
        }
        self.c.rounded(left + 1, row + 1, width - 2, ROW - 2, 6, PANEL);
        if !mobile
            && edit.is_none()
            && let Some(t) = guest.filter(|t| t.page.web())
        {
            right -= ROW;
            self.button(
                right,
                row,
                ROW,
                Control::Star(t.page.clone()),
                b.space().bookmarks.iter().any(|p| p.same(&t.page)),
            );
        }
        if !mobile
            && edit.is_none()
            && let Some((_, enabled)) = b.site()
        {
            right -= ROW;
            self.button(right, row, ROW, Control::BlockSite, enabled);
        }
        self.hit(Area { w: right - left, ..field }, Control::Field);
        let mut text_x = left + 9;
        if t.is_none_or(|t| t.page.blank()) && right - left > 160 {
            glass(self.c, left + 16, row + 14, SUB);
            text_x = left + 30;
        }
        let mut text_width = right - text_x - 6;
        let label = t.map_or("", |t| {
            if t.page.web() || t.page.manager() || t.page.blank() {
                t.page.url.strip_prefix("https://").unwrap_or(&t.page.url)
            } else {
                t.page.title.as_str()
            }
        });
        let chip;
        let shown = if let Some(e) = edit
            && !e.all
            && text_width > 120
            && let Some((name, _)) = address::bang(&e.text)
            && e.text.starts_with(name)
            && e.cursor >= name.len()
        {
            let span = self.c.measure(BODY, name) + 14;
            self.c.rounded(text_x, row + 4, span, ROW - 8, 5, mix(PANEL, MINT, 0.18));
            self.c.text(text_x + 7, baseline(row, ROW, BODY), BODY, MINT, name, span - 10);
            text_x += span + 3;
            text_width -= span + 3;
            chip = Editor { text: e.text[name.len()..].to_owned(), cursor: e.cursor - name.len(), ..Editor::default() };
            Some(&chip)
        } else {
            edit
        };
        self.field(
            Area { x: text_x, w: text_width, ..field },
            shown,
            label,
            if edit.is_some_and(|e| !e.text.is_empty()) {
                ""
            } else if text_width < 154 {
                "Address"
            } else {
                "Search or enter address"
            },
            BODY,
        );
        if edit.is_some_and(|e| e.dirty && !e.text.trim().is_empty()) {
            self.omni(b, Area { x: x + 8, y: y + BAR + 4, w: w - 16, h: 4 });
            return None;
        }
        if t.is_some_and(|t| t.page.manager()) {
            self.manager(b, &Panel::Installed);
            return None;
        }
        let mut top = y + BAR;
        if !b.chrome.message.is_empty() && !b.overlay() {
            self.c.text(x + 12, top + 19, BODY, WARN, b.chrome.message, w - 24);
            top += ROW;
        }
        let Some(t) = guest else {
            self.home(b, top);
            return None;
        };
        if crate::engine::WEB_STORE_INSTALLS
            && !t.runtime.failed
            && !t.runtime.loading
            && let Some(id) = extensions::store_id(&t.page.url)
        {
            let space = b.space();
            let button = Area { x: x + w - 134, y: top, w: 126, h: ROW };
            if let Some(phase) = space.installing.get(&id) {
                self.c.text(x + 12, top + 19, BODY, MINT, phase.label(), w - 24);
            } else if space.extension(&id).is_some() {
                self.c.text(x + 12, top + 19, BODY, SUB, "Installed in this Space", w - 148);
                self.link(button, "Manage", Control::Ext(Ext::Installed));
            } else if space.extensions.is_some() {
                self.c.text(x + 12, top + 19, BODY, DIM, "Manual updates", w - 148);
                self.link(button, "+ Add to Space", Control::Ext(Ext::Install(id)));
            }
            top += ROW;
        }
        if t.runtime.failed {
            self.c.text(x + 18, top + 32, 16, WHITE, "This page did not load", w - 36);
            self.c.text(x + 18, top + 56, BODY, DIM, address::short(&t.page.url), w - 36);
            self.link(Area { x: x + 12, y: top + 68, w: 96, h: ROW }, "Try again", Control::Reload);
            return None;
        }
        (y + h > top).then_some((t.id, Area { x, y: top, w, h: y + h - top }))
    }
}

impl Browser {
    pub fn overlay(&self) -> bool {
        matches!(self.chrome.panel, Panel::Menu | Panel::Extensions)
    }

    pub(super) fn paint(&mut self, c: &mut Canvas, area: Area) {
        self.chrome.area = Some(area);
        let mut layout = Layout { c, area, hits: vec![], scroll: self.chrome.scroll, limit: 0 };
        self.chrome.viewport = if let Some((token, extension)) = self.review() {
            layout.review(self, *token, extension);
            None
        } else if self.chrome.panel == Panel::Browser || self.overlay() {
            layout.bar(self)
        } else {
            layout.manager(self, &self.chrome.panel);
            None
        };
        self.chrome.companion = None;
        self.chrome.divider = None;
        if let Some((active, full)) = self.chrome.viewport
            && let Some(other) = self.partner()
            && self.space().tabs.iter().any(|t| t.id == other && t.runtime.live)
            && full.w > 80
        {
            let panes = crate::shell::panes::Layout::new(full, self.space().divider.unwrap_or(500));
            let right = self.visible_pair().unwrap()[1] == active;
            self.chrome.viewport = Some((active, panes.sides[usize::from(right)]));
            self.chrome.companion = Some((other, panes.sides[usize::from(!right)]));
            self.chrome.divider = Some(panes.bar);
            panes.draw(layout.c, right, self.chrome.resizing);
        }
        if !self.overlay() {
            self.set_layout(layout);
        }
    }

    fn set_layout(&mut self, layout: Layout<'_>) {
        self.chrome.hits = layout.hits;
        self.chrome.limit = layout.limit;
        self.chrome.scroll = self.chrome.scroll.min(layout.limit);
    }

    pub fn draw_cycle(&self, c: &mut Canvas, area: Area) {
        let Some(order) = &self.chrome.cycle else { return };
        let n = order.len().min(7).min(((area.h - 20) / ROW).max(1) as usize);
        let i = order.iter().position(|&id| Some(id) == self.active_tab()).unwrap_or(0);
        let start = i.saturating_sub(n / 2).min(order.len() - n);
        let w = (area.w - 20).clamp(1, 360);
        let h = n as i32 * ROW + 12;
        let x = area.x + (area.w - w) / 2;
        let y = area.y + (area.h - h) / 3;
        crate::popup::menu(c, Area { x, y, w, h });
        for (j, &id) in order.iter().skip(start).take(n).enumerate() {
            let Some(tab) = self.space().tabs.iter().find(|t| t.id == id) else { continue };
            let top = y + 6 + j as i32 * ROW;
            let active = j + start == i;
            if active {
                c.rounded(x + 6, top, w - 12, ROW, 6, mix(PANEL, MINT, 0.15));
            }
            site_mark(c, &tab.page.url, &tab.page.title, x + 23, top + ROW / 2, 18);
            c.text(x + 42, baseline(top, ROW, BODY), BODY, if active { MINT } else { SUB }, &tab.page.title, w - 56);
        }
    }

    pub fn draw_overlay(&mut self, c: &mut Canvas) {
        if !self.overlay() {
            return;
        }
        let Some(area) = self.chrome.area else { return };
        let mut layout = Layout { c, area, hits: vec![], scroll: self.chrome.scroll, limit: 0 };
        layout.popup(self);
        self.set_layout(layout);
    }
}

/// A site's mark, centred on `x`, `y`: its initial in the hue of its address. The rail, the new-tab
/// page, the address field and search all draw a pin, bookmark or tab through this.
pub(crate) fn site_mark(c: &mut Canvas, url: &str, title: &str, x: i32, y: i32, size: i32) {
    let host = address::short(url).split('/').next().unwrap_or_default();
    let hue = crate::shell::identity::hue(host);
    let ch = title.chars().next().unwrap_or_default().to_uppercase().to_string();
    let font = ((size / 2 + 1).max(10), crate::paint::TextStyle::Strong);
    let left = x - c.fit_text(font, &ch, size).1 / 2;
    c.rounded(x - size / 2, y - size / 2, size, size, size / 4, mix(PANEL, hue, 0.16));
    c.styled_text(left, baseline(y - size / 2, size, font.0), font, hue, &ch, size);
}

fn elide<'a>(c: &Canvas, text: &'a str, font: (i32, crate::paint::TextStyle), width: i32) -> std::borrow::Cow<'a, str> {
    if c.fit_text(font, text, width).0 == text.len() {
        return text.into();
    }
    let end = c.fit_text(font, text, width - c.fit_text(font, "…", width).1).0;
    format!("{}…", &text[..end]).into()
}

fn glass(c: &mut Canvas, x: i32, y: i32, ink: u32) {
    c.icon(Icon::Search, x, y, 16, ink);
}

fn highlight(c: &mut Canvas, x: i32, y: i32, title: &str, query: &str, width: i32) -> i32 {
    let lower = title.to_ascii_lowercase();
    let query = query.trim().to_ascii_lowercase();
    if query.is_empty() {
        return c.text(x, y, 14, WHITE, title, width);
    }
    let words = if lower.contains(&query) { vec![query.as_str()] } else { query.split_whitespace().collect() };
    let mut left = x;
    let mut at = 0;
    while at < title.len() && left < x + width {
        let hit = words.iter().filter_map(|word| lower[at..].find(word).map(|i| (at + i, word.len()))).min();
        let (end, len) = hit.unwrap_or((title.len(), 0));
        left = c.text(left, y, 14, WHITE, &title[at..end], x + width - left);
        left = c.text(left, y, 14, MINT, &title[end..end + len], x + width - left);
        at = end + len;
    }
    left
}
