//! Native conversations use the shell's authenticated hub session.
mod actions;
mod bridge;
mod cards;
mod chat;
mod compose;
mod data;
mod details;
mod draw;
mod editor;
mod emoji;
mod face;
mod files;
mod live;
mod mask;
mod media;
mod memory;
mod menu;
mod models;
mod offers;
mod output;
mod panel;
mod previews;
mod resume;
mod roster;
mod schedule;
mod usage;

use crate::{
    notes::Editor,
    paint::Canvas,
    ui::{Area, Effect, Input, Screen},
};
use chat::Transcript;
use compose::Draft;
use data::*;
use panel::Destination;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone)]
enum Action {
    Card(cards::Tap),
    Preview(previews::Tap),
    Offer(offers::Tap),
    Output(usize),
    Media(files::Input),
    Search,
    Group(String),
    GroupMore(String),
    More(String),
    Menu(actions::Choice),
    Name,
    Switch,
    ToggleRoster,
    Settings,
    Clear,
    Pick(String),
    Found(usize),
    Back,
    Details,
    Panel(Destination),
    Refresh,
    Compose,
    Send,
    Stop,
    Reply(usize),
    ClearReply,
    Attachment(compose::Attachment),
    Latest,
    Timeline(chat::Input),
    Older,
    Message(usize),
    RemoveReaction(usize),
    Fact(String),
    Copy,
}

#[derive(Default)]
struct Scroll {
    y: i32,
    max: i32,
}

impl Scroll {
    fn shift(&mut self, delta: i32) {
        self.y = self.y.saturating_add(delta).clamp(0, self.max);
    }

    fn fit(&mut self, height: i32, viewport: i32) {
        self.max = (height - viewport).max(0);
        self.shift(0);
    }
}

#[derive(Default, PartialEq, Clone, Copy)]
enum Focus {
    #[default]
    None,
    Panel,
    Rename,
    Search,
    Compose,
}

fn tab_target<T: Copy + PartialEq>(fields: &[T], current: Option<T>, back: bool) -> Option<T> {
    let Some(i) = fields.iter().position(|f| Some(*f) == current) else {
        return if back { fields.last() } else { fields.first() }.copied();
    };
    let step = if back { fields.len() - 1 } else { 1 };
    Some(fields[(i + step) % fields.len()])
}

struct Loaded {
    chat: Conversation,
    at: i64,
}

enum PendingStop {
    FirstRoster,
    Thread(String),
}

#[derive(Default)]
pub struct Bots {
    flight: Option<cards::Flight>,
    entered: bool,
    hidden: bool,
    deferred_entry: Option<String>,
    resume: resume::Resume,
    roster: Roster,
    menu: Option<menu::Menu>,
    pending_action: Option<actions::Pending>,
    new_message: bool,
    pending_stop: Option<PendingStop>,
    viewing: Option<String>,
    prefetch_entry: bool,
    warm: VecDeque<String>,
    prefetch_request: Option<(String, String)>,
    loaded: Option<i64>,
    unconfigured: bool,
    list_error: Option<&'static str>,
    list_request: Option<String>,
    chat_request: Option<String>,
    poll_at: Option<Instant>,
    offer_deadline: Option<Instant>,
    chat_error: Option<&'static str>,
    picked: Option<String>,
    last: Option<String>,
    active: Option<String>,
    cache: VecDeque<Loaded>,
    transcript: Transcript,
    search: Editor,
    lookup: roster::MessageSearch,
    focus: Focus,
    highlighted: Option<usize>,
    drafts: HashMap<String, Draft>,
    previous: Vec<String>,
    rows: Vec<usize>,
    list_scroll: Scroll,
    reveal_pick: bool,
    details: bool,
    panels: Vec<panel::Frame>,
    pending_panel: Option<Destination>,
    panel_area: Option<Area>,
    detail_scroll: Scroll,
    selected: Option<usize>,
    fact: Option<String>,
    hits: Vec<(Area, Action)>,
    hover: Option<(i32, i32)>,
    roster_area: Option<Area>,
    roster_hidden: bool,
    phone: bool,
}

impl Bots {
    pub fn unread_count(&self) -> usize {
        self.roster.bots.iter().filter(|b| b.unread).count()
    }

    pub fn back(&mut self) -> Option<Vec<Effect>> {
        if self.transcript.media.viewer.is_some() {
            return Some(self.act(Action::Media(files::Input::Close)));
        }
        if self.menu.is_some() {
            return Some(self.dismiss_menu());
        }
        if self.details {
            return Some(self.pop_panels(self.panels.len() - 1));
        }
        if self.transcript.cards.focused() {
            return Some(self.card_input(Input::Blur));
        }
        (if self.phone { self.picked.is_some() } else { !self.previous.is_empty() }).then(|| self.act(Action::Back))
    }

    fn modal(&self) -> bool {
        self.details
    }

    fn focus(&mut self, target: Focus) -> Vec<Effect> {
        if target == self.focus {
            return vec![];
        }
        let mut effects = vec![];
        if self.focus == Focus::Search {
            effects.extend(self.lookup.close());
        } else if target == Focus::Search {
            effects.extend(self.lookup.change(&self.search.text, &self.resume.client));
        }
        if target == Focus::Search {
            self.roster_hidden = false;
        }
        self.focus = target;
        self.highlighted = None;
        self.selected = None;
        effects.push(Effect::Focus(target != Focus::None));
        effects
    }

    fn hit_index(&self, (x, y): (i32, i32)) -> Option<usize> {
        // Footer controls overlap the edge of the editor's hit area.
        let mut editor = None;
        for (index, (area, action)) in self.hits.iter().enumerate().rev() {
            if area.contains(x, y) {
                if !matches!(action, Action::Compose) {
                    return Some(index);
                }
                editor = Some(index);
            }
        }
        editor
    }

    fn current(&self) -> Option<&Bot> {
        self.roster.find(self.active.as_deref()?)
    }

    fn conversation(&self) -> Option<&Loaded> {
        self.cache.front().filter(|c| Some(&c.chat.bot) == self.active.as_ref())
    }

    // The shell returns the path as the request identity. A fresh tag also
    // separates retries of the same logical message.
    fn tagged(path: &str) -> String {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let sep = if path.contains('?') { '&' } else { '?' };
        format!("{path}{sep}request={}", NEXT.fetch_add(1, Ordering::Relaxed))
    }

    fn request(slot: &mut Option<String>, path: &str) -> Effect {
        let path = Self::tagged(path);
        *slot = Some(path.clone());
        Effect::Get(path)
    }

    fn roster_activity<'a>(&'a self, bot: &'a Bot) -> roster::Activity<'a> {
        let chat = self.cache.iter().find(|e| e.chat.bot == bot.id).map(|e| &e.chat);
        let latest = chat.and_then(|c| c.messages.last());
        let active = self.active.as_ref() == Some(&bot.id);
        let running = match bot.state.as_str() {
            "typing" => Some(roster::Run::Typing),
            "working" => Some(roster::Run::Working),
            _ if active && latest.is_some_and(|m| m.streaming && m.kind == "text") => Some(roster::Run::Typing),
            _ if active && chat.is_some_and(|c| c.running) => Some(roster::Run::Working),
            _ => None,
        };
        roster::Activity {
            at: latest.and_then(|m| time(&m.at)).max(time(&bot.notified_at)),
            preview: bot.preview.as_deref().or_else(|| latest?.text.as_deref()),
            draft: self.drafts.get(&bot.id).is_some_and(|d| !d.editor.text.is_empty()),
            running,
        }
    }

    fn resolve(&mut self, entering: bool) -> Vec<Effect> {
        let id = self.picked.clone().or_else(|| {
            self.last
                .as_deref()
                .and_then(|id| self.roster.find(id))
                .or_else(|| self.roster.bots.first())
                .map(|b| b.id.clone())
        });
        if matches!(self.pending_stop, Some(PendingStop::FirstRoster)) {
            self.pending_stop = id.clone().map(PendingStop::Thread);
        }
        if self.new_message
            || self.pending_stop.is_some()
            || self.pending_panel.is_some()
            || self.phone && entering && self.focus != Focus::Search
        {
            self.picked = id.clone();
        }
        let mut effects = vec![];
        if self.details
            && (self.active != id || (self.current().is_none() && self.destination().is_some_and(Destination::per_bot)))
        {
            if let Some(effects) = self.guard_editor() {
                return effects;
            }
            effects.extend(self.hide_editor());
            self.panels.clear();
            self.details = false;
            effects.extend(self.focus(Focus::None));
        }
        if self.active != id {
            self.active = id;
            self.chat_request = None;
            self.chat_error = None;
            self.fact = None;
            self.selected = None;
            self.transcript = Transcript::default();
        }
        if let Some(bot) = self.current() {
            let id = bot.id.clone();
            if let Some(i) = self.cache.iter().position(|entry| entry.chat.bot == id)
                && i > 0
            {
                let entry = self.cache.remove(i).unwrap();
                self.cache.push_front(entry);
            }
            self.last = Some(id);
        }
        if self.loaded.is_some() {
            self.resume.remember(&self.roster.bots, self.last.as_deref());
        }
        if let Some(dest) = self.pending_panel.take() {
            effects.extend(self.leave());
            if self.chat_request.is_none() {
                effects.extend(self.chat());
            }
            effects.extend(self.open_panel(dest));
        }
        // Paint a cached switch before queueing either presence or timeline I/O.
        if self.conversation().is_some() && self.live_bot().is_some() && self.live_bot() != self.viewing.as_deref() {
            self.poll_at = None;
            return effects;
        }
        effects.extend(self.leave());
        if self.viewing.is_none() && self.conversation().is_none() && self.list_request.is_none() {
            effects.extend(self.chat());
        }
        self.schedule();
        effects
    }

    fn filter(&mut self) {
        self.rows = self.roster.matches(&self.search.text);
        self.lookup.results.retain(|h| self.roster.find(&h.thread_id).is_some());
        self.highlighted = self.highlighted.filter(|&i| i < self.rows.len());
    }

    fn copy(&self) -> Option<Effect> {
        if let Some(s) = self.transcript.selected_text() {
            return Some(Effect::Copy(s));
        }
        if let Some(s) = &self.fact {
            return Some(Effect::Copy(s.clone()));
        }
        self.transcript.message_text(self.selected?).map(|text| Effect::Copy(text.into()))
    }

    fn act(&mut self, action: Action) -> Vec<Effect> {
        if let Action::Found(i) = action {
            let Some(hit) = self.lookup.results.get(i).cloned() else { return vec![] };
            let effects = self.act(Action::Pick(hit.thread_id.clone()));
            if self.search.text.is_empty() && self.active.as_ref() == Some(&hit.thread_id) {
                self.transcript.target = Some(hit);
                self.transcript.pages = 0;
            }
            return effects;
        }
        if matches!(&action, Action::Pick(id) if Some(id) != self.active.as_ref())
            && let Some(effects) = self.guard_editor()
        {
            return effects;
        }
        if !matches!(action, Action::Card(_)) && self.transcript.cards.focused() {
            let mut effects = self.card_input(Input::Blur);
            effects.extend(self.act(action));
            return effects;
        }
        match action {
            Action::Panel(dest) if self.phone && self.picked.is_none() && dest.per_bot() => {
                let Some(id) = self.active.clone() else {
                    return vec![];
                };
                let mut effects = self.act(Action::Pick(id));
                effects.extend(self.open_panel(dest));
                return effects;
            }
            Action::Panel(dest) => return self.open_panel(dest),
            Action::Settings => return vec![Effect::Navigate("#/settings".into())],
            Action::Details if self.details => return self.pop_panels(0),
            Action::Details => return self.open_panel(Destination::Details),
            Action::Back if self.details => return self.pop_panels(self.panels.len() - 1),
            _ => (),
        }
        if matches!(action, Action::Pick(_) | Action::Back | Action::Switch | Action::Stop) {
            self.pending_stop = None;
            self.pending_panel = None;
        }
        let searching = self.focus == Focus::Search || !self.search.text.is_empty();
        let mut effects = vec![];
        if self.focus == Focus::Panel {
            effects.extend(self.panel_event(|s| s.input(Input::Blur)));
        }
        effects.extend(self.focus(match action {
            Action::Search | Action::Switch => Focus::Search,
            Action::Compose | Action::Send | Action::Reply(_) | Action::ClearReply if self.can_focus() => {
                Focus::Compose
            }
            Action::Attachment(_) if self.can_focus() => Focus::Compose,
            Action::Latest | Action::Stop | Action::Timeline(_) | Action::Output(_) | Action::Offer(_) => self.focus,
            _ => Focus::None,
        }));
        self.hits.clear();
        self.highlighted = None;
        if !matches!(action, Action::Fact(_) | Action::Copy) {
            self.fact = None;
        }
        if matches!(action, Action::Fact(_)) {
            self.selected = None;
        }
        match action {
            Action::Search | Action::More(_) | Action::GroupMore(_) | Action::Menu(_) | Action::Name => (),
            Action::ToggleRoster => self.roster_hidden = !self.roster_hidden,
            Action::Group(name) => self.resume.toggle(&name),
            Action::Switch => {
                if self.phone && self.picked.take().is_some() {
                    effects.extend(self.resolve(false));
                }
                if !self.search.text.is_empty() {
                    self.search.input(Input::Shortcut('a'), false, false);
                }
            }
            Action::Compose => (),
            Action::Clear => {
                self.search = Editor::default();
                self.list_scroll.y = 0;
                self.filter();
            }
            Action::Pick(id) => {
                if self.roster.find(&id).is_none() {
                    return effects;
                }
                if !self.phone
                    && let Some(bot) = self.current().filter(|bot| bot.id != id)
                {
                    self.previous.push(bot.id.clone());
                    if self.previous.len() > 32 {
                        self.previous.remove(0);
                    }
                }
                if searching {
                    self.search = Editor::default();
                    self.filter();
                    self.list_scroll.y = 0;
                    self.reveal_pick = true;
                    if !self.resume.pinned.contains(&id) && self.roster.find(&id).is_some_and(|b| !b.main) {
                        let group = self.resume.groups.get(&id).cloned().unwrap_or_default();
                        if !self.resume.expanded(&group) {
                            self.resume.toggle(&group);
                        }
                    }
                }
                self.selected = None;
                self.picked = Some(id);
                effects.extend(self.resolve(false));
            }
            Action::Back => {
                self.picked = if self.phone { None } else { self.previous.pop() };
                effects.extend(self.resolve(false));
                self.selected = None;
                self.fact = None;
            }
            Action::Details | Action::Settings | Action::Panel(_) | Action::Found(_) => unreachable!(),
            Action::Refresh => effects.extend(self.refresh()),
            Action::Older => effects.extend(self.older()),
            Action::Send => effects.extend(self.send()),
            Action::Stop => effects.extend(self.stop()),
            Action::Reply(i) => self.reply(i),
            Action::ClearReply => self.clear_reply(),
            Action::Attachment(action) => effects.extend(self.attachment(action)),
            Action::Latest => {
                self.transcript.target = None;
                self.transcript.scroll.shift(i32::MAX);
            }
            Action::Timeline(input) => effects.extend(self.timeline_input(input)),
            Action::Card(tap) => effects.extend(self.card_tap(tap)),
            Action::Preview(tap) => effects.extend(self.transcript.cards.previews.tap(tap)),
            Action::Output(slot) => self.expand_output(slot),
            Action::Offer(tap) => effects.extend(self.tap_offer(tap)),
            Action::Media(media) => {
                if let Some(bot) = &self.active {
                    effects.extend(files::input(&mut self.transcript.media, bot, media));
                }
            }
            Action::RemoveReaction(i) => {
                if let Some(m) = self.conversation().and_then(|chat| chat.chat.messages.get(i))
                    && m.reaction.is_some()
                    && let Some(id) = m.message_id.clone()
                    && let Some(bot) = self.active.clone()
                {
                    effects.extend(self.dispatch(bot, actions::Choice::React(None), None, Some(&id)));
                }
            }
            Action::Message(i) => self.selected = (self.selected != Some(i)).then_some(i),
            Action::Fact(text) => self.fact = (self.fact.as_ref() != Some(&text)).then_some(text),
            Action::Copy => effects.extend(self.copy()),
        }
        effects.push(Effect::Redraw);
        effects
    }

    fn scroll(&mut self, delta: i32, pointer: bool) {
        let list = self
            .roster_area
            .is_some_and(|a| self.phone || pointer && self.hover.is_some_and(|(x, y)| a.contains(x, y)));
        if self.modal() {
            self.detail_scroll.shift(delta)
        } else if list {
            self.list_scroll.shift(delta)
        } else if pointer
            && self.hover.and_then(|p| self.hit_index(p)).is_some_and(|i| matches!(self.hits[i].1, Action::Compose))
            && let Some(draft) = self.draft_mut()
        {
            draft.editor.scroll = draft.editor.scroll.saturating_add(delta);
        } else {
            self.transcript.target = None;
            self.transcript.scroll.shift(delta)
        }
    }
}

impl Bots {
    fn receive(&mut self, path: &str, status: u16, mut body: Value) -> Vec<Effect> {
        if let Some(effects) = self.lookup.receive(path, status, &mut body, &self.roster) {
            self.hits.clear();
            if status == 401 {
                *self = Self::default();
                return vec![Effect::Focus(false), Effect::Logout, Effect::Redraw];
            }
            return effects;
        }
        if let Some(effects) = self.panel_update(path, status, &mut body) {
            return effects;
        }
        if status == 401 && path.starts_with("/api/bots/native/media?") {
            *self = Self::default();
            return vec![Effect::Focus(false), Effect::Logout, Effect::Redraw];
        }
        if path.starts_with("/api/bots/native/media?") {
            return self.transcript.media.update(path, status, body);
        }
        if let Some(effects) = self.output_update(path, status, &mut body) {
            return effects;
        }
        if self.pending_action.as_ref().is_some_and(|a| a.path == path) {
            return self.action_result(status, body);
        }
        let send = self.drafts.iter().find(|(_, d)| d.pending.as_deref() == Some(path)).map(|(id, _)| id.clone());
        let prefetch = self.prefetch_request.as_ref().is_some_and(|(p, _)| p == path);
        let list = self.list_request.as_deref() == Some(path);
        if !list && !prefetch && self.chat_request.as_deref() != Some(path) && send.is_none() {
            return vec![];
        }
        if status == 401 || (status == 403 && send.is_none()) {
            *self = Self::default();
            return vec![Effect::Focus(false), Effect::Logout, Effect::Redraw];
        }
        if prefetch {
            return self.prefetched(status, body).into_iter().collect();
        }
        let before = self.active.clone();
        let mut effects = if let Some(id) = send {
            let mut effects = vec![Effect::Redraw];
            if !self.offer_sent(&id, status, &body) {
                effects.extend(self.sent(id, status, body));
            }
            effects
        } else if list {
            let mut effects = self.update_list(status, body);
            if self.list_error.is_some() || self.current().is_none() || !self.roster.stop {
                self.pending_stop = None;
            }
            effects.push(Effect::Redraw);
            effects
        } else {
            let mut effects = self.update_chat(status, body);
            if let Some(PendingStop::Thread(target)) = self.pending_stop.take()
                && self.chat_error.is_none()
                && self.active.as_ref() == Some(&target)
                && self.conversation().is_some_and(|c| c.chat.bot == target)
            {
                effects.extend(self.stop());
            }
            effects
        };
        if self.focus == Focus::Compose && (self.active != before || !self.can_focus()) {
            effects.extend(self.focus(Focus::None));
        }
        effects.extend(self.focus_new_message());
        if !effects.is_empty() {
            self.hits.clear();
        }
        effects
    }
}

impl Screen for Bots {
    fn popup_open(&self) -> bool {
        self.modal() || self.menu.is_some() || self.transcript.media.viewer.is_some()
    }

    fn before_caret(&self) -> Option<char> {
        if self.transcript.cards.focused() {
            return None;
        }
        match self.focus {
            Focus::Panel => self.panel_screen()?.before_caret(),
            Focus::Rename => self.menu_caret(),
            Focus::Search => self.search.before_caret(),
            Focus::Compose => self.draft()?.editor.before_caret(),
            Focus::None => None,
        }
    }

    fn drop_target(&self) -> Option<&str> {
        if self.focus == Focus::Panel { None } else { self.attachment_target() }
    }

    fn visibility(&mut self, shown: bool) -> Vec<Effect> {
        if shown && !self.hidden && !self.entered {
            return self.enter("");
        }
        if self.hidden != shown {
            return vec![];
        }
        self.hidden = !shown;
        self.transcript.selection.clear();
        if !shown {
            let mut effects = self.hide_editor();
            effects.extend(self.lookup.close());
            self.transcript.target = None;
            self.list_request = None;
            self.prefetch_request = None;
            self.pending_stop = None;
            self.transcript.reset_cards();
            effects.extend(self.leave());
            self.hits.clear();
            return effects;
        }
        if let Some(query) = self.deferred_entry.take() {
            return self.enter(&query);
        }
        let mut effects = vec![self.list()];
        if self.focus == Focus::Search {
            effects.extend(self.lookup.change(&self.search.text, &self.resume.client));
        }
        effects.extend(self.chat());
        effects.extend(self.reveal_editor());
        effects
    }

    fn enter(&mut self, query: &str) -> Vec<Effect> {
        self.entered = true;
        if self.hidden {
            self.deferred_entry = Some(query.to_owned());
            return vec![];
        }
        if let Some(mut effects) = self.guard_editor() {
            if self.viewing.is_none() {
                effects.extend(self.chat());
                effects.extend(self.reveal_editor());
            }
            return effects;
        }
        let mut effects = self.hide_editor();
        effects.extend(self.lookup.close());
        self.transcript.target = None;
        self.transcript.reset_media();
        self.offer_deadline = None;
        if self.loaded.is_none() {
            if self.resume.client.is_empty() {
                self.resume = resume::Resume::load();
            }
            self.unconfigured = false;
            self.last = self.resume.last.clone();
            self.roster.bots = self.resume.skeleton();
        }
        self.menu = None;
        let query = query.trim_start_matches('?');
        self.new_message = query == "action=new-message";
        let stopping = actions::take_stop(query);
        self.pending_panel = Destination::requested(query);
        self.picked = if stopping {
            self.active.clone().or_else(|| self.last.clone())
        } else if self.new_message || self.pending_panel.is_some() {
            self.active.clone()
        } else {
            requested(query)
        };
        self.pending_stop = stopping.then(|| self.picked.clone().map_or(PendingStop::FirstRoster, PendingStop::Thread));
        self.previous.clear();
        self.focus = Focus::None;
        self.details = false;
        self.panels.clear();
        self.fact = None;
        self.selected = None;
        self.search = Editor::default();
        self.highlighted = None;
        self.list_scroll.y = 0;
        self.filter();
        self.hits.clear();
        self.chat_request = None;
        self.prefetch_entry = true;
        self.warm.clear();
        self.prefetch_request = None;
        self.poll_at = None;
        effects.extend([self.list(), Effect::Focus(false)]);
        if self.loaded.is_some() {
            effects.extend(self.resolve(true));
            if let Some(PendingStop::Thread(target)) = &self.pending_stop
                && self.active.as_ref() == Some(target)
                && let Some(stop) = self.stop()
            {
                self.pending_stop = None;
                effects.push(stop);
            }
            effects.extend(self.focus_new_message());
        }
        effects
    }

    fn refresh(&mut self) -> Vec<Effect> {
        if self.hidden {
            return vec![];
        }
        self.transcript.cards.refresh();
        if self.unconfigured {
            return self.enter("");
        }
        self.chat_request = None;
        let mut effects = vec![self.list()];
        effects.extend(self.panel_event(|s| s.refresh()));
        effects
    }

    fn update(&mut self, path: &str, status: u16, mut body: Value) -> Vec<Effect> {
        // Only an owner action already in progress may dispatch another step while hidden.
        let mut effects = if path.starts_with("/api/bots/native/upload?") {
            self.uploaded(path, status, body)
        } else if let Some(effects) = self.card_update(path, status, &mut body) {
            effects
        } else {
            let effects = self.receive(path, status, body);
            return if self.hidden { vec![] } else { effects };
        };
        if self.hidden {
            effects.retain(|e| matches!(e, Effect::Upload(_) | Effect::Post(..)));
        }
        effects
    }

    fn input(&mut self, event: Input) -> Vec<Effect> {
        if self.hidden {
            return vec![];
        }
        if matches!(event, Input::Blur) {
            self.transcript.selection.release();
        }
        if self.transcript.media.viewer.is_some() {
            return if matches!(event, Input::Escape) { self.act(Action::Media(files::Input::Close)) } else { vec![] };
        }
        if !matches!(event, Input::Hover(..)) {
            self.new_message = false;
        }
        if self.menu.is_some() {
            return self.menu_input(event);
        }
        if matches!(event, Input::Escape) && self.transcript.selection.active() {
            self.selected = None;
            self.transcript.selection.clear();
            return vec![Effect::Redraw];
        }
        if let Some(effects) = self.panel_input(&event) {
            return effects;
        }
        if matches!(event, Input::Tab | Input::BackTab) && !self.modal() {
            return self.tab_chat(matches!(event, Input::BackTab));
        }
        if self.transcript.cards.focused() && !matches!(event, Input::Hover(..) | Input::Scroll(_)) {
            return self.card_input(event);
        }
        let search = self.focus == Focus::Search;
        let compose = self.focus == Focus::Compose;
        match event {
            Input::Drop(file) => return self.attach(file),
            Input::Hover(x, y) => {
                self.hover = Some((x, y));
                if self.transcript.selection.drag(x, y) {
                    return vec![Effect::Redraw];
                }
                return vec![];
            }
            Input::Scroll(delta) => self.scroll(delta, true),
            Input::Blur => {
                self.hover = None;
                let mut effects = self.focus(Focus::None);
                effects.push(Effect::Redraw);
                return effects;
            }
            Input::Escape if self.pending_panel.take().is_some() => return vec![],
            Input::Escape if self.selected.is_some() => self.selected = None,
            Input::Escape if compose && self.draft().is_some_and(Draft::has_reply) => {
                return self.act(Action::ClearReply);
            }
            Input::Escape if search || !self.search.text.is_empty() => return self.act(Action::Clear),
            Input::Escape if compose => return self.input(Input::Blur),
            Input::Escape => return self.back().unwrap_or_default(),
            Input::Shortcut('i' | 'I') if self.current().is_some() && (!self.phone || self.picked.is_some()) => {
                return self.act(Action::Details);
            }
            Input::Shortcut('f' | 'F') if !self.modal() && !self.unconfigured => {
                return self.act(Action::Switch);
            }
            Input::Enter if search => {
                if let Some(&i) = self.rows.get(self.highlighted.unwrap_or_default()) {
                    return self.act(Action::Pick(self.roster.bots[i].id.clone()));
                }
            }
            Input::Enter if compose => return self.act(Action::Send),
            Input::Enter if self.transcript.selection.active() => {
                if let Some((a, _)) = self
                    .hits
                    .iter()
                    .find(|(_, action)| matches!(action,Action::Message(i) if self.transcript.includes(*i)))
                {
                    return self.open_menu(a.x + 1, a.y + 1);
                }
            }
            Input::Enter if self.can_focus() => return self.act(Action::Compose),
            Input::Down | Input::Up | Input::Home | Input::End
                if search
                    && !self.rows.is_empty()
                    && (self.highlighted.is_some() || matches!(event, Input::Down | Input::Up)) =>
            {
                let last = self.rows.len() - 1;
                self.highlighted = match event {
                    Input::Up => self.highlighted.and_then(|i| i.checked_sub(1)),
                    Input::Home => Some(0),
                    Input::End => Some(last),
                    _ => Some(self.highlighted.map_or(0, |i| (i + 1).min(last))),
                };
                if let (Some(i), Some(area)) = (self.highlighted, self.roster_area) {
                    let height = self.row_height();
                    let top = i as i32 * height;
                    let bottom = top + height - area.h + 144;
                    self.list_scroll.y = self.list_scroll.y.clamp(bottom.min(top), top);
                }
            }
            _ if search => {
                let (changed, mut effects) = self.search.input(event, false, true);
                if changed {
                    self.hits.clear();
                    effects.extend(self.lookup.change(&self.search.text, &self.resume.client));
                    self.highlighted = None;
                    self.filter();
                    self.list_scroll.y = 0;
                }
                return effects;
            }
            _ if compose => return self.compose(event),
            Input::Shortcut('c' | 'C') => return self.copy().into_iter().collect(),
            Input::Home => self.scroll(i32::MIN, false),
            Input::End => self.scroll(i32::MAX, false),
            Input::Down => self.scroll(48, false),
            Input::Up => self.scroll(-48, false),
            _ => return vec![],
        }
        vec![Effect::Redraw]
    }

    fn release(&mut self, x: i32, y: i32) -> Vec<Effect> {
        let changed = self.transcript.selection.drag(x, y);
        self.transcript.selection.release();
        if changed { vec![Effect::Redraw] } else { vec![] }
    }

    fn secondary_click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        self.transcript.selection.release();
        if self.menu.is_none() && self.in_panel(x, y) {
            return self.panel_event(|s| s.secondary_click(x, y));
        }
        if self.transcript.cards.focused() {
            return self.card_input(Input::Blur);
        }
        self.open_menu(x, y)
    }

    fn click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        self.new_message = false;
        self.hover = Some((x, y));
        if self.transcript.cards.focused()
            && !self.hit_index((x, y)).is_some_and(|i| matches!(self.hits[i].1, Action::Card(_)))
        {
            let mut effects = self.card_input(Input::Blur);
            effects.extend(self.click(x, y));
            return effects;
        }
        if self.menu.is_none() && !self.modal() && self.transcript.media.viewer.is_none() {
            if self.visible_bot().is_some() && self.transcript.press(x, y) {
                self.selected = None;
                self.fact = None;
                let mut effects = self.focus(Focus::None);
                effects.push(Effect::Redraw);
                return effects;
            }
            self.transcript.selection.clear();
            if !self.hit_index((x, y)).is_some_and(|i| matches!(self.hits[i].1, Action::Copy)) {
                self.selected = None;
            }
        }
        if let Some(i) = self.hit_index((x, y)) {
            let action = self.hits[i].1.clone();
            match action {
                Action::Media(files::Input::Save(key)) => return self.save_click(key),
                Action::Menu(choice) => return self.choose(choice),
                Action::Name => {
                    if let Some(editor) = self.name_editor() {
                        editor.click(x, y);
                    }
                    return vec![Effect::Redraw];
                }
                Action::More(_) | Action::GroupMore(_) | Action::Message(_) => return self.open_menu(x, y),
                Action::Search => self.search.click(x, y),
                Action::Compose if let Some(draft) = self.draft_mut() => draft.editor.click(x, y),
                _ => (),
            }
            return self.act(action);
        }
        if self.menu.is_none() && self.in_panel(x, y) && self.panel_screen().is_some() {
            let mut effects = if self.focus == Focus::Panel { vec![] } else { self.focus(Focus::None) };
            effects.extend(self.panel_event(|s| s.click(x, y)));
            return effects;
        }
        self.selected = None;
        self.transcript.selection.clear();
        self.fact = None;
        self.input(Input::Blur)
    }

    fn clickable(&self, x: i32, y: i32) -> bool {
        self.hit_index((x, y)).is_some()
            || self.menu.is_none() && self.in_panel(x, y) && self.panel_screen().is_some_and(|s| s.clickable(x, y))
    }

    fn draw(&mut self, c: &mut Canvas, area: Area) {
        self.transcript.media.begin();
        self.paint(c, area);
        if self.modal() || self.visible_bot().is_none() {
            self.transcript.reset_cards();
        }
        self.transcript.media.finish();
        files::lightbox(c, &self.transcript.media, &mut self.hits);
        self.paint_menu(c, area);
        if self.poll_at.is_none() && self.live_bot().is_some() {
            self.schedule();
        }
    }
}

pub(crate) fn has_icon(icon: &str) -> bool {
    face::has_icon(icon)
}

pub(crate) fn draw_icon(c: &mut Canvas, icon: &str, x: i32, y: i32, size: i32, ink: u32) {
    face::glyph(c, icon, x, y, size, ink);
}

#[cfg(test)]
impl Bots {
    /// The open bot's draft.
    pub(crate) fn typed(&self) -> &str {
        self.draft().map_or("", |d| &d.editor.text)
    }
}

#[cfg(test)]
mod tests;
