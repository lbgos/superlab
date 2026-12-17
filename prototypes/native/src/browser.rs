mod address;
mod draw;
mod extensions;
pub(crate) mod prompt;
pub(crate) mod sidebar;
mod store;

use crate::{
    guest::Action,
    paint::Canvas,
    settings::Settings,
    ui::{Area, Effect, Input, Screen},
};
use address::Choice;
use extensions::Ext;
use std::{collections::HashSet, path::PathBuf};
use store::{BOOKMARKS, PINS, Page, Runtime, SPACES, Space, Store, TABS, Tab};
use url::Url;

pub(crate) use draw::site_mark;

#[derive(Clone)]
enum Control {
    Field,
    BlockSite,
    Split,
    Reopen,
    Ext(Ext),
    Menu,
    Extensions,
    Manage,
    New,
    Close(u64),
    Select(String),
    Add,
    Rename,
    Save,
    Back,
    Forward,
    Reload,
    Stop,
    Pin(Page),
    Star(Page),
    Visit(Page),
    VisitPin(Page),
    Forget(Page),
    Clear,
    Pick(usize),
}

#[derive(Default, PartialEq)]
enum Panel {
    #[default]
    Browser,
    Menu,
    Extensions,
    Installed,
    Folder,
    Remove(String),
    Manage,
    Add,
    Rename,
}

#[derive(Default)]
struct Editor {
    text: String,
    cursor: usize,
    all: bool,
    dirty: bool,
    selected: usize,
    engine: Option<String>,
}

impl Editor {
    fn edit(&mut self, key: Input) {
        self.edit_text(key, false);
    }
    fn edit_text(&mut self, key: Input, verbatim: bool) {
        let before = self.text[..self.cursor].char_indices().next_back().map_or(0, |(i, _)| i);
        let after = self.text[self.cursor..].chars().next().map_or(self.cursor, |c| self.cursor + c.len_utf8());
        match key {
            Input::Home => self.cursor = 0,
            Input::End => self.cursor = self.text.len(),
            Input::Left => self.cursor = if self.all { 0 } else { before },
            Input::Right => self.cursor = if self.all { self.text.len() } else { after },
            Input::Shortcut('a') => {
                self.all = true;
                self.cursor = self.text.len();
                return;
            }
            Input::Text(_) | Input::Delete | Input::Backspace => {
                let (start, end) = if self.all {
                    (0, self.text.len())
                } else {
                    match key {
                        Input::Backspace => (before, self.cursor),
                        Input::Delete => (self.cursor, after),
                        _ => (self.cursor, self.cursor),
                    }
                };
                let insert = if let Input::Text(s) = key {
                    if verbatim { s } else { s.replace(['\r', '\t', '\n'], "") }
                } else {
                    String::new()
                };
                if verbatim && self.text.len() - (end - start) + insert.len() > crate::engine::MAX_PROMPT {
                    // Keep both the selection and its contents on a refused paste.
                    return;
                }
                // Reject an oversized paste as a whole. A truncated URL can become a search.
                if !verbatim
                    && (self.text.len() - (end - start) + insert.len() > address::MAX
                        || insert.contains(char::is_control))
                {
                    self.text.clear();
                    self.cursor = 0;
                } else {
                    self.text.replace_range(start..end, &insert);
                    self.cursor = start + insert.len();
                }
                self.dirty = true;
                self.selected = 0;
            }
            _ => return,
        }
        self.all = false;
    }
}

enum Suggestion {
    Extensions,
    Typed(Choice),
    Tab(u64, Page),
    Saved(&'static str, Page),
}

#[derive(Default)]
struct Chrome {
    editor: Option<Editor>,
    panel: Panel,
    message: &'static str,
    viewport: Option<(u64, Area)>,
    cycle: Option<Vec<u64>>,
    companion: Option<(u64, Area)>,
    divider: Option<Area>,
    resizing: bool,
    hits: Vec<(Area, Control)>,
    scroll: i32,
    limit: i32,
    area: Option<Area>,
}

pub struct Browser {
    store: Store,
    single: bool,
    blocking: bool,
    directory: Option<PathBuf>,
    chrome: Chrome,
    commands: Vec<Action>,
}

impl Browser {
    pub fn new() -> Self {
        let directory = crate::shell::route::Page::Browser.enabled().then(Store::directory).flatten();
        let store = directory.as_deref().and_then(Store::load).unwrap_or_default();
        Self { store, single: false, blocking: true, directory, chrome: Chrome::default(), commands: vec![] }
    }
    pub fn reset(&mut self) {
        *self = Self { blocking: self.blocking, ..Self::new() };
    }

    pub fn take_commands(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.commands)
    }
    pub fn editing(&self) -> bool {
        self.chrome.editor.is_some()
    }
    pub fn viewport(&self) -> Option<(u64, Area)> {
        self.chrome.viewport
    }
    pub fn companion(&self) -> Option<(u64, Area)> {
        self.chrome.companion
    }

    pub fn split_pair(&self) -> Option<[u64; 2]> {
        self.space().split.filter(|_| !self.single)
    }

    pub fn single_pane(&mut self, single: bool) {
        self.single = single;
    }

    pub fn divider(&self) -> Option<Area> {
        self.chrome.divider
    }

    pub fn can_pair(&self, ids: [u64; 2]) -> bool {
        ids[0] != ids[1] && ids.iter().all(|id| self.space().tabs.iter().any(|t| t.id == *id && t.page.web()))
    }

    pub fn set_pair(&mut self, pair: Option<[u64; 2]>) {
        self.space_mut().split = pair;
        self.restore();
        self.save();
    }

    pub fn visible_pair(&self) -> Option<[u64; 2]> {
        let active = self.active_tab()?;
        self.split_pair().filter(|pair| pair.contains(&active))
    }

    fn partner(&self) -> Option<u64> {
        self.visible_pair()?.into_iter().find(|&id| Some(id) != self.active_tab())
    }

    fn split_candidate(&self) -> Option<u64> {
        if self.single {
            return None;
        }
        let current = self.space().current().filter(|t| t.page.web())?;
        self.space()
            .mru
            .iter()
            .copied()
            .find(|&id| id != current.id && self.space().tabs.iter().any(|t| t.id == id && t.page.web()))
    }

    fn toggle_split(&mut self) {
        let pair = if self.visible_pair().is_some() {
            None
        } else if let (Some(active), Some(other)) = (self.active_tab(), self.split_candidate()) {
            Some([active, other])
        } else {
            self.chrome.message = "Open two web pages to split the view.";
            return;
        };
        self.manage(Panel::Browser);
        self.set_pair(pair);
    }

    fn on_divider(&self, x: i32, y: i32) -> bool {
        !self.overlay() && self.chrome.divider.is_some_and(|bar| bar.contains(x, y))
    }

    pub fn resize_split(&mut self, x: i32, y: i32, pressed: Option<bool>) -> bool {
        if pressed == Some(true) {
            self.chrome.resizing = self.on_divider(x, y);
        }
        if !self.chrome.resizing {
            return false;
        }
        if let Some(area) = self.chrome.area {
            self.space_mut().divider = Some(crate::shell::panes::Layout::ratio(area, x));
        }
        if pressed == Some(false) {
            self.finish_resize();
        }
        true
    }

    pub fn finish_resize(&mut self) {
        if std::mem::take(&mut self.chrome.resizing) {
            self.save();
        }
    }

    pub fn tabs(&self) -> Vec<(u64, String)> {
        self.space().tabs.iter().map(|t| (t.id, t.page.title.clone())).collect()
    }
    pub fn tab_url(&self, id: u64) -> &str {
        self.space().tabs.iter().find(|t| t.id == id).map_or("", |t| &t.page.url)
    }
    pub(crate) fn saved_url(&self, id: u64) -> Option<&str> {
        let space = &self.store.spaces[self.store.find(id)?];
        let tab = space.tabs.iter().find(|t| t.id == id && t.page.web())?;
        Some(&tab.page.url)
    }

    pub fn active_tab(&self) -> Option<u64> {
        self.space().active
    }
    pub fn spaces(&self) -> Vec<(String, String)> {
        self.store.spaces.iter().map(|s| (s.id.clone(), s.name.clone())).collect()
    }
    pub fn active_space(&self) -> &str {
        &self.space().id
    }
    pub fn bookmarks(&self) -> Vec<(String, String)> {
        self.space().bookmarks.iter().map(|p| (p.url.clone(), p.title.clone())).collect()
    }
    pub fn pin_count(&self) -> usize {
        self.store.pins.len()
    }

    pub fn pins(&self) -> Vec<(String, String)> {
        self.store.pins.iter().map(|p| (p.url.clone(), p.title.clone())).collect()
    }

    pub fn set_blocking(&mut self, enabled: bool, engine: &crate::engine::Engine) {
        if self.blocking != enabled {
            self.blocking = enabled;
            for space in &self.store.spaces {
                engine.blocking(&space.id, enabled.then_some(&space.unblocked), false);
            }
        }
    }

    pub fn prepare_blocking(&self, space: &str, engine: &crate::engine::Engine) {
        if let Some(s) = self.store.spaces.iter().find(|s| s.id == space) {
            engine.blocking(space, self.blocking.then_some(&s.unblocked), true);
        }
    }

    fn site(&self) -> Option<(String, bool)> {
        if !self.blocking {
            return None;
        }
        let host = address::external(&self.space().current()?.page.url)?.host_str()?.to_owned();
        if host == "all-urls" {
            return None;
        }
        let parent = self
            .space()
            .unblocked
            .iter()
            .find(|site| host == **site || host.strip_suffix(site.as_str()).is_some_and(|p| p.ends_with('.')));
        Some((parent.cloned().unwrap_or(host), parent.is_none()))
    }

    fn space(&self) -> &Space {
        &self.store.spaces[self.store.current]
    }
    fn space_mut(&mut self) -> &mut Space {
        &mut self.store.spaces[self.store.current]
    }
    pub(crate) fn flush(&self) -> bool {
        self.directory.as_deref().is_none_or(|dir| self.store.save(dir).is_ok())
    }

    fn save(&mut self) {
        if !self.flush() {
            self.chrome.message = "Could not save browser state.";
        }
    }

    fn restore(&mut self) {
        // A session can contain hundreds of tabs. Resume each guest on first use.
        if self.space().current().is_some_and(|t| t.page.manager()) {
            self.request(crate::engine::ExtensionRequest::Refresh);
            return;
        }
        let visible = [self.partner(), self.active_tab()];
        let space = &mut self.store.spaces[self.store.current];
        for id in visible.into_iter().flatten() {
            if let Some(t) = space.tabs.iter_mut().find(|t| t.id == id && t.page.web() && !t.runtime.live) {
                t.runtime.live = true;
                t.runtime.loading = true;
                self.commands.push(Action::Open { id, space: space.id.clone(), url: t.page.url.clone() });
            }
        }
    }

    fn select(&mut self, index: usize, id: Option<u64>) {
        self.space_mut().updated = None;
        self.chrome = Chrome::default();
        self.store.current = index;
        self.space_mut().active = id;
        self.space_mut().remember();
        self.restore();
        self.save();
    }

    pub fn switch_space(&mut self, id: &str) {
        if let Some(index) = self.store.spaces.iter().position(|s| s.id == id) {
            self.select(index, self.store.spaces[index].active);
            self.focus_guest();
        }
    }

    pub fn switch_tab(&mut self, id: u64) {
        if let Some(index) = self.action_space(id) {
            self.select(index, Some(id));
            self.focus_guest();
        }
    }

    pub fn move_tab(&mut self, id: u64, before: Option<u64>) -> Vec<Effect> {
        let tabs = &mut self.space_mut().tabs;
        let Some(from) = tabs.iter().position(|t| t.id == id) else { return vec![] };
        let to = match before {
            Some(id) => {
                let Some(i) = tabs.iter().position(|t| t.id == id) else { return vec![] };
                i
            }
            None => tabs.len(),
        };
        let to = to - usize::from(from < to);
        if from == to {
            return vec![];
        }
        let tab = tabs.remove(from);
        tabs.insert(to, tab);
        self.save();
        vec![Effect::Redraw]
    }

    fn focus_guest(&mut self) {
        if self.review().is_none() && self.space().current().is_some_and(|t| t.runtime.live) {
            self.commands.push(Action::Focus(true));
        }
    }

    #[cfg(feature = "code-bench")]
    pub(crate) fn bench_tab(&mut self, url: &str) -> Option<u64> {
        if self.space().tabs.iter().any(|t| t.page.url == url) {
            return None;
        }
        // Use the normal in-memory tab model and Space, but do not save a
        // benchmark visit over the user's tab layout or native history.
        self.directory = None;
        let old = self.active_tab();
        self.open_url(url.to_owned());
        self.active_tab().filter(|id| Some(*id) != old)
    }

    #[cfg(feature = "code-bench")]
    pub(crate) fn bench_field(&self) -> Option<(i32, i32)> {
        self.chrome.hits.iter().find_map(|(a, c)| matches!(c, Control::Field).then_some((a.x + a.w / 2, a.y + a.h / 2)))
    }

    #[cfg(feature = "code-bench")]
    pub(crate) fn bench_editing(&self) -> bool {
        self.chrome.panel == Panel::Browser && self.chrome.editor.is_some()
    }

    pub fn open_url(&mut self, url: String) {
        self.open_external(self.store.current, &url);
    }

    pub fn popup(&mut self, id: u64, url: String) {
        let space =
            if id == u64::MAX { self.store.spaces.iter().position(|s| s.id == "default") } else { self.store.find(id) };
        if let Some(index) = space {
            self.open_external(index, &url);
        }
    }

    pub fn attach_window(&mut self, opener: u64) -> Option<u64> {
        if self.active_tab() != Some(opener) || self.space().tabs.len() >= TABS {
            return None;
        }
        let id = self.store.new_id();
        let runtime = Runtime { live: true, loading: true, opener: Some(opener), ..Default::default() };
        self.space_mut().tabs.push(Tab { id, page: Page::new_tab(), runtime });
        self.select(self.store.current, Some(id));
        self.focus_guest();
        Some(id)
    }

    pub fn window_closed(&mut self, id: u64) {
        let Some(index) = self.store.find(id) else { return };
        let space = &mut self.store.spaces[index];
        let Some(pos) = space.tabs.iter().position(|t| t.id == id) else { return };
        let tab = space.tabs.remove(pos);
        let partner = space.remove_pane(id);
        if space.active == Some(id) {
            space.active = partner
                .or(tab.runtime.opener.filter(|id| space.tabs.iter().any(|t| t.id == *id)))
                .or_else(|| space.tabs.last().map(|t| t.id));
            if index == self.store.current {
                self.chrome = Chrome::default();
                self.restore();
                self.focus_guest();
            }
        }
        self.store.spaces[index].remember();
        self.save();
    }

    fn open_external(&mut self, index: usize, raw: &str) {
        if let Some(url) = address::external(raw) {
            self.open(index, url, "", None);
        }
    }

    fn open(&mut self, index: usize, url: Url, title: &str, replace: Option<u64>) {
        let space = &mut self.store.spaces[index];
        let page = Page::new(&url, title);
        let runtime = Runtime { live: true, loading: true, ..Default::default() };
        let id = if let Some(id) = replace {
            let Some(t) = space.tabs.iter_mut().find(|t| t.id == id) else {
                return;
            };
            if t.runtime.live {
                self.commands.push(Action::Navigate(id, url.into()));
            } else {
                self.commands.push(Action::Open { id, space: space.id.clone(), url: url.into() });
            }
            t.page = page.clone();
            t.runtime = runtime;
            id
        } else if let Some(t) = space.tabs.iter().find(|t| t.page.same(&page) && page.url == url.as_str()) {
            let id = t.id;
            space.visit(t.page.clone());
            self.select(index, Some(id));
            self.focus_guest();
            return;
        } else {
            if space.tabs.len() >= TABS {
                self.chrome.message = "This space has 60 tabs. Close one first.";
                return;
            }
            let id = self.store.new_id();
            let space = &mut self.store.spaces[index];
            self.commands.push(Action::Open { id, space: space.id.clone(), url: url.into() });
            space.tabs.push(Tab { id, page: page.clone(), runtime });
            id
        };
        self.store.spaces[index].visit(page);
        self.select(index, Some(id));
    }

    pub fn state(&mut self, id: u64, url: String, title: String, loading: bool, back: bool, forward: bool) {
        let Some(index) = self.store.find(id) else { return };
        let space = &mut self.store.spaces[index];
        let Some(t) = space.tabs.iter_mut().find(|t| t.id == id && t.runtime.live) else { return };
        t.runtime = Runtime { live: true, loading, back, forward, failed: false, opener: t.runtime.opener };
        let Some(url) = address::external(&url) else { return };
        let page = Page::new(&url, &title);
        if crate::engine::WEB_STORE_INSTALLS
            && !loading
            && space.extensions.is_none()
            && extensions::store_id(&page.url).is_some()
        {
            self.commands.push(Action::Extensions {
                space: space.id.clone(),
                request: crate::engine::ExtensionRequest::Refresh,
            });
        }
        // Chromium announces an empty title while it starts a restored URL.
        // Keep the saved title until the document can supply its own.
        if page == t.page || (loading && title.is_empty() && t.page.url == page.url) {
            return;
        }
        let navigated = page.url != t.page.url;
        t.page = page.clone();
        if navigated {
            space.visit(page);
        } else if let Some(item) = space.history.iter_mut().find(|p| p.same(&page)) {
            item.title = page.title;
        }
        self.save();
    }

    pub fn error(&mut self, id: u64) {
        if let Some(index) = self.store.find(id)
            && let Some(t) = self.store.spaces[index].tabs.iter_mut().find(|t| t.id == id)
        {
            t.runtime.failed = true;
            t.runtime.loading = false;
        }
    }

    pub fn close_tab(&mut self, id: u64) -> Vec<Effect> {
        let Some(owner) = self.action_space(id) else { return vec![] };
        let active = self.active_tab() == Some(id);
        let space = &mut self.store.spaces[owner];
        let Some(index) = space.tabs.iter().position(|t| t.id == id) else {
            return vec![];
        };
        // The rail is also available before Browser has ever been shown.
        // Closing a dormant page there must not start Chromium for its neighbour.
        let tab = &space.tabs[index];
        let dormant = tab.page.web() && !tab.runtime.live;
        if space.close(index, &self.store.pins) {
            self.commands.push(Action::Close(id));
        }
        // A background close must leave the current guest and address edit untouched.
        if active {
            self.space_mut().updated = None;
            self.chrome = Chrome::default();
            if !dormant {
                self.restore();
                self.focus_guest();
            }
        }
        self.save();
        self.effects()
    }

    pub fn reopen_tab(&mut self) -> Vec<Effect> {
        let space = self.space();
        if space.closed.is_empty() {
            return vec![];
        }
        if space.tabs.len() == TABS {
            self.chrome.message = "This space has 60 tabs. Close one first.";
        } else {
            // Never reuse a closed guest's ID, even if another tab has the same URL.
            let id = self.store.new_id();
            let space = self.space_mut();
            let store::ClosedTab { index, page } = space.closed.remove(0);
            if page.web() {
                space.visit(page.clone());
            }
            space.tabs.insert(index.min(space.tabs.len()), Tab { id, page, runtime: Runtime::default() });
            self.switch_tab(id);
        }
        self.effects()
    }

    fn hit(&self, x: i32, y: i32) -> Option<&Control> {
        self.chrome.hits.iter().rev().find(|(area, _)| area.contains(x, y)).map(|(_, ctl)| ctl)
    }

    pub fn middle_click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        match self.hit(x, y) {
            Some(Control::Close(id)) => self.close_tab(*id),
            _ => vec![],
        }
    }

    fn engine() -> Option<String> {
        let settings = Settings::default();
        let (engine, template) = settings.search();
        if engine == "degoog" { address::template(template) } else { None }
    }

    fn focus(&mut self) {
        let text = match self.chrome.panel {
            Panel::Rename => self.space().name.clone(),
            Panel::Add | Panel::Folder => String::new(),
            _ => self.space().current().map(|t| t.page.url.clone()).unwrap_or_default(),
        };
        self.chrome.scroll = 0;
        self.chrome.message = "";
        self.chrome.editor = Some(Editor {
            all: !text.is_empty(),
            cursor: text.len(),
            text,
            engine: Self::engine(),
            ..Default::default()
        });
        self.commands.push(Action::Focus(false));
    }

    fn suggestions(&self) -> Result<Vec<Suggestion>, &'static str> {
        let Some(edit) = &self.chrome.editor else { return Ok(vec![]) };
        if matches!(edit.text.trim(), "chrome://extensions" | "chrome://extensions/") {
            return Ok(vec![Suggestion::Extensions]);
        }
        let mut seen = HashSet::new();
        let mut rows = vec![];
        for choice in address::choices(&edit.text, edit.engine.as_deref())? {
            let url = match &choice {
                Choice::Open(u) | Choice::Search(u, _) => u,
            };
            seen.insert(address::safe(url).to_string());
            rows.push(Suggestion::Typed(choice));
        }
        let words = edit.text.to_lowercase();
        let max = rows.len() + 8;
        let space = self.space();
        let tabs = space
            .tabs
            .iter()
            .filter(|t| Some(t.id) != space.active && t.page.web())
            .map(|t| ("Tab", Some(t.id), &t.page));
        let pages = [("Pinned", &self.store.pins), ("Bookmark", &space.bookmarks), ("Recent", &space.history)]
            .into_iter()
            .flat_map(|(kind, list)| list.iter().map(move |p| (kind, None, p)));
        for (kind, tab, p) in tabs.chain(pages) {
            let haystack = format!("{} {}", p.title, p.url).to_lowercase();
            if words.split_whitespace().all(|w| haystack.contains(w)) && seen.insert(p.url.clone()) {
                rows.push(if let Some(id) = tab {
                    Suggestion::Tab(id, p.clone())
                } else {
                    Suggestion::Saved(kind, p.clone())
                });
                if rows.len() >= max {
                    break;
                }
            }
        }
        Ok(rows)
    }

    fn submit(&mut self, index: usize) {
        let Some(edit) = &mut self.chrome.editor else { return };
        if edit.text.trim().is_empty() {
            return;
        }
        edit.engine = Self::engine();
        let Ok(rows) = self.suggestions() else { return };
        let Some(target) = rows.into_iter().nth(index) else { return };
        let active = self.active_tab();
        match target {
            Suggestion::Extensions => self.extension(Ext::Installed),
            Suggestion::Tab(id, _) => self.switch_tab(id),
            Suggestion::Saved(kind, p) => {
                if kind == "Pinned"
                    && let Some((_, tab)) = self.pinned_tab(&p)
                {
                    self.switch_tab(tab.id);
                } else if let Some(url) = address::external(&p.url) {
                    self.open(self.store.current, url, &p.title, active);
                }
            }
            Suggestion::Typed(Choice::Open(url)) if address::pairing(&url) => {
                self.chrome = Chrome::default();
                self.commands.push(Action::Pair(url.into()));
            }
            Suggestion::Typed(Choice::Open(url)) => self.open(self.store.current, url, "", active),
            Suggestion::Typed(Choice::Search(url, q)) => self.open(self.store.current, url, &q, active),
        }
    }

    fn manage(&mut self, panel: Panel) {
        self.chrome = Chrome { panel, ..Default::default() };
        if matches!(self.chrome.panel, Panel::Add | Panel::Rename | Panel::Folder) {
            self.focus();
        } else if self.chrome.panel == Panel::Browser {
            self.focus_guest();
        }
    }

    fn save_name(&mut self) {
        let Some(edit) = &self.chrome.editor else { return };
        let name = address::label(&edit.text, 40);
        if name.is_empty() {
            self.chrome.message = "Enter a space name.";
            return;
        }
        if self.chrome.panel == Panel::Add {
            self.store.add_space(name);
        } else if self.chrome.panel == Panel::Rename {
            self.space_mut().name = name;
        }
        self.manage(Panel::Browser);
        self.save();
    }

    fn toggle(&mut self, p: Page, pin: bool) {
        let (list, max) = if pin { (&mut self.store.pins, PINS) } else { (&mut self.space_mut().bookmarks, BOOKMARKS) };
        if let Some(i) = list.iter().position(|item| item.same(&p)) {
            list.remove(i);
            if pin {
                self.prune_pin_icons();
            }
        } else if list.len() < max {
            list.push(p);
        } else {
            self.chrome.message = if pin { "Unpin a page first." } else { "Remove a bookmark first." };
            return;
        }
        self.save();
    }

    fn activate(&mut self, control: Control) {
        use Control::*;
        self.chrome.message = "";
        match control {
            Field => {
                if self.chrome.editor.is_none() {
                    self.focus();
                }
            }
            Split => self.toggle_split(),
            BlockSite => {
                if let Some((host, enabled)) = self.site() {
                    let sites = &mut self.space_mut().unblocked;
                    if enabled {
                        sites.retain(|s| !s.strip_suffix(&host).is_some_and(|p| p.ends_with('.')));
                        sites.push(host);
                    } else {
                        sites.retain(|s| s != &host);
                    }
                    self.save();
                    self.commands.push(Action::Blocking(self.active_space().to_owned()));
                    self.activate(Reload);
                }
            }
            Reopen => {
                self.reopen_tab();
            }
            Extensions => self.extension(extensions::Ext::List),
            Ext(action) => self.extension(action),
            Menu => self.manage(Panel::Menu),
            Manage => self.manage(if matches!(self.chrome.panel, Panel::Browser | Panel::Menu) {
                Panel::Manage
            } else {
                Panel::Browser
            }),
            Add => {
                if self.store.spaces.len() < SPACES {
                    self.manage(Panel::Add);
                }
            }
            Rename => self.manage(Panel::Rename),
            Save => self.save_name(),
            Select(id) => self.switch_space(&id),
            New => {
                if self.space().tabs.len() == TABS {
                    self.chrome.message = "This space has 60 tabs. Close one first.";
                    return;
                }
                let id = self.store.new_id();
                self.space_mut().tabs.push(Tab { id, page: Page::new_tab(), runtime: Runtime::default() });
                self.select(self.store.current, Some(id));
                self.focus();
            }
            Close(id) => {
                self.close_tab(id);
            }
            Back | Forward | Reload | Stop => {
                if let Some(t) = self.space().current().filter(|t| t.runtime.live) {
                    let id = t.id;
                    let action = match control {
                        Back if t.runtime.back => Action::Back(id),
                        Forward if t.runtime.forward => Action::Forward(id),
                        Reload if t.runtime.failed => Action::Restart(id),
                        Reload => Action::Reload(id),
                        Stop => Action::Stop(id),
                        _ => return,
                    };
                    self.commands.push(action);
                    self.manage(Panel::Browser);
                    if let Some(t) = self.space_mut().tabs.iter_mut().find(|t| t.id == id) {
                        t.runtime.failed = false;
                        t.runtime.loading = !matches!(control, Stop);
                    }
                }
            }
            Pin(p) => {
                if self.overlay() {
                    self.manage(Panel::Browser);
                }
                if let Some(tab) = self.space().current().filter(|t| t.page.same(&p)) {
                    self.pin_tab(tab.id);
                } else {
                    self.toggle(p, true);
                }
            }
            Star(p) => {
                if self.overlay() {
                    self.manage(Panel::Browser);
                }
                self.toggle(p, false);
            }
            VisitPin(p) => {
                if let Some((_, tab)) = self.pinned_tab(&p) {
                    self.switch_tab(tab.id);
                } else {
                    self.activate(Visit(p));
                }
            }
            Visit(p) => {
                if let Some(url) = address::external(&p.url) {
                    let blank = self.space().current().filter(|t| t.page.blank()).map(|t| t.id);
                    self.open(self.store.current, url, &p.title, blank);
                }
            }
            Forget(p) => {
                self.space_mut().closed.retain(|t| !t.page.same(&p));
                self.space_mut().history.retain(|item| !item.same(&p));
                self.save();
            }
            Clear => {
                self.space_mut().closed.clear();
                self.space_mut().history.clear();
                self.save();
            }
            Pick(index) => self.submit(index),
        }
    }

    pub fn end_cycle(&mut self) -> bool {
        self.chrome.cycle.take().is_some()
    }

    fn cycle(&mut self, reverse: bool) {
        if self.space().tabs.len() < 2 {
            return;
        }
        let mut order = self.chrome.cycle.take().unwrap_or_else(|| {
            self.space_mut().remember();
            self.space().mru.clone()
        });
        order.retain(|&id| self.space().tabs.iter().any(|tab| tab.id == id));
        if order.len() < 2 {
            return;
        }
        let i = order.iter().position(|&id| Some(id) == self.active_tab()).unwrap_or(0);
        let next = order[(i + if reverse { order.len() - 1 } else { 1 }) % order.len()];
        self.space_mut().mru = order.clone();
        self.switch_tab(next);
        self.chrome.cycle = Some(order);
    }

    fn shortcut(&mut self, key: char) {
        use Control::*;
        match key {
            '\\' => self.activate(Split),
            't' => self.activate(New),
            'T' => self.activate(Reopen),
            'l' => {
                if self.chrome.panel != Panel::Browser {
                    self.chrome = Chrome::default();
                }
                if let Some(edit) = &mut self.chrome.editor {
                    edit.all = true;
                    edit.cursor = edit.text.len();
                } else {
                    self.focus();
                }
            }
            'w' => {
                if let Some(id) = self.active_tab() {
                    self.close_tab(id);
                }
            }
            'r' => self.activate(Reload),
            'd' => {
                if let Some(t) = self.space().current().filter(|t| t.page.web()) {
                    self.toggle(t.page.clone(), false);
                }
            }
            '[' => self.activate(Back),
            ']' => self.activate(Forward),
            '\t' => self.cycle(false),
            '1'..='9' => {
                let space = self.space();
                let index = match key {
                    '9' => space.tabs.len().saturating_sub(1),
                    _ => key as usize - '1' as usize,
                };
                if let Some(t) = space.tabs.get(index) {
                    self.switch_tab(t.id);
                }
            }
            _ => {}
        }
    }

    fn effects(&self) -> Vec<Effect> {
        vec![Effect::Focus(self.chrome.editor.is_some()), Effect::Redraw]
    }
}

impl Screen for Browser {
    fn clickable(&self, x: i32, y: i32) -> bool {
        self.hit(x, y).is_some()
    }

    fn enter(&mut self, query: &str) -> Vec<Effect> {
        if query == "new=space" {
            if self.store.spaces.len() < SPACES {
                self.manage(Panel::Add);
            } else {
                self.manage(Panel::Manage);
            }
        } else if query == "new=1" {
            self.activate(Control::New);
        } else {
            self.restore();
        }
        self.effects()
    }

    fn input(&mut self, event: Input) -> Vec<Effect> {
        if let Some((token, _)) = self.review() {
            match event {
                Input::Escape => {
                    self.extension(Ext::Review(*token, false));
                    return self.effects();
                }
                Input::Up => return self.input(Input::Scroll(-22)),
                Input::Down => return self.input(Input::Scroll(22)),
                Input::Home => return self.input(Input::Scroll(i32::MIN)),
                Input::End => return self.input(Input::Scroll(i32::MAX)),
                Input::Shortcut('w' | 'T' | 't' | '1'..='9' | '\t') | Input::BackTab | Input::Scroll(_) => {}
                _ => return vec![],
            }
        }
        match event {
            Input::Hover(..) => return vec![],
            Input::Scroll(delta) => {
                self.chrome.scroll = self.chrome.scroll.saturating_add(delta).clamp(0, self.chrome.limit);
                return vec![Effect::Redraw];
            }
            Input::Blur => {
                self.chrome.editor = None;
                if self.chrome.panel != Panel::Browser {
                    self.chrome = Chrome::default();
                }
            }
            Input::Escape => {
                if self.chrome.panel == Panel::Browser
                    && self.space().current().is_none_or(|t| t.page.blank())
                    && self.chrome.editor.as_ref().is_some_and(|e| !e.text.is_empty())
                {
                    self.focus();
                } else if self.chrome.editor.is_some() || self.chrome.panel != Panel::Browser {
                    self.chrome = Chrome::default();
                    self.focus_guest();
                } else if self.space().current().is_some_and(|t| t.runtime.loading) {
                    self.activate(Control::Stop);
                }
            }
            Input::Shortcut('c' | 'x') if self.chrome.editor.as_ref().is_some_and(|e| e.all) => {
                let edit = self.chrome.editor.as_mut().unwrap();
                let copy = edit.text.clone();
                if matches!(event, Input::Shortcut('x')) {
                    edit.edit(Input::Delete);
                }
                return vec![Effect::Copy(copy), Effect::Redraw];
            }
            Input::BackTab => self.cycle(true),
            Input::Shortcut(k) if k != 'a' => self.shortcut(k),
            Input::Enter if matches!(self.chrome.panel, Panel::Add | Panel::Rename) => self.save_name(),
            Input::Enter if self.chrome.panel != Panel::Browser => return vec![],
            Input::Enter => {
                if let Some(edit) = &self.chrome.editor {
                    self.submit(edit.selected);
                }
            }
            Input::Down | Input::Up if self.chrome.editor.is_some() => {
                let count = self.suggestions().unwrap_or_default().len();
                if let Some(edit) = &mut self.chrome.editor {
                    edit.selected = if matches!(event, Input::Down) {
                        (edit.selected + 1).min(count.saturating_sub(1))
                    } else {
                        edit.selected.saturating_sub(1)
                    };
                }
            }
            Input::Tab if self.chrome.editor.is_none() && self.chrome.panel == Panel::Browser => self.focus(),
            Input::Tab
                if self.chrome.panel == Panel::Browser && self.chrome.editor.as_ref().is_some_and(|e| e.dirty) =>
            {
                return self.input(Input::Down);
            }
            key => {
                if let Some(edit) = &mut self.chrome.editor {
                    edit.edit(key);
                    self.chrome.scroll = 0;
                    self.chrome.message = "";
                } else {
                    return vec![];
                }
            }
        }
        self.effects()
    }

    fn click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        let hit = self.hit(x, y).cloned();
        if let Some(control) = hit {
            self.activate(control);
        } else if self.overlay() {
            self.chrome = Chrome::default();
            self.focus_guest();
        } else if self.chrome.panel == Panel::Browser {
            self.chrome.editor = None;
        }
        self.effects()
    }

    fn draw(&mut self, c: &mut Canvas, area: Area) {
        self.paint(c, area);
    }
}

#[cfg(test)]
mod tests;
