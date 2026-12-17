#[path = "nightly.rs"]
mod nightly;

use super::{
    Area, Bot, Bots, Editor, Effect, Input, Screen, Scroll, Value,
    chat::wrap,
    draw::{bar, label},
    panel::Destination,
};
use crate::paint::*;
use serde::Deserialize;
use serde_json::json;

const PAGE: usize = 20;

pub(super) fn panel(dest: Destination, bot: Option<&Bot>) -> Box<dyn Screen> {
    Box::new(Memory::new(dest, bot))
}

impl Memory {
    fn new(dest: Destination, bot: Option<&Bot>) -> Self {
        let mut lists = vec![];
        if dest == Destination::Memory
            && let Some(bot) = bot
        {
            lists.push(List::new(bot.name.clone(), Scope::Bot(bot.id.clone())));
        }
        lists.push(List::new("You".into(), Scope::You));
        Memory { lists, open: Some(Section::Notes(0)), ..Memory::default() }
    }
}

enum Scope {
    Bot(String),
    You,
    Group(String),
}

impl Scope {
    fn body(&self, mut body: Value) -> Value {
        body["threadId"] = match self {
            Self::Bot(id) => json!(id),
            Self::You => Value::Null,
            Self::Group(group) => {
                body["group"] = json!(group);
                Value::Null
            }
        };
        body
    }
}

#[derive(Deserialize)]
struct Note {
    id: String,
    text: String,
    pinned: Option<String>,
    status: Option<String>,
    reason: Option<String>,
}

#[derive(Deserialize)]
struct Page {
    notes: Vec<Note>,
    total: usize,
}

struct List {
    title: String,
    scope: Scope,
    page: Option<Page>,
    offset: usize,
    query: String,
    retired: bool,
}

impl List {
    fn new(title: String, scope: Scope) -> Self {
        Self { title, scope, page: None, offset: 0, query: String::new(), retired: false }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Notes(usize),
    Nightly,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Request {
    Roster,
    Page(usize),
    Write(usize),
    Dreams,
    Change,
    Catalog,
    Runs,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Delete {
    Remove,
    Forget,
}

#[derive(Clone)]
enum Action {
    Open(Section),
    Field,
    Search,
    Clear,
    Removed,
    Page(usize),
    Edit(Option<usize>),
    Save,
    Cancel,
    Pin(usize),
    Restore(usize),
    Delete(usize, Delete),
    Nightly(nightly::Action),
    Refresh,
}

struct Draft {
    id: Option<String>,
    text: Editor,
}

#[derive(Default)]
struct Memory {
    lists: Vec<List>,
    open: Option<Section>,
    roster: Vec<Member>,
    nightly: nightly::Nightly,
    presence: super::editor::Presence,
    pending: Vec<(String, Request)>,
    error: Option<&'static str>,
    search: Editor,
    draft: Option<Draft>,
    focused: bool,
    confirm: Option<(usize, Delete)>,
    scroll: Scroll,
    hits: Vec<(Area, Action)>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Member {
    id: String,
    name: String,
    shared_memory: Option<String>,
}

impl Memory {
    fn busy(&self) -> bool {
        self.pending.iter().any(|(_, r)| matches!(r, Request::Write(_) | Request::Change))
    }

    fn waiting(&self, request: Request) -> bool {
        self.pending.iter().any(|(_, r)| *r == request)
    }

    fn post(&mut self, kind: Request, endpoint: &str, body: Value) -> Effect {
        let path = Bots::tagged("/api/bots/native/call");
        self.pending.retain(|(_, r)| *r != kind);
        self.pending.push((path.clone(), kind));
        Effect::Post(path, json!({"endpoint":endpoint,"body":body}))
    }

    fn load(&mut self, i: usize) -> Effect {
        let list = &mut self.lists[i];
        let mut body = list.scope.body(json!({"offset":list.offset,"limit":PAGE,"retired":list.retired}));
        if !list.query.is_empty() {
            body["query"] = json!(list.query);
        }
        list.page = None;
        self.post(Request::Page(i), "notes", body)
    }

    fn load_lists(&mut self) -> Vec<Effect> {
        (0..self.lists.len()).map(|i| self.load(i)).collect()
    }

    fn members(&mut self, body: Value) -> Vec<Effect> {
        let roster = serde_json::from_value::<Vec<Member>>(body).unwrap_or_else(|_| {
            self.error = Some("Groups unavailable");
            vec![]
        });
        self.roster = roster;
        let Scope::Bot(id) = &self.lists[0].scope else { return vec![] };
        let group = self.roster.iter().find(|b| b.id == *id).and_then(|b| b.shared_memory.as_ref());
        if let Some(group) = group {
            let names = self
                .roster
                .iter()
                .filter(|b| b.shared_memory.as_ref() == Some(group))
                .map(|b| b.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let title = format!("{group} · {names}");
            if let Some(list) = self.lists.get_mut(2)
                && matches!(&list.scope, Scope::Group(g) if g == group)
            {
                list.title = title;
            } else {
                self.lists.truncate(2);
                self.lists.push(List::new(title, Scope::Group(group.clone())));
                if self.open == Some(Section::Notes(2)) {
                    self.search = Editor::default();
                }
            }
            return vec![self.load(2)];
        }
        self.lists.truncate(2);
        self.pending.retain(|(_, r)| *r != Request::Page(2));
        if self.open == Some(Section::Notes(2)) {
            self.open = None;
        }
        vec![]
    }

    fn received(&mut self, r: Request, mut body: Value) -> Vec<Effect> {
        match r {
            Request::Roster => return self.members(body["bots"].take()),
            Request::Page(i) => {
                let list = &mut self.lists[i];
                if let Ok(page) = serde_json::from_value::<Page>(body) {
                    if page.notes.is_empty() && list.offset > 0 && list.offset >= page.total {
                        list.offset = page.total.saturating_sub(1) / PAGE * PAGE;
                        return vec![self.load(i)];
                    }
                    list.page = Some(page);
                }
            }
            Request::Write(i) if body["ok"] == true => {
                self.draft = None;
                self.confirm = None;
                return vec![self.load(i)];
            }
            Request::Write(_) => self.error = Some("Save unconfirmed"),
            _ => return self.nightly_reply(r, body),
        }
        vec![]
    }

    fn act(&mut self, action: Action) -> Vec<Effect> {
        if self.busy() {
            return vec![];
        }
        self.error = None;
        self.hits.clear();
        let mut effects = vec![Effect::Redraw];
        self.focused = false;
        let confirm = self.confirm.take();
        match action {
            Action::Open(section) => {
                effects.extend(self.close_models());
                self.open = (self.open != Some(section)).then_some(section);
                self.scroll.y = 0;
                self.nightly.confirm = None;
                if let Section::Notes(i) = section {
                    self.search = Editor::new(self.lists[i].query.clone());
                }
            }
            Action::Refresh => effects.extend(self.refresh()),
            Action::Nightly(a) => effects.extend(self.nightly_action(a)),
            other => {
                let Some(Section::Notes(i)) = self.open else { return effects };
                let list = &mut self.lists[i];
                let mut write = None;
                match other {
                    Action::Field => self.focused = true,
                    Action::Search | Action::Clear | Action::Removed | Action::Page(_) => {
                        if !matches!(other, Action::Clear) && self.search.text.trim().encode_utf16().count() > 200 {
                            self.error = Some("200 characters maximum");
                            return vec![Effect::Focus(false), Effect::Redraw];
                        }
                        if matches!(other, Action::Clear) {
                            self.search = Editor::default();
                        }
                        if matches!(other, Action::Removed) {
                            list.retired = !list.retired;
                        }
                        list.offset = if let Action::Page(offset) = other { offset } else { 0 };
                        list.query = self.search.text.trim().to_owned();
                        self.scroll.y = 0;
                        effects.push(self.load(i));
                    }
                    Action::Edit(row) => {
                        let note = row.and_then(|j| list.page.as_ref()?.notes.get(j));
                        self.draft = Some(Draft {
                            id: note.map(|n| n.id.clone()),
                            text: Editor::new(note.map(|n| n.text.clone()).unwrap_or_default()),
                        });
                        self.focused = true;
                        self.scroll.y = 0;
                    }
                    Action::Save => {
                        let Some(draft) = &self.draft else { return effects };
                        let text = draft.text.text.trim();
                        if text.is_empty() || text.encode_utf16().count() > 500 {
                            return effects;
                        }
                        write = Some(("editNote", json!({"id":draft.id,"text":text})));
                    }
                    Action::Cancel => self.draft = None,
                    Action::Pin(j) | Action::Restore(j) | Action::Delete(j, _) => {
                        let Some(note) = list.page.as_ref().and_then(|p| p.notes.get(j)) else { return effects };
                        match other {
                            Action::Pin(_) => {
                                write = Some(("setNote", json!({"id":note.id,"pinned":note.pinned.is_none()})))
                            }
                            Action::Restore(_) => write = Some(("setNote", json!({"id":note.id,"retired":false}))),
                            Action::Delete(_, kind) if confirm != Some((j, kind)) => self.confirm = Some((j, kind)),
                            Action::Delete(_, Delete::Remove) => {
                                write = Some(("setNote", json!({"id":note.id,"retired":true})))
                            }
                            Action::Delete(_, Delete::Forget) => {
                                write = Some(("editNote", json!({"id":note.id,"text":""})))
                            }
                            _ => (),
                        }
                    }
                    _ => (),
                }
                if let Some((endpoint, body)) = write {
                    let body = self.lists[i].scope.body(body);
                    effects.push(self.post(Request::Write(i), endpoint, body));
                }
            }
        }
        effects.push(Effect::Focus(self.focused));
        effects
    }

    fn editor(&mut self) -> &mut Editor {
        self.draft.as_mut().map_or(&mut self.search, |d| &mut d.text)
    }
}

impl Screen for Memory {
    fn enter(&mut self, query: &str) -> Vec<Effect> {
        if query == "poll" {
            return self.poll_nightly();
        }
        self.presence.client = query.into();
        self.refresh()
    }

    fn visibility(&mut self, shown: bool) -> Vec<Effect> {
        if shown { vec![] } else { self.close_models() }
    }

    fn refresh(&mut self) -> Vec<Effect> {
        if self.busy() || self.draft.is_some() || self.confirm.is_some() || self.nightly.confirm.is_some() {
            return vec![];
        }
        self.hits.clear();
        self.confirm = None;
        self.error = None;
        let path = Bots::tagged("/api/bots/native/roster");
        self.pending.clear();
        self.pending.push((path.clone(), Request::Roster));
        if let Some(group) = self.lists.get_mut(2) {
            group.page = None;
        }
        let mut effects: Vec<_> = (0..self.lists.len().min(2)).map(|i| self.load(i)).collect();
        if self.presence.active() {
            effects.extend(self.load_models());
        }
        effects.push(Effect::Get(path));
        effects.push(self.post(Request::Dreams, "dreams", json!({})));
        effects.push(Effect::Redraw);
        effects
    }

    fn update(&mut self, path: &str, status: u16, body: Value) -> Vec<Effect> {
        if let Some(opened) = self.presence.reply(path, status, &body) {
            if opened {
                return self.load_models();
            }
            self.error = Some("Models unavailable");
            return vec![Effect::Redraw];
        }
        let Some(i) = self.pending.iter().position(|(p, _)| p == path) else { return vec![] };
        let (_, r) = self.pending.swap_remove(i);
        self.hits.clear();
        let mut effects = vec![Effect::Redraw];
        if status == 200 && body["v"] == 1 {
            effects.extend(self.received(r, body));
        } else {
            self.error = Some(match r {
                Request::Write(_) | Request::Change => "Change unconfirmed",
                Request::Catalog => {
                    effects.extend(self.close_models());
                    "Models unavailable"
                }
                Request::Roster => {
                    self.lists.truncate(2);
                    if self.open == Some(Section::Notes(2)) {
                        self.open = None;
                    }
                    "Groups unavailable"
                }
                Request::Runs => "Runs unavailable",
                Request::Dreams => "Nightly check unavailable",
                Request::Page(_) => "Notes unavailable",
            });
        }
        effects
    }

    fn before_caret(&self) -> Option<char> {
        if !self.focused {
            return None;
        }
        self.draft.as_ref().map_or(&self.search, |d| &d.text).before_caret()
    }

    fn input(&mut self, event: Input) -> Vec<Effect> {
        match event {
            Input::Blur => {
                self.focused = false;
                vec![Effect::Focus(false), Effect::Redraw]
            }
            Input::Scroll(d) => {
                if let Some(draft) = &mut self.draft {
                    draft.text.scroll = draft.text.scroll.saturating_add(d);
                } else {
                    self.scroll.shift(d);
                }
                vec![Effect::Redraw]
            }
            Input::Tab | Input::BackTab if !self.busy() => self.act(Action::Field),
            Input::Enter if self.focused && self.draft.is_none() => self.act(Action::Search),
            _ if self.focused && !self.busy() => {
                let multiline = self.draft.is_some();
                let editor = self.editor();
                if let Input::Text(s) = &event
                    && (s.contains('\0') || s.encode_utf16().count() > if multiline { 500 } else { 200 })
                {
                    self.error = Some(if multiline { "500 characters maximum" } else { "200 characters maximum" });
                    return vec![Effect::Redraw];
                }
                let (changed, effects) = editor.input(event, multiline, true);
                if changed {
                    self.error = None;
                    self.hits.clear();
                }
                effects
            }
            _ => vec![],
        }
    }

    fn clickable(&self, x: i32, y: i32) -> bool {
        self.hits.iter().any(|(a, _)| a.contains(x, y))
    }
    fn click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        let Some((_, action)) = self.hits.iter().find(|(a, _)| a.contains(x, y)).cloned() else {
            return self.input(Input::Blur);
        };
        if matches!(action, Action::Field) {
            self.editor().click(x, y);
        }
        self.act(action)
    }

    fn draw(&mut self, c: &mut Canvas, area: Area) {
        self.hits.clear();
        if area.w < 180 || area.h <= 0 {
            return;
        }
        c.set_clip(Some(area));
        let mut view = View { c, area, y: area.y - self.scroll.y, hits: vec![] };
        self.paint(&mut view);
        let old = self.scroll.y;
        self.scroll.fit(view.y - area.y + old + 8, area.h);
        if self.busy() {
            view.hits.clear()
        }
        self.hits = view.hits;
        c.set_clip(None);
        if self.scroll.y != old {
            c.rect(area.x + 1, area.y, area.w - 1, area.h, PANEL);
            self.draw(c, area);
            return;
        }
        bar(c, area, &self.scroll);
    }
}

struct View<'a> {
    c: &'a mut Canvas,
    area: Area,
    y: i32,
    hits: Vec<(Area, Action)>,
}

impl View<'_> {
    fn row(&mut self, h: i32) -> Area {
        let a = Area { x: self.area.x + 12, y: self.y, w: self.area.w - 24, h };
        self.y += h;
        a
    }

    fn hit(&mut self, a: Area, action: Action) {
        let top = a.y.max(self.area.y);
        let bottom = (a.y + a.h).min(self.area.y + self.area.h);
        if bottom > top && a.w > 0 {
            let hit = Area { y: top, h: bottom - top, ..a };
            self.c.control(hit, 4);
            self.hits.push((hit, action));
        }
    }

    fn rule(&mut self) {
        let a = self.row(1);
        self.c.rect(a.x, a.y, a.w, 1, EDGE);
    }

    fn line(&mut self, text: &str, ink: u32) {
        let a = self.row(24);
        label(self.c, a.x, a.y + 17, BODY, ink, text, a.w);
    }

    fn paragraph(&mut self, text: &str, ink: u32) {
        for range in wrap(self.c, text, self.area.w - 24, BODY) {
            let a = self.row(19);
            if a.y + a.h > self.area.y && a.y < self.area.y + self.area.h {
                self.c.text(a.x, a.y + 14, BODY, ink, &text[range], a.w);
            }
        }
    }

    fn button(&mut self, a: Area, name: &str, ink: u32, action: Action) {
        self.hit(a, action);
        label(self.c, a.x + 3, a.y + a.h / 2 + 5, BODY, ink, name, a.w - 6);
    }

    fn buttons(&mut self, actions: &[(&str, u32, Action)]) {
        let a = self.row(ROW);
        let mut x = a.x;
        for (name, ink, action) in actions {
            let w = (self.c.measure(BODY, name) + 18).min((a.x + a.w - x).max(0));
            self.button(Area { x, w, ..a }, name, *ink, action.clone());
            x += w;
        }
    }

    fn header(&mut self, title: &str, detail: &str, open: bool, action: Action) {
        let a = self.row(ROW);
        self.hit(a, action);
        let ink = if open { MINT } else { WHITE };
        self.c.icon(if open { Icon::Down } else { Icon::Right }, a.x + 6, a.y + 14, 12, ink);
        let w = self.c.measure(12, detail).min(a.w / 2);
        label(self.c, a.x + 20, a.y + 19, BODY, ink, title, a.w - w - 26);
        self.c.text(a.x + a.w - w, a.y + 19, 12, SUB, detail, w + 1);
    }
}

impl Memory {
    fn paint(&mut self, v: &mut View) {
        if let Some(error) = self.error {
            if self.draft.is_some() {
                v.line(error, WARN);
            } else {
                let a = v.row(ROW);
                label(v.c, a.x, a.y + 19, BODY, WARN, error, a.w - 70);
                v.button(Area { x: a.x + a.w - 68, w: 68, ..a }, "Refresh", MINT, Action::Refresh);
            }
        }
        if self.busy() {
            v.line("Saving…", SUB)
        }
        if let Some(d) = &mut self.draft {
            let Some(Section::Notes(i)) = self.open else { return };
            let title = if d.id.is_some() { "Edit note" } else { "Add note" };
            v.line(&format!("{title} · {}", self.lists[i].title), WHITE);
            let a = v.row((v.area.h - 95).clamp(42, 168));
            v.c.rect(a.x, a.y, a.w, a.h, BG);
            v.hit(a, Action::Field);
            d.text.body(v.c, Area { x: a.x + 6, w: a.w - 12, ..a }, self.focused);
            let n = d.text.text.encode_utf16().count();
            let a = v.row(ROW);
            if !d.text.text.trim().is_empty() && n <= 500 {
                v.button(Area { w: 54, ..a }, "Save", MINT, Action::Save);
            }
            v.button(Area { x: a.x + 54, w: 64, ..a }, "Cancel", SUB, Action::Cancel);
            v.c.text(a.x + a.w - 68, a.y + 19, 12, if n > 500 { WARN } else { DIM }, &format!("{n} / 500"), 68);
            return;
        }
        for (i, list) in self.lists.iter().enumerate() {
            let s = Section::Notes(i);
            let count = list.page.as_ref().map_or_else(String::new, |p| match (list.retired, list.query.is_empty()) {
                (true, true) => format!("{} removed", p.total),
                (true, false) => format!("{} found in removed", p.total),
                (false, false) => format!("{} found", p.total),
                (false, true) => p.total.to_string(),
            });
            let title = if self.lists.len() == 1 { "Notes" } else { &list.title };
            v.header(title, &count, self.open == Some(s), Action::Open(s));
        }
        v.header(
            "Nightly check",
            &self.nightly.status(),
            self.open == Some(Section::Nightly),
            Action::Open(Section::Nightly),
        );
        v.rule();
        match self.open {
            Some(Section::Nightly) => self.paint_nightly(v),
            Some(Section::Notes(i)) => self.paint_list(v, i),
            None => (),
        }
    }

    fn paint_list(&mut self, v: &mut View, i: usize) {
        let list = &self.lists[i];
        if matches!(list.scope, Scope::Group(_)) && self.waiting(Request::Roster) {
            v.line("Loading…", DIM);
            return;
        }
        let a = v.row(32);
        let field = Area { w: a.w - 90, ..a };
        v.hit(field, Action::Field);
        self.search.field(v.c, field, BODY, self.focused, "Search notes");
        if !self.search.text.is_empty() || !list.query.is_empty() {
            v.button(Area { x: a.x + field.w, w: 48, ..a }, "Clear", SUB, Action::Clear);
        }
        if self.search.text.trim().encode_utf16().count() <= 200 {
            v.button(Area { x: a.x + a.w - 42, w: 42, ..a }, "Find", MINT, Action::Search);
        } else {
            v.c.text(a.x + a.w - 42, a.y + 20, 12, WARN, ">200", 42);
        }
        v.rule();
        if list.retired {
            v.buttons(&[("Back to notes", MINT, Action::Removed)]);
        } else {
            v.buttons(&[("+ Add note", MINT, Action::Edit(None)), ("Removed", SUB, Action::Removed)]);
        }
        let Some(page) = &list.page else {
            if self.waiting(Request::Page(i)) {
                v.line("Loading…", DIM)
            } else {
                v.buttons(&[("Reload notes", MINT, Action::Refresh)])
            }
            return;
        };
        if page.notes.is_empty() {
            v.line(
                if list.retired {
                    "No removed notes"
                } else if list.query.is_empty() {
                    "No notes"
                } else {
                    "No matches"
                },
                DIM,
            );
        }
        for (j, note) in page.notes.iter().enumerate() {
            v.rule();
            v.y += 7;
            v.paragraph(&note.text, WHITE);
            if let Some(status @ ("stale" | "contradicted")) = note.status.as_deref() {
                let reason = note.reason.as_deref().unwrap_or("");
                v.paragraph(&format!("{status}  {reason}"), WARN);
            }
            if let Some((k, kind)) = self.confirm
                && k == j
            {
                let question = if kind == Delete::Remove { "Confirm removal" } else { "Forget permanently" };
                v.buttons(&[(question, WARN, Action::Delete(j, kind)), ("Cancel", SUB, Action::Cancel)]);
            } else if list.retired {
                v.buttons(&[("Restore", MINT, Action::Restore(j))]);
            } else {
                let (pin, ink) = if note.pinned.is_some() { ("Unpin", MINT) } else { ("Pin", SUB) };
                v.buttons(&[
                    ("Edit", SUB, Action::Edit(Some(j))),
                    (pin, ink, Action::Pin(j)),
                    ("Remove", SUB, Action::Delete(j, Delete::Remove)),
                    ("Forget", SUB, Action::Delete(j, Delete::Forget)),
                ]);
            }
        }
        if list.offset > 0 || page.total > PAGE {
            let a = v.row(ROW);
            let end = list.offset + page.notes.len();
            if list.offset > 0 {
                v.button(Area { w: 75, ..a }, "Previous", MINT, Action::Page(list.offset.saturating_sub(PAGE)));
            }
            label(v.c, a.x + 77, a.y + 19, 12, SUB, &format!("{}–{end} of {}", list.offset + 1, page.total), a.w - 128);
            if end < page.total {
                v.button(Area { x: a.x + a.w - 50, w: 50, ..a }, "Next", MINT, Action::Page(end));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nightly::Action::Undo;

    fn post(effects: &[Effect], endpoint: &str) -> (String, Value) {
        let mut posts = effects.iter().filter_map(|e| match e {
            Effect::Post(path, v) if v["endpoint"] == endpoint => Some((path.clone(), v["body"].clone())),
            _ => None,
        });
        let first = posts.next().expect("missing request");
        assert!(posts.next().is_none());
        first
    }

    fn loaded() -> Memory {
        let mut m =
            Memory::new(Destination::Memory, Some(&Bot { id: "t1".into(), name: "Life".into(), ..Bot::default() }));
        let effects = m.enter("");
        let roster = effects.iter().find_map(|e| if let Effect::Get(p) = e { Some(p) } else { None }).unwrap();
        let effects=m.update(roster,200,json!({"v":1,"bots":[{"id":"t1","name":"Life","sharedMemory":"life"},{"id":"t2","name":"Deep","sharedMemory":"life"}]}));
        assert!(m.lists[2].title == "life · Life, Deep");
        let (path, body) = post(&effects, "notes");
        assert!(body["threadId"].is_null() && body["group"] == "life");
        m.update(&path, 200, json!({"v":1,"notes":[{"id":"n1","text":"old"}],"total":1}));
        m.act(Action::Open(Section::Notes(2)));
        m
    }

    #[test]
    fn edit_preserves_group_and_draft_until_confirmed() {
        let mut m = loaded();
        m.act(Action::Edit(Some(0)));
        m.input(Input::Shortcut('a'));
        m.input(Input::Text("new".into()));
        m.input(Input::Tab);
        assert!(m.focused && m.editor().text == "new");
        let (path, body) = post(&m.act(Action::Save), "editNote");
        assert!(body == json!({"threadId":null,"group":"life","id":"n1","text":"new"}));
        assert!(m.act(Action::Save).is_empty());
        let effects = m.update(&path, 502, json!({"error":"untrusted"}));
        assert!(m.draft.as_ref().is_some_and(|d| d.text.text == "new"));
        assert!(m.error == Some("Change unconfirmed") && matches!(effects.as_slice(), [Effect::Redraw]));
        let (retry, _) = post(&m.act(Action::Save), "editNote");
        assert!(path != retry);
        assert!(m.update(&path, 200, json!({"v":1,"ok":true})).is_empty());
        let (_, read) = post(&m.update(&retry, 200, json!({"v":1,"ok":true})), "notes");
        assert!(read["group"] == "life" && m.draft.is_none());
    }

    #[test]
    fn you_can_add_but_blank_saves_never_forget() {
        let mut m = Memory::new(Destination::You, None);
        let (_, body) = post(&m.enter(""), "notes");
        assert!(body.get("threadId") == Some(&Value::Null) && body.get("group").is_none());
        m.act(Action::Edit(None));
        m.input(Input::Text("  ".into()));
        assert!(!m.act(Action::Save).iter().any(|e| matches!(e, Effect::Post(..))));
        m.act(Action::Field);
        m.input(Input::Text("added".into()));
        let (_, add) = post(&m.act(Action::Save), "editNote");
        assert!(add == json!({"threadId":null,"id":null,"text":"added"}));
    }

    #[test]
    fn restore_uses_retired_false_and_reloads_removed_list() {
        let mut m = loaded();
        let (path, read) = post(&m.act(Action::Removed), "notes");
        assert!(read["retired"] == true);
        m.update(&path, 200, json!({"v":1,"notes":[{"id":"r1","text":"a"}],"total":1}));
        let (path, body) = post(&m.act(Action::Restore(0)), "setNote");
        assert!(body == json!({"threadId":null,"group":"life","id":"r1","retired":false}));
        let (_, read) = post(&m.update(&path, 200, json!({"v":1,"ok":true})), "notes");
        assert!(read["retired"] == true);
    }

    #[test]
    fn removal_and_forgetting_require_different_confirmations() {
        let mut m = loaded();
        for kind in [Delete::Remove, Delete::Forget] {
            assert!(!m.act(Action::Delete(0, kind)).iter().any(|e| matches!(e, Effect::Post(..))));
        }
        let (_, body) = post(&m.act(Action::Delete(0, Delete::Forget)), "editNote");
        assert!(body["text"] == "" && body["id"] == "n1");
    }

    #[test]
    fn nightly_closes_pending_presence_and_does_not_retry_refused_access() {
        let mut m = Memory::new(Destination::You, None);
        let (path, _) = post(&m.enter("client"), "dreams");
        m.update(&path, 200, json!({"v":1,"enabled":false,"running":false,"changes":[]}));
        m.act(Action::Open(Section::Nightly));
        let open = |m: &mut Memory| {
            m.act(Action::Nightly(nightly::Action::Models))
                .into_iter()
                .find_map(|e| match e {
                    Effect::Post(p, v) if v["open"] == true => Some(p),
                    _ => None,
                })
                .unwrap()
        };
        let stale = open(&mut m);
        assert!(matches!(m.visibility(false).as_slice(), [Effect::Post(_,v)] if v["open"]==false));
        assert!(m.update(&stale, 200, json!({"v":1,"ok":true})).is_empty());
        m.visibility(true);
        let path = open(&mut m);
        assert!(matches!(m.update(&path, 403, Value::Null).as_slice(), [Effect::Redraw]));
        assert_eq!(m.error, Some("Models unavailable"));
        assert!(m.enter("poll").is_empty());
        let path = open(&mut m);
        let (read, _) = post(&m.update(&path, 200, json!({"v":1,"ok":true})), "serverConfig");
        let close = m.act(Action::Open(Section::Nightly));
        assert!(close.iter().any(|e| matches!(e, Effect::Post(_,v) if v["open"]==false)));
        assert!(m.update(&read, 200, json!({"v":1,"providers":[]})).is_empty());
    }

    #[test]
    fn undo_is_bound_to_the_displayed_change_and_refreshes_notes() {
        let mut m = loaded();
        let path = m.pending.iter().find(|(_, k)| *k == Request::Dreams).unwrap().0.clone();
        let mut d = json!({"v":1,"enabled":true,"running":false,"changes":[
            {"id":"d","at":"2026-12-15","op":"rewrite","before":[{"id":"n","text":"a"}],"after":[{"id":"n","text":"b"}]}
        ]});
        m.update(&path, 200, d.clone());
        m.act(Action::Open(Section::Nightly));
        let undo = Action::Nightly(Undo("d".into()));
        assert!(!m.act(undo.clone()).iter().any(|e| matches!(e, Effect::Post(..))));
        let (path, body) = post(&m.act(undo.clone()), "undoDream");
        assert!(body == json!({"id":"d"}));
        d["changes"][0]["undone"] = json!(true);
        let effects = m.update(&path, 200, d);
        assert_eq!(effects.iter().filter(|e| matches!(e,Effect::Post(_,b) if b["endpoint"]=="notes")).count(), 3);
        for _ in 0..2 {
            assert!(!m.act(undo.clone()).iter().any(|e| matches!(e, Effect::Post(..))));
        }
    }

    #[test]
    fn stale_page_cannot_replace_new_query() {
        let mut m = loaded();
        let (old, _) = post(&m.act(Action::Page(PAGE)), "notes");
        m.search = Editor::new("query".into());
        let (new, body) = post(&m.act(Action::Search), "notes");
        assert!(body["offset"] == 0 && body["query"] == "query");
        m.update(&new, 200, json!({"v":1,"notes":[],"total":0}));
        assert!(m.update(&old, 200, json!({"v":1,"notes":[{"id":"n","text":"old"}],"total":21})).is_empty());
        assert!(m.lists[2].page.as_ref().unwrap().notes.is_empty());
    }
}
