#[path = "upload.rs"]
mod upload;
pub(super) use upload::Attachment;

use super::{Action, Area, Bots, Conversation, Editor, Effect, Focus, Input, Message, Value, draw::label};
use crate::paint::*;
use serde_json::json;
use std::io::Read;

const LIMIT: usize = 16_000;

// Match quoteReply's UTF-16 budget without splitting a surrogate pair.
fn quote(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let mut body = String::new();
    let mut units = 0;
    for ch in text.chars() {
        units += ch.len_utf16();
        if units > 280 {
            if units - ch.len_utf16() == 280 {
                body.pop();
            }
            body.truncate(body.trim_end().len());
            body.push('…');
            break;
        }
        body.push(ch);
    }
    let mut prefix = String::new();
    for line in body.lines() {
        prefix.push('>');
        if !line.trim().is_empty() {
            prefix.push(' ');
            prefix.push_str(line);
        }
        prefix.push('\n');
    }
    prefix.push('\n');
    Some(prefix)
}

#[derive(Default)]
pub(super) struct Draft {
    pub offers: super::offers::Offers,
    pub editor: Editor,
    pub pending: Option<String>,
    client_id: Option<String>,
    pub uncertain: bool,
    waiting_for: Option<String>,
    pub queued: Vec<Message>,
    pub(super) error: Option<String>,
    reply: Option<String>,
    files: upload::Files,
    stop_id: Option<String>,
    stop_error: Option<&'static str>,
}

impl Draft {
    pub fn waiting(&self) -> bool {
        self.pending.is_some() || !self.queued.is_empty() || self.waiting_for.is_some()
    }

    pub fn has_reply(&self) -> bool {
        self.reply.is_some()
    }

    pub(super) fn locked(&self) -> bool {
        self.pending.is_some() || self.files.queued
    }

    fn edited(&mut self) {
        self.files.error = None;
        self.client_id = None;
        self.uncertain = false;
        self.error = None;
    }

    fn set_reply(&mut self, reply: Option<String>) {
        if !self.locked() && self.reply != reply {
            self.reply = reply;
            self.edited();
        }
    }

    fn message(&self) -> String {
        let mut text = self.reply.clone().unwrap_or_default();
        text.push_str(&self.editor.text);
        text
    }

    fn delivered(&mut self) {
        self.waiting_for = self.client_id.take();
        self.editor = Editor::default();
        self.reply = None;
        self.files = upload::Files::default();
        self.uncertain = false;
        self.error = None;
    }

    pub fn reconcile(&mut self, chat: &Conversation) {
        // A poll may establish delivery even if the POST response was lost.
        let matches =
            |id: &str| chat.messages.iter().position(|m| m.from == "owner" && m.client_id.as_deref() == Some(id));
        if self.client_id.as_deref().and_then(matches).is_some() {
            self.delivered();
            if self.stop_id.is_none() {
                self.pending = None;
            }
        }
        self.queued.retain(|m| m.client_id.as_deref().and_then(matches).is_none());
        if !chat.running {
            self.stop_error = None;
        }
        if let Some(i) = self.waiting_for.as_deref().and_then(matches)
            && chat.messages[i + 1..].iter().any(|m| m.from == "bot" && !m.streaming)
        {
            self.waiting_for = None;
        }
    }

    fn invalid(&self) -> Option<&'static str> {
        let prefix = self.reply.as_deref().unwrap_or_default();
        if self.editor.text.contains('\0') || prefix.contains('\0') {
            Some("Remove the NUL character to send")
        } else if self.editor.text.chars().count() + prefix.chars().count() > LIMIT {
            Some("Message exceeds 16,000 characters")
        } else {
            None
        }
    }

    fn ready(&self) -> bool {
        !self.locked()
            && !self.files.failed()
            && (!self.editor.text.trim().is_empty() || !self.files.empty())
            && self.invalid().is_none()
    }
}

pub(super) fn uuid() -> Option<String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom").ok()?.read_exact(&mut bytes).ok()?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = format!("{:032x}", u128::from_be_bytes(bytes));
    Some(format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]))
}

impl Bots {
    pub(crate) fn unsaved_for_restart(&self) -> bool {
        self.panels.iter().any(|panel| panel.editable())
            || self.drafts.values().any(|draft| {
                !draft.editor.text.is_empty() || !draft.files.empty() || draft.has_reply() || draft.locked()
            })
    }

    pub(super) fn draft(&self) -> Option<&Draft> {
        self.drafts.get(self.active.as_ref()?)
    }

    pub(super) fn draft_mut(&mut self) -> Option<&mut Draft> {
        Some(self.drafts.entry(self.current()?.id.clone()).or_default())
    }

    pub(super) fn enabled(&self) -> bool {
        self.roster.send
            && self.list_error.is_none()
            && self.chat_error.is_none()
            && self.current().is_some_and(|bot| !bot.stopped)
            && self.conversation().is_some()
    }

    pub(super) fn can_focus(&self) -> bool {
        !self.modal()
            && (!self.phone || self.picked.is_some())
            && (self.enabled() || self.draft().is_some_and(|d| !d.editor.text.is_empty() || !d.files.empty()))
    }

    pub(super) fn compose(&mut self, event: Input) -> Vec<Effect> {
        if !self.can_focus() {
            return self.focus(Focus::None);
        }
        let editable = self.enabled();
        let Some(draft) = self.draft_mut() else { return vec![] };
        let retry = draft.client_id.as_ref().map(|_| draft.editor.text.clone());
        let (changed, effects) = draft.editor.input(event, true, editable && !draft.locked());
        if changed && retry.as_ref() != Some(&draft.editor.text) {
            draft.edited();
        }
        effects
    }

    pub(super) fn reply(&mut self, index: usize) {
        if !self.enabled() {
            return;
        }
        let text = self.conversation().and_then(|c| c.chat.messages.get(index)?.text.as_deref());
        if let Some(prefix) = text.and_then(quote)
            && let Some(draft) = self.draft_mut()
        {
            draft.set_reply(Some(prefix));
        }
    }

    pub(super) fn clear_reply(&mut self) {
        if let Some(draft) = self.draft_mut() {
            draft.set_reply(None);
        }
    }

    pub(super) fn missing_model(&self) -> bool {
        self.current().and_then(|b| b.model.as_deref()).is_none_or(|model| model.trim().is_empty())
    }

    pub(super) fn stop(&mut self) -> Option<Effect> {
        if !self.roster.stop
            || self.modal()
            || (self.phone && self.picked.is_none())
            || !self.conversation()?.chat.running
            || self.list_error.is_some()
            || self.chat_error.is_some()
        {
            return None;
        }
        let bot = self.current()?.id.clone();
        let draft = self.draft_mut()?;
        if draft.locked() {
            return None;
        }
        let Some(id) = uuid() else {
            draft.stop_error = Some("Stop unavailable");
            return None;
        };
        let path = Self::tagged("/api/bots/native/stop");
        let payload = json!({ "bot": bot, "clientMessageId": id });
        draft.pending = Some(path.clone());
        draft.stop_id = Some(id);
        draft.stop_error = None;
        self.schedule();
        Some(Effect::Post(path, payload))
    }

    pub(super) fn send(&mut self) -> Option<Effect> {
        if !self.can_focus() || !self.enabled() || self.missing_model() || self.focus != Focus::Compose {
            return None;
        }
        self.send_draft(self.current()?.id.clone())
    }

    fn send_draft(&mut self, bot: String) -> Option<Effect> {
        let target = self.roster.find(&bot)?;
        if !self.roster.send || target.stopped || target.model.as_deref().is_none_or(|s| s.trim().is_empty()) {
            return None;
        }
        let draft = self.drafts.get_mut(&bot)?;
        if !draft.ready() {
            return None;
        }
        if draft.files.uploading() {
            draft.files.queued = true;
            return Some(Effect::Redraw);
        }
        if draft.client_id.is_none() {
            draft.client_id = uuid();
        }
        let Some(id) = &draft.client_id else {
            draft.error = Some("Could not create a message ID.".into());
            return None;
        };
        let path = Self::tagged("/api/bots/native/send");
        let mut payload = json!({ "bot": bot, "text": draft.message(), "clientMessageId": id });
        if !draft.files.empty() {
            payload["attachments"] = Value::Array(draft.files.attachments()?);
        }
        draft.pending = Some(path.clone());
        draft.error = None;
        if self.active.as_ref() == Some(&bot) {
            self.transcript.scroll.shift(i32::MAX);
            self.schedule();
        }
        Some(Effect::Post(path, payload))
    }

    pub(super) fn sent(&mut self, bot: String, status: u16, body: Value) -> Option<Effect> {
        let draft = self.drafts.get_mut(&bot)?;
        draft.pending.take()?;
        let stop_id = draft.stop_id.take();
        let receipt = stop_id.as_deref().or(draft.client_id.as_deref());
        let accepted = status == 200
            && body["v"] == 1
            && body["status"] == "accepted"
            && body["sequence"].is_u64()
            && receipt.is_some_and(|id| body["clientMessageId"] == id);
        if stop_id.is_some() {
            if status == 403 {
                self.roster.stop = false;
            }
            if accepted {
                draft.waiting_for = None;
            } else {
                draft.stop_error = Some("Stop unconfirmed");
            }
        } else if accepted {
            let mut text = draft.message();
            if text.trim().is_empty() {
                text = draft.files.names();
            }
            draft.delivered();
            draft.queued.push(Message {
                from: "owner".into(),
                text: Some(text),
                client_id: draft.waiting_for.clone(),
                ..Message::default()
            });
        } else {
            if status == 403 {
                self.roster.send = false;
            }
            let before_dispatch =
                matches!(status, 400 | 403 | 404 | 409 | 429) || (status == 502 && body["outcome"] == "not_dispatched");
            draft.uncertain |= !before_dispatch;
            if !draft.uncertain {
                draft.client_id = None;
            }
            draft.error = Some(if draft.uncertain {
                "Delivery unconfirmed. Retry safely.".into()
            } else {
                "Could not send. Try again.".into()
            });
        }
        if self.active.as_ref() == Some(&bot) {
            self.schedule();
            if accepted {
                return self.chat();
            }
        }
        None
    }

    pub(super) fn paint_composer(&mut self, c: &mut Canvas, area: Area) -> i32 {
        let Some(bot) = self.current() else { return area.y + area.h };
        let picker = self.selected.map(|i| (i, bot.name.clone()));
        let hue = MINT;
        let placeholder = format!("Message {}", bot.name);
        let enabled = self.enabled();
        let online = self.list_error.is_none() && self.chat_error.is_none();
        let running = self.conversation().is_some_and(|c| c.chat.running);
        let can_stop = running && online && self.roster.stop;
        let missing = self.missing_model();
        let hint = if !self.roster.send {
            "Replies are off on this hub"
        } else if bot.stopped {
            "Stopped"
        } else if !enabled {
            "Replies unavailable"
        } else {
            &placeholder
        };
        let pill = if self.phone { 56 } else { 62 };
        let bottom = area.y + area.h - if self.phone { 8 } else { 22 };
        let w = area.w;
        let x = area.x;
        if !enabled
            && !running
            && !self.draft().is_some_and(|d| !d.editor.text.is_empty() || !d.files.empty() || d.has_reply())
        {
            if self.conversation().is_none() || !online {
                return bottom;
            }
            let center = x + (w - c.measure(13, hint)) / 2;
            if bot.stopped && self.roster.send {
                super::face::stopped(c, center - 3, bottom - 11);
                c.text(center + 10, bottom - 6, 13, WARN, hint, w);
            } else {
                c.text(center, bottom - 6, 13, DIM, hint, w);
            }
            return bottom - 24;
        }
        let focus = self.focus == Focus::Compose;
        let draft = self.draft_mut().unwrap();
        let pending = draft.locked();
        let retry = draft.error.is_some();
        let ready = enabled && !missing && draft.ready();
        let warning = if draft.files.error.is_some() {
            draft.files.error
        } else if enabled && missing {
            Some("Model unavailable")
        } else if !enabled && draft.uncertain {
            Some("Delivery unconfirmed. Replies unavailable.")
        } else if !enabled {
            online.then_some(hint)
        } else {
            draft.stop_error.or_else(|| draft.invalid()).or(draft.error.as_deref())
        };
        let send_w = if retry { 60 } else { 44 };
        let mic = enabled && !running && w >= 240;
        let controls = send_w
            + if running {
                60
            } else if mic {
                36
            } else {
                0
            };
        let attach_w = if enabled { 38 } else { 0 };
        let text_w = w - 32 - controls - attach_w;
        let max_lines = if area.h < 360 { 2 } else { 4 };
        let lines = draft
            .editor
            .text
            .split('\n')
            .map(|s| 1 + c.measure(BODY, s) / text_w.max(1))
            .take(max_lines)
            .sum::<i32>()
            .min(max_lines as i32);
        let quote_h = if draft.has_reply() { ROW } else { 0 };
        let footer = if picker.is_some() { ROW } else { 0 };
        let files_h = if draft.files.empty() { 0 } else { 32 };
        let h = pill + 21 * (lines - 1) + quote_h + files_h + footer;
        let y = bottom - h;
        let field = Area { x: x + 12 + attach_w, y: y + quote_h + files_h + (pill - 21) / 2, w: text_w, h: 21 * lines };
        let edit = Area {
            x: x + attach_w,
            y: y + quote_h + files_h,
            w: w - controls - 12 - attach_w,
            h: h - quote_h - files_h - footer,
        };
        c.rounded(x, y, w, h, if h == pill { pill / 2 } else { 24 }, super::draw::floating());
        c.target(edit);
        if focus {
            c.outline(Area { x, y, w, h }, if h == pill { pill / 2 } else { 24 }, mix(PANEL, MINT, 0.6));
        }
        if draft.editor.text.is_empty() {
            label(c, field.x + 2, field.y + 16, 16, DIM, hint, text_w - 2);
        }
        draft.editor.body(c, field, focus);
        let mid = bottom - footer - pill / 2;
        let button = Area { x: x + w - send_w - (pill - 44) / 2, y: mid - 22, w: send_w, h: 44 };
        let (bx, by) = (button.x, mid - 16);
        let ink = if pending { DIM } else { BG };
        c.rounded(bx, button.y, send_w, 44, 22, WHITE);
        if ready {
            c.control(button, 22);
        }
        if pending && draft.stop_id.is_none() {
            for dx in [-6, 0, 6] {
                c.circle(bx + send_w / 2 + dx, mid, 1.5, ink);
            }
        } else if retry {
            c.text(bx + 12, mid + 5, 13, ink, "Retry", 40);
        } else {
            let cx = bx + 22;
            c.rect(cx - 1, mid - 7, 2, 16, ink);
            for dx in [-1, 0] {
                c.line(cx + dx, mid, &[(-7, -1), (0, -8), (7, -1)], ink);
            }
        }
        let mut top = y;
        if let Some(message) = warning {
            label(c, x + 4, y - 8, 12, WARN, message, w - 8);
            top -= 22;
        }
        if let Some(prefix) = &draft.reply {
            let close = Area { x: x + w - 34, y: y + 4, w: ROW, h: ROW };
            c.rect(x + 12, y + 10, 2, 16, hue);
            let preview = crate::markdown::plain_line(prefix);
            label(c, x + 22, y + 22, BODY, SUB, &preview, w - 62);
            c.icon(Icon::Close, close.x + 14, close.y + 14, 16, if pending { DIM } else { SUB });
            if !pending {
                self.button(c, close, Action::ClearReply);
            }
        }
        if enabled {
            let attach = Area { x: x + 7, y: by, w: 32, h: 32 };
            c.icon(Icon::Plus, attach.x + 18, mid, 21, if pending { DIM } else { WHITE });
            if !pending {
                self.button(c, attach, Action::Attachment(Attachment::Pick));
            }
        }
        if mic {
            let area = Area { x: bx - 41, y: by, w: 32, h: 32 };
            super::face::glyph(c, "mic", area.x + 16, mid, 20, WHITE);
            if c.target(area) != Feedback::Idle {
                let hint = "Hold Right Ctrl";
                c.rounded(bx - 124, y - 30, 116, 26, 6, EDGE);
                c.text(bx - 115, y - 13, 12, WHITE, hint, 105);
            }
            self.hits.push((area, Action::Compose));
        }
        if files_h > 0 {
            self.paint_files(c, Area { x: x + 9, y: y + quote_h + 8, w: w - 18, h: 24 }, hue);
        }
        if running {
            let stop = Area { x: bx - 60, y: by, w: 54, h: 32 };
            let active = can_stop && !pending;
            let ink = if active { hue } else { DIM };
            c.rounded(stop.x + 4, by + 12, 8, 8, 2, ink);
            c.text(stop.x + 17, by + 21, BODY, ink, "Stop", 37);
            if active {
                self.button(c, stop, Action::Stop);
            }
        }
        if let Some((index, name)) = picker {
            let picker = Area { x: x + 8, y: bottom - 30, w: (c.measure(12, &name) + 32).min(w / 2), h: 24 };
            self.button(c, picker, Action::Switch);
            label(c, picker.x + 7, bottom - 14, 12, SUB, &name, picker.w - 28);
            c.icon(Icon::Down, picker.x + picker.w - 12, bottom - 18, 16, SUB);
            if enabled && !pending {
                let reply = Area { x: x + w - 62, w: 54, ..picker };
                self.button(c, reply, Action::Reply(index));
                c.text(reply.x + 9, bottom - 14, BODY, hue, "Reply", 42);
            }
        }
        self.hits.push((edit, Action::Compose));
        if ready {
            self.hits.push((button, Action::Send));
        }
        top
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bots::{Bot, Loaded},
        ui::Screen,
    };

    fn open() -> Bots {
        let mut bots = Bots::default();
        bots.roster.bots.push(Bot {
            id: "a".into(),
            name: "Main".into(),
            model: Some("demo".into()),
            ..Bot::default()
        });
        bots.roster.send = true;
        bots.roster.stop = true;
        bots.active = Some("a".into());
        let chat = Conversation {
            bot: "a".into(),
            messages: vec![Message {
                from: "bot".into(),
                text: Some(" Done.\r\n\nTwo items ".into()),
                ..Message::default()
            }],
            ..Conversation::default()
        };
        bots.cache.push_front(Loaded { chat, at: 0 });
        bots.focus = Focus::Compose;
        bots
    }

    fn select(bots: &mut Bots, name: &str, size: u64) -> crate::ui::Upload {
        let file = crate::shell::SelectedFile::fixture(name, size);
        bots.input(Input::Drop(Ok(file)))
            .into_iter()
            .find_map(|e| match e {
                Effect::Upload(chunk) => Some(chunk),
                _ => None,
            })
            .unwrap()
    }

    #[test]
    fn queued_send_waits_for_all_chunks_and_retries_the_identical_receipt() {
        let mut bots = open();
        bots.focus = Focus::None;
        let mut chunk = select(&mut bots, "slides.pdf", 300 << 20);
        let small = select(&mut bots, "chart.PNG", 5);
        assert_eq!(small.body["type"], "image");
        assert_eq!(small.body["mimeType"], "image/png");
        assert!(matches!(bots.send(), Some(Effect::Redraw)));
        bots.input(Input::Text("late".into()));
        assert!(bots.typed().is_empty());
        let receipt = |chunk: &crate::ui::Upload, id: &str| {
            json!({"v":1, "attachment":{
                "type":chunk.body["type"],"id":id,"name":chunk.body["name"],
                "mimeType":chunk.body["mimeType"],"sizeBytes":chunk.body["sizeBytes"]
            }})
        };
        assert!(matches!(bots.update(&small.path, 200, receipt(&small, "pending-small")).as_slice(), [Effect::Redraw]));
        bots.visibility(false);
        assert!(bots.poll().is_empty() && bots.refresh().is_empty());
        for i in 0..300 {
            assert_eq!(chunk.offset, i * (1 << 20));
            assert_eq!(chunk.len, 1 << 20);
            assert_eq!(chunk.body["chunkBytes"], chunk.len);
            assert_eq!(chunk.body["offset"], chunk.offset);
            assert_eq!(chunk.body["name"], "slides.pdf");
            assert_eq!(chunk.body["bot"], "a");
            assert_eq!(chunk.body["upload"].as_str(), (i > 0).then_some("opaque"));
            if i == 299 {
                break;
            }
            let reply = json!({"v":1,"offset":chunk.offset+(1<<20),"upload":"opaque"});
            let mut updates = bots.update(&chunk.path, 200, reply.clone());
            assert!(bots.update(&chunk.path, 200, reply).is_empty());
            let Some(Effect::Upload(next)) = updates.pop() else { panic!() };
            chunk = next;
        }
        let last = receipt(&chunk, "pending-large");
        let Some(Effect::Post(path, send)) = bots.update(&chunk.path, 200, last).pop() else { panic!() };
        assert_eq!(send["text"], "");
        assert_eq!(send["attachments"][0]["id"], "pending-large");
        assert_eq!(send["attachments"][1]["id"], "pending-small");
        assert!(chunk.file.upgrade().is_none());
        bots.update(&path, 0, Value::Null);
        bots.visibility(true);
        let Some(Effect::Post(_, retry)) = bots.send() else { panic!() };
        assert_eq!(retry, send);
        bots.attachment(Attachment::Remove(0));
        assert_eq!(bots.draft().unwrap().files.attachments().unwrap().len(), 2);
        bots.sent(
            "a".into(),
            200,
            json!({"v":1,"status":"accepted","sequence":1,"clientMessageId":send["clientMessageId"]}),
        );
        assert!(bots.draft().unwrap().files.empty());
    }

    #[test]
    fn rejected_removed_and_failed_uploads_do_not_dispatch_or_read_paths_from_chat() {
        let mut bots = open();
        for size in [0, (300 << 20) + 1] {
            let file = crate::shell::SelectedFile::fixture("a.bin", size);
            assert!(!bots.input(Input::Drop(Ok(file))).iter().any(|e| matches!(e, Effect::Upload(_))));
            assert!(bots.draft().unwrap().files.error.is_some());
        }
        assert!(!bots.input(Input::Text("/etc/passwd".into())).iter().any(|e| matches!(e, Effect::Upload(_))));
        let first = select(&mut bots, "a.jpg", (50 << 20) + 1);
        assert_eq!(first.body["type"], "file");
        bots.send();
        bots.attachment(Attachment::Remove(0));
        assert!(first.file.upgrade().is_none());
        assert!(bots.update(&first.path, 200, json!({"v":1,"offset":1<<20,"upload":"opaque"})).is_empty());
        for (status, reply) in [(502, json!({"error":"untrusted"})), (200, json!({"v":1,"offset":1,"upload":"opaque"}))]
        {
            let chunk = select(&mut bots, "b.bin", (50 << 20) + 1);
            bots.send();
            assert!(matches!(bots.update(&chunk.path, status, reply).as_slice(), [Effect::Redraw]));
            assert!(bots.draft().unwrap().files.failed() && bots.send().is_none());
            bots.attachment(Attachment::Remove(0));
        }
        assert_eq!(bots.typed(), "/etc/passwd");
    }

    #[test]
    fn dictation_and_ime_commits_insert_at_the_multiline_caret() {
        let mut bots = open();
        bots.input(Input::Text("first".into()));
        bots.input(Input::Text("\n".into()));
        bots.input(Input::Text("λ!".into()));
        bots.input(Input::Left);
        let text = crate::dictation::spaced(bots.before_caret(), "тест".into());
        bots.input(Input::Text(text));
        bots.input(Input::Text("語".into()));
        assert_eq!(bots.typed(), "first\nλ тест語!");
        assert_eq!(bots.before_caret(), Some('語'));
        bots.input(Input::Shortcut('a'));
        assert_eq!(bots.before_caret(), None);
        bots.input(Input::Text("new".into()));
        assert_eq!(bots.typed(), "new");
    }

    #[test]
    fn stop_is_explicit_and_preserves_an_unconfirmed_send() {
        let mut bots = open();
        assert!(bots.stop().is_none());
        bots.cache[0].chat.running = true;
        bots.roster.stop = false;
        assert!(bots.stop().is_none());
        bots.roster.stop = true;
        assert!(!bots.input(Input::Enter).iter().any(|e| matches!(e, Effect::Post(..))));
        bots.input(Input::Text("follow up".into()));
        bots.roster.bots[0].model = None;
        assert!(bots.send().is_none());
        bots.roster.bots[0].model = Some("demo".into());
        let Some(Effect::Post(_, send)) = bots.send() else { panic!() };
        assert!(bots.stop().is_none());
        bots.sent("a".into(), 0, Value::Null);
        let Some(Effect::Post(path, stop)) = bots.stop() else { panic!() };
        assert!(path.starts_with("/api/bots/native/stop?"));
        assert_eq!(stop, json!({"bot":"a","clientMessageId":stop["clientMessageId"]}));
        assert_ne!(stop["clientMessageId"], send["clientMessageId"]);
        assert!(bots.send().is_none() && bots.stop().is_none());
        bots.sent("a".into(), 502, json!({"outcome":"unknown"}));
        let Some(Effect::Post(_, again)) = bots.stop() else { panic!() };
        assert_ne!(stop["clientMessageId"], again["clientMessageId"]);
        bots.sent(
            "a".into(),
            200,
            json!({"v":1,"status":"accepted","clientMessageId":again["clientMessageId"],"sequence":3}),
        );
        assert!(bots.draft().unwrap().uncertain);
        let Some(Effect::Post(_, retry)) = bots.send() else { panic!() };
        assert_eq!(retry, send);
    }

    #[test]
    fn changing_the_reply_retires_the_send_id_and_ack_queues_the_quote() {
        let mut bots = open();
        bots.reply(0);
        assert!(bots.send().is_none());
        bots.input(Input::Text("Thanks".into()));
        let Some(Effect::Post(_, first)) = bots.send() else { panic!() };
        assert_eq!(first["text"], "> Done.\n>\n> Two items\n\nThanks");
        bots.clear_reply();
        assert!(bots.draft().unwrap().has_reply());
        bots.sent("a".into(), 0, Value::Null);
        bots.clear_reply();
        assert!(!bots.draft().unwrap().has_reply());
        assert_eq!(bots.typed(), "Thanks");
        bots.reply(0);
        let Some(Effect::Post(_, second)) = bots.send() else { panic!() };
        assert_ne!(first["clientMessageId"], second["clientMessageId"]);
        bots.sent(
            "a".into(),
            200,
            json!({"v":1,"status":"accepted","clientMessageId":second["clientMessageId"],"sequence":1}),
        );
        let draft = bots.draft().unwrap();
        assert!(!draft.has_reply() && bots.typed().is_empty());
        assert_eq!(draft.queued[0].text.as_deref(), first["text"].as_str());
    }

    #[test]
    fn quote_is_bounded_and_counts_toward_the_message_limit() {
        assert_eq!(quote(&"x".repeat(400)), Some(format!("> {}…\n\n", "x".repeat(279))));
        assert_eq!(quote(&"🦊".repeat(150)), Some(format!("> {}…\n\n", "🦊".repeat(139))));
        let mut draft = Draft::default();
        draft.set_reply(quote("a"));
        draft.editor = Editor::new("λ".repeat(LIMIT - 5));
        assert!(draft.ready());
        draft.editor.input(Input::Text("x".into()), true, true);
        assert!(!draft.ready());
        draft.set_reply(quote("a\0b"));
        assert!(!draft.ready());
    }
}
