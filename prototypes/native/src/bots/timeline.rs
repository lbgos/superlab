use super::{Area, Canvas, Conversation, Input, Message, Scroll, appearance, day, items::Item, time};
use crate::settings::config::Face;
use std::collections::HashMap;

// Keep wire indices intact for output requests, message selection and incremental updates.
fn group_anchor(messages: &[Message], target: usize) -> Option<String> {
    let message = messages.get(target)?;
    if !matches!(message.kind.as_str(), "thinking" | "tool") {
        return None;
    }
    let owner_at = |i: usize| messages[..=i].iter().rposition(|m| m.from == "owner").unwrap_or(0);
    let turn = message.turn_id.as_deref().ok_or(owner_at(target));
    let mut indices = Vec::new();
    let mut owner = 0;
    for (i, m) in messages.iter().enumerate() {
        if m.from == "owner" {
            owner = i;
        }
        if matches!(m.kind.as_str(), "thinking" | "tool") && m.turn_id.as_deref().ok_or(owner) == turn {
            indices.push(i);
        }
    }
    let anchor = *indices.first()?;
    if indices.len() == 1 && messages[anchor].turn_id.is_none() {
        return None;
    }
    Some(messages[anchor].id.clone())
}

fn grouped(messages: &[Message], expanded: &std::collections::HashSet<&str>) -> Vec<(usize, Option<(usize, usize)>)> {
    let mut steps = HashMap::<_, Vec<usize>>::new();
    let mut owner = 0;
    for (i, m) in messages.iter().enumerate() {
        if m.from == "owner" {
            owner = i;
        }
        if matches!(m.kind.as_str(), "thinking" | "tool") {
            let turn = m.turn_id.as_deref().ok_or(owner);
            steps.entry(turn).or_default().push(i);
        }
    }
    owner = 0;
    let mut result = Vec::with_capacity(messages.len());
    for (i, m) in messages.iter().enumerate() {
        if m.from == "owner" {
            owner = i;
        }
        if !matches!(m.kind.as_str(), "thinking" | "tool") {
            result.push((i, None));
            continue;
        }
        let turn = m.turn_id.as_deref().ok_or(owner);
        let Some(indices) = steps.remove(&turn) else { continue };
        if indices.len() == 1 && m.turn_id.is_none() {
            result.push((i, None));
            continue;
        }
        let failed = indices.iter().filter(|&&j| messages[j].status.as_deref() == Some("failed")).count();
        result.push((i, Some((indices.len(), failed))));
        if expanded.contains(m.id.as_str()) {
            result.extend(indices.into_iter().map(|j| (j, None)));
        }
    }
    result
}

pub(super) struct Row {
    pub index: usize,
    pub top: i32,
    pub height: i32,
    pub reaction: bool,
    pub separator: Option<i64>,
    pub item: Item,
    id: String,
}

#[derive(Default)]
pub(in crate::bots) struct Transcript {
    pub scroll: Scroll,
    pub(in crate::bots) selection: super::selection::Selection,
    pub target: Option<crate::bots::MessageHit>,
    pub pages: usize,
    pub cards: crate::bots::cards::Cards,
    pub media: crate::bots::media::Media,
    pub(super) rows: Vec<Row>,
    pub(super) height: i32,
    pub(super) source: Option<String>,
    metrics: Option<(i32, f32, Face)>,
    queued: usize,
    dirty: bool,
    older: bool,
    opening: Option<i32>,
}

impl Transcript {
    pub(in crate::bots) fn thinking(&self, chat: &Conversation, index: usize) -> Option<(usize, bool)> {
        let message = chat.messages.get(index)?;
        if message.from != "bot" {
            return None;
        }
        let (slot, row) = self.rows.iter().enumerate().rev().find(|(_, r)| r.index < index)?;
        let prev = chat.messages.get(row.index)?;
        (prev.kind == "thinking" && !row.item.group() && prev.turn_id.is_none()).then_some((slot, row.item.open))
    }

    pub(in crate::bots) fn relayout(&mut self, top: i32) {
        self.dirty = true;
        self.opening = Some(top);
    }

    pub fn changing(&mut self, _: &Conversation, older: bool) {
        self.older |= older;
    }

    pub(in crate::bots) fn reset_cards(&mut self) {
        self.dirty |= self.cards.height > 0;
        self.cards = Default::default();
    }

    pub(in crate::bots) fn reset_media(&mut self) {
        self.media = Default::default();
        self.cards = Default::default();
        self.dirty = true;
    }

    pub fn changed(&mut self, chat: &Conversation) {
        self.selection.clear();
        self.media.retain(&chat.messages);
        self.dirty = true;
    }

    pub fn input(&mut self, input: Input) {
        match input {
            Input::Toggle(i) => {
                self.selection.clear();
                if let Some(row) = self.rows.get_mut(i) {
                    row.item.open = !row.item.open;
                    self.opening = Some(self.scroll.y);
                    self.dirty = true;
                }
            }
            Input::Pan(i, block, dir) => {
                if let Some(row) = self.rows.get_mut(i) {
                    row.item.pan(block, dir);
                }
            }
        }
    }

    pub(super) fn layout(&mut self, c: &Canvas, chat: &Conversation, queued: &[Message], area: Area) {
        self.dirty |= self.media.take_layout_change();
        let pinned = self.scroll.y == self.scroll.max && !self.older;
        let metrics = (area.w, c.scale, appearance().font);
        self.dirty |= self.cards.layout(c, area.w, self.metrics != Some(metrics));
        let target_index = self.target.as_ref().and_then(|hit| hit.position(chat));
        let target_anchor = target_index.and_then(|index| group_anchor(&chat.messages, index));
        if target_anchor.is_some() {
            self.dirty = true;
        }
        if self.dirty || self.metrics != Some(metrics) || self.queued != queued.len() {
            let anchor = if pinned {
                None
            } else {
                self.rows
                    .iter()
                    .find(|r| r.top + r.height > self.scroll.y)
                    .map(|r| (r.id.clone(), r.item.group(), self.scroll.y - r.top))
            };
            let mut expanded: std::collections::HashSet<&str> =
                self.rows.iter().filter(|r| r.item.group() && r.item.open).map(|r| r.id.as_str()).collect();
            if let Some(open) = target_anchor.as_deref() {
                expanded.insert(open);
            }
            let order = grouped(&chat.messages, &expanded);
            let mut old = [HashMap::new(), HashMap::new()];
            for row in self.rows.drain(..) {
                old[usize::from(row.item.group())].insert(row.id, row.item);
            }
            let narrow = area.w < 480;
            let mut y = if narrow { 0 } else { 12 } + if chat.earlier { 37 } else { 0 };
            let mut previous = None;
            let mut previous_sender = None;
            let mut compact = false;
            for (index, summary) in order.into_iter().chain((0..queued.len()).map(|i| (chat.messages.len() + i, None)))
            {
                let m = chat.messages.get(index).unwrap_or_else(|| &queued[index - chat.messages.len()]);
                let local = index >= chat.messages.len();
                let key = if local { m.client_id.as_deref().unwrap_or(&m.id) } else { &m.id };
                let (id, mut item) = old[usize::from(summary.is_some())]
                    .remove_entry(key)
                    .unwrap_or_else(|| (key.to_owned(), Item::default()));
                if let Some((steps, failed)) = summary {
                    item.summarize(steps, failed, narrow);
                    if target_anchor.as_deref() == Some(id.as_str()) {
                        item.open = true;
                    }
                } else if !item.layout(c, m, area.w, local, self.metrics != Some(metrics)) {
                    continue;
                }
                let at = time(&m.at);
                let separator =
                    at.filter(|&t| previous.is_none_or(|p| day(t) != day(p) || !item.compact() && t - p >= 180));
                if separator.is_some() {
                    y += if narrow { 30 } else { 36 };
                } else if previous_sender.is_some_and(|sender| sender != m.from.as_str()) {
                    y += 1;
                } else if compact && item.compact() && !item.group() {
                    y -= if narrow { 10 } else { 12 };
                }
                previous_sender = Some(m.from.as_str());
                previous = at.or(previous);
                compact = item.compact();
                if let Some((_, _, offset)) =
                    anchor.as_ref().filter(|(key, group, _)| key == &id && *group == item.group())
                {
                    self.scroll.y = y + offset;
                }
                let height = if crate::bots::files::failed(m, &self.media) { crate::paint::ROW } else { item.height() };
                // A text item and its attachments share one reaction at the end of the message.
                let reaction = (m.reaction.is_some() || m.bot_reaction.is_some())
                    && !m.message_id.as_ref().is_some_and(|id| {
                        chat.messages.get(index + 1).and_then(|next| next.message_id.as_ref()) == Some(id)
                    });
                let height = height + item.preview + if reaction { 28 } else { 0 };
                self.rows.push(Row { index, top: y, height, reaction, separator, item, id });
                y += height + if narrow { 10 } else { 12 };
            }
            self.source = chat
                .messages
                .iter()
                .rev()
                .find(|m| m.kind == "text")
                .filter(|m| m.from == "bot")
                .and_then(crate::bots::previews::source);
            self.height = y + self.cards.height;
            self.metrics = Some(metrics);
            self.queued = queued.len();
            self.dirty = false;
            self.older = false;
        }
        let note =
            if self.source.is_some() || self.cards.next_run.is_some_and(|at| at > super::now()) { 24 } else { 0 };
        self.scroll.fit(self.height + note, area.h);
        let limit = self.opening.take().unwrap_or(self.scroll.max);
        if pinned {
            self.scroll.y = self.scroll.max.min(limit);
        }
        if let Some(index) = self.target.as_ref().and_then(|hit| hit.position(chat))
            && let Some(row) = self.rows.iter().find(|r| r.index == index && !r.item.group())
        {
            self.scroll.y = (row.top - 12).clamp(0, self.scroll.max);
            self.target = None;
        }
    }
}

#[cfg(test)]
#[test]
fn one_disclosure_per_turn_keeps_its_position_and_original_step_indices() {
    let mut chat = Conversation::default();
    for i in 0..25 {
        let step = i >= 15 && i != 19;
        chat.messages.push(Message {
            id: i.to_string(),
            turn_id: Some("run".into()),
            kind: if !step {
                "text"
            } else if i < 19 {
                "thinking"
            } else {
                "tool"
            }
            .into(),
            status: (i >= 21).then(|| "failed".into()),
            text: Some("line".into()),
            ..Default::default()
        });
    }
    let mut log = Transcript::default();
    let view = Area { x: 0, y: 0, w: 400, h: 220 };
    let c = Canvas::new();
    log.layout(&c, &chat, &[], view);
    assert_eq!(log.rows.len(), 17);
    let before = log.rows[15].top - log.scroll.y;
    log.input(Input::Toggle(15));
    log.layout(&c, &chat, &[], view);
    assert_eq!(log.rows[15].top - log.scroll.y, before);
    assert_eq!(log.rows[24].index, 24);
    assert_eq!(log.rows[25].index, 19);
    log.input(Input::Toggle(15));
    log.layout(&c, &chat, &[], view);
    assert_eq!(log.rows.len(), 17);
    assert_eq!(log.rows[15].top - log.scroll.y, before);
}

#[test]
fn search_target_expands_collapsed_group_and_scrolls_to_the_step() {
    let mut chat = Conversation::default();
    chat.messages.push(Message {
        id: "intro".into(),
        kind: "text".into(),
        text: Some("hello".into()),
        ..Default::default()
    });
    for i in 1..=4 {
        chat.messages.push(Message {
            id: format!("s{i}"),
            message_id: Some(format!("s{i}")),
            turn_id: Some("run".into()),
            kind: if i == 2 { "thinking" } else { "tool" }.into(),
            text: Some("line".into()),
            ..Default::default()
        });
    }
    chat.messages.push(Message {
        id: "after".into(),
        kind: "text".into(),
        text: Some("bye".into()),
        ..Default::default()
    });
    let view = Area { x: 0, y: 0, w: 400, h: 220 };
    let c = Canvas::new();
    let hit = |id: &str| {
        serde_json::from_value(serde_json::json!({
            "threadId": "t", "snippet": "line", "source": "assistant", "messageId": id
        }))
        .unwrap()
    };
    let mut log = Transcript::default();
    log.layout(&c, &chat, &[], view);
    assert_eq!(log.rows.len(), 3);
    assert!(log.rows.iter().all(|r| r.index != 2));

    log.target = Some(hit("s2"));
    log.layout(&c, &chat, &[], view);
    let step = log.rows.iter().find(|r| r.index == 2 && !r.item.group()).expect("step row");
    assert_eq!(log.scroll.y, (step.top - 12).clamp(0, log.scroll.max));
    assert!(log.target.is_none());

    let first_top = log.rows.iter().find(|r| r.index == 1 && !r.item.group()).expect("first step").top;
    assert!(first_top > 0);
    log.target = Some(hit("s1"));
    log.layout(&c, &chat, &[], view);
    assert_eq!(log.scroll.y, (first_top - 12).clamp(0, log.scroll.max));
    assert!(log.target.is_none());
}
