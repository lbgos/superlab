use super::*;
use serde::Deserialize;
use serde_json::json;

const CACHE: usize = 32;

#[derive(Deserialize)]
struct Window {
    v: u8,
    bot: String,
    revision: u64,
    snapshot: bool,
    since: Option<u64>,
    keep: Option<usize>,
    items: Vec<Value>,
    running: bool,
    #[serde(rename = "runId")]
    run_id: Option<String>,
    #[serde(default, rename = "forceStopAvailable")]
    force_stop_available: bool,
    sequence: u64,
    earlier: bool,
    cursor: Option<String>,
    roster: Option<Value>,
}

struct Change {
    window: Window,
    items: Vec<Message>,
    roster: Option<Roster>,
}

fn item(value: Value) -> Option<Message> {
    let kind = value["kind"].as_str()?;
    let id = value["id"].as_str()?;
    if !matches!(kind, "text" | "thinking" | "tool" | "image" | "file" | "html_render" | "card" | "chip") {
        // Unknown kinds still occupy a wire slot for the next keep.
        return Some(Message { id: id.into(), kind: kind.into(), ..Message::default() });
    }
    let mut item: Message = serde_json::from_value(value).ok()?;
    mask_step(&mut item);
    Some(item)
}

fn mask_step(item: &mut Message) {
    if matches!(item.kind.as_str(), "tool" | "thinking") {
        for field in [&mut item.label, &mut item.tool, &mut item.text].into_iter().flatten() {
            if let std::borrow::Cow::Owned(masked) = mask::credentials(field) {
                *field = masked;
            }
        }
    }
}

impl Change {
    fn parse(body: Value, bot: &str, old: Option<&Conversation>) -> Option<Self> {
        let mut window: Window = serde_json::from_value(body).ok()?;
        if window.v != 1 || window.bot != bot {
            return None;
        }
        if !window.snapshot {
            let old = old?;
            if old.revision == 0
                || window.since != Some(old.revision)
                || window.keep? > old.messages.len() - old.history
            {
                return None;
            }
        }
        let roster = match window.roster.take() {
            Some(body) => Some(Roster::parse(body)?),
            None => None,
        };
        let items = std::mem::take(&mut window.items).into_iter().map(item).collect::<Option<_>>()?;
        Some(Self { window, items, roster })
    }

    fn apply(self, chat: &mut Conversation) -> Option<Roster> {
        let w = self.window;
        if w.snapshot {
            chat.history = 0;
            chat.history_cursor = None;
            chat.messages = self.items;
        } else {
            chat.messages.truncate(chat.history + w.keep.unwrap_or_default());
            chat.messages.extend(self.items);
        }
        chat.bot = w.bot;
        chat.running = w.running;
        chat.run_id = w.run_id;
        chat.force_stop_available = w.force_stop_available;
        chat.sequence = w.sequence;
        chat.earlier = w.earlier;
        chat.cursor = w.cursor;
        chat.revision = w.revision;
        self.roster
    }
}

impl Bots {
    pub(super) fn list(&mut self) -> Effect {
        Self::request(&mut self.list_request, "/api/bots/native/roster")
    }

    pub(super) fn visible_bot(&self) -> Option<&str> {
        if self.phone && self.details {
            return None;
        }
        self.live_bot()
    }

    pub(super) fn live_bot(&self) -> Option<&str> {
        self.loaded?;
        if self.hidden
            || self.phone
                && (self.picked.is_none() || self.details && !self.destination().is_some_and(Destination::per_bot))
        {
            return None;
        }
        Some(&self.current()?.id)
    }

    fn live_path(&self, bot: &str) -> String {
        format!("/api/bots/native/live?bot={}&client={}", bot.replace(':', "%3A"), self.resume.client)
    }

    pub(super) fn chat(&mut self) -> Option<Effect> {
        self.poll_chat(false)
    }

    pub(super) fn poll_chat(&mut self, reactions: bool) -> Option<Effect> {
        let id = self.live_bot()?;
        let since = self.conversation().map_or(0, |c| c.chat.revision);
        let mut path = format!("{}&since={since}", self.live_path(id));
        if reactions {
            path.push_str("&reactions=true");
        }
        self.viewing = Some(id.to_owned());
        Some(Self::request(&mut self.chat_request, &path))
    }

    pub(super) fn older(&mut self) -> Option<Effect> {
        if self.chat_request.is_some() {
            return None;
        }
        let id = self.visible_bot()?.replace(':', "%3A");
        let cursor = self.conversation()?.chat.before()?;
        // Only explicit history paging uses the existing read-only route.
        let path = format!("/api/bots/conversation?bot={id}&before={cursor}");
        Some(Self::request(&mut self.chat_request, &path))
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.live_deadline()
            .into_iter()
            .chain(self.lookup.deadline())
            .chain(self.offer_deadline)
            .chain(self.visible_bot().filter(|_| !self.modal()).and_then(|_| self.transcript.cards.deadline()))
            .chain(self.transcript.media.deadline())
            .min()
    }

    fn live_deadline(&self) -> Option<Instant> {
        if self.list_request.is_some() || self.unconfigured {
            return None;
        }
        if self.live_bot() != self.viewing.as_deref() {
            return self.poll_at;
        }
        self.poll_at.filter(|_| self.chat_request.is_none())
    }

    pub fn poll(&mut self) -> Vec<Effect> {
        if self.hidden {
            return vec![];
        }
        if let Some(effect) = self.lookup.poll(&self.search.text) {
            return vec![effect];
        }
        if !self.modal()
            && let Some(bot) = self.active.as_deref()
            && let Some(effect) = self.transcript.cards.poll(bot)
        {
            self.hits.clear();
            return vec![effect];
        }
        if self.offer_deadline.is_some_and(|at| at <= Instant::now()) {
            self.offer_deadline = None;
            self.hits.clear();
            return vec![Effect::Redraw];
        }
        if let Some(bot) = self.active.as_deref()
            && let Some(effect) = self.transcript.media.poll(bot)
        {
            return vec![effect];
        }
        let mut cards = if self.modal() { vec![] } else { self.sync_cards() };
        if self.live_deadline().is_none_or(|at| at > Instant::now()) {
            return cards;
        }
        let mut effects = self.leave().into_iter().collect::<Vec<_>>();
        self.poll_outputs(&mut effects);
        effects.append(&mut cards);
        effects.push(if self.list_error.is_some() { self.list() } else { self.chat().unwrap_or_else(|| self.list()) });
        effects.extend(self.poll_panel());
        effects
    }

    pub(super) fn leave(&mut self) -> Option<Effect> {
        if self.viewing.as_deref() == self.live_bot() {
            return None;
        }
        self.transcript.reset_media();
        self.chat_request = None;
        let bot = self.viewing.take()?;
        Some(Effect::Post("/api/bots/native/left".into(), json!({"bot":bot,"client":self.resume.client})))
    }

    pub(super) fn schedule(&mut self) {
        let visible = self.live_bot();
        let ms = if self.list_error.is_some() {
            5000
        } else if self.viewing.as_deref() != visible {
            0
        } else if visible.is_none() {
            5000
        } else if self.conversation().is_some_and(|c| c.chat.running || c.chat.messages.iter().any(|m| m.streaming))
            || self.draft().is_some_and(Draft::waiting)
        {
            300
        } else {
            1000
        };
        self.poll_at = Some(Instant::now() + Duration::from_millis(ms));
    }

    fn roster(&mut self, roster: Roster) {
        self.loaded = Some(now());
        self.list_error = None;
        self.unconfigured = false;
        self.cache.retain(|e| roster.find(&e.chat.bot).is_some());
        self.previous.retain(|id| roster.find(id).is_some());
        self.roster = roster;
        self.filter();
    }

    pub(super) fn update_list(&mut self, status: u16, body: Value) -> Vec<Effect> {
        self.list_request = None;
        if status == 404 {
            let mut effects = self.hide_editor();
            effects.extend(self.lookup.close());
            *self = Self {
                resume: std::mem::take(&mut self.resume),
                unconfigured: true,
                drafts: std::mem::take(&mut self.drafts),
                ..Self::default()
            };
            effects.push(Effect::Focus(false));
            return effects;
        }
        let Some(roster) = (status == 200).then(|| Roster::parse(body)).flatten() else {
            self.list_error = Some(if status == 0 { "Server unreachable" } else { "Bots unavailable" });
            self.schedule();
            return vec![];
        };
        let entering = self.loaded.is_none();
        self.roster(roster);
        let mut effects = self.resolve(entering);
        if self.chat_request.is_none() && self.poll_at.is_some() {
            effects.extend(self.chat());
        }
        if self.prefetch_entry {
            self.prefetch_entry = false;
            self.warm = self
                .roster
                .bots
                .iter()
                .filter(|b| b.main || b.unread)
                .filter(|b| Some(b.id.as_str()) != self.live_bot())
                .take(CACHE - 1)
                .map(|b| b.id.clone())
                .collect();
            effects.extend(self.prefetch());
        }
        effects
    }

    fn prefetch(&mut self) -> Option<Effect> {
        while let Some(bot) = self.warm.pop_front() {
            if self.live_bot() == Some(&bot) || self.roster.find(&bot).is_none() {
                continue;
            }
            let path = Self::tagged(&format!("{}&prefetch=true", self.live_path(&bot)));
            self.prefetch_request = Some((path.clone(), bot));
            return Some(Effect::Get(path));
        }
        None
    }

    pub(super) fn prefetched(&mut self, status: u16, body: Value) -> Option<Effect> {
        let (_, bot) = self.prefetch_request.take()?;
        if status == 200
            && self.live_bot() != Some(&bot)
            && self.roster.find(&bot).is_some()
            && let Some(change) = Change::parse(body, &bot, None)
        {
            let mut chat = Conversation::default();
            change.apply(&mut chat);
            if let Some(draft) = self.drafts.get_mut(&bot) {
                draft.reconcile(&chat);
            }
            self.cache.retain(|c| c.chat.bot != bot);
            self.cache.truncate(CACHE - 1);
            let entry = Loaded { chat, at: now() };
            if Some(&bot) == self.active.as_ref() {
                self.transcript = Transcript::default();
                self.cache.push_front(entry);
            } else {
                self.cache.insert(self.cache.len().min(1), entry);
            }
        }
        self.prefetch()
    }

    pub(super) fn update_chat(&mut self, status: u16, body: Value) -> Vec<Effect> {
        let older = self.chat_request.take().is_some_and(|p| p.contains("&before="));
        if !older && status == 204 && self.conversation().is_some() {
            self.transcript.media.live();
            self.schedule();
            if self.transcript.target.is_some() {
                self.chat_error = None;
                return self.seek_message().into_iter().chain([Effect::Redraw]).collect();
            }
            if self.chat_error.take().is_none() {
                return vec![];
            }
            return vec![Effect::Redraw];
        }
        let mut effects = vec![Effect::Redraw];
        if status != 200 || self.merge(body, older).is_none() {
            self.transcript.target = None;
            self.chat_error = Some(match status {
                404 => "Bot unavailable",
                0 => "Server unreachable",
                200 => "Cannot display chat",
                _ => "Chat unavailable",
            });
            if status == 404 {
                self.cache.retain(|e| Some(&e.chat.bot) != self.active.as_ref());
                self.selected = None;
                self.transcript = Transcript::default();
                self.list_error = Some("Bot unavailable");
            }
        } else {
            if !older {
                self.transcript.media.live();
            }
            self.chat_error = None;
            effects.extend(self.seek_message());
            if !older {
                self.transcript.cards.changed = true;
            }
            if self.current().is_none() {
                effects.extend(self.resolve(false));
            }
        }
        self.schedule();
        effects
    }

    fn seek_message(&mut self) -> Option<Effect> {
        let target = self.transcript.target.as_ref()?;
        let chat = &self.conversation()?.chat;
        if target.position(chat).is_some() {
            return None;
        }
        if chat.before().is_none() || chat.history >= 2000 || self.transcript.pages >= 16 {
            self.transcript.target = None;
            self.chat_error = Some("Message unavailable");
            return None;
        }
        self.transcript.pages += 1;
        self.older()
    }

    fn merge(&mut self, body: Value, older: bool) -> Option<()> {
        let bot = self.active.as_deref()?;
        let old = self.conversation().map(|c| &c.chat);
        let selected = self.selected.and_then(|i| old?.messages.get(i)).map(|m| m.id.clone());
        let roster = if !older && old.is_none() && body.get("v").is_none() {
            // An unversioned conversation can seed a draft but has no live revision.
            let mut chat: Conversation = serde_json::from_value(body).ok()?;
            chat.messages.iter_mut().for_each(mask_step);
            if chat.bot != bot {
                return None;
            }
            self.cache.push_front(Loaded { chat, at: now() });
            self.cache.truncate(CACHE);
            None
        } else if older {
            let mut page: Conversation = serde_json::from_value(body).ok()?;
            page.messages.iter_mut().for_each(mask_step);
            if page.bot != bot {
                return None;
            }
            old?;
            let chat = &mut self.cache.front_mut()?.chat;
            self.transcript.changing(chat, true);
            chat.prepend(page);
            None
        } else {
            let change = Change::parse(body, bot, old)?;
            if old.is_none() {
                self.cache.push_front(Loaded { chat: Conversation::default(), at: now() });
                self.cache.truncate(CACHE);
            }
            let chat = &mut self.cache.front_mut()?.chat;
            self.transcript.changing(chat, false);
            change.apply(chat)
        };
        let cached = self.cache.front_mut()?;
        cached.at = now();
        let chat = &cached.chat;
        self.transcript.changed(chat);
        self.selected =
            selected.filter(|id| !id.is_empty()).and_then(|id| chat.messages.iter().position(|m| m.id == id));
        if let Some(draft) = self.drafts.get_mut(&chat.bot) {
            draft.reconcile(chat);
        }
        if let Some(roster) = roster {
            self.roster(roster);
            self.resume.remember(&self.roster.bots, self.last.as_deref());
        }
        Some(())
    }
}
