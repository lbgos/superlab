use super::{Action, Area, Scroll, data::*, emoji};
use crate::paint::*;
use std::ops::Range;

// Byte ranges preserve line breaks for copy. Measure with the same fallback fonts as paint.
pub(super) fn wrap(c: &Canvas, text: &str, max: i32, size: i32) -> Vec<Range<usize>> {
    let mut lines = vec![];
    let mut start = 0;
    for paragraph in text.split('\n') {
        let end = start + paragraph.len();
        while start < end {
            let mut used = 0;
            let mut cut = start;
            for (unit, icon) in emoji::units(&text[start..end]) {
                used += if icon.is_some() { 24 } else { c.measure(size, unit) };
                if used > max && cut > start {
                    break;
                }
                cut += unit.len();
            }
            while emoji::width(c, (size, TextStyle::Normal), &text[start..cut], 24) > max {
                let Some((last, _)) = emoji::units(&text[start..cut]).last() else { break };
                let i = cut - start - last.len();
                if i == 0 {
                    break;
                }
                cut = start + i;
            }
            if cut == end {
                break;
            }
            if let Some((i, ch)) = text[start..cut].char_indices().rev().find(|(_, ch)| ch.is_whitespace()) {
                cut = start + i + ch.len_utf8();
            }
            lines.push(start..cut);
            start = cut;
        }
        lines.push(start..end);
        start = end + 1;
    }
    lines
}

#[path = "items.rs"]
mod items;
#[path = "selection.rs"]
mod selection;
#[path = "timeline.rs"]
mod timeline;
pub(super) use timeline::Transcript;

#[derive(Clone, Copy)]
pub(super) enum Input {
    Toggle(usize),
    Pan(usize, usize, i32),
}

impl Transcript {
    pub fn paint(
        &mut self,
        c: &mut Canvas,
        a: Area,
        chat: &Conversation,
        queued: &[Message],
        (selected, roster): (Option<usize>, &Roster),
        hits: &mut Vec<(Area, Action)>,
    ) {
        self.layout(c, chat, queued, a);
        self.selection.frame(a);
        let empty = self.rows.is_empty() && self.cards.height == 0;
        let origin = a.y - self.scroll.y;
        let bottom = a.y + a.h;
        let center = a.x + a.w / 2;
        let now = now();
        let note_y = origin + 27;
        if chat.earlier && note_y >= a.y + 12 && note_y + 4 < bottom {
            let text = if chat.before().is_some() {
                let area = Area { x: center - 64, y: note_y - 18, w: 128, h: 26 };
                c.control(area, 6);
                hits.push((area, Action::Older));
                "Load older messages"
            } else {
                "Showing recent messages"
            };
            let left = (center - c.measure(12, text) / 2).max(a.x);
            c.text(left, note_y, 12, if chat.before().is_some() { MINT } else { DIM }, text, a.w);
        }
        if empty && note_y + if chat.earlier { 41 } else { 4 } < bottom {
            c.text(center - 58, note_y + if chat.earlier { 37 } else { 0 }, 13, DIM, "No messages yet.", a.w);
        }
        let first = self.rows.partition_point(|r| r.top + r.height <= self.scroll.y);
        for (slot, row) in self.rows.iter().enumerate().skip(first) {
            let top = origin + row.top;
            if top - 37 >= bottom {
                break;
            }
            if let Some(t) = row.separator.filter(|_| top - 27 >= a.y && top - 6 < bottom) {
                let label = if day(t) == day(now) { "Today".into() } else { relative(t, now) };
                let stamp = if slot == 0 || day(t) != day(now) { format!("{label} {}", clock(t)) } else { clock(t) };
                let left = center - c.measure(12, &stamp) / 2;
                c.text(left, top - 15, 12, DIM, &stamp, a.w);
            }
            let local = row.index >= chat.messages.len();
            let m = if local { &queued[row.index - chat.messages.len()] } else { &chat.messages[row.index] };
            row.item.draw(
                c,
                items::View {
                    area: a,
                    top,
                    message: m,
                    slot,
                    index: row.index,
                    selected,
                    roster,
                    selection: &mut self.selection,
                },
                &mut self.media,
                hits,
            );
            let (preview, at) = row.item.preview(a, top);
            self.cards.previews.draw(c, preview, at, m, hits);
            if row.reaction {
                let owner = m.from == "owner";
                let mut x = if owner { a.x + a.w - 34 } else { a.x };
                let y = top + row.height - 24;
                c.set_clip(Some(a));
                for (mine, reaction) in [(false, &m.bot_reaction), (true, &m.reaction)] {
                    let Some(ch) = reaction.as_deref().and_then(|s| s.chars().next()) else { continue };
                    let chip = Area { x, y, w: 32, h: 24 };
                    c.rounded(x, y, chip.w, chip.h, 12, mix(PANEL, MINT, if mine { 0.19 } else { 0.06 }));
                    if mine && roster.send && m.message_id.is_some() && y >= a.y && y + chip.h <= bottom {
                        c.control(chip, 12);
                        hits.push((chip, Action::RemoveReaction(row.index)));
                    }
                    crate::bots::emoji::draw(c, ch, x + 16, y + 12, 16);
                    x += if owner { -36 } else { 36 };
                }
                c.set_clip(None);
            }
        }
        self.cards.draw(c, a, origin + self.height - self.cards.height, hits);
        let y = origin + self.height + 10;
        if y >= a.y + 8 && y + 8 <= bottom && (self.source.is_some() || self.cards.next_run.is_some()) {
            let mut text = self.source.clone().unwrap_or_default();
            if let Some(at) = self.cards.next_run.filter(|at| *at > now) {
                if !text.is_empty() {
                    text.push_str(" · ");
                }
                text.push_str(&format!("Next run at {}", crate::bots::schedule::local_clock(at)));
            }
            if !text.is_empty() {
                let x = center - (c.measure(12, &text) + 20).min(a.w) / 2;
                c.icon(if self.cards.next_run.is_some() { Icon::Clock } else { Icon::Globe }, x + 7, y, 13, DIM);
                crate::bots::draw::label(c, x + 20, y + 4, 12, DIM, &text, a.w - 20);
            }
        }
    }
}

#[cfg(test)]
#[test]
fn a_reaction_reserves_space_once_per_message_and_releases_it_on_removal() {
    let mut log = Transcript::default();
    let c = Canvas::new();
    let view = Area { x: 0, y: 0, w: 320, h: 400 };
    let mut chat = Conversation::default();
    for (id, from, kind) in [("a", "owner", "text"), ("b", "bot", "text"), ("c", "bot", "file")] {
        chat.messages.push(Message {
            id: id.into(),
            kind: kind.into(),
            from: from.into(),
            text: Some("Text".into()),
            message_id: Some(if id == "a" { "one" } else { "two" }.into()),
            ..Message::default()
        });
    }
    log.layout(&c, &chat, &[], view);
    let heights = |log: &Transcript| log.rows.iter().map(|r| r.height).collect::<Vec<_>>();
    let before = heights(&log);
    chat.messages[0].bot_reaction = Some("👀".into());
    chat.messages[1].reaction = Some("👍".into());
    chat.messages[2].reaction = Some("👍".into());
    log.changed(&chat);
    log.layout(&c, &chat, &[], view);
    let after = heights(&log);
    assert!(after[0] > before[0] && after[1] == before[1] && after[2] > before[2]);
    for m in &mut chat.messages {
        m.bot_reaction = None;
        m.reaction = None;
    }
    log.changed(&chat);
    log.layout(&c, &chat, &[], view);
    assert_eq!(heights(&log), before);
}

#[cfg(test)]
#[test]
fn anchored_when_history_rolls_and_sticky_at_the_end() {
    let conversation = |start: usize| Conversation {
        bot: "a".into(),
        earlier: true,
        messages: (start..start + 60)
            .map(|i| Message { id: i.to_string(), from: "bot".into(), text: Some(i.to_string()), ..Message::default() })
            .collect(),
        ..Conversation::default()
    };
    let mut log = Transcript::default();
    let c = Canvas::new();
    let view = Area { x: 0, y: 0, w: 320, h: 400 };
    let old = conversation(0);
    log.layout(&c, &old, &[], view);
    assert_eq!(log.scroll.y, log.scroll.max);
    log.scroll.shift(-525);
    let before = log.scroll.y;
    let mut next = conversation(3);
    log.changing(&old, false);
    log.changed(&next);
    log.layout(&c, &next, &[], view);
    assert_eq!(before - log.scroll.y, 3 * (24 + 20 + 10));
    log.scroll.shift(i32::MAX);
    let end = log.scroll.y;
    next.messages.push(Message::default());
    log.changing(&old, false);
    log.changed(&next);
    log.layout(&c, &next, &[], view);
    assert!(log.scroll.y > end && log.scroll.y == log.scroll.max);
}

#[cfg(test)]
#[test]
fn streaming_follows_only_at_the_end() {
    let mut chat = Conversation::default();
    chat.messages.push(Message {
        id: "turn".into(),
        from: "bot".into(),
        text: Some("First line\n".repeat(28)),
        streaming: true,
        ..Message::default()
    });
    let mut log = Transcript::default();
    let c = Canvas::new();
    let view = Area { x: 0, y: 0, w: 320, h: 240 };
    log.layout(&c, &chat, &[], view);
    let mut grow = |log: &mut Transcript| {
        log.changing(&chat, false);
        chat.messages[0].text.as_mut().unwrap().push_str("Another line\n");
        log.changed(&chat);
        log.layout(&c, &chat, &[], view);
    };
    let end = log.scroll.y;
    grow(&mut log);
    assert!(log.scroll.y > end && log.scroll.y == log.scroll.max);
    log.scroll.shift(-1);
    let reading = log.scroll.y;
    grow(&mut log);
    assert_eq!(log.scroll.y, reading);
    log.scroll.shift(i32::MAX);
    grow(&mut log);
    assert_eq!(log.scroll.y, log.scroll.max);
}

#[cfg(test)]
#[test]
fn opening_long_thinking_keeps_the_toggle_visible_and_skips_unknown_kinds() {
    let mut chat = Conversation::default();
    chat.messages.push(Message { id: "a".into(), kind: "future".into(), ..Message::default() });
    chat.messages.push(Message {
        id: "b".into(),
        kind: "thinking".into(),
        text: Some("Line\n".repeat(30)),
        ..Message::default()
    });
    let mut log = Transcript::default();
    let mut c = Canvas::new();
    c.start(320, 240, 1.);
    let view = Area { x: 0, y: 0, w: 320, h: 240 };
    let mut hits = vec![];
    log.paint(&mut c, view, &chat, &[], (None, &Default::default()), &mut hits);
    assert_eq!(log.rows.len(), 1);
    assert_eq!((log.rows[0].index, log.rows[0].height), (1, ROW));
    let Action::Timeline(input) = hits[0].1 else { panic!("missing toggle") };
    log.input(input);
    hits.clear();
    log.paint(&mut c, view, &chat, &[], (None, &Default::default()), &mut hits);
    assert!(log.scroll.max > 0);
    assert!(matches!(hits.first(), Some((_, Action::Timeline(Input::Toggle(_))))));
}

#[cfg(test)]
#[test]
fn cached_markdown_keeps_pan_until_content_or_metrics_change() {
    let mut chat = Conversation::default();
    chat.messages.push(Message {
        id: "code".into(),
        kind: "text".into(),
        text: Some(format!("~~~\n{}\n~~~", "ab".repeat(80))),
        ..Message::default()
    });
    let mut c = Canvas::new();
    let mut log = Transcript::default();
    let mut paint = |log: &mut Transcript, chat: &Conversation, width, scale| {
        c.start(600, 600, scale);
        let mut hits = vec![];
        log.changed(chat);
        log.paint(&mut c, Area { x: 0, y: 0, w: width, h: 300 }, chat, &[], (None, &Default::default()), &mut hits);
        let mut back = false;
        let mut forward = false;
        for (_, action) in hits {
            if let Action::Timeline(input @ Input::Pan(_, _, dir)) = action {
                if dir < 0 {
                    back = true;
                } else {
                    log.input(input);
                    forward = true;
                }
            }
        }
        assert!(forward);
        back
    };
    assert!(!paint(&mut log, &chat, 300, 1.));
    chat.messages.push(Message { id: "live".into(), kind: "text".into(), streaming: true, ..Message::default() });
    assert!(paint(&mut log, &chat, 300, 1.));
    chat.messages[0].text = Some(format!("~~~\n{}\n~~~", "cd".repeat(80)));
    assert!(!paint(&mut log, &chat, 300, 1.));
    assert!(!paint(&mut log, &chat, 250, 1.));
    assert!(!paint(&mut log, &chat, 250, 1.25));
}
