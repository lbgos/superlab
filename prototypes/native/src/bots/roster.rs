use super::{
    Action, Area, Bots, Duration, Effect, Focus, Instant, MessageHit, Value,
    data::{Bot, clock, now, relative, time},
    draw::{HEAD, bar, label},
    resume::Resume,
};
use crate::paint::*;
use std::{cmp::Reverse, collections::BTreeMap};

use serde_json::json;

#[derive(Default)]
pub(super) struct MessageSearch {
    presence: super::editor::Presence,
    pub due: Option<Instant>,
    pub renew: Option<Instant>,
    request: Option<String>,
    pub results: Vec<MessageHit>,
}

impl MessageSearch {
    pub fn close(&mut self) -> Vec<Effect> {
        let effects = self.presence.close();
        *self = Self::default();
        effects
    }

    pub fn change(&mut self, text: &str, client: &str) -> Vec<Effect> {
        let query = text.trim();
        if client.is_empty()
            || query.chars().nth(1).is_none()
            || query.encode_utf16().count() > 200
            || query.contains('\0')
        {
            return self.close();
        }
        // A docked editor and search can be open at the same time.
        self.presence.client = format!("{client}-search");
        self.due = Some(Instant::now() + Duration::from_millis(250));
        self.request = None;
        self.results.clear();
        vec![]
    }

    pub fn deadline(&self) -> Option<Instant> {
        if self.presence.active() && self.renew.is_none() {
            return None;
        }
        self.due.into_iter().chain(self.renew).min()
    }

    pub fn poll(&mut self, text: &str) -> Option<Effect> {
        if self.deadline()? > Instant::now() {
            return None;
        }
        if let Some(open) = self.presence.ensure() {
            self.renew = None;
            return Some(open);
        }
        self.due.take()?;
        let (path, effect) = super::cards::post("searchThreads", json!({"query":text.trim(),"limit":20}));
        self.request = Some(path);
        Some(effect)
    }

    pub fn receive(
        &mut self,
        path: &str,
        status: u16,
        body: &mut Value,
        roster: &super::Roster,
    ) -> Option<Vec<Effect>> {
        if let Some(open) = self.presence.reply(path, status, body) {
            if open {
                self.renew = Some(Instant::now() + Duration::from_secs(45));
                return Some(vec![]);
            }
        } else if self.request.as_deref() == Some(path) {
            self.request = None;
            if status == 200
                && body["v"] == 1
                && let Some(rows) = body["matches"].as_array_mut()
            {
                self.results = rows
                    .drain(..)
                    .take(20)
                    .filter_map(|v| serde_json::from_value::<MessageHit>(v).ok())
                    .filter(|h| !h.snippet.trim().is_empty() && roster.find(&h.thread_id).is_some())
                    .collect();
                return Some(vec![Effect::Redraw]);
            }
        } else {
            return None;
        }
        let mut effects = self.close();
        effects.push(Effect::Redraw);
        Some(effects)
    }
}

pub(super) enum Run {
    Typing,
    Working,
}

#[derive(Default)]
pub(super) struct Activity<'a> {
    pub at: Option<i64>,
    pub preview: Option<&'a str>,
    pub running: Option<Run>,
    pub draft: bool,
}

impl Activity<'_> {
    fn timestamp(&self, bot: &Bot) -> Option<i64> {
        self.at.or_else(|| time(&bot.notified_at)).or_else(|| time(&bot.created_at))
    }

    fn status(&self, bot: &Bot, preview: bool, now: i64) -> (String, u32) {
        if bot.stopped {
            return (bot.subtitle(now), WARN);
        }
        if let Some(run) = &self.running {
            return (
                match run {
                    Run::Typing => "Typing",
                    Run::Working => "Working",
                }
                .into(),
                MINT,
            );
        }
        if self.draft {
            return ("Draft".into(), WARN);
        }
        if bot.pending_requests.unwrap_or_default() > 0 {
            return ("Pending".into(), WARN);
        }
        if preview
            && let Some(source) = self.preview
            && let line = crate::markdown::plain_line(source)
            && !line.is_empty()
        {
            return (line.chars().take(96).collect(), DIM);
        }
        let Some(t) = self.timestamp(bot) else { return (String::new(), DIM) };
        let age = match now - t {
            0..60 => "now".into(),
            d @ 60..3600 => format!("{}m", d / 60),
            d @ 3600..86400 => format!("{}h", d / 3600),
            d @ 86400..604800 => format!("{}d", d / 86400),
            _ => relative(t, now),
        };
        (age, DIM)
    }
}

#[derive(Debug, PartialEq)]
enum Row {
    Messages,
    Match(usize),
    Bot(usize),
    Needs(usize),
    Group { name: String, count: usize, unread: bool },
}

fn rows<'a>(bots: &'a [Bot], resume: &Resume, activity: impl Fn(&'a Bot) -> Activity<'a>) -> Vec<Row> {
    let mut order: Vec<_> = bots
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let state = activity(b);
            let needs = b.unread || b.pending_requests.unwrap_or_default() > 0 || state.running.is_some();
            (i, state.timestamp(b), needs)
        })
        .collect();
    order.sort_by_key(|&(_, at, _)| Reverse(at));
    let mut result = Vec::with_capacity(bots.len());
    let mut pinned = Vec::new();
    let mut needs = Vec::new();
    let mut groups = BTreeMap::<&str, (Vec<Row>, bool)>::new();
    for (i, _, attention) in order {
        let bot = &bots[i];
        if bot.main {
            result.push(Row::Bot(i));
            continue;
        }
        if resume.pinned.contains(&bot.id) {
            pinned.push(Row::Bot(i));
            continue;
        }
        let name = resume.groups.get(&bot.id).map_or("", |s| s.trim());
        let (members, unread) = groups.entry(name).or_default();
        if attention {
            needs.push(Row::Bot(i));
            *unread |= bot.unread && !name.is_empty();
        } else {
            members.push(Row::Bot(i));
        }
    }
    result.extend(pinned);
    if !needs.is_empty() {
        result.push(Row::Needs(needs.len()));
        result.extend(needs);
    }
    for name in &resume.named_groups {
        groups.entry(name).or_default();
    }
    for (name, (members, unread)) in groups {
        if !members.is_empty() || !name.is_empty() {
            result.push(Row::Group { name: name.into(), count: members.len(), unread });
            if resume.expanded(name) {
                result.extend(members);
            }
        }
    }
    result
}

impl Bots {
    pub(super) fn row_height(&self) -> i32 {
        if self.phone { 60 } else { 56 }
    }

    pub(super) fn paint_roster(&mut self, c: &mut Canvas, a: Area) {
        let (x, y, w) = (a.x, a.y, a.w);
        c.rect(x, y, w, a.h, mix(PANEL, WHITE, 0.0075));
        if x == 0 && self.phone && self.menu.is_some() {
            Self::menu_icon(c, 22, a.y + 34, 12, SUB);
        }
        let left = x + if x == 0 { 48 } else { 18 };
        let right = x + w;
        let focus = self.focus == Focus::Search;
        let filtering = focus || !self.search.text.is_empty();
        let mid = y + HEAD / 2;
        let button = |x| Area { x: x - 14, y: mid - 14, w: 28, h: 28 };
        let end = c.styled_text(left, mid + 6, (18, TextStyle::Display), WHITE, "Bots", 64);
        if !self.roster.bots.is_empty() {
            c.text(end + 8, mid + 5, 13, DIM, &self.roster.bots.len().to_string(), 44);
        }
        let reload = right - if self.phone { 28 } else { 68 };
        let circle = mix(PANEL, MINT, 0.12);
        c.circle(reload, mid, 16., circle);
        self.button(c, button(reload), Action::Refresh);
        c.icon(Icon::Reload, reload, mid, 16, SUB);
        if !self.phone {
            c.circle(right - 30, mid, 16., circle);
            self.button(c, button(right - 30), Action::ToggleRoster);
            c.icon(Icon::Sidebar, right - 30, mid, 16, SUB);
        }
        if self.phone {
            for (offset, icon, action) in
                [(68, "sliders-horizontal", Action::Settings), (108, "user", Action::Panel(super::Destination::You))]
            {
                self.button(c, button(right - offset), action);
                super::face::glyph(c, icon, right - offset, mid, 17, SUB);
            }
        }
        let mut top = y + HEAD;
        let field = Area { x: x + 10, y: top + 2, w: w - 62, h: 32 };
        self.button(c, field, Action::Search);
        c.icon(Icon::Search, x + 27, top + 18, 16, DIM);
        self.search.field(
            c,
            Area { x: x + 42, w: field.w - if filtering { 64 } else { 40 }, ..field },
            BODY,
            focus,
            "Search",
        );
        if focus {
            c.outline(field, 8, MINT);
        }
        if filtering {
            self.button(c, Area { x: right - 82, y: top + 4, w: 28, h: 28 }, Action::Clear);
            c.icon(Icon::Close, right - 68, top + 18, 14, SUB);
        }
        c.circle(right - 30, top + 18, 16., circle);
        self.button(c, Area { x: right - 46, y: top + 2, w: 32, h: 32 }, Action::Panel(super::Destination::NewBot));
        super::face::glyph(c, "notebook-pen", right - 30, top + 18, 17, SUB);
        top += 48;
        let foot = a.y + a.h - if self.phone { 0 } else { 59 };
        if !self.phone {
            for (i, action) in
                [Action::Panel(super::Destination::You), Action::Panel(super::Destination::Schedule), Action::Settings]
                    .into_iter()
                    .enumerate()
            {
                let cx = x + 12 + (w - 24) * (2 * i as i32 + 1) / 6;
                self.button(c, Area { x: cx - 18, y: foot + 8, w: 36, h: 32 }, action);
                super::face::glyph(c, ["user", "clock", "settings"][i], cx, foot + 24, 17, SUB);
            }
        }
        if let Some(error) = self.list_error {
            let msg = self.loaded.map_or_else(|| error.into(), |t| format!("Stale · {} UTC", clock(t)));
            c.disconnected(x + 12, top + 8, WARN);
            label(c, x + 32, baseline(top, BAR, BODY), BODY, WARN, &msg, w - 44);
            top += BAR;
        }
        let list = if filtering {
            let mut list = self.rows.iter().copied().map(Row::Bot).collect::<Vec<_>>();
            if !self.lookup.results.is_empty() {
                list.push(Row::Messages);
                list.extend((0..self.lookup.results.len()).map(Row::Match));
            }
            list
        } else {
            rows(&self.roster.bots, &self.resume, |b| self.roster_activity(b))
        };
        let height = self.row_height();
        let view = Area { x, y: top, w: w - 1, h: (foot - top).max(0) };
        let size = |r: &Row| if matches!(r, Row::Needs(_) | Row::Group { .. }) { 27 } else { height };
        self.list_scroll.fit(list.iter().map(size).sum(), view.h);
        if std::mem::take(&mut self.reveal_pick) {
            let mut bottom = 0;
            for row in &list {
                bottom += size(row);
                if matches!(row, Row::Bot(index) if Some(&self.roster.bots[*index].id) == self.active.as_ref()) {
                    self.list_scroll.y = (bottom - view.h).max(0);
                    break;
                }
            }
        }
        if list.is_empty() {
            let msg = match (self.loaded, self.list_error) {
                (None, Some(_)) => "",
                (None, _) => "Loading bots…",
                _ if !self.search.text.trim().is_empty() => "No bots match.",
                _ => "No bots yet.",
            };
            c.text(x + 14, top + 25, BODY, DIM, msg, w - 28);
            return;
        }
        let now = now();
        c.set_clip(Some(view));
        let mut next = top - self.list_scroll.y;
        for (i, row) in list.into_iter().enumerate() {
            let y = next;
            let height = size(&row);
            next += height;
            let h = (y + height).min(foot) - y.max(top);
            if h <= 0 {
                continue;
            }
            let hit = Area { y: y.max(top), h, ..view };
            let mid = y + height / 2;
            let base = baseline(y, height, BODY);
            match row {
                Row::Bot(index) => {
                    let bot = &self.roster.bots[index];
                    let selected = !self.phone && Some(&bot.id) == self.active.as_ref();
                    let state = c.target(hit);
                    let picked = selected || filtering && self.highlighted == Some(i);
                    let tint = match (picked, state) {
                        (true, Feedback::Idle) => 0.18,
                        (true, _) => 0.22,
                        (false, Feedback::Press) => 0.14,
                        (false, Feedback::Hover) => 0.09,
                        _ => 0.,
                    };
                    if tint > 0. {
                        c.rounded(x + 7, y + 1, w - 14, height - 2, height / 2 - 1, mix(PANEL, MINT, tint));
                    }
                    let size = if self.phone { 40 } else { 36 };
                    let start = x + 17;
                    bot.face(c, start, mid, size);
                    let text = start + size + if self.phone { 12 } else { 10 };
                    let activity = self.roster_activity(bot);
                    let time = activity.timestamp(bot).map(|at| relative(at, now)).unwrap_or_default();
                    let hover = state != Feedback::Idle;
                    let showed_more = hover || self.phone;
                    let end = right - if showed_more { 36 } else { 20 };
                    let stop = if hover {
                        right - 36
                    } else {
                        let tx = end - c.measure(11, &time);
                        c.text(tx, mid - 5, 11, DIM, &time, end - tx + 1);
                        tx
                    };
                    let pinned = bot.main || self.resume.pinned.contains(&bot.id);
                    let max = stop - text - if pinned { 25 } else { 6 };
                    let title = c.styled_text(
                        text,
                        mid - 5,
                        (if self.phone { 15 } else { 14 }, TextStyle::Strong),
                        WHITE,
                        &bot.name,
                        max,
                    );
                    if pinned {
                        c.icon(Icon::Pin, title + 10, mid - 10, 12, DIM);
                    }
                    let mut limit = if !bot.unread && !showed_more { end + 6 } else { end };
                    if bot.unread && bot.unread_count.is_none() {
                        c.circle(end - 5, mid + 10, 4., MINT);
                        limit -= 16;
                    } else if bot.unread {
                        let count = bot.unread_count.unwrap_or(1).clamp(1, 999).to_string();
                        let badge = (c.measure(11, &count) + 10).max(18);
                        c.rounded(end - badge, mid + 2, badge, 16, 8, MINT);
                        c.styled_text(end - badge + 5, mid + 14, (11, TextStyle::Strong), BG, &count, badge);
                        limit -= badge + 6;
                    }
                    let font = if self.phone { 13 } else { 12 };
                    let mut px = text;
                    let (line, ink) =
                        if !bot.stopped && bot.pending_requests.unwrap_or_default() > 0 && activity.preview.is_some() {
                            (crate::markdown::plain_line(activity.preview.unwrap_or_default()), WARN)
                        } else if bot.stopped || bot.pending_requests.unwrap_or_default() > 0 {
                            let prefix = if bot.stopped { "Paused" } else { "Needs you" };
                            let preview = activity.preview.map(crate::markdown::plain_line).unwrap_or_default();
                            px = c.text(px, mid + 14, font, if bot.stopped { DIM } else { WARN }, prefix, limit - px);
                            if !preview.is_empty() {
                                px = c.text(px, mid + 14, font, DIM, " · ", limit - px);
                            }
                            (preview, DIM)
                        } else {
                            activity.status(bot, true, now)
                        };
                    if activity.preview.is_some() || ink != DIM {
                        label(
                            c,
                            px,
                            mid + 14,
                            font,
                            if ink == DIM && !bot.stopped { SUB } else { ink },
                            &super::mask::credentials(&line),
                            limit - px,
                        );
                    }
                    self.hits.push((hit, Action::Pick(bot.id.clone())));
                    let more = Area { x: right - 34, y: y.max(top), w: 32, h };
                    if showed_more {
                        ellipsis(c, more, right, mid - 10);
                    }
                    self.hits.push((more, Action::More(bot.id.clone())));
                }
                Row::Messages => {
                    c.text(x + 16, base, BODY, SUB, "In messages", w - 32);
                }
                Row::Match(index) => {
                    let result = &self.lookup.results[index];
                    let Some(bot) = self.roster.find(&result.thread_id) else { continue };
                    c.control(hit, 0);
                    bot.face(c, x + 10, mid, 30);
                    label(c, x + 48, mid - 2, 13, WHITE, &bot.name, w - 60);
                    label(c, x + 48, mid + 13, 12, SUB, &super::mask::credentials(&result.snippet), w - 60);
                    self.hits.push((hit, Action::Found(index)));
                }
                Row::Needs(count) => {
                    c.text(x + 20, base, 12, DIM, &format!("Needs you  {count}"), w - 40);
                }
                Row::Group { name, count, unread } => {
                    c.control(hit, 0);
                    let icon = if self.resume.expanded(&name) { Icon::Down } else { Icon::Right };

                    let inset = if name.is_empty() { 0 } else { 22 };
                    let end =
                        label(c, x + 20, base, 12, DIM, if name.is_empty() { "All" } else { &name }, w - 88 - inset);
                    let end = c.text(end + 6, base, 12, DIM, &count.to_string(), 40);
                    c.icon(icon, end + 13, mid, 13, DIM);
                    if unread {
                        c.circle(x + 8, mid, 3., MINT);
                    }

                    self.hits.push((hit, Action::Group(name.clone())));
                    if !name.is_empty() {
                        self.hits.push((ellipsis(c, hit, right, mid), Action::GroupMore(name)));
                    }
                }
            }
        }
        c.set_clip(None);
        bar(c, view, &self.list_scroll);
    }
}

pub(super) fn ellipsis(c: &mut Canvas, hit: Area, right: i32, mid: i32) -> Area {
    let more = Area { x: right - 34, w: 32, ..hit };
    c.control(more, 4);
    for offset in [-5, 0, 5] {
        c.circle(right - 18 + offset, mid, 1.5, SUB);
    }
    more
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::Screen;

    #[test]
    fn main_then_attention_then_recent_without_duplicates() {
        let mut bots: Vec<_> = (0..7)
            .map(|i| Bot { id: i.to_string(), notified_at: Some(format!("2026-01-0{}", i + 1)), ..Bot::default() })
            .collect();
        bots[0].pending_requests = Some(1);
        bots[1].main = true;
        bots[1].unread = true;
        bots[4].unread = true;
        let activity = |bot: &Bot| Activity {
            running: match bot.id.as_str() {
                "2" => Some(Run::Working),
                "5" => Some(Run::Typing),
                _ => None,
            },
            ..Activity::default()
        };
        let mut saved = Resume::default();
        let mut expected = vec![Row::Bot(1), Row::Needs(4), Row::Bot(5), Row::Bot(4), Row::Bot(2), Row::Bot(0)];
        let all = Row::Group { name: String::new(), count: 2, unread: false };
        expected.extend([all, Row::Bot(6), Row::Bot(3)]);
        assert_eq!(rows(&bots, &saved, activity), expected);
        for i in [3, 4, 6] {
            saved.groups.insert(i.to_string(), "Lab".into());
        }
        expected.truncate(6);
        expected.push(Row::Group { name: "Lab".into(), count: 2, unread: true });
        assert_eq!(rows(&bots, &saved, activity), expected);
        saved.toggle("Lab");
        expected.extend([Row::Bot(6), Row::Bot(3)]);
        assert_eq!(rows(&bots, &saved, activity), expected);
        saved.pinned.insert("4".into());
        assert_eq!(&rows(&bots, &saved, activity)[..3], &[Row::Bot(1), Row::Bot(4), Row::Needs(3)]);
        saved.pinned.clear();
        assert_eq!(rows(&bots, &saved, activity), expected);
    }

    #[test]
    fn default_roster_keeps_needs_you_and_all_without_named_groups() {
        let mut b = Bots::default();
        b.roster.bots = vec![
            Bot { id: "main".into(), name: "Main".into(), main: true, ..Bot::default() },
            Bot { id: "need".into(), name: "Need".into(), unread: true, ..Bot::default() },
            Bot { id: "all".into(), name: "All Bot".into(), ..Bot::default() },
        ];
        let draw = |b: &mut Bots| {
            let mut c = Canvas::new();
            c.start(1024, 768, 1.0);
            b.draw(&mut c, Area { x: 0, y: 0, w: 1024, h: 768 });
        };
        let y = |b: &Bots, id: &str| {
            b.hits.iter().find_map(|(a, action)| matches!(action, Action::Pick(x) if x == id).then_some(a.y)).unwrap()
        };
        draw(&mut b);
        assert!(b.hits.iter().any(|(_, a)| matches!(a, Action::Group(name) if name.is_empty())));
        assert_eq!(y(&b, "need") - y(&b, "main"), b.row_height() + 27);
        assert_eq!(y(&b, "all") - y(&b, "main"), 2 * (b.row_height() + 27));
        b.resume.toggle("");
        draw(&mut b);
        assert!(b.hits.iter().any(|(_, a)| matches!(a, Action::Group(name) if name.is_empty())));
        assert!(!b.hits.iter().any(|(_, a)| matches!(a, Action::Pick(x) if x == "all")));
    }

    #[test]
    fn preview_requires_hover_or_selection_and_never_masks_live_state() {
        let bot = Bot::default();
        let mut state = Activity { at: Some(60), preview: Some("first\nsecond"), ..Activity::default() };
        assert_eq!(state.status(&bot, false, 180).0, "2m");
        assert_eq!(state.status(&bot, true, 180).0, "first");
        state.preview = Some("## Done **today**\nHidden");
        assert_eq!(state.status(&bot, true, 180).0, "Done today");
        state.preview = Some("---\n\n## Done **today**\nHidden");
        assert_eq!(state.status(&bot, true, 180).0, "Done today");
        state.preview = Some("```rust\na_b * c\n```");
        assert_eq!(state.status(&bot, true, 180).0, "a_b * c");
        state.running = Some(Run::Typing);
        assert_eq!(state.status(&bot, true, 180).0, "Typing");
    }
}
