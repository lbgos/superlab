use super::{Action, Area, Bots, Focus, Scroll, data::*, face};
use crate::paint::*;

pub(super) fn bar(c: &mut Canvas, a: Area, scroll: &Scroll) {
    if scroll.max <= 0 || a.h < 18 {
        return;
    }
    let h = (a.h * a.h / (a.h + scroll.max)).max(18);
    let y = (i64::from(a.h - h) * i64::from(scroll.y) / i64::from(scroll.max)) as i32;
    c.rect(a.x + a.w - 4, a.y + y, 3, h, mix(BG, DIM, 0.45));
}

pub(super) fn label(c: &mut Canvas, x: i32, y: i32, size: i32, ink: u32, s: &str, max: i32) -> i32 {
    if max <= size {
        return x;
    }
    if c.measure(size, s) <= max {
        c.text(x, y, size, ink, s, max)
    } else {
        let end = c.text(x, y, size, ink, s, max - size);
        c.text(end, y, size, ink, "…", size + 1)
    }
}

pub(super) fn strong_label(c: &mut Canvas, x: i32, y: i32, size: i32, text: &str, max: i32) -> i32 {
    let font = (size, TextStyle::Strong);
    if c.fit_text(font, text, max).0 == text.len() {
        c.styled_text(x, y, font, WHITE, text, max)
    } else {
        label(c, x, y, size, WHITE, text, max)
    }
}

pub(super) const HEAD: i32 = 62;

pub(super) fn floating() -> u32 {
    mix(PANEL, MINT, 0.06)
}

pub(super) fn bubble() -> u32 {
    mix(PANEL, MINT, 0.025)
}

impl Bots {
    pub(super) fn button(&mut self, c: &mut Canvas, area: Area, action: Action) {
        self.hits.push((area, action));
        c.control(area, 5);
    }

    fn reload(&mut self, c: &mut Canvas, right: i32, y: i32) {
        let x = right - 22;
        let y = y + 6;
        self.button(c, Area { x: x - 14, y: y + 4, w: 28, h: 28 }, Action::Refresh);
        c.icon(Icon::Reload, x, y + 18, 16, SUB);
    }

    pub(super) fn menu_icon(c: &mut Canvas, x: i32, y: i32, width: i32, ink: u32) {
        for dy in [-4, 0, 4] {
            c.rect(x - width / 2, y + dy, width, 1, ink);
        }
    }

    pub(super) fn paint(&mut self, c: &mut Canvas, a: Area) {
        self.hits.clear();
        self.panel_area = None;
        let phone = a.w < 720;
        if phone && !self.phone && self.focus != Focus::Search {
            self.picked = self.active.clone();
        }
        if self.phone != phone {
            self.phone = phone;
            self.schedule();
        }
        self.roster_area = None;
        if a.w < 220 || a.h < 200 {
            return;
        }
        c.rect(a.x, a.y, a.w, a.h, BG);
        if self.unconfigured {
            let message = "Bots are not configured here";
            let x = a.x + (a.w - c.measure(13, message)).max(0) / 2;
            c.text(x, a.y + a.h / 2, 13, DIM, message, a.w);
            self.reload(c, a.x + a.w, a.y);
            return;
        }
        let a = if self.phone && a.h >= 350 {
            self.phone_nav(c, a);
            Area { h: a.h - 70, ..a }
        } else {
            a
        };
        let roster_w = if self.phone {
            a.w
        } else if self.roster_hidden {
            0
        } else {
            236
        };
        if roster_w > 0 && (!self.phone || !self.details && (self.picked.is_none() || self.loaded.is_none())) {
            let area = Area { w: roster_w, ..a };
            self.roster_area = Some(area);
            self.paint_roster(c, area);
            if self.phone {
                return;
            }
        }
        let chat = if self.phone { a } else { Area { x: a.x + roster_w, w: a.w - roster_w, ..a } };
        self.paint_chat(c, chat);
        if self.modal() {
            self.hits.clear();
            self.paint_panel(c);
        }
    }

    fn phone_nav(&mut self, c: &mut Canvas, a: Area) {
        let w = (a.w - 28).min(312);
        let x = a.x + (a.w - w) / 2;
        let y = a.y + a.h - 66;
        c.rounded(x, y, w, 54, 27, PANEL);
        let first = (w / 3).min(98);
        let hit = Area { x: x + 5, y: y + 5, w: first, h: 44 };
        c.rounded(hit.x, hit.y, hit.w, 44, 22, mix(PANEL, MINT, 0.18));
        if let Some(id) = &self.active {
            self.hits.push((hit, if self.picked.is_some() { Action::Back } else { Action::Pick(id.clone()) }));
            c.control(hit, 22);
        }
        let cx = hit.x + first / 2;
        face::glyph(c, "messages-square", if first >= 84 { cx - 22 } else { cx }, y + 27, 19, WHITE);
        if first >= 84 {
            c.text(cx - 6, y + 32, BODY, WHITE, "Chats", 46);
        }
        let width = (w - first - 10) / 3;
        for (i, (key, dest)) in [
            ("user", super::Destination::Memory),
            ("clock", super::Destination::Schedule),
            ("settings", super::Destination::EditBot),
        ]
        .into_iter()
        .enumerate()
        {
            let hit = Area { x: x + 5 + first + i as i32 * width, w: width, ..hit };
            let enabled = self.current().is_some();
            if enabled {
                self.hits.push((hit, Action::Panel(dest)));
                c.control(hit, 22);
            }
            face::glyph(c, key, hit.x + width / 2, y + 27, 19, if enabled { SUB } else { DIM });
        }
    }

    fn paint_chat(&mut self, c: &mut Canvas, a: Area) {
        let head = if self.phone { 68 } else { 78 };
        let (x, y, right) = (a.x, a.y + head / 2, a.x + a.w);
        let mut left = x + if x == 0 {
            42
        } else if self.phone {
            12
        } else {
            24
        };
        if x == 0 && self.phone {
            c.circle(22, y, 17., floating());
            // With an open menu the shell painted the toggle before the page.
            if self.menu.is_some() {
                Self::menu_icon(c, 22, y, 12, SUB);
            }
        }
        if !self.phone {
            c.circle(left + 20, y, 20., floating());
            self.button(c, Area { x: left, y: y - 20, w: 40, h: 40 }, Action::ToggleRoster);
            Self::menu_icon(c, left + 20, y, 14, WHITE);
            left += 46;
        }
        if self.phone || !self.previous.is_empty() {
            c.circle(left + 20, y, 20., floating());
            self.button(c, Area { x: left, y: y - 20, w: 40, h: 40 }, Action::Back);
            c.icon(Icon::Left, left + 17, y, 18, WHITE);
            c.rect(left + 14, y - 1, 13, 2, WHITE);
            left += 42;
        }
        let Some(bot) = self.current() else {
            if self.picked.is_some() && self.loaded.is_some() {
                label(c, left + 8, y + 5, BODY, DIM, "Bot unavailable", right - left - 48);
            }
            return;
        };
        let id = bot.id.clone();
        let latest = self.transcript.scroll.max - self.transcript.scroll.y > 64;
        let wide = !self.phone;
        let tools = right - if wide { 24 } else { 12 };
        let controls = tools - 6 - 34 * (3 + i32::from(latest));
        let room = (controls - left - 4).max(0);
        if let Some(i) = self.selected {
            self.button(c, Area { x: left, y: y - 16, w: room.min(108), h: 32 }, Action::Copy);
            label(c, left + 6, y + 5, 13, MINT, "Copy message", room - 6);
            if let Some(t) = self.conversation().and_then(|chat| time(&chat.chat.messages.get(i)?.at)) {
                label(c, left + 122, y + 5, 12, DIM, &stamp(t), room - 126);
            }
        } else {
            let size = if wide { 46 } else { 40 };
            let next = self.transcript.cards.next_run.filter(|at| *at > now());
            let subtitle = next.map(|at| format!("Next run at {}", super::schedule::local_clock(at)));
            let font = (if wide { 16 } else { 15 }, TextStyle::Strong);
            let text_w =
                (c.fit_text(font, &bot.name, i32::MAX).1 + 32).max(subtitle.as_ref().map_or(0, |s| c.measure(12, s)));
            let width = (size + 10 + text_w).min(room);
            let start = (x + (a.w - width) / 2).clamp(left, (controls - width).max(left));
            if room >= size {
                let hit = Area { x: start, y: y - size / 2, w: size, h: size };
                bot.face(c, start, y, size);
                c.control(hit, size / 2);
                let text = start + size + 10;
                let avail = width - size - 10;
                let title_y = if let Some(s) = subtitle {
                    label(c, text, y + 16, 12, DIM, &s, avail);
                    y - 8
                } else {
                    y
                };
                let end = c.styled_text(text, title_y + 5, font, WHITE, &bot.name, (avail - 30).max(0));
                if avail >= 30 {
                    if self.list_error.is_some() || self.chat_error.is_some() {
                        c.disconnected(end + 4, title_y - 6, WARN);
                    } else if bot.stopped {
                        face::stopped(c, end + 10, title_y);
                    } else {
                        c.circle(end + 9, title_y, 3., MINT);
                    }
                    c.icon(Icon::Down, end + 23, title_y, 13, DIM);
                }
                self.hits.push((hit, Action::Details));
                if avail > 0 {
                    self.button(c, Area { x: text - 6, w: avail + 6, ..hit }, Action::Switch);
                }
            }
        }
        c.rounded(controls, y - 20, tools - controls, 40, 20, floating());
        let mut cx = tools - 20;
        let button = |cx| Area { x: cx - 17, y: y - 17, w: 34, h: 34 };
        self.button(c, button(cx), Action::More(id));
        for dx in [-6, 0, 6] {
            c.circle(cx + dx, y, 1.5, WHITE);
        }
        cx -= 34;
        if wide {
            self.button(c, button(cx), Action::Details);
            c.icon(Icon::Sidebar, cx, y, 17, WHITE);
            cx -= 34;
        }
        self.button(c, button(cx), Action::Panel(super::Destination::Schedule));
        c.icon(Icon::Clock, cx, y, 18, WHITE);
        if !wide {
            cx -= 34;
            self.button(c, button(cx), Action::Settings);
            face::glyph(c, "sliders-horizontal", cx, y, 18, WHITE);
        }
        if latest {
            cx -= 34;
            self.button(c, button(cx), Action::Latest);
            c.line(cx, y, &[(-5, 1), (0, 6), (5, 1)], SUB);
            c.line(cx, y, &[(0, -6), (0, 6)], SUB);
        }
        let w = (a.w - if a.w < 480 { 28 } else { 48 }).min(780);
        let gap = (a.w - w) / 2;
        let col = x + if c.width() >= 1600 { gap.min(144) } else { gap };
        let foot = self.paint_composer(c, Area { x: col, w, ..a });
        let foot = self.paint_offers(c, Area { x: col, w, ..a }, foot);
        let mut top = a.y + head;
        let error = if self.phone {
            self.list_error.or(self.chat_error)
        } else {
            self.chat_error.filter(|_| self.list_error.is_none())
        };
        if let Some(error) = error {
            let msg = self
                .conversation()
                .map_or_else(|| error.into(), |c| format!("{error} Last update {} UTC", clock(c.at)));
            c.disconnected(col, top + 16, WARN);
            label(c, col + 20, top + 27, 13, WARN, &msg, w - 84);
            self.button(c, Area { x: col + w - 54, y: top + 8, w: 54, h: 28 }, Action::Refresh);
            c.text(col + w - 44, top + 27, 13, MINT, "Retry", 44);
            top += 44;
        }
        if let Some(data) = self.cache.front().filter(|e| Some(&e.chat.bot) == self.active.as_ref()) {
            let view = Area { x: col, y: top, w, h: foot - top - 6 };
            let queued = self.drafts.get(&data.chat.bot).map_or(&[][..], |d| d.queued.as_slice());
            self.transcript.paint(c, view, &data.chat, queued, (self.selected, &self.roster), &mut self.hits);
            bar(c, Area { x, w: a.w, ..view }, &self.transcript.scroll);
        } else if error.is_none() && self.list_error.is_none() {
            c.text(col, top + 31, 13, DIM, "Loading conversation…", w);
        }
    }
}
