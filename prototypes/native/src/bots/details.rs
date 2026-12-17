use super::{
    Action, Area, Bots,
    chat::wrap,
    data::*,
    draw::{bar, label},
};
use crate::paint::*;

pub(super) fn compact(value: Option<f64>) -> String {
    match value {
        Some(n) if n >= 1e9 => format!("{:.1}B", n / 1e9),
        Some(n) if n >= 1e6 => format!("{:.1}M", n / 1e6),
        Some(n) if n >= 1e4 => format!("{:.0}k", n / 1e3),
        Some(n) => format!("{n:.0}"),
        None => "—".into(),
    }
}

enum Mark {
    Plain,
    Dot(u32),
    Quantity(u32, Option<f64>),
}

struct Fact {
    label: String,
    value: String,
    mark: Mark,
}

impl Bots {
    fn facts(&self, bot: &Bot) -> Vec<Fact> {
        let mut facts = vec![];
        let mut add = |label: &str, value: String, mark| {
            facts.push(Fact { label: label.into(), value, mark });
        };
        if bot.stopped {
            add("Status", bot.subtitle(now()), Mark::Plain);
        }
        if let Some(v) = &bot.stop_reason {
            add("Stop reason", v.clone(), Mark::Plain);
        }
        add("Model", bot.model.clone().unwrap_or_else(|| "—".into()), Mark::Plain);
        if let Some(v) = &bot.worker_model {
            add("Worker model", v.clone(), Mark::Plain);
        }
        add("Notifications", if bot.muted { "Muted" } else { "On" }.into(), Mark::Plain);
        add("Memory notes", bot.note_count.map_or_else(|| "—".into(), |n| n.to_string()), Mark::Quantity(MINT, None));
        let mut tokens = compact(bot.tokens_today);
        if bot.daily_token_cap.is_some_and(|n| n > 0.) {
            tokens.push_str(&format!(" / {}", compact(bot.daily_token_cap)));
        }
        let fraction = bot.tokens_today.zip(bot.daily_token_cap).filter(|(_, cap)| *cap > 0.).map(|(n, cap)| n / cap);
        add("Tokens today", tokens, Mark::Quantity(MINT, fraction));
        let grants = match bot.pending_requests {
            None => "—".into(),
            _ if bot.grants.is_empty() => "None".into(),
            _ => bot.grants.iter().map(|g| format!("{} ({})", g.environment, g.access)).collect::<Vec<_>>().join(", "),
        };
        add("Bridge access", grants, Mark::Plain);
        if let Some(n) = bot.pending_requests.filter(|n| *n > 0) {
            add("Pending requests", n.to_string(), Mark::Quantity(WARN, None));
        }
        if bot.standalone {
            add("Standalone", "Sealed from other bots".into(), Mark::Plain);
        }
        for (label, s) in [("Created", &bot.created_at), ("Last notified", &bot.notified_at)] {
            add(label, time(s).map_or_else(|| "—".into(), stamp), Mark::Plain);
        }
        for (title, list) in [("Readiness", &self.roster.readiness), ("Environments", &self.roster.environments)] {
            if list.as_ref().is_some_and(Vec::is_empty) {
                continue;
            }
            match list {
                None => facts.push(Fact { label: title.into(), value: "Unavailable".into(), mark: Mark::Dot(WARN) }),
                Some(items) => {
                    facts.push(Fact { label: title.into(), value: String::new(), mark: Mark::Plain });
                    for item in items {
                        let label = if item.label.is_empty() { item.id.clone() } else { item.label.clone() };
                        let (value, dot) = if title == "Environments" {
                            (
                                format!(
                                    "{} · {}",
                                    item.link_access,
                                    if item.writes { "Writes allowed" } else { "No writes" }
                                ),
                                item.writes.then_some(WARN),
                            )
                        } else {
                            let color = match item.state.as_str() {
                                "ok" => MINT,
                                "missing" => WARN,
                                "error" => WARN,
                                _ => DIM,
                            };
                            (item.state.clone(), Some(color))
                        };
                        facts.push(Fact { label, value, mark: dot.map_or(Mark::Plain, Mark::Dot) });
                        if !item.detail.is_empty() {
                            facts.push(Fact { label: String::new(), value: item.detail.clone(), mark: Mark::Plain });
                        }
                    }
                }
            }
        }
        if let Some(at) = self.loaded {
            let mut times = format!("List {}", clock(at));
            if let Some(chat) = self.conversation() {
                times.push_str(&format!(" · chat {}", clock(chat.at)));
            }
            facts.push(Fact { label: "UTC".into(), value: times, mark: Mark::Plain });
        }
        facts
    }

    pub(super) fn paint_details(&mut self, c: &mut Canvas) {
        let Some(bot) = self.current() else { return };
        let facts = self.facts(bot);
        let name = bot.name.clone();
        if self.fact.as_ref().is_some_and(|s| !facts.iter().any(|f| f.value == *s)) {
            self.fact = None;
        }
        let cols = crate::popup::Columns::compact(c);
        let width = cols.width;
        let mut rows = Vec::with_capacity(facts.len());
        for fact in facts {
            let value_width = if fact.label.is_empty() { width } else { width - width * 40 / 100 - 14 };
            let lines = wrap(c, &fact.value, value_width, 13);
            let meter = matches!(fact.mark, Mark::Quantity(_, Some(_)));
            let h = if fact.value.is_empty() {
                48
            } else {
                34 + 20 * (lines.len() as i32 - 1) + if meter { 15 } else { 0 }
            };
            rows.push((fact, value_width, lines, h));
        }
        let (height, slots) = cols.layout(rows.iter().map(|r| r.3), None);
        let tabs = 50;
        let newbot = 32;
        let popup = crate::popup::Popup::compact(c, tabs + newbot + height + 26);
        self.panel_area = Some(popup.frame);
        let action = if self.fact.is_some() { 100 } else { 0 };
        popup.draw_compact(c, &name, action, |c, x, mid| {
            if let Some(b) = self.current() {
                b.face(c, x, mid, 40);
            }
        });
        self.hits.extend(popup.dismiss().map(|a| (a, Action::Details)));
        if self.fact.is_some() {
            let copy = Area { x: popup.close.x - 104, w: 98, ..popup.close };
            self.button(c, copy, Action::Copy);
            c.text(copy.x + 8, copy.y + 21, 14, MINT, "Copy value", 90);
        }
        let bar_area = Area { x: popup.body.x, y: popup.body.y, w: popup.body.w, h: tabs };
        self.panel_tabs(c, bar_area);
        let scroll = Area { y: popup.body.y + tabs, h: popup.body.h - tabs, ..popup.body };
        self.detail_scroll.fit(newbot + height + 16, scroll.h);
        c.set_clip(Some(scroll));
        let Area { x, y, w, h } = scroll;
        let bottom = y + h;
        let origin = y + 8 - self.detail_scroll.y;
        let left = popup.frame.x + cols.pad;
        let right = left + cols.width;
        let top = origin;
        if top + newbot > y && top < bottom {
            let start = top.max(y);
            let end = (top + newbot).min(bottom);
            self.button(
                c,
                Area { x: left - 6, y: start, w: right - left + 12, h: end - start },
                Action::Panel(super::Destination::NewBot),
            );
            if top + 21 >= y + 14 && top + 25 <= bottom {
                c.text(left, top + 21, BODY, MINT, "New bot", right - left);
                c.icon(Icon::Right, right - 6, top + 16, 13, SUB);
            }
        }
        for ((fact, value_width, lines, h), slot) in rows.into_iter().zip(slots) {
            let top = origin + newbot + slot.y;
            let x = popup.frame.x + slot.x;
            let end = x + slot.w;
            let title = fact.value.is_empty();
            let note = fact.label.is_empty();
            if top + h > y && top < bottom {
                let start = top.max(y);
                let height = (top + h).min(bottom) - start;
                if !title {
                    if self.fact.as_ref() == Some(&fact.value) {
                        c.rect(x - 6, start, end - x + 12, height, mix(PANEL, MINT, 0.13));
                    }
                    self.button(
                        c,
                        Area { x: x - 6, y: start, w: end - x + 12, h: height },
                        Action::Fact(fact.value.clone()),
                    );
                }
                let baseline = top + if title { 34 } else { 22 };
                if baseline >= y + 14 && baseline + 4 < bottom {
                    label(
                        c,
                        x,
                        baseline,
                        if title { 17 } else { 13 },
                        if title { WHITE } else { SUB },
                        &fact.label,
                        if title { end - x } else { end - x - value_width - 14 },
                    );
                }
                for (j, line) in lines.iter().enumerate() {
                    let baseline = baseline + 20 * j as i32;
                    if baseline < y + 14 || baseline + 4 >= bottom {
                        continue;
                    }
                    let s = fact.value[line.clone()].trim_end();
                    let at = if note { x } else { end - c.measure(13, s) };
                    match fact.mark {
                        Mark::Dot(dot) if j == 0 => c.dot(at - 10, baseline - 5, dot),
                        Mark::Quantity(ink, fraction) if lines.len() == 1 && !s.starts_with('—') => {
                            let split = s.find(' ').unwrap_or(s.len());
                            let (value, cap) = s.split_at(split);
                            let unit = end - c.measure(13, cap);
                            let start = unit - c.measure(18, value);
                            if let Some(fraction) = fraction.filter(|_| baseline + 17 <= bottom) {
                                c.meter(Area { x: end - 120, y: baseline + 7, w: 120, h: 9 }, fraction, ink);
                            }
                            if end - start <= value_width {
                                c.text(start, baseline, 18, ink, value, unit - start);
                                c.text(unit, baseline, 13, SUB, cap, end - unit);
                                continue;
                            }
                        }
                        _ => {}
                    }
                    c.text(at, baseline, 13, if note { DIM } else { WHITE }, s, value_width);
                }
            }
        }
        let area = Area { x, y, w, h };
        bar(c, area, &self.detail_scroll);
        c.set_clip(None);
    }
}
