use super::{Action, Area, Bots, Effect, Message, Value, compose, draw::label};
use crate::paint::*;
use serde_json::json;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn millis() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

#[derive(Default)]
pub(super) struct Offers {
    dismissed: Vec<(String, u64)>,
    pending: Option<Reply>,
}

struct Reply {
    client_id: String,
    text: String,
    choices: Vec<String>,
    state: Delivery,
}

#[derive(PartialEq)]
enum Delivery {
    Sending,
    Retrying,
    Unconfirmed,
}

#[derive(Clone)]
pub(super) enum Tap {
    Choose(String),
    Show(String),
    Dismiss(String),
}

#[derive(Default)]
struct Visible<'a> {
    chips: Vec<&'a Message>,
    tip: Option<&'a Message>,
    retry: bool,
}

impl Offers {
    fn visible<'a>(&self, messages: &'a [Message], now: u64) -> Visible<'a> {
        let mut visible = Visible::default();
        let mut latest = None;
        let mut closed = false;
        for m in messages.iter().rev() {
            if m.from == "owner" {
                break;
            }
            if m.kind == "text" {
                closed |= *latest.get_or_insert(&m.turn_id) != &m.turn_id;
            }
            if m.expires_at.is_none_or(|expiry| expiry <= now)
                || m.id.is_empty()
                || self.dismissed.iter().any(|(id, _)| id == &m.id)
            {
                continue;
            }
            if m.kind == "card" && m.card.as_deref() == Some("show_ui") {
                visible.tip = Some(m);
            }
            if m.kind == "chip"
                && !closed
                && latest.is_none_or(|id| id == &m.turn_id)
                && visible.chips.len() < 4
                && m.text.as_deref().is_some_and(|s| !s.trim().is_empty())
                && m.value
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty() && !s.contains('\0') && s.chars().count() <= 16000)
            {
                latest = Some(&m.turn_id);
                visible.chips.push(m);
            }
        }
        visible.chips.reverse();
        visible
    }
}

impl Bots {
    fn visible_offers(&self, now: u64) -> Visible<'_> {
        let (Some(chat), Some(draft)) = (self.conversation(), self.draft()) else { return Visible::default() };
        if !draft.queued.is_empty() || draft.offers.pending.as_ref().is_some_and(|p| p.state != Delivery::Unconfirmed) {
            return Visible::default();
        }
        let mut visible = draft.offers.visible(&chat.chat.messages[chat.chat.history..], now);
        if !self.enabled() || self.missing_model() || draft.locked() || draft.uncertain {
            visible.chips.clear();
        } else if let Some(p) = &draft.offers.pending
            && visible.chips.iter().any(|m| p.choices.contains(&m.id))
        {
            visible.retry = true;
            visible.chips.retain(|m| p.choices.first() == Some(&m.id) && m.value.as_ref() == Some(&p.text));
        }
        visible
    }

    pub(super) fn tap_offer(&mut self, tap: Tap) -> Vec<Effect> {
        if self.visible_bot().is_none() || self.modal() {
            return vec![];
        }
        let visible = self.visible_offers(millis());
        match tap {
            Tap::Choose(id) => {
                let Some(m) = visible.chips.iter().find(|m| m.id == id) else { return vec![] };
                let reply = if visible.retry {
                    let Some(mut reply) = self.draft_mut().and_then(|d| d.offers.pending.take()) else { return vec![] };
                    reply.state = Delivery::Retrying;
                    reply
                } else {
                    let Some(client_id) = compose::uuid() else { return vec![] };
                    let Some(text) = m.value.clone() else { return vec![] };
                    let mut choices = vec![id.clone()];
                    choices.extend(visible.chips.iter().filter(|m| m.id != id).map(|m| m.id.clone()));
                    Reply { client_id, text, choices, state: Delivery::Sending }
                };
                let path = Self::tagged("/api/bots/native/send");
                let payload = json!({"bot": self.active, "text": reply.text, "clientMessageId": reply.client_id});
                let Some(draft) = self.draft_mut() else { return vec![] };
                draft.pending = Some(path.clone());
                draft.offers.pending = Some(reply);
                self.transcript.scroll.shift(i32::MAX);
                self.schedule();
                vec![Effect::Post(path, payload)]
            }
            Tap::Show(ref id) | Tap::Dismiss(ref id) => {
                let Some(m) = visible.tip.filter(|m| &m.id == id) else { return vec![] };
                let target = m.target.clone();
                let expiry = m.expires_at.unwrap_or_default();
                if let Some(draft) = self.draft_mut() {
                    draft.offers.dismissed.push((id.clone(), expiry));
                }
                if matches!(tap, Tap::Show(_)) {
                    match target.as_deref() {
                        Some("dictation") => return self.act(Action::Compose),
                        Some("bots") => return self.act(Action::Switch),
                        Some("settings") => return vec![Effect::Navigate("#/settings".into())],
                        _ => (),
                    }
                }
                vec![]
            }
        }
    }

    pub(super) fn offer_sent(&mut self, bot: &str, status: u16, body: &Value) -> bool {
        let Some(draft) = self.drafts.get_mut(bot) else { return false };
        let Some(mut reply) = draft.offers.pending.take_if(|p| p.state != Delivery::Unconfirmed) else { return false };
        draft.pending = None;
        let chat = self.cache.iter().find(|e| e.chat.bot == bot).map(|e| &e.chat);
        let echoed = chat.is_some_and(|c| {
            c.messages.iter().any(|m| m.from == "owner" && m.client_id.as_ref() == Some(&reply.client_id))
        });
        if echoed
            || (status == 200
                && body["v"] == 1
                && body["clientMessageId"] == reply.client_id
                && body["status"] == "accepted"
                && body["sequence"].is_u64())
        {
            if !echoed {
                draft.queued.push(Message {
                    from: "owner".into(),
                    text: Some(reply.text),
                    client_id: Some(reply.client_id),
                    ..Message::default()
                });
            }
            if let Some(chat) = chat {
                for m in &chat.messages {
                    if reply.choices.contains(&m.id) {
                        draft.offers.dismissed.push((m.id.clone(), m.expires_at.unwrap_or_default()));
                    }
                }
            }
        } else {
            let refused =
                matches!(status, 400 | 403 | 404 | 409 | 429) || (status == 502 && body["outcome"] == "not_dispatched");
            // A refused retry cannot disprove delivery of the original request.
            if !refused || reply.state == Delivery::Retrying {
                reply.state = Delivery::Unconfirmed;
                draft.offers.pending = Some(reply);
            }
            if status == 403 {
                self.roster.send = false;
            }
        }
        self.schedule();
        true
    }

    pub(super) fn paint_offers(&mut self, c: &mut Canvas, a: Area, bottom: i32) -> i32 {
        let now = millis();
        self.offer_deadline = None;
        let Some(draft) = self.draft_mut() else { return bottom };
        draft.offers.dismissed.retain(|(_, end)| *end > now);
        let visible = self.visible_offers(now);
        let expiry = visible.chips.iter().copied().chain(visible.tip).filter_map(|m| m.expires_at).min();
        let Some(end) = expiry else { return bottom };
        let mut hits = vec![];
        let mut buttons = vec![];
        let mut x = 0;
        let mut line = 0;
        for m in visible.chips {
            let text = m.text.as_deref().unwrap_or_default();
            let text = if visible.retry { format!("Retry · {text}") } else { text.to_owned() };
            let w = (c.measure(BODY, &text) + 24).min(a.w);
            if x + w > a.w {
                x = 0;
                line += ROW + 4;
            }
            buttons.push((Area { x: a.x + x, y: line, w, h: ROW }, text, Tap::Choose(m.id.clone())));
            x += w + 6;
        }
        let mut top = bottom;
        let min_top = a.y + super::draw::HEAD + 4;
        if !buttons.is_empty() && bottom - line - ROW - 6 >= min_top {
            top -= line + ROW + 6;
            for (mut b, text, tap) in buttons {
                b.y += top;
                c.rounded(b.x, b.y, b.w, b.h, 5, mix(PANEL, MINT, 0.10));
                c.control(b, 5);
                label(c, b.x + 12, b.y + 19, BODY, MINT, &text, b.w - 20);
                hits.push((b, Action::Offer(tap)));
            }
        }
        if let Some(m) = visible.tip
            && top - ROW - 4 >= min_top
        {
            let hint = m.text.as_deref().or(m.label.as_deref()).unwrap_or_default();
            let speaker = self.current().map_or("", |bot| bot.name.as_str());
            let text = format!("{speaker} · {hint}").replace(['\r', '\n'], " ");
            let mapped = matches!(m.target.as_deref(), Some("dictation" | "bots" | "settings"));
            let left = a.x + 6;
            let right = a.x + a.w;
            let width = a.w - 44 - if mapped { 54 } else { 0 };
            let lines = super::chat::wrap(c, &text, width, BODY);
            let limit = ((top - a.y - super::draw::HEAD - 18) / 18).max(1) as usize;
            let h = ROW.max(lines.len().min(limit) as i32 * 18 + 6);
            top -= h + 4;
            c.rect(a.x, top + 3, 2, h - 6, DIM);
            for (i, r) in lines.iter().take(limit).enumerate() {
                let y = top + 18 + i as i32 * 18;
                if i + 1 == limit && lines.len() > limit {
                    label(c, left + 4, y, BODY, SUB, &text[r.start..], width);
                } else {
                    c.text(left + 4, y, BODY, SUB, &text[r.clone()], width);
                }
            }
            let close = Area { x: right - ROW, y: top, w: ROW, h: ROW };
            if mapped {
                let b = Area { x: close.x - 54, w: 54, ..close };
                c.control(b, 4);
                c.text(b.x + 8, top + 18, BODY, MINT, "Show", 42);
                hits.push((b, Action::Offer(Tap::Show(m.id.clone()))));
            }
            c.control(close, 4);
            c.icon(Icon::Close, close.x + 14, top + 14, 14, SUB);
            hits.push((close, Action::Offer(Tap::Dismiss(m.id.clone()))));
        }
        self.hits.extend(hits);
        self.offer_deadline = Instant::now().checked_add(Duration::from_millis(end - now));
        top
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bots::{Bot, Conversation, Loaded},
        ui::Screen,
    };

    fn open() -> Bots {
        let mut b = Bots::default();
        b.roster.bots.push(Bot { id: "a".into(), name: "Main".into(), model: Some("demo".into()), ..Bot::default() });
        b.loaded = Some(0);
        b.active = Some("a".into());
        b.roster.send = true;
        let end = millis() + 60000;
        let messages = serde_json::from_value(json!([
            {"id":"tip","kind":"card","card":"show_ui","target":"dictation","text":"Dictate here","expiresAt":end},
            {"id":"a","kind":"chip","text":"Yes","value":"Yes, please","turnId":"r","expiresAt":end},
            {"id":"b","kind":"chip","text":"No","value":"No","turnId":"r","expiresAt":end}
        ]))
        .unwrap();
        b.cache
            .push_front(Loaded { chat: Conversation { bot: "a".into(), messages, ..Conversation::default() }, at: 0 });
        b.draft_mut().unwrap().editor.text = "unfinished".into();
        b
    }

    #[test]
    fn reply_cannot_bypass_a_queued_attachment() {
        let mut b = open();
        let file = crate::shell::SelectedFile::fixture("demo.pdf", 10);
        assert!(b.attach(Ok(file)).iter().any(|e| matches!(e, Effect::Upload(_))));
        assert!(matches!(b.send(), Some(Effect::Redraw)));
        assert!(b.tap_offer(Tap::Choose("a".into())).is_empty());
        assert!(b.typed() == "unfinished");
    }

    fn choose(b: &mut Bots) -> (String, Value) {
        let effects = b.tap_offer(Tap::Choose("a".into()));
        let [Effect::Post(path, body)] = effects.as_slice() else { panic!("expected one send") };
        assert!(path.starts_with("/api/bots/native/send?") && body["bot"] == "a" && body["text"] == "Yes, please");
        (path.clone(), body["clientMessageId"].clone())
    }

    #[test]
    fn double_tap_and_other_choices_share_one_send_even_before_the_echo() {
        let mut b = open();
        let (path, id) = choose(&mut b);
        for other in ["a", "b"] {
            assert!(b.tap_offer(Tap::Choose(other.into())).is_empty());
        }
        b.update(&path, 200, json!({"v":1,"status":"accepted","clientMessageId":id,"sequence":9}));
        assert_eq!(b.draft().unwrap().queued.len(), 1);
        assert!(b.typed() == "unfinished");
        assert!(b.visible_offers(millis()).tip.is_none());
        b.draft_mut().unwrap().queued.clear();
        assert!(b.tap_offer(Tap::Choose("a".into())).is_empty());
        assert!(b.tap_offer(Tap::Choose("b".into())).is_empty());
    }

    #[test]
    fn ambiguous_result_only_retries_original_value_and_id() {
        let mut b = open();
        let (path, id) = choose(&mut b);
        b.update(&path, 0, Value::Null);
        assert!(b.tap_offer(Tap::Choose("b".into())).is_empty());
        let (other, retry) = choose(&mut b);
        assert!(other != path && retry == id);
        b.update(&other, 429, Value::Null);
        let (other, retry) = choose(&mut b);
        assert!(retry == id);
        b.cache.front_mut().unwrap().chat.messages.push(Message {
            from: "owner".into(),
            client_id: id.as_str().map(str::to_owned),
            ..Message::default()
        });
        b.update(&other, 0, Value::Null);
        assert!(b.draft().unwrap().queued.is_empty());
        assert!(b.visible_offers(millis()).chips.is_empty());
    }

    #[test]
    fn clicks_recheck_expiry_and_turn_and_tips_are_local() {
        let mut b = open();
        assert!(b.tap_offer(Tap::Show("tip".into())).iter().all(|e| !matches!(e, Effect::Post(..))));
        assert!(b.visible_offers(millis()).tip.is_none());
        assert_eq!(b.visible_offers(millis()).chips.len(), 2);
        let end = b.cache[0].chat.messages[1].expires_at.unwrap();
        assert!(b.visible_offers(end).chips.is_empty());
        b.cache[0].chat.messages[1].expires_at = Some(millis());
        assert!(b.tap_offer(Tap::Choose("a".into())).is_empty());
        b.cache[0].chat.messages.push(Message {
            kind: "text".into(),
            turn_id: Some("next".into()),
            ..Message::default()
        });
        assert!(b.tap_offer(Tap::Choose("b".into())).is_empty());
    }
}
