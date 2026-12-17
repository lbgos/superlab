mod lab;
mod login;
mod mail;
mod proposal;
mod reply;
mod secret;

use super::{Action, Area, Bots, Editor, Effect, Input, Message, Value, compose, data, previews::Previews};
use crate::paint::*;
pub(super) use proposal::Flight;
use serde_json::json;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn millis() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

pub(super) fn post(endpoint: &str, body: Value) -> (String, Effect) {
    let path = Bots::tagged("/api/bots/native/call");
    let mut payload = json!({"endpoint":endpoint});
    payload["body"] = body;
    (path.clone(), Effect::Post(path, payload))
}

fn owned<'a>(rows: &'a Value, bot: &'a str) -> impl Iterator<Item = &'a Value> {
    rows.as_array().into_iter().flatten().filter(move |r| r["botThreadId"] == bot)
}

pub(super) fn replaces(m: &Message) -> bool {
    m.kind == "card"
        && matches!(m.card.as_deref(), Some("ask_secret" | "request_login" | "connect_account" | "propose_bots"))
}

#[derive(Clone, Copy, PartialEq)]
enum Op {
    Toggle,
    Field,
    Save,
    Page,
    Remove,
    Browser,
    Checked,
    Dismiss,
    Disconnect,
    Lab(bool),
    Mail(bool),
    Reply(bool),
    Edit,
    Create(bool),
    Confirm,
    Cancel,
    Refresh,
}

impl Op {
    fn confirm(self) -> Option<&'static str> {
        Some(match self {
            Self::Lab(true) => "Confirm run",
            Self::Lab(false) => "Confirm denial",
            Self::Mail(true) | Self::Reply(true) => "Confirm send",
            Self::Mail(false) => "Confirm denial",
            Self::Reply(false) => "Confirm skip",
            Self::Disconnect => "Disconnect",
            Self::Dismiss | Self::Remove => "Dismiss",
            Self::Create(true) => "Confirm creation",
            _ => return None,
        })
    }
}

#[derive(Clone)]
pub(super) struct Tap(u64, Op);

struct Card {
    key: u64,
    source: &'static str,
    id: String,
    title: String,
    details: Vec<String>,
    script: Option<String>,
    result: Option<String>,
    draft: Option<String>,
    version: String,
    nonce: Option<String>,
    expires: Option<u64>,
    retry_at: Option<i64>,
    field: Option<&'static str>,
    grouped: Vec<String>,
    state: &'static str,
    buttons: Vec<(&'static str, Op)>,
    folded: bool,
    confirm: Option<Op>,
    lines: Vec<(String, TextStyle, u32)>,
    height: i32,
}

impl Card {
    fn new(source: &'static str, row: &Value, title: String) -> Option<Self> {
        Some(Self::plain(source, row["id"].as_str().filter(|s| !s.is_empty())?, title))
    }
    fn plain(source: &'static str, id: &str, title: String) -> Self {
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            key: SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            source,
            id: id.into(),
            title,
            details: vec![],
            script: None,
            result: None,
            draft: None,
            version: String::new(),
            nonce: None,
            expires: None,
            retry_at: None,
            field: None,
            grouped: vec![],
            state: "Pending",
            buttons: vec![],
            folded: false,
            confirm: None,
            lines: vec![],
            height: 0,
        }
    }
    fn note(&mut self, v: &Value) {
        if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
            self.details.push(s.into());
        }
    }
    fn close(&mut self, state: &'static str) {
        self.state = state;
        self.confirm = None;
        self.buttons.clear();
        self.nonce = None;
        self.expires = None;
        self.field = None;
    }
    fn failed(&mut self) {
        self.close("Unconfirmed");
        self.buttons.push(("Refresh", Op::Refresh));
    }
    fn layout(&mut self, c: &Canvas, w: i32, editing: bool) {
        self.lines.clear();
        self.height = 32;
        if self.folded {
            return;
        }
        if self.source == "mailState" {
            self.height += if w < 460 { 24 } else { 32 };
        }
        let mut wrap = |value: &str, style, ink| {
            for line in value.split('\n') {
                let mut tail = line;
                loop {
                    let (n, _) = c.fit_text((BODY, style), tail, (w - 16).max(1));
                    let n = if n == 0 { tail.chars().next().map_or(0, char::len_utf8) } else { n };
                    self.lines.push((tail[..n].into(), style, ink));
                    tail = &tail[n..];
                    if tail.is_empty() {
                        break;
                    }
                }
            }
        };
        for line in &self.details {
            wrap(line, TextStyle::Normal, SUB);
        }
        if let Some(script) = &self.script {
            wrap(&script.replace('\t', "    "), TextStyle::Mono, WHITE);
        }
        if let Some(result) = &self.result {
            wrap(result, TextStyle::Normal, if self.state == "Failed" { WARN } else { SUB });
        }
        if !editing && let Some(draft) = &self.draft {
            wrap(draft, TextStyle::Normal, WHITE);
        }
        self.height += self.lines.len() as i32 * 20
            + if editing {
                94
            } else if self.field.is_some() {
                38
            } else {
                0
            };
        if !self.buttons.is_empty() {
            self.height += 36;
        }
    }
}

#[derive(Default, PartialEq)]
struct Notice {
    at: Option<String>,
    pending: Option<u32>,
    connect: bool,
    offer: Option<(String, u64)>,
}

#[derive(Default)]
pub(super) struct Cards {
    pub previews: Previews,
    pub next_run: Option<i64>,
    pub changed: bool,
    wake: Option<Instant>,
    notice: Option<Notice>,
    reads: Vec<(String, &'static str)>,
    write: Option<(String, u64, Op)>,
    rows: Vec<Card>,
    edit: Option<(u64, Editor)>,
    field: Option<u64>,
    masked: secret::Masked,
    dirty: bool,
    pub height: i32,
    running: Option<Instant>,
    expiry: Option<Instant>,
}

impl Cards {
    pub fn refresh(&mut self) {
        self.notice = None;
        self.changed = true;
    }
    pub fn focused(&self) -> bool {
        self.edit.is_some() || self.field.is_some()
    }
    pub fn blur(&mut self) {
        self.dirty |= self.edit.is_some();
        self.field = None;
        self.masked = Default::default();
        self.edit = None;
        for card in &mut self.rows {
            card.confirm = None;
        }
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.expiry.into_iter().chain(self.previews.deadline()).chain(self.wake).chain(self.running).min()
    }
    pub fn poll(&mut self, bot: &str) -> Option<Effect> {
        if let Some(c) = self.rows.iter_mut().find(|c| c.expires.is_some_and(|end| end <= millis())) {
            self.expiry = None;
            c.close("Expired");
            self.dirty = true;
            return Some(Effect::Redraw);
        }
        if self.expiry.is_some_and(|at| at <= Instant::now()) {
            self.expiry = None;
            self.dirty = true;
            return Some(Effect::Redraw);
        }
        if self.running.is_some_and(|at| at <= Instant::now()) {
            self.running = None;
            return Some(self.read("labState", bot));
        }
        self.previews.poll()
    }
    fn read(&mut self, source: &'static str, bot: &str) -> Effect {
        let (path, effect) = post(
            source,
            if matches!(source, "replies" | "scheduledTasks") { json!({"threadId":bot}) } else { json!({}) },
        );
        self.reads.retain(|(_, s)| *s != source);
        self.reads.push((path, source));
        effect
    }
    fn receive(&mut self, source: &'static str, bot: &str, body: &Value, ok: bool) {
        if source == "scheduledTasks" {
            self.next_run = body["tasks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|t| ok && t["threadId"] == bot && t["enabled"] == true)
                .filter_map(|t| data::time(&t["nextRunAt"].as_str().map(str::to_owned)))
                .filter(|at| *at > data::now())
                .min();
            return;
        }
        let Some(Notice { connect, offer, .. }) = &self.notice else { return };
        let mut next = if !ok {
            let mut card = Card::plain(
                source,
                "",
                match source {
                    "secrets" => "Secrets",
                    "loginRequests" => "Sign-in",
                    "labState" => "Lab",
                    "mailState" => "Mail",
                    "replies" => "Telegram",
                    _ => "Create bots",
                }
                .into(),
            );
            card.state = "Unavailable";
            card.buttons.push(("Retry", Op::Refresh));
            vec![card]
        } else {
            match source {
                "secrets" => secret::parse(body, bot),
                "loginRequests" => owned(&body["requests"], bot).filter_map(login::request).collect(),
                "labState" => owned(&body["requests"], bot).filter_map(lab::request).collect(),
                "mailState" => mail::parse(body, bot, *connect),
                "replies" => body["replies"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|r| r["botThreadId"].is_null() || r["botThreadId"] == bot)
                    .filter_map(reply::parse)
                    .collect(),
                "proposal" => offer.iter().map(|o| proposal::parse(body, o)).collect(),
                _ => return,
            }
        };
        if source == "labState" {
            self.running = next.iter().any(|c| c.state == "Running").then(|| Instant::now() + Duration::from_secs(3));
        }
        let mut removed_focus = false;
        self.rows.retain_mut(|old| {
            if old.source != source {
                return true;
            }
            let new = next.iter().position(|c| c.id == old.id).map(|i| next.remove(i));
            if self.write.as_ref().is_some_and(|(_, k, _)| *k == old.key) || old.state == "Submitting" {
                return true;
            }
            if let Some(mut new) = new {
                if new.state == "Pending"
                    && old.buttons.is_empty()
                    && !matches!(old.state, "Pending" | "Running" | "Sending" | "Loading")
                {
                    return true;
                }
                if old.state == new.state
                    && old.title == new.title
                    && old.details == new.details
                    && old.draft == new.draft
                    && old.version == new.version
                    && old.script == new.script
                    && old.nonce == new.nonce
                    && old.field == new.field
                    && old.grouped == new.grouped
                    && old.expires == new.expires
                    && old.retry_at == new.retry_at
                    && old.result == new.result
                    && old.buttons == new.buttons
                {
                    return true;
                }
                new.folded = old.folded;
                next.push(new);
            } else if ok
                && !old.id.is_empty()
                && matches!(old.state, "Saved" | "Dismissed" | "Disconnected" | "Approved" | "Declined" | "Done")
                && (source != "secrets" || next.is_empty())
                && source != "labState"
            {
                return true;
            }
            removed_focus |= self.field == Some(old.key) || self.edit.as_ref().is_some_and(|(k, _)| *k == old.key);
            false
        });
        if removed_focus {
            self.blur();
        }
        self.rows.extend(next);
        self.rows.sort_by_key(|c| (c.source, c.state == "Pending"));
        self.dirty = true;
    }

    pub fn layout(&mut self, c: &Canvas, w: i32, resized: bool) -> bool {
        if !std::mem::take(&mut self.dirty) && !resized {
            return false;
        }
        self.expiry = self
            .rows
            .iter()
            .filter_map(|c| c.expires)
            .min()
            .map(|end| Instant::now() + Duration::from_millis(end.saturating_sub(millis()).min(1_800_000)));
        self.height = 0;
        for card in &mut self.rows {
            card.layout(c, w - 20, self.edit.as_ref().is_some_and(|(key, _)| *key == card.key));
            self.height += card.height + 8;
        }
        true
    }
    pub fn draw(&mut self, c: &mut Canvas, view: Area, mut y: i32, hits: &mut Vec<(Area, Action)>) {
        if self.changed || self.notice.is_none() {
            self.wake = Some(Instant::now());
        }
        if self.rows.is_empty() {
            return;
        }
        c.set_clip(Some(view));
        for card in &mut self.rows {
            let top = y;
            y += card.height + 8;
            if top >= view.y + view.h || y <= view.y {
                continue;
            }
            let mut hit = |a: Area, op| {
                let clipped = a.y.max(view.y);
                let h = (a.y + a.h).min(view.y + view.h) - clipped;
                if h > 0 {
                    hits.push((Area { y: clipped, h, ..a }, Action::Card(Tap(card.key, op))));
                }
            };
            let x = view.x + 10;
            let w = view.w - 20;
            let end = x + w;
            let tag = c.measure(12, card.state);
            let mail = card.source == "mailState" && !card.folded;
            let radius = if card.folded { 16 } else { 23 };
            let start = top.max(view.y - 48);
            c.rounded(
                view.x,
                start,
                view.w,
                (top + card.height).min(view.y + view.h + 48) - start,
                radius,
                super::draw::bubble(),
            );
            let top = if mail { top + 10 } else { top };
            if mail {
                c.icon(Icon::Mail, x + 17, top + 16, 17, MINT);
            } else {
                c.icon(if card.folded { Icon::Right } else { Icon::Down }, x + 7, top + 16, 14, DIM);
            }
            let available = w - tag - if mail { 56 } else { 32 };
            let preview = card.script.as_deref().filter(|_| card.folded);
            let end_title = if mail {
                super::draw::strong_label(c, x + 34, top + 21, 15, &card.title, available)
            } else {
                super::draw::label(
                    c,
                    x + 20,
                    top + 21,
                    14,
                    WHITE,
                    &card.title,
                    if preview.is_some() { available / 2 } else { available },
                )
            };
            if let Some(script) = preview {
                c.styled_text(
                    end_title + 10,
                    top + 20,
                    (12, TextStyle::Mono),
                    DIM,
                    script.lines().next().unwrap_or_default(),
                    end - tag - end_title - 20,
                );
            }
            let ink = match card.state {
                "Pending" | "Failed" | "Refused" | "Unconfirmed" | "Unavailable" => WARN,
                "Sent" | "Done" | "Saved" | "Connected" | "Approved" => MINT,
                _ => DIM,
            };
            c.text(end - tag - if mail { 8 } else { 0 }, top + 20, 12, ink, card.state, tag + 1);
            hit(Area { x, y: top, w, h: 32 }, Op::Toggle);
            if card.folded {
                continue;
            }
            let mut line = top + 32;
            for (text, style, ink) in &card.lines {
                if line + 20 > view.y && line < view.y + view.h {
                    if *style == TextStyle::Mono {
                        c.rect(x, line, w, 20, PANEL);
                    }
                    c.styled_text(x + 8, line + 15, (BODY, *style), *ink, text, w - 16);
                }
                line += 20;
            }
            let editor = self.edit.as_mut().filter(|(key, _)| *key == card.key);
            let editing = editor.is_some();
            let mut ready = card.draft.as_ref().is_none_or(|s| !s.trim().is_empty());
            if let Some((_, editor)) = editor {
                let area = Area { x: x + 8, y: line + 6, w: w - 16, h: 84 };
                c.outline(Area { x, y: line + 3, w, h: 90 }, 5, MINT);
                editor.body(c, area, true);
                ready = !editor.text.trim().is_empty() && editor.text.chars().count() <= 4096;
                hit(area, Op::Edit);
                line += 94;
            } else if let Some(hint) = card.field {
                let a = Area { x, y: line + 4, w: w.min(400), h: 30 };
                self.masked.draw(c, a, hint, self.field == Some(card.key));
                hit(a, Op::Field);
                line += 38;
            }
            if mail {
                line += 6;
            }
            let first = if mail { x + 8 } else { x };
            let mut left = first;
            let confirmation = card.confirm.and_then(Op::confirm);
            let choices = if let Some(label) = confirmation {
                &[("Cancel", Op::Cancel), (label, Op::Confirm)][..]
            } else if editing {
                &[("Send", Op::Reply(true)), ("Cancel", Op::Cancel)][..]
            } else {
                &card.buttons
            };
            for &(text, op) in choices {
                let width = c.measure(BODY, text) + if mail { 30 } else { 18 };
                let enabled = self.write.is_none()
                    && match op {
                        Op::Save => self.field == Some(card.key) && self.masked.ready(),
                        Op::Reply(true) => ready && card.retry_at.is_none_or(|t| t <= data::now()),
                        _ => true,
                    };
                let a = Area { x: left, y: line + 5, w: width, h: if mail { 32 } else { ROW } };
                if enabled {
                    c.control(a, a.h / 2);
                    hit(a, op);
                }
                let ink = if !enabled {
                    DIM
                } else if op == Op::Confirm {
                    WARN
                } else if left == first && op != Op::Cancel {
                    c.rounded(a.x, a.y, a.w, a.h, a.h / 2, MINT);
                    BG
                } else if mail {
                    c.rounded(a.x, a.y, a.w, a.h, a.h / 2, mix(PANEL, MINT, 0.12));
                    WHITE
                } else {
                    SUB
                };
                c.text(left + if mail { 15 } else { 9 }, baseline(a.y, a.h, BODY), BODY, ink, text, width - 12);
                left += width + 6;
            }
        }
        c.set_clip(None);
    }
}

impl Bots {
    pub(super) fn sync_cards(&mut self) -> Vec<Effect> {
        if self.transcript.cards.wake.take().is_none() {
            return vec![];
        }
        self.transcript.cards.changed = false;
        let Some(bot) = self.current() else { return vec![] };
        let Some(chat) = self.conversation().map(|entry| &entry.chat) else { return vec![] };
        if self.visible_bot().is_none() || self.chat_error.is_some() {
            return vec![];
        }
        let live = &chat.messages[chat.history..];
        let offer = proposal::offer(live);
        let connect = live.iter().any(|m| m.card.as_deref() == Some("connect_account"));
        let notice =
            Notice { at: bot.notified_at.clone(), pending: bot.pending_requests, connect, offer: offer.clone() };
        let id = bot.id.clone();
        let cards = &mut self.transcript.cards;
        if cards.next_run.is_some_and(|t| t <= data::now()) {
            cards.next_run = None;
            cards.notice = None;
        }
        if cards.notice.as_ref() == Some(&notice) {
            return vec![];
        }
        // A local receipt belongs to this notice. Later reads only list outstanding sign-ins and secrets.
        cards.rows.retain(|c| {
            !matches!(c.state, "Saved" | "Dismissed" | "Disconnected")
                && !(c.source == "loginRequests" && c.state == "Done")
        });
        cards.dirty = true;
        cards.notice = Some(notice);
        cards.reads.retain(|(_, s)| *s != "proposal");
        cards.rows.retain(|c| c.source != "proposal" || offer.as_ref().is_some_and(|(id, _)| *id == c.id));
        let mut effects = vec![];
        for source in ["loginRequests", "secrets", "mailState", "replies", "labState", "proposal", "scheduledTasks"] {
            if source == "proposal" && offer.is_none() {
                continue;
            }
            effects.push(cards.read(source, &id));
        }
        effects
    }

    pub(super) fn tab_chat(&mut self, back: bool) -> Vec<Effect> {
        use super::{Focus, Screen};
        #[derive(Clone, Copy, PartialEq)]
        enum Field {
            Secret(u64),
            Compose,
            Search,
        }
        let cards = &self.transcript.cards;
        // The reply editor has a single field. Leaving it discards the pending edit.
        if cards.edit.is_some() {
            return vec![];
        }
        let mut fields = Vec::new();
        if cards.write.is_none() {
            for card in &cards.rows {
                if card.field.is_some() && !card.folded {
                    fields.push(Field::Secret(card.key));
                }
            }
        }
        if self.can_focus() {
            fields.push(Field::Compose);
        }
        if self.roster_area.is_some() {
            fields.push(Field::Search);
        }
        let current = match self.focus {
            Focus::Compose => Some(Field::Compose),
            Focus::Search => Some(Field::Search),
            _ => cards.field.map(Field::Secret),
        };
        match super::tab_target(&fields, current, back) {
            Some(Field::Secret(key)) => {
                if !self.hits.iter().any(|(_, a)| matches!(a, Action::Card(Tap(k, Op::Field)) if *k == key)) {
                    let below: i32 = cards.rows.iter().rev().take_while(|c| c.key != key).map(|c| c.height + 8).sum();
                    self.transcript.scroll.y = (self.transcript.scroll.max - below).max(0);
                }
                self.act(Action::Card(Tap(key, Op::Field)))
            }
            Some(Field::Compose) => self.act(Action::Compose),
            Some(Field::Search) => self.act(Action::Search),
            None => self.input(Input::Blur),
        }
    }

    pub(super) fn card_input(&mut self, event: Input) -> Vec<Effect> {
        let cards = &mut self.transcript.cards;
        if matches!(event, Input::Blur | Input::Escape) {
            cards.blur();
            return vec![Effect::Focus(false), Effect::Redraw];
        }
        if let Some(key) = cards.field {
            if matches!(event, Input::Enter) {
                return self.card_tap(Tap(key, Op::Save));
            }
            cards.masked.input(event);
        } else if let Some((key, editor)) = &mut cards.edit {
            if let Some(card) = cards.rows.iter_mut().find(|c| c.key == *key) {
                card.confirm = None;
            }
            return editor.input(event, true, true).1;
        }
        vec![Effect::Redraw]
    }

    pub(super) fn card_tap(&mut self, Tap(key, mut op): Tap) -> Vec<Effect> {
        let mut effects = vec![Effect::Redraw];
        let Some(bot) = self.visible_bot().map(str::to_owned) else { return effects };
        if self.modal() {
            return effects;
        }
        let can_send = self.flight.is_none()
            && self.enabled()
            && !self.missing_model()
            && self.draft().is_none_or(|d| !d.locked() && !d.uncertain && d.queued.is_empty());
        let cards = &mut self.transcript.cards;
        if cards.field.is_some_and(|k| k != key) || cards.edit.as_ref().is_some_and(|(k, _)| *k != key) {
            cards.blur();
            effects.push(Effect::Focus(false));
        }
        let Some(card) = cards.rows.iter_mut().find(|c| c.key == key) else { return effects };
        if op == Op::Toggle {
            card.folded = !card.folded;
            cards.dirty = true;
            if cards.focused() {
                effects.push(Effect::Focus(false));
            }
            cards.blur();
            return effects;
        }
        if cards.write.is_some() || card.folded || card.expires.is_some_and(|t| t <= millis()) {
            return effects;
        }
        if op == Op::Cancel {
            if card.confirm.take().is_none() {
                cards.blur();
                effects.push(Effect::Focus(false));
            }
            return effects;
        }
        if op == Op::Field && card.field.is_some() {
            if cards.field != Some(key) {
                cards.blur();
                cards.field = Some(key);
            }
            effects.push(Effect::Focus(true));
            return effects;
        }
        if op == Op::Confirm {
            let Some(pending) = card.confirm.take() else { return effects };
            op = pending;
        } else if op.confirm().is_some() && card.buttons.iter().any(|&(_, b)| b == op) {
            card.confirm = Some(op);
            return effects;
        }
        if !card.buttons.iter().any(|&(_, b)| b == op) {
            return effects;
        }
        let source = card.source;
        let id = &card.id;
        if source == "proposal"
            && cards.notice.as_ref().and_then(|n| n.offer.as_ref()).is_none_or(|(proposal, _)| proposal != id)
        {
            return effects;
        }
        let (endpoint, body) = match op {
            Op::Refresh => {
                card.close("Loading");
                cards.dirty = true;
                effects.push(cards.read(source, &bot));
                return effects;
            }
            Op::Edit => {
                if let Some((_, editor)) = cards.edit.as_mut().filter(|(k, _)| *k == key) {
                    if let Some((x, y)) = self.hover {
                        editor.click(x, y);
                    }
                } else {
                    let editor = Editor::new(card.draft.clone().unwrap_or_default());
                    cards.blur();
                    cards.edit = Some((key, editor));
                    cards.dirty = true;
                }
                effects.push(Effect::Focus(true));
                return effects;
            }
            Op::Save if cards.field == Some(key) && cards.masked.ready() => {
                let mut body = json!({"id":id});
                body["value"] = cards.masked.take();
                ("secretSave", body)
            }
            Op::Page => ("secretChoosePage", json!({"id":id})),
            Op::Remove => ("secretRemove", json!({"id":id})),
            Op::Browser => ("ui", json!({})),
            Op::Checked => ("checkDone", json!({"id":id})),
            Op::Dismiss => ("loginDismiss", json!({"id":id})),
            Op::Disconnect => ("mailDisconnect", json!({"id":id})),
            Op::Lab(approve) => ("labDecide", json!({"id":id,"approve":approve})),
            Op::Mail(approve) => ("mailSendDecide", json!({"id":id,"approve":approve})),
            Op::Reply(send) => {
                let mut body = json!({"id":id,"action":if send{"send"}else{"skip"},"version":card.version});
                if send {
                    if card.retry_at.is_some_and(|t| t > data::now()) {
                        return effects;
                    }
                    let edit = cards.edit.as_ref().filter(|(k, _)| *k == key).map(|(_, editor)| editor.text.as_str());
                    let text = edit.or(card.draft.as_deref()).unwrap_or_default();
                    if text.trim().is_empty() || text.chars().count() > 4096 {
                        return effects;
                    }
                    if edit.is_some() {
                        body["text"] = json!(text);
                    }
                }
                ("decideReply", body)
            }
            Op::Create(create) if can_send => {
                if let Some((flight, effect)) = Flight::start(&bot, card, create) {
                    self.flight = Some(flight);
                    effects.push(effect);
                    card.close("Submitting");
                    cards.dirty = true;
                }
                return effects;
            }
            _ => return effects,
        };
        let (path, effect) = post(endpoint, body);
        cards.write = Some((path, key, op));
        if op != Op::Browser {
            card.close("Submitting");
        }
        if cards.focused() {
            effects.push(Effect::Focus(false));
        }
        cards.blur();
        cards.dirty = true;
        effects.push(effect);
        effects
    }

    pub(super) fn card_update(&mut self, path: &str, status: u16, body: &mut Value) -> Option<Vec<Effect>> {
        let cards = &mut self.transcript.cards;
        let read = cards.reads.iter().position(|(p, _)| p == path);
        let write = cards.write.as_ref().is_some_and(|(p, _, _)| p == path);
        let flight = self.flight.as_ref().is_some_and(|f| f.path == path);
        if read.is_none() && !write && !flight && !cards.previews.pending(path) {
            return None;
        }
        if status == 401 {
            *self = Self::default();
            return Some(vec![Effect::Focus(false), Effect::Logout, Effect::Redraw]);
        }
        self.hits.clear();
        let ok = status == 200 && body["v"] == 1;
        let mut effects = vec![Effect::Redraw];
        let bot = self.active.as_deref().unwrap_or_default();
        if flight {
            let mut f = self.flight.take()?;
            let valid = bot == f.bot
                && f.expires > millis()
                && cards
                    .notice
                    .as_ref()
                    .is_none_or(|n| n.offer.as_ref().is_some_and(|(id, end)| *id == f.id && *end > millis()));
            match f.receive(ok, body, valid) {
                Err(effect) => {
                    self.flight = Some(f);
                    effects.push(*effect);
                }
                Ok(state) if f.bot == bot => {
                    if let Some(c) = cards.rows.iter_mut().find(|c| c.source == "proposal" && c.id == f.id) {
                        c.close(state);
                        cards.dirty = true;
                    }
                    self.poll_at = Some(Instant::now());
                }
                _ => (),
            }
        } else if let Some(i) = read {
            let (_, source) = cards.reads.remove(i);
            let focused = cards.focused();
            cards.receive(source, bot, body, ok);
            if focused && !cards.focused() {
                effects.push(Effect::Focus(false));
            }
        } else if write {
            let (_, key, op) = cards.write.take()?;
            let Some(card) = cards.rows.iter_mut().find(|c| c.key == key) else { return Some(effects) };
            let source = card.source;
            let mut refresh = true;
            let result = match op {
                Op::Lab(_) if body["request"]["botThreadId"] == bot => lab::request(&body["request"]),
                Op::Mail(_) if body["send"]["botThreadId"] == bot => mail::send(&body["send"]),
                Op::Reply(_) if body["reply"]["botThreadId"].is_null() || body["reply"]["botThreadId"] == bot => {
                    reply::parse(&body["reply"])
                }
                _ => None,
            };
            if !ok {
                card.failed();
                if op == Op::Save && status == 422 && body["error"] == "refused" {
                    card.state = "Refused";
                }
                refresh = false;
            } else if matches!(op, Op::Lab(_) | Op::Mail(_) | Op::Reply(_)) {
                if let Some(result) = result.filter(|c| c.id == card.id) {
                    *card = result;
                } else {
                    card.failed();
                }
            } else if op == Op::Browser {
                if let Some(effect) = login::open(body, bot) {
                    effects.push(effect);
                } else {
                    card.failed();
                }
                refresh = false;
            } else if op == Op::Page && body["requestId"].is_string() {
                card.close("Sign in");
                card.buttons.push(("Open chat", Op::Browser));
                let (path, effect) = post("ui", json!({}));
                cards.write = Some((path, key, Op::Browser));
                effects.push(effect);
            } else if op == Op::Remove
                && body["ok"] == true
                && let Some(id) = card.grouped.pop()
            {
                let (path, effect) = post("secretRemove", json!({"id":id}));
                cards.write = Some((path, key, op));
                effects.push(effect);
                refresh = false;
            } else if body["ok"] == true {
                card.close(match op {
                    Op::Save => "Saved",
                    Op::Checked => "Done",
                    Op::Disconnect => "Disconnected",
                    _ => "Dismissed",
                });
            } else {
                card.failed();
                refresh = false;
            }
            cards.dirty = true;
            if refresh && !self.hidden {
                effects.push(cards.read(source, bot));
                if source == "secrets" {
                    effects.push(cards.read("loginRequests", bot));
                }
            }
        } else {
            cards.previews.receive(path, status, body);
        }
        Some(effects)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bots::{Bot, Conversation, Loaded};
    use crate::ui::Screen;

    fn open(source: &'static str, body: Value) -> Bots {
        let mut b = Bots::default();
        b.roster.bots.push(Bot { id: "t1".into(), model: Some("demo".into()), ..Default::default() });
        b.roster.send = true;
        b.active = Some("t1".into());
        b.loaded = Some(0);
        b.cache.push_front(Loaded { chat: Conversation { bot: "t1".into(), ..Default::default() }, at: 0 });
        b.transcript.cards.notice =
            Some(Notice { connect: true, offer: Some(("plan".into(), millis() + 60000)), ..Default::default() });
        b.transcript.cards.receive(source, "t1", &body, true);
        b
    }
    fn one(effects: Vec<Effect>) -> (String, Value) {
        let mut posts =
            effects.into_iter().filter_map(|e| if let Effect::Post(p, v) = e { Some((p, v)) } else { None });
        let post = posts.next().expect("one post");
        assert!(posts.next().is_none());
        post
    }
    fn none(effects: Vec<Effect>) {
        assert!(effects.iter().all(|e| matches!(e, Effect::Focus(_) | Effect::Redraw)));
    }
    fn confirm(b: &mut Bots, op: Op) -> (String, Value) {
        let key = b.transcript.cards.rows[0].key;
        none(b.card_tap(Tap(key, op)));
        let post = one(b.card_tap(Tap(key, Op::Confirm)));
        none(b.card_tap(Tap(key, Op::Confirm)));
        none(b.card_tap(Tap(key, op)));
        post
    }

    #[test]
    fn grep_masked_login_stdout_and_stderr_with_tracing_enabled() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .env("SUPERLAB_TRACE", "1")
            .args([
                "--exact",
                "bots::cards::tests::masked_login_saves_once_in_order_and_never_becomes_editor_text",
                "--nocapture",
            ])
            .output()
            .unwrap();
        let marker = ["synthetic", "value", "314159"].join("");
        for stream in [&output.stdout, &output.stderr] {
            assert!(!stream.windows(marker.len()).any(|w| w == marker.as_bytes()), "marker leaked to process output");
        }
        assert!(output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }

    #[test]
    fn masked_login_saves_once_in_order_and_never_becomes_editor_text() {
        let mut data = json!({"secrets":[
            {"id":"password","request":"pair","botThreadId":"t1","label":"Account","kind":"password"},
            {"id":"name","request":"pair","botThreadId":"t1","label":"Account","kind":"username"},
            {"id":"saved","botThreadId":"t1","label":"Saved","savedAt":"yesterday"},
            {"id":"foreign","botThreadId":"t2","label":"Elsewhere"}
        ]});
        let mut b = open("secrets", data.clone());
        let marker = ["synthetic", "value", "314159"].join("");
        assert_eq!(b.transcript.cards.rows.len(), 1);
        let key = b.transcript.cards.rows[0].key;
        let mut hidden = open("secrets", data.clone());
        hidden.card_tap(Tap(hidden.transcript.cards.rows[0].key, Op::Field));
        hidden.input(Input::Text(marker.clone()));
        assert!(hidden.transcript.cards.masked.ready());
        hidden.visibility(false);
        assert!(!hidden.transcript.cards.masked.ready() && !hidden.transcript.cards.focused());
        none(b.card_tap(Tap(key, Op::Field)));
        none(b.input(Input::Text(marker.clone())));
        none(b.input(Input::Shortcut('a')));
        for ch in ['c', 'x'] {
            none(b.input(Input::Shortcut(ch)));
        }
        let (path, payload) = one(b.input(Input::Enter));
        assert!(
            payload["endpoint"] == "secretSave"
                && payload["body"]["id"] == "name"
                && payload["body"]["value"] == marker
        );
        assert!(!path.contains(&marker) && !b.transcript.cards.masked.ready() && !b.transcript.cards.focused());
        assert!(b.typed().is_empty() && b.drafts.is_empty() && b.cache[0].chat.messages.is_empty());
        none(b.card_tap(Tap(key, Op::Save)));
        let mut response = b.update(&path, 200, json!({"v":1,"ok":true}));
        let reload = response
            .drain(..)
            .find_map(|e| match e {
                Effect::Post(p, b) if b["endpoint"] == "secrets" => Some(p),
                _ => None,
            })
            .unwrap();
        data["secrets"][1]["savedAt"] = json!("now");
        data["v"] = json!(1);
        b.update(&reload, 200, data);
        let key = b.transcript.cards.rows.iter().find(|c| c.field == Some("Password")).unwrap().key;
        b.card_tap(Tap(key, Op::Field));
        none(b.input(Input::Text(marker.clone())));
        none(b.input(Input::Escape));
        assert!(!b.transcript.cards.masked.ready());
        b.card_tap(Tap(key, Op::Field));
        none(b.input(Input::Text(marker.clone())));
        let (path, post) = one(b.input(Input::Enter));
        assert!(post["body"]["id"] == "password");
        none(b.update(&path, 502, json!({"error":marker})));
        assert!(!b.transcript.cards.masked.ready());
        none(b.card_tap(Tap(key, Op::Save)));
        assert!(b.transcript.cards.rows.iter().any(|c| c.state == "Unconfirmed"));
    }
    #[test]
    fn tab_moves_between_visible_masked_fields_and_composer_without_sending() {
        let mut b = open(
            "secrets",
            json!({"secrets":[
                {"id":"a","botThreadId":"t1","label":"One"}, {"id":"b","botThreadId":"t1","label":"Two"}
            ]}),
        );
        b.act(Action::Compose);
        none(b.input(Input::BackTab));
        assert!(b.transcript.cards.field == Some(b.transcript.cards.rows[1].key));
        none(b.input(Input::Text("synthetic".into())));
        none(b.input(Input::BackTab));
        assert!(b.transcript.cards.field == Some(b.transcript.cards.rows[0].key));
        assert!(!b.transcript.cards.masked.ready());
        none(b.input(Input::Tab));
        assert!(b.transcript.cards.field == Some(b.transcript.cards.rows[1].key));
        none(b.input(Input::Tab));
        assert!(b.focus == crate::bots::Focus::Compose && !b.transcript.cards.focused());
        b.transcript.cards.rows[1].folded = true;
        none(b.input(Input::BackTab));
        assert!(b.transcript.cards.field == Some(b.transcript.cards.rows[0].key));
    }

    #[test]
    fn refused_secret_is_distinct_from_an_unconfirmed_save() {
        let mut b = open("secrets", json!({"secrets":[{"id":"a","botThreadId":"t1","label":"Account"}]}));
        b.card_tap(Tap(b.transcript.cards.rows[0].key, Op::Field));
        b.input(Input::Text("synthetic".into()));
        let (path, _) = one(b.input(Input::Enter));
        none(b.update(&path, 422, json!({"error":"refused"})));
        assert_eq!(b.transcript.cards.rows[0].state, "Refused");
        assert!(!b.transcript.cards.masked.ready());
    }

    #[test]
    fn hiding_during_sign_in_releases_the_card_and_ignores_the_late_reply() {
        let data = json!({"secrets":[{"id":"name","request":"pair","botThreadId":"t1","label":"Account"}]});
        let mut b = open("secrets", data.clone());
        let key = b.transcript.cards.rows[0].key;
        let (path, body) = one(b.card_tap(Tap(key, Op::Page)));
        assert_eq!(body["endpoint"], "secretChoosePage");
        b.visibility(false);
        assert!(b.update(&path, 200, json!({"v":1,"requestId":"login"})).is_empty());
        b.visibility(true);
        b.transcript.cards.wake = Some(Instant::now());
        b.sync_cards();
        b.transcript.cards.receive("secrets", "t1", &data, true);
        let key = b.transcript.cards.rows[0].key;
        let (_, body) = one(b.card_tap(Tap(key, Op::Page)));
        assert_eq!(body["endpoint"], "secretChoosePage");
    }

    #[test]
    fn grouped_dismiss_stops_on_failure_and_never_replays_a_field() {
        let mut b = open(
            "secrets",
            json!({"secrets":[
                {"id":"pass","request":"pair","botThreadId":"t1","label":"Account","kind":"password"},
                {"id":"user","request":"pair","botThreadId":"t1","label":"Account","kind":"username"}
            ]}),
        );
        let (path, post) = confirm(&mut b, Op::Remove);
        assert!(post == json!({"endpoint":"secretRemove","body":{"id":"user"}}));
        let (second, post) = one(b.update(&path, 200, json!({"v":1,"ok":true})));
        assert!(post == json!({"endpoint":"secretRemove","body":{"id":"pass"}}));
        none(b.update(&path, 200, json!({"v":1,"ok":true})));
        none(b.update(&second, 502, Value::Null));
        assert!(b.transcript.cards.rows[0].state == "Unconfirmed");
    }

    #[test]
    fn lab_shows_every_line_and_confirms_each_direction_once_without_echoing_script() {
        for approve in [true, false] {
            let script = format!("echo {}\n\nprintf done", "a".repeat(400));
            let mut b = open(
                "labState",
                json!({"requests":[{"id":"x","botThreadId":"t1","host":"demo","status":"pending","script":script}]}),
            );
            let key = b.transcript.cards.rows[0].key;
            assert!(b.transcript.cards.rows[0].folded);
            none(b.card_tap(Tap(key, Op::Toggle)));
            let cards = &mut b.transcript.cards;
            cards.layout(&Canvas::new(), 230, true);
            let shown = cards.rows[0].lines.iter().map(|(s, _, _)| s.as_str()).collect::<String>();
            assert!(shown == script.replace('\n', ""));
            none(b.card_tap(Tap(key, Op::Lab(approve))));
            none(b.card_tap(Tap(key, Op::Cancel)));
            none(b.card_tap(Tap(key, Op::Confirm)));
            let (path, request) = confirm(&mut b, Op::Lab(approve));
            assert!(request == json!({"endpoint":"labDecide","body":{"id":"x","approve":approve}}));
            let result = if approve { "done" } else { "denied" };
            let (_,refresh)=one(b.update(&path,200,json!({"v":1,"request":{"id":"x","botThreadId":"t1","host":"demo","script":script,"status":result,"exitCode":0}})));
            assert!(refresh["endpoint"] == "labState" && b.transcript.cards.rows[0].buttons.is_empty());
            none(b.card_tap(Tap(key, Op::Lab(approve))));
        }
    }
    #[test]
    fn edit_is_bound_to_the_version_shown_and_superseded_actions_expire() {
        let mut body =
            json!({"replies":[{"id":"a","status":"pending","chatTitle":"Test","draft":"OK","version":"one"}]});
        let mut b = open("replies", body.clone());
        let key = b.transcript.cards.rows[0].key;
        b.card_tap(Tap(key, Op::Edit));
        b.input(Input::Text("!".into()));
        none(b.input(Input::Tab));
        let (_, post) = confirm(&mut b, Op::Reply(true));
        assert!(post["body"] == json!({"id":"a","version":"one","text":"OK!","action":"send"}));
        let mut b = open("replies", body.clone());
        let key = b.transcript.cards.rows[0].key;
        b.card_tap(Tap(key, Op::Reply(true)));
        body["replies"][0]["version"] = json!("two");
        b.transcript.cards.receive("replies", "t1", &body, true);
        none(b.card_tap(Tap(key, Op::Confirm)));
        let (_, post) = confirm(&mut b, Op::Reply(false));
        assert!(post["body"] == json!({"id":"a","version":"two","action":"skip"}));
    }
    #[test]
    fn proposal_binds_nonce_and_message_id_releases_failure_and_refuses_stale_clicks() {
        let body = json!({"proposal":{"id":"plan","nonce":"one-use"}});
        let mut b = open("proposal", body.clone());
        let (approve, payload) = confirm(&mut b, Op::Create(true));
        let id = &payload["body"]["clientMessageId"];
        assert!(payload["body"]["nonce"] == "one-use" && payload["body"]["proposalId"] == "plan");
        b.visibility(false);
        let (send, create) = one(b.update(&approve, 200, json!({"v":1,"ok":true})));
        assert!(send.contains("/send?") && create["text"] == "Create" && create["clientMessageId"] == *id);
        none(b.update(&approve, 200, json!({"v":1,"ok":true})));
        let (release, post) = one(b.update(&send, 502, Value::Null));
        assert!(post == json!({"endpoint":"releaseProposal","body":{"proposalId":"plan"}}));
        none(b.update(&release, 200, json!({"v":1,"ok":true})));
        let mut b = open("proposal", body.clone());
        let key = b.transcript.cards.rows[0].key;
        let (path, post) = one(b.card_tap(Tap(key, Op::Create(false))));
        assert!(path.contains("/send?") && post["text"] == "Not now");
        none(b.card_tap(Tap(key, Op::Create(false))));
        let mut b = open("proposal", body);
        let c = &mut b.transcript.cards.rows[0];
        let key = c.key;
        c.expires = Some(1);
        none(b.card_tap(Tap(key, Op::Create(true))));
        none(b.card_tap(Tap(key, Op::Confirm)));
        assert!(b.transcript.cards.poll("t1").is_some());
        assert!(b.transcript.cards.rows[0].state == "Expired");
        let b = open("proposal", json!({"proposal":{"id":"other","nonce":"invalid"}}));
        assert!(b.transcript.cards.rows[0].buttons.is_empty());
    }
    #[test]
    fn mail_lists_every_recipient_and_browser_uses_only_configured_origin() {
        let mut b = open(
            "mailState",
            json!({"accounts":[{"id":"acc","botThreadId":"t2","address":"foreign"}],"sends":[
            {"id":"d","subject":"News","botThreadId":"t1","address":"from","to":"one","cc":"two","bcc":"three","status":"pending"}]}),
        );
        assert_eq!(b.transcript.cards.rows.len(), 2);
        b.transcript.cards.rows.remove(0);
        assert!(b.transcript.cards.rows[0].details == ["To  one", "Cc  two", "Bcc  three", "From  from"]);
        let (_, post) = confirm(&mut b, Op::Mail(true));
        assert!(post == json!({"endpoint":"mailSendDecide","body":{"id":"d","approve":true}}));
        let mut b = open(
            "loginRequests",
            json!({"requests":[{"id":"a","botThreadId":"t1","site":"demo","url":"https://untrusted.example"}]}),
        );
        let key = b.transcript.cards.rows[0].key;
        let (path, post) = one(b.card_tap(Tap(key, Op::Browser)));
        assert!(post == json!({"endpoint":"ui","body":{}}));
        none(b.card_tap(Tap(key, Op::Browser)));
        let effects = b.update(&path, 200, json!({"v":1,"ui":"https://bots.example"}));
        assert!(effects.iter().any(|e| matches!(e,Effect::External(s) if s=="https://bots.example/bots?thread=t1")));
    }
}
