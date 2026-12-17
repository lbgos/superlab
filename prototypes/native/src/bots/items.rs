use super::{Action, Area, Input, Message, Roster, emoji, wrap};
use crate::{
    bots::{Bots, Effect, Value, output::Output},
    markdown::{Layout, TextRun},
    paint::*,
};
use std::ops::Range;

#[derive(Default)]
enum Body {
    Owner {
        text: String,
        lines: Vec<Range<usize>>,
        width: i32,
    },
    Markdown {
        text: String,
        layout: Layout,
        plain: super::selection::Plain,
    },
    Group {
        steps: usize,
        failed: usize,
    },
    Output(Box<Output>),
    #[default]
    Compact,
}

pub(super) struct View<'a> {
    pub selection: &'a mut super::selection::Selection,
    pub area: Area,
    pub top: i32,
    pub message: &'a Message,
    pub roster: &'a Roster,
    pub slot: usize,
    pub index: usize,
    pub selected: Option<usize>,
}

#[derive(Default)]
pub(super) struct Item {
    pub open: bool,
    local: bool,
    byline: i32,
    header: i32,
    pad: i32,
    width: i32,
    pub(super) preview: i32,
    body: Body,
}

impl Item {
    pub(super) fn plain(&self) -> Option<&str> {
        match &self.body {
            Body::Owner { text, .. } => Some(text),
            Body::Markdown { plain, .. } => Some(&plain.text),
            _ => None,
        }
    }

    pub fn group(&self) -> bool {
        matches!(self.body, Body::Group { .. })
    }
    pub fn summarize(&mut self, steps: usize, failed: usize, narrow: bool) {
        self.header = if narrow { 44 } else { 46 };
        self.body = Body::Group { steps, failed };
    }

    pub fn compact(&self) -> bool {
        self.header != 0
    }

    fn padding_y(&self) -> i32 {
        if self.compact() {
            0
        } else if self.pad == 17 {
            10
        } else {
            13
        }
    }

    pub fn height(&self) -> i32 {
        self.byline
            + self.header
            + match &self.body {
                Body::Owner { lines, .. } => 2 * self.padding_y() + lines.len() as i32 * 24,
                Body::Markdown { layout, .. } => layout.height() + 2 * self.padding_y(),
                Body::Output(output) => output.height(),
                Body::Compact if self.open => ROW,
                Body::Compact | Body::Group { .. } => 0,
            }
    }

    pub fn pan(&mut self, block: usize, dir: i32) {
        if let Body::Markdown { layout, .. } = &mut self.body {
            layout.pan(block, dir);
        }
    }

    pub fn layout(&mut self, c: &Canvas, m: &Message, width: i32, local: bool, resized: bool) -> bool {
        let owner = m.from == "owner";
        let text = m.text.as_deref().unwrap_or_default();
        self.local = local;
        self.byline = 0;
        self.header = ROW;
        self.pad = 0;
        self.width = width;
        self.preview = crate::bots::previews::Previews::height(m);
        match m.kind.as_str() {
            "thinking" if self.open => (),
            "tool" if self.open && m.command_id.as_deref().is_some_and(|id| !id.is_empty()) => {
                let id = m.command_id.as_deref().unwrap_or_default();
                if !matches!(&self.body, Body::Output(output) if output.command == id) {
                    self.body = Body::Output(Box::new(Output::new(id)));
                }
                if let Body::Output(output) = &mut self.body {
                    output.layout(c, width - 22, resized);
                }
                return true;
            }
            "thinking" | "tool" => {
                self.body = Body::Compact;
                return true;
            }
            "image" | "file" | "html_render" => {
                self.open = false;
                self.body = Body::Compact;
                self.header = crate::bots::files::height(m);
                return true;
            }
            "card" if crate::bots::cards::replaces(m) => return false,
            "card" if m.card.as_deref() != Some("show_ui") => {
                self.open = false;
                self.body = Body::Compact;
                return true;
            }
            "" | "text" => {
                self.open = false;
                self.header = 0;
                self.pad = if width < 480 { 17 } else { 21 };
                if local
                    || m.streaming
                    || (owner && m.via.as_deref() == Some("telegram"))
                    || (!owner && !matches!(m.from.as_str(), "" | "bot"))
                {
                    self.byline = 24;
                }
                if owner {
                    if !resized && matches!(&self.body, Body::Owner { text: old, .. } if old == text) {
                        return true;
                    }
                    let limit = (width * 90 / 100 - self.pad * 2).max(1);
                    let lines = wrap(c, text, limit, 16);
                    let width = lines
                        .iter()
                        .map(|r| emoji::width(c, (16, TextStyle::Normal), &text[r.clone()], 24))
                        .max()
                        .unwrap_or(0)
                        .min(limit)
                        + 2 * self.pad;
                    self.body = Body::Owner { text: text.into(), lines, width };
                    return true;
                }
            }
            _ => return false,
        }
        let width = (width - self.indent() - 2 * self.pad).max(1);
        if !matches!(&self.body, Body::Markdown { text: old, layout, .. } if old == text && layout.fits(c, width)) {
            let layout = Layout::new(c, &emoji::for_layout(c, text), width, &|_| None);
            let plain = super::selection::Plain::markdown(&layout);
            self.body = Body::Markdown { text: text.into(), layout, plain };
        }
        if !self.compact()
            && self.byline == 0
            && self.preview == 0
            && let Body::Markdown { layout, .. } = &self.body
            && layout.height() <= 24
        {
            let end = layout.runs().map(|r| r.area.x + r.area.w).max().unwrap_or(width);
            self.width = (end + 2 * self.pad).clamp(48, self.width.max(48));
        }
        true
    }

    pub fn preview(&self, view: Area, top: i32) -> (Area, i32) {
        if matches!(self.body, Body::Markdown { .. }) && !self.compact() {
            (Area { x: view.x + self.pad, w: view.w - self.pad * 2, ..view }, top + self.height() - self.padding_y())
        } else {
            (view, top + self.height())
        }
    }

    fn indent(&self) -> i32 {
        if self.compact() { 22 } else { 0 }
    }

    pub(super) fn draw(
        &self,
        c: &mut Canvas,
        place: View<'_>,
        media: &mut crate::bots::media::Media,
        hits: &mut Vec<(Area, Action)>,
    ) {
        let View { area: view, top, message: m, slot, index, selected, roster, selection } = place;
        let bottom = view.y + view.h;
        let y = top.max(view.y);
        let bubble_end =
            top + self.height() + if matches!(self.body, Body::Markdown { .. }) { self.preview } else { 0 };
        let h = bubble_end.min(bottom) - y;
        if h <= 0 {
            return;
        }
        if matches!(m.kind.as_str(), "image" | "file" | "html_render") {
            return crate::bots::files::draw(c, view, top, m, index, media, hits);
        }
        let (x, width) = match self.body {
            Body::Owner { width, .. } => (view.x + view.w - width, width),
            Body::Markdown { .. } => (view.x, self.width),
            _ => (view.x, view.w),
        };
        let area = Area { x, y, w: width, h };
        c.set_clip(Some(view));
        if self.compact() {
            let h = (top + self.header).min(bottom) - y;
            if h > 0 {
                if matches!(m.kind.as_str(), "thinking" | "tool") {
                    let hit = Area { h, ..area };
                    c.control(hit, if self.group() { h / 2 } else { 4 });
                    hits.push((hit, Action::Timeline(Input::Toggle(slot))));
                }
                self.draw_header(c, m, Area { y: top, h: self.header, ..area });
            }
        } else {
            let ink = if selected == Some(index) {
                mix(PANEL, MINT, 0.25)
            } else if m.from == "owner" {
                mix(PANEL, MINT, 0.18)
            } else {
                crate::bots::draw::bubble()
            };
            // Only rasterize visible rows and the two rounded ends of a long message.
            let start = (top + self.byline).max(view.y - 48);
            let height = bubble_end.min(bottom + 48) - start;
            if height > 0 {
                c.rounded(x, start, width, height, 24.min(height / 2).min(width / 2), ink);
            }
            if !self.local && m.text.is_some() {
                c.target(area);
                hits.push((area, Action::Message(index)));
            }
            if self.byline > 0 && top + self.byline > view.y {
                let mut start = x;
                if m.from == "agent"
                    && let Some(id) = &m.sender_id
                {
                    if let Some(sender) = roster.find(id) {
                        sender.face(c, x, top + 11, 22);
                    } else {
                        crate::bots::face::avatar(
                            c,
                            x + 11,
                            top + 11,
                            22,
                            None,
                            m.sender.as_deref().unwrap_or_default(),
                            false,
                        );
                    }
                    start += 28;
                }
                let label = if self.local { "Queued".into() } else { m.author() };
                let label_width = c.measure(12, &label).min(view.w);
                if m.from == "owner" {
                    start = (view.x + view.w - label_width).min(start);
                }
                c.text(start, top + 15, 12, if m.streaming { MINT } else { SUB }, &label, view.w - (start - view.x));
            }
        }
        let body_top = top + self.byline + self.header;
        match &self.body {
            Body::Owner { text, lines, width } => {
                let y = body_top.max(view.y);
                let h = (top + self.height()).min(bottom) - y;
                if h > 0 {
                    let first = ((view.y - body_top - self.padding_y()) / 24).max(0) as usize;
                    for (i, r) in lines.iter().enumerate().skip(first) {
                        let line = body_top + self.padding_y() + i as i32 * 24;
                        if line >= bottom {
                            break;
                        }
                        let run = TextRun {
                            index: i,
                            area: Area { x: x + self.pad, y: line, w: *width - 2 * self.pad, h: 24 },
                            value: &text[r.clone()],
                            font: (16, TextStyle::Normal),
                        };
                        selection.paint(c, slot, r.start, run, line + 18, WHITE);
                    }
                }
            }
            Body::Markdown { layout, plain, .. } => {
                let indent = self.indent();
                let viewport = Area { x: x + indent + self.pad, w: view.w - indent - 2 * self.pad, ..view };
                layout.draw_with(
                    c,
                    viewport,
                    view.y - body_top - self.padding_y(),
                    hits,
                    (|_| Action::Message(index), |block, dir| Action::Timeline(Input::Pan(slot, block, dir))),
                    |c, run, base, ink| {
                        let span = &plain.spans[run.index];
                        selection.paint(
                            c,
                            slot,
                            span.start,
                            TextRun { value: &plain.text[span.clone()], ..run },
                            base,
                            ink,
                        )
                    },
                );
                return;
            }
            Body::Output(output) => output.draw(c, view, body_top, slot, hits),
            Body::Compact if self.open => {
                let tool = m.tool.as_deref().unwrap_or_default();
                let end = c.styled_text(x + 22, body_top + 18, (12, TextStyle::Mono), SUB, tool, width - 112);
                c.text(end + 8, body_top + 18, 12, DIM, m.status.as_deref().unwrap_or_default(), width - (end - x) - 8);
            }
            Body::Compact | Body::Group { .. } => (),
        }
        c.set_clip(None);
    }

    fn draw_header(&self, c: &mut Canvas, m: &Message, a: Area) {
        let arrow = if self.open { Icon::Down } else { Icon::Right };
        if let Body::Group { steps, failed } = self.body {
            let mid = a.y + a.h / 2;
            c.outline(a, a.h / 2, mix(PANEL, MINT, 0.2));
            crate::bots::face::glyph(c, "circle-check", a.x + 24, mid, 19, MINT);
            let mut end = c.styled_text(a.x + 41, mid + 5, (14, TextStyle::Strong), WHITE, "Worked", a.w - 64);
            end = c.text(
                end,
                mid + 5,
                14,
                WHITE,
                &format!("  ·  {steps} {}", if steps == 1 { "step" } else { "steps" }),
                a.x + a.w - end - 30,
            );
            if failed > 0 {
                end = c.text(end, mid + 5, 13, WARN, &format!("  ·  {failed} failed"), a.x + a.w - end - 30);
            }
            let action = if self.open { "Hide steps" } else { "See all steps" };
            let text_w = c.measure(BODY, action);
            if a.x + a.w - end > text_w + 44 {
                c.text(a.x + a.w - 35 - text_w, mid + 5, BODY, SUB, action, text_w + 1);
            }
            c.icon(arrow, a.x + a.w - 19, mid, 14, DIM);
            return;
        }
        let (icon, label) = match m.kind.as_str() {
            "thinking" => (arrow, "Thinking"),
            "tool" => (arrow, m.label.as_deref().unwrap_or("Tool")),
            "card" => (Icon::Layers, m.label.as_deref().unwrap_or("Card")),
            _ => return,
        };
        let mid = a.y + ROW / 2;
        c.icon(icon, a.x + 8, mid, 14, DIM);
        let end = c.text(a.x + 22, mid + 5, BODY, SUB, label, a.w - 46);
        match m.status.as_deref() {
            Some("failed") => c.icon(Icon::Warning, end + 14, mid, 14, WARN),
            Some("completed") => c.icon(Icon::Check, end + 14, mid, 14, DIM),
            Some("running") => c.dot(end + 14, mid, MINT),
            _ => (),
        }
    }
}

impl Bots {
    pub(in crate::bots) fn timeline_input(&mut self, input: Input) -> Option<Effect> {
        self.transcript.input(input);
        let Input::Toggle(slot) = input else { return None };
        let row = self.transcript.rows.get_mut(slot)?;
        if row.item.group() {
            return None;
        }
        if !row.item.open {
            if matches!(row.item.body, Body::Output(_)) {
                row.item.body = Body::Compact;
            }
            return None;
        }
        let index = row.index;
        let chat = &self.conversation()?.chat;
        let message = chat.messages.get(index).filter(|m| m.kind == "tool")?;
        let command = message.command_id.as_deref().filter(|s| !s.is_empty())?;
        let mut output = Output::new(command);
        let effect = output.request(&chat.bot);
        self.transcript.rows[slot].item.body = Body::Output(Box::new(output));
        effect
    }

    pub(in crate::bots) fn expand_output(&mut self, slot: usize) {
        if let Some(row) = self.transcript.rows.get_mut(slot)
            && let Body::Output(output) = &mut row.item.body
        {
            output.expanded = !output.expanded;
            let top = row.top;
            self.transcript.relayout(top);
        }
    }

    pub(in crate::bots) fn poll_outputs(&mut self, effects: &mut Vec<Effect>) {
        let Some(bot) = self.visible_bot().map(str::to_owned) else { return };
        for row in &mut self.transcript.rows {
            if let Body::Output(output) = &mut row.item.body {
                effects.extend(output.request(&bot));
            }
        }
    }

    pub(in crate::bots) fn output_update(&mut self, path: &str, status: u16, body: &mut Value) -> Option<Vec<Effect>> {
        if !path.starts_with("/api/bots/native/call?") {
            return None;
        }
        for row in &mut self.transcript.rows {
            if let Body::Output(output) = &mut row.item.body
                && output.pending.as_deref() == Some(path)
            {
                if status == 401 {
                    *self = Self::default();
                    return Some(vec![Effect::Focus(false), Effect::Logout, Effect::Redraw]);
                }
                if output.receive(status, body.take()) {
                    let top = row.top;
                    self.transcript.relayout(top);
                    self.hits.clear();
                    return Some(vec![Effect::Redraw]);
                }
                return Some(vec![]);
            }
        }
        None
    }
}

#[cfg(test)]
#[test]
fn closing_a_tool_drops_its_poll_and_ignores_late_results_after_reopening() {
    use crate::{
        bots::{Conversation, Loaded},
        ui::Screen,
    };
    let mut b = Bots::default();
    let mut c = Canvas::new();
    c.start(320, 240, 1.);
    let view = Area { x: 0, y: 0, w: 320, h: 240 };
    b.active = Some("a".into());
    let m = Message { id: "one".into(), kind: "tool".into(), command_id: Some("c".into()), ..Message::default() };
    let chat = Conversation { bot: "a".into(), messages: vec![m], ..Conversation::default() };
    b.transcript.paint(&mut c, view, &chat, &[], (None, &Default::default()), &mut b.hits);
    b.cache.push_front(Loaded { chat, at: 0 });
    let Some(Effect::Post(first, _)) = b.timeline_input(Input::Toggle(0)) else { panic!("missing request") };
    assert!(b.timeline_input(Input::Toggle(0)).is_none());
    assert!(matches!(b.transcript.rows[0].item.body, Body::Compact));
    let Some(Effect::Post(next, _)) = b.timeline_input(Input::Toggle(0)) else { panic!("missing refresh") };
    assert_ne!(first, next);
    assert!(b.update(&first, 200, Value::Null).is_empty());
    let Body::Output(o) = &b.transcript.rows[0].item.body else { panic!("lost disclosure") };
    assert!(o.pending.as_ref() == Some(&next));
}
