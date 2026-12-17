mod resume;
pub(crate) use draw::{age, magnifier};
pub(crate) use resume::Saved;
mod draw;
mod editor;
mod list;

use crate::{
    markdown::{self as preview, Link, wrap},
    paint::Canvas,
    ui::{Area, Effect, Input, Screen},
};
pub(crate) use editor::Editor;
use serde_json::{Value, json};
use url::form_urlencoded::{Serializer, parse};

pub(crate) fn query(path: &str, pairs: &[(&str, &str)]) -> String {
    let args = Serializer::new(String::new()).extend_pairs(pairs).finish();
    if args.is_empty() { path.into() } else { format!("{path}?{args}") }
}

pub(crate) fn search_path(term: &str) -> String {
    query("/api/notes/search", &[("q", term)])
}

pub(crate) fn title(entry: &Value) -> String {
    if let Some(s) = entry["title"].as_str().filter(|s| !s.is_empty()) {
        return s.into();
    }
    let name = entry["path"].as_str().unwrap_or_default().rsplit('/').next().unwrap_or_default();
    if name.to_ascii_lowercase().ends_with(".md") { name[..name.len() - 3].to_owned() } else { name.into() }
}

fn resolve(path: &str, href: &str) -> Option<String> {
    if href.starts_with("#/") {
        return Some(href.into());
    }
    if let Ok(url) = url::Url::parse(href) {
        return (matches!(url.scheme(), "https" | "http" | "mailto")
            && url.username().is_empty()
            && url.password().is_none())
        .then(|| url.into());
    }
    let file = href.split('#').next()?;
    if !file.to_ascii_lowercase().ends_with(".md") || file.starts_with("//") || file.contains([':', '\\']) {
        return None;
    }
    let mut parts = Vec::new();
    if !file.starts_with('/') {
        parts.extend(path.split('/'));
        parts.pop();
    }
    for segment in file.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    Some(query("#/notes", &[("path", &parts.join("/"))]))
}

fn new_path(raw: &str) -> Option<String> {
    let path = raw.trim().trim_start_matches('/');
    if path.split('/').any(|s| matches!(s, "" | "." | "..")) || path.contains(['\\', '\0']) {
        return None;
    }
    Some(if path.to_ascii_lowercase().ends_with(".md") { path.into() } else { format!("{path}.md") })
}

#[derive(Default, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
enum Mode {
    #[default]
    Read,
    Edit,
    Split,
}
#[derive(Default, Clone, Copy, PartialEq)]
enum Focus {
    #[default]
    None,
    Search,
    Name,
    Body,
}
#[derive(Clone)]
enum Action {
    Search,
    New,
    Name,
    Create,
    Open(String, Option<usize>),
    Group(String),
    Link(String),
    Pan(usize, i32),
    PanSource(usize, i32, bool),
    Close,
    Layout(Mode),
    Body,
    Save,
    Copy,
    Compare,
    Reload,
    Confirm,
    Cancel,
}

#[derive(Default)]
struct Conflict {
    exists: bool,
    remote: Option<Editor>,
    show: bool,
}

#[derive(Default)]
struct Document {
    path: String,
    revision: Option<String>,
    base: String,
    body: Editor,
    lock: &'static str,
    saving: Option<String>,
    error: String,
    warning: String,
    conflict: Option<Conflict>,
    preview: Option<preview::Layout>,
    position: Option<(usize, i32)>,
    wiki: std::collections::HashMap<String, String>,
}

fn lock(v: &Value) -> &'static str {
    if v["redacted"] == true {
        "Read-only. This note contains redacted secrets."
    } else if v["truncated"] == true {
        "Read-only. This note was too large to load in full."
    } else {
        ""
    }
}

impl Document {
    fn link(&self, link: Link<'_>) -> Option<String> {
        match link {
            Link::Wiki(target) => self.wiki.get(target).map(|path| query("#/notes", &[("path", path)])),
            Link::Href(href) => resolve(&self.path, href),
        }
    }

    fn wiki_request(&self) -> Option<Effect> {
        (self.lock.is_empty() && self.base.contains("[["))
            .then(|| Effect::Get(query("/api/notes/links", &[("path", &self.path)])))
    }

    fn dirty(&self) -> bool {
        self.body.text != self.base
    }
    fn can_save(&self) -> bool {
        self.dirty() && self.lock.is_empty() && self.saving.is_none() && self.conflict.is_none()
    }
}

#[derive(PartialEq)]
enum Read {
    Resume,
    Open(Option<usize>),
    Compare,
    Reload,
}

#[derive(Default)]
pub struct Notes {
    cached: bool,
    received: u64,
    search: Editor,
    entries: Vec<Value>,
    rows: Vec<list::Row>,
    collapsed: std::collections::HashSet<String>,
    list_message: String,
    list_scroll: i32,
    selected: usize,
    reveal: bool,
    request: String,
    doc: Option<Document>,
    loading: Option<(String, Read)>,
    open_error: String,
    name: Option<Editor>,
    invalid: bool,
    mode: Mode,
    focus: Focus,
    confirm: Option<Action>,
    preview_scroll: i32,
    preview_height: i32,
    hits: Vec<(Area, Action)>,
    pointer: (i32, i32),
    list_area: Option<Area>,
    body_area: Option<Area>,
}

impl Notes {
    pub fn naming(&self) -> bool {
        self.name.is_some()
    }

    pub fn dirty(&self) -> bool {
        self.doc.as_ref().is_some_and(|d| d.dirty() || d.saving.is_some())
    }

    fn list(&mut self) -> Vec<Effect> {
        let term = self.search.text.trim();
        self.request = if term.is_empty() { "/api/notes?limit=200".into() } else { search_path(term) };
        self.list_message = if term.is_empty() { "Loading…" } else { "Searching…" }.into();
        self.entries.clear();
        self.rows.clear();
        self.list_scroll = 0;
        self.selected = 0;
        vec![Effect::Get(self.request.clone())]
    }

    fn focus(&mut self, focus: Focus) -> Vec<Effect> {
        self.focus = focus;
        vec![Effect::Focus(focus != Focus::None), Effect::Redraw]
    }

    fn read(&mut self, path: String, kind: Read) -> Vec<Effect> {
        self.open_error.clear();
        let url = query("/api/notes/read", &[("path", &path)]);
        self.loading = Some((path, kind));
        vec![Effect::Get(url)]
    }

    fn activate(&mut self, action: Action, confirmed: bool) -> Vec<Effect> {
        if let Action::Open(ref path, offset) = action
            && self
                .doc
                .as_ref()
                .is_some_and(|d| d.path == *path && (offset.is_none() || d.dirty() || d.saving.is_some()))
        {
            return vec![];
        }
        if matches!(action, Action::Open(..) | Action::Close | Action::Create | Action::Reload) {
            if self.doc.as_ref().is_some_and(|d| d.saving.is_some()) {
                return vec![];
            }
            if !confirmed && (self.dirty() || matches!(action, Action::Reload)) {
                self.confirm = Some(action);
                return self.focus(Focus::None);
            }
        }
        match action {
            Action::Confirm => {
                if let Some(next) = self.confirm.take() {
                    return self.activate(next, true);
                }
            }
            Action::Cancel => {
                if self.confirm.take().is_none() {
                    self.name = None;
                }
                return self.focus(if self.name.is_some() {
                    Focus::Name
                } else if self.mode != Mode::Read && self.doc.is_some() {
                    Focus::Body
                } else {
                    Focus::None
                });
            }
            Action::New => {
                self.name = Some(Editor::new(self.search.text.trim().into()));
                self.invalid = false;
                return self.focus(Focus::Name);
            }
            Action::Create => {
                let Some(path) = self.name.as_ref().and_then(|n| new_path(&n.text)) else {
                    self.invalid = true;
                    return vec![Effect::Redraw];
                };
                let name = path.rsplit('/').next().unwrap();
                let body = Editor::new(format!("# {}\n\n", &name[..name.len() - 3]));
                self.doc = Some(Document { path, body, ..Default::default() });
                self.name = None;
                self.loading = None;
                self.open_error.clear();
                self.preview_scroll = 0;
                if self.mode == Mode::Read {
                    self.mode = Mode::Edit
                }
                return self.focus(Focus::Body);
            }
            Action::Group(name) => {
                if !self.collapsed.remove(&name) {
                    self.collapsed.insert(name);
                }
                self.group_rows();
            }
            Action::Open(path, offset) => {
                self.doc = None;
                self.preview_scroll = 0;
                let mut effects = self.focus(Focus::None);
                effects.extend(self.read(path, Read::Open(offset)));
                return effects;
            }
            Action::PanSource(index, dir, remote) => {
                if let Some(doc) = &mut self.doc {
                    let editor = if remote {
                        doc.conflict.as_mut().and_then(|c| c.remote.as_mut())
                    } else {
                        Some(&mut doc.body)
                    };
                    if let Some(editor) = editor {
                        editor.pan(index, dir);
                    }
                }
            }
            Action::Pan(index, dir) => {
                if let Some(layout) = self.doc.as_mut().and_then(|d| d.preview.as_mut()) {
                    layout.pan(index, dir);
                }
            }
            Action::Link(url) => {
                if url.starts_with("#/") {
                    return vec![Effect::Navigate(url)];
                }
                return vec![Effect::External(url)];
            }
            Action::Close => {
                self.doc = None;
                self.loading = None;
                self.open_error.clear();
                return self.focus(Focus::None);
            }
            Action::Layout(mode) => {
                if self.mode != mode
                    && let Some(d) = &mut self.doc
                {
                    d.position = if self.mode == Mode::Edit {
                        d.body.position()
                    } else {
                        d.preview.as_ref().map(|layout| layout.position(self.preview_scroll))
                    };
                }
                self.mode = mode;
                if let Some(conflict) = self.doc.as_mut().and_then(|d| d.conflict.as_mut()) {
                    conflict.show = false
                }
                return self.focus(if mode == Mode::Read { Focus::None } else { Focus::Body });
            }
            Action::Save if self.cached => return vec![],
            Action::Save => {
                if let Some(d) = &mut self.doc
                    && d.can_save()
                {
                    d.saving = Some(d.body.text.clone());
                    d.error.clear();
                    d.warning.clear();
                    return vec![
                        Effect::Put(
                            "/api/notes".into(),
                            json!({"path":d.path,"revision":d.revision,"body":d.body.text}),
                        ),
                        Effect::Redraw,
                    ];
                }
            }
            Action::Copy => {
                if let Some(d) = &self.doc {
                    return vec![Effect::Copy(d.body.text.clone())];
                }
            }
            Action::Compare | Action::Reload => {
                if let Some(d) = &mut self.doc
                    && let Some(conflict) = &mut d.conflict
                    && conflict.exists
                    && self.loading.is_none()
                {
                    d.error.clear();
                    if matches!(action, Action::Reload) {
                        let path = d.path.clone();
                        return self.read(path, Read::Reload);
                    }
                    if conflict.remote.is_none() {
                        let path = d.path.clone();
                        return self.read(path, Read::Compare);
                    }
                    conflict.show = !conflict.show;
                    if conflict.show {
                        self.mode = Mode::Edit
                    }
                }
            }
            Action::Search => return self.focus(Focus::Search),
            Action::Name => return self.focus(Focus::Name),
            Action::Body => return self.focus(Focus::Body),
        }
        vec![Effect::Redraw]
    }

    fn save_result(&mut self, status: u16, v: Value, error: String) -> Vec<Effect> {
        let Some(d) = &mut self.doc else { return vec![] };
        let Some(sent) = d.saving.take() else { return vec![] };
        if status == 409 {
            d.conflict = Some(Conflict { exists: v["revision"].is_string(), ..Default::default() });
        } else if (200..300).contains(&status)
            && v["path"] == d.path
            && let Some(rev) = v["revision"].as_str().filter(|r| !r.is_empty())
        {
            let created = d.revision.is_none();
            d.revision = Some(rev.into());
            d.base = sent;
            d.lock = lock(&v);
            d.warning = v["commit_error"].as_str().unwrap_or_default().into();
            let links = d.wiki_request();
            let mut effects = if created { self.list() } else { vec![Effect::Redraw] };
            effects.extend(links);
            return effects;
        } else {
            d.error = error
        }
        vec![Effect::Redraw]
    }

    fn scroll(&mut self, delta: i32) {
        let (x, y) = self.pointer;
        let target = if self.list_area.is_some_and(|a| a.contains(x, y)) || self.doc.is_none() {
            &mut self.list_scroll
        } else if let Some(d) = &mut self.doc
            && self.body_area.is_some_and(|a| a.contains(x, y))
        {
            &mut d.body.scroll
        } else if let Some(remote) =
            self.doc.as_mut().and_then(|d| d.conflict.as_mut()).filter(|c| c.show).and_then(|c| c.remote.as_mut())
        {
            &mut remote.scroll
        } else {
            &mut self.preview_scroll
        };
        *target = target.saturating_add(delta).max(0);
    }
}

impl Screen for Notes {
    fn popup_open(&self) -> bool {
        self.name.is_some() || self.confirm.is_some()
    }

    fn before_caret(&self) -> Option<char> {
        match self.focus {
            Focus::Search => self.search.before_caret(),
            Focus::Name => self.name.as_ref()?.before_caret(),
            Focus::Body => self.doc.as_ref()?.body.before_caret(),
            Focus::None => None,
        }
    }

    fn enter(&mut self, raw: &str) -> Vec<Effect> {
        let mut path = None;
        let mut offset = None;
        for (k, v) in parse(raw.trim_start_matches('?').as_bytes()) {
            match k.as_ref() {
                "offset" => offset = Some(v.parse().unwrap_or(usize::MAX)),
                "q" => self.search = Editor::new(v.into_owned()),
                "path" if !v.is_empty() => path = Some(v.into_owned()),
                _ => {}
            }
        }
        let mut out = self.list();
        if let Some(p) = path {
            self.confirm = None;
            self.name = None;
            out.extend(self.activate(Action::Open(p, offset), false));
        } else {
            out.push(Effect::Focus(self.focus != Focus::None))
        }
        out
    }

    fn refresh(&mut self) -> Vec<Effect> {
        if self.cached {
            return self.revalidate();
        }
        self.list()
    }

    fn update(&mut self, path: &str, status: u16, v: Value) -> Vec<Effect> {
        let ok = (200..300).contains(&status);
        let error = match status {
            0 => "Server unreachable.".into(),
            200..=299 => "Invalid response from server.".into(),
            _ => v["error"].as_str().map(str::to_owned).unwrap_or_else(|| format!("HTTP {status}")),
        };
        if path == "/api/notes" {
            return self.save_result(status, v, error);
        }
        if path.starts_with("/api/notes/links?") {
            if ok
                && let Some(doc) = &mut self.doc
                && doc.lock.is_empty()
                && path == query("/api/notes/links", &[("path", &doc.path)])
                && let Some(links) = v["outgoing"].as_array()
            {
                doc.wiki = links
                    .iter()
                    .filter_map(|link| Some((link["target"].as_str()?.to_owned(), link["path"].as_str()?.to_owned())))
                    .collect();
                doc.preview = None;
            }
            return vec![Effect::Redraw];
        }
        if path == self.request {
            self.request.clear();
            if ok && let Value::Array(entries) = v {
                if self.doc.is_none() {
                    self.cached = false;
                    self.received = crate::shell::header::now();
                }
                self.entries =
                    entries.into_iter().filter(|n| n["path"].as_str().is_some_and(|p| !p.is_empty())).collect();
                self.group_rows();
                self.list_message = if !self.entries.is_empty() {
                    ""
                } else if self.search.text.trim().is_empty() {
                    "No notes yet."
                } else {
                    "No matching notes."
                }
                .into();
            } else {
                self.list_message =
                    if status == 404 { "Notes are not configured on this server.".into() } else { error }
            }
        } else if let Some((p, _)) = &self.loading
            && path == query("/api/notes/read", &[("path", p)])
        {
            let (p, kind) = self.loading.take().unwrap();
            if ok
                && v["path"] == p
                && let Some(body) = v["body"].as_str()
                && let Some(rev) = v["revision"].as_str().filter(|s| !s.is_empty())
            {
                self.cached = false;
                self.received = crate::shell::header::now();
                if kind == Read::Resume
                    && self.dirty()
                    && let Some(doc) = &mut self.doc
                {
                    // Keep edits made while the refresh was outstanding. Only a
                    // matching server version can still accept this draft.
                    if doc.revision.as_deref() != Some(rev) || doc.base != body || !lock(&v).is_empty() {
                        doc.conflict = Some(Conflict { exists: true, ..Default::default() });
                    }
                    return vec![Effect::Redraw];
                }
                if kind == Read::Compare {
                    if let Some(c) = self.doc.as_mut().and_then(|d| d.conflict.as_mut()) {
                        c.remote = Some(Editor::document(body.into()));
                        c.show = true;
                        self.mode = Mode::Edit;
                    }
                } else {
                    let mut editor = Editor::document(body.into());
                    let position = if let Read::Open(Some(offset)) = kind {
                        self.mode = Mode::Edit;
                        // Keep the start of the append near the top, with a few lines of context.
                        Some((editor.jump(offset), -56))
                    } else {
                        None
                    };
                    if kind == Read::Resume {
                        editor.scroll = self.doc.as_ref().map_or(0, |d| d.body.scroll);
                    } else {
                        self.preview_scroll = 0;
                    }
                    self.doc = Some(Document {
                        path: p,
                        base: body.into(),
                        body: editor,
                        position,
                        revision: Some(rev.into()),
                        lock: lock(&v),
                        ..Default::default()
                    });
                    let mut effects = if self.mode != Mode::Read && self.focus == Focus::None && self.name.is_none() {
                        self.focus(Focus::Body)
                    } else {
                        vec![Effect::Redraw]
                    };
                    effects.extend(self.doc.as_ref().and_then(Document::wiki_request));
                    return effects;
                }
            } else if kind == Read::Resume {
                if matches!(status, 403 | 404) && !self.dirty() {
                    self.doc = None;
                    self.cached = false;
                }
            } else if let Some(d) = &mut self.doc {
                d.error = error
            } else {
                self.open_error = if status == 404 { format!("Not found: {p}") } else { error }
            }
        }
        vec![Effect::Redraw]
    }

    fn input(&mut self, event: Input) -> Vec<Effect> {
        match event {
            Input::Hover(x, y) => {
                self.pointer = (x, y);
                return vec![];
            }
            Input::Blur => return self.focus(Focus::None),
            Input::Escape if self.confirm.is_some() || self.name.is_some() => {
                return self.activate(Action::Cancel, false);
            }
            _ if self.confirm.is_some() => return vec![],
            Input::Enter if self.name.is_some() => return self.activate(Action::Create, false),
            _ if self.name.is_some() => return self.name.as_mut().unwrap().input(event, false, true).1,
            Input::Scroll(delta) => {
                self.scroll(delta);
                return vec![Effect::Redraw];
            }
            Input::Shortcut('s') => return self.activate(Action::Save, false),
            Input::Shortcut('n') => return self.activate(Action::New, false),
            Input::Shortcut('f') if self.list_area.is_some() => return self.focus(Focus::Search),
            Input::Escape if self.focus == Focus::Search => {
                if self.search.text.is_empty() {
                    return self.focus(Focus::None);
                }
                self.search = Editor::new(String::new());
                let mut effects = self.list();
                effects.push(Effect::Redraw);
                return effects;
            }
            Input::Escape => return self.activate(Action::Close, false),
            _ => {}
        }
        match self.focus {
            Focus::Search => match event {
                Input::Up | Input::Down => {
                    self.select_next(matches!(event, Input::Up));
                    return vec![Effect::Redraw];
                }
                Input::Enter => {
                    if let Some(p) = self.entries.get(self.selected).and_then(|n| n["path"].as_str()) {
                        return self.activate(Action::Open(p.into(), None), false);
                    }
                }
                _ => {
                    let (changed, mut effects) = self.search.input(event, false, true);
                    if changed {
                        effects.extend(self.list())
                    }
                    return effects;
                }
            },
            Focus::Body => {
                if let Some(d) = &mut self.doc {
                    let editable = d.lock.is_empty() && !matches!(self.loading, Some((_, Read::Reload)));
                    let (edited, effects) = d.body.input(event, true, editable);
                    if edited {
                        d.preview = None;
                    }
                    return effects;
                }
            }
            _ => {
                if matches!(event, Input::Left | Input::Right)
                    && let Some(layout) = self.doc.as_mut().and_then(|d| d.preview.as_mut())
                    && let Some(index) = layout.visible_overflow(self.preview_scroll, self.preview_height)
                {
                    layout.pan(index, if matches!(event, Input::Left) { -1 } else { 1 });
                    return vec![Effect::Redraw];
                }
                if matches!(event, Input::Up | Input::Down) {
                    let delta = if matches!(event, Input::Down) { 52 } else { -52 };
                    if self.doc.is_some() {
                        self.preview_scroll = (self.preview_scroll + delta).max(0)
                    } else {
                        self.list_scroll = (self.list_scroll + delta).max(0)
                    }
                    return vec![Effect::Redraw];
                }
            }
        }
        vec![]
    }

    fn clickable(&self, x: i32, y: i32) -> bool {
        self.hits.iter().any(|(area, _)| area.contains(x, y))
    }

    fn click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        self.pointer = (x, y);
        if let Some((_, action)) = self.hits.iter().rev().find(|(a, _)| a.contains(x, y)).cloned() {
            match &action {
                Action::Body => {
                    if let Some(d) = &mut self.doc {
                        d.body.click(x, y)
                    }
                }
                Action::Search => self.search.click(x, y),
                Action::Name => {
                    if let Some(n) = &mut self.name {
                        n.click(x, y)
                    }
                }
                _ => {}
            }
            return self.activate(action, false);
        }
        vec![]
    }
    fn draw(&mut self, c: &mut Canvas, a: Area) {
        self.render(c, a)
    }
}

#[cfg(test)]
impl Notes {
    /// The search field and the open note's body.
    pub(crate) fn typed(&self) -> (&str, &str) {
        (&self.search.text, self.doc.as_ref().map_or("", |d| &d.body.text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_links_are_scoped() {
        assert_eq!(resolve("a/b/c.md", "../d.md#title").as_deref(), Some("#/notes?path=a%2Fd.md"));
        assert_eq!(resolve("", "../a.md").as_deref(), Some("#/notes?path=a.md"));
        for link in ["javascript:alert(1)", "file:///draft.md", "//other/site.md", "data:text/html,x"] {
            assert!(resolve("a.md", link).is_none());
        }
    }

    #[test]
    fn wide_tables_pan_and_click_only_inside_the_viewport() {
        let mut n = Notes::default();
        let mut c = Canvas::new();
        let a = Area { x: 0, y: 0, w: 340, h: 420 };
        let src = "| Week | Plot | Sampling date | Observation | Reference |\n|-|-|-|-|-|\n| 12 | [[East|Orchard]] | 2026-06-01 | Clear skies | [Field guide](guide.md) |";
        n.enter("path=entry.md");
        let effects =
            n.update("/api/notes/read?path=entry.md", 200, json!({"path":"entry.md","revision":"1","body":src}));
        assert!(effects.iter().any(|e| matches!(e,Effect::Get(url) if url=="/api/notes/links?path=entry.md")));
        n.update("/api/notes/links?path=entry.md", 200, json!({"outgoing":[{"target":"East","path":"Plots/East.md"}]}));
        c.start(595, 735, 1.75);
        n.draw(&mut c, a);
        let click_link = |n: &mut Notes, expected: &str| {
            let hit = n
                .hits
                .iter()
                .find_map(|(area, action)| matches!(action,Action::Link(url) if url==expected).then_some(*area))
                .unwrap();
            assert!(hit.x >= 16 && hit.x + hit.w <= a.w - 16);
            assert!(matches!(&n.click(hit.x+hit.w/2,hit.y+hit.h/2)[..],[Effect::Navigate(path)] if path==expected));
        };
        click_link(&mut n, "#/notes?path=Plots%2FEast.md");
        let pan = n.hits.iter().find(|(_, action)| matches!(action, Action::Pan(_, 1))).unwrap().0;
        n.click(pan.x + 4, pan.y + 4);
        n.draw(&mut c, a);
        click_link(&mut n, "#/notes?path=guide.md");
        n.input(Input::Left);
        n.draw(&mut c, a);
        click_link(&mut n, "#/notes?path=Plots%2FEast.md");
        assert!(!n.dirty());
        assert_eq!(n.doc.as_ref().unwrap().body.text, src);
        n.activate(Action::Layout(Mode::Split), false);
        n.input(Input::Text("New ".into()));
        assert!(n.doc.as_ref().unwrap().preview.is_none());
        n.draw(&mut c, a);
        assert!(n.doc.as_ref().unwrap().preview.is_some());
    }

    #[test]
    fn switching_modes_keeps_the_visible_source_block() {
        let mut n = Notes::default();
        let mut c = Canvas::new();
        c.start(1100, 600, 1.);
        let a = Area { x: 0, y: 0, w: 1100, h: 600 };
        let body = "# Page\n\n## Section\n\n- One item\n- A second item\n\n".repeat(20);
        n.doc = Some(Document { path: "journal/entry.md".into(), body: Editor::document(body), ..Default::default() });
        n.draw(&mut c, a);
        n.preview_scroll = 610;
        n.activate(Action::Layout(Mode::Edit), false);
        n.draw(&mut c, a);
        assert!(n.doc.as_ref().unwrap().body.scroll > 400);
        n.activate(Action::Layout(Mode::Read), false);
        n.draw(&mut c, a);
        assert!(n.preview_scroll.abs_diff(610) < 30);
    }

    fn draft() -> Notes {
        let mut n = Notes::default();
        n.input(Input::Shortcut('n'));
        n.input(Input::Text("/demo/test".into()));
        n.input(Input::Enter);
        assert!(n.dirty());
        n
    }

    #[test]
    fn notes_dialog_owns_clicks_and_preserves_an_existing_draft() {
        let mut n = draft();
        let mut c = Canvas::new();
        let a = Area { x: 44, y: 0, w: 1246, h: 1080 };
        c.start(1720, 1440, 4. / 3.);
        n.draw(&mut c, a);
        let new = n.hits.iter().find(|(_, act)| matches!(act, Action::New)).unwrap().0;
        n.click(new.x + 8, new.y + 8);
        assert!(n.popup_open());
        n.draw(&mut c, a);
        assert!(!n.hits.iter().any(|(_, act)| matches!(act, Action::Body | Action::Layout(_))));
        n.input(Input::Text("Lab/experiment".into()));
        n.input(Input::Enter);
        assert!(n.confirm.is_some());
        n.draw(&mut c, a);
        n.click(4, 400);
        assert!(n.confirm.is_none() && n.name.is_some());
        n.click(4, 400);
        assert!(!n.popup_open());
        assert_eq!(n.typed().1, "# test\n\n");
        assert!(n.dirty());
    }

    #[test]
    fn cached_note_cannot_save_before_revalidation() {
        let mut n = Notes::default();
        n.enter("path=doc.md");
        let doc = json!({"path":"doc.md","revision":"rev","body":"clean"});
        n.update("/api/notes/read?path=doc.md", 200, doc.clone());
        let mut restored = Notes::default();
        restored.restore(n.snapshot());
        restored.doc.as_mut().unwrap().body.text.push('!');
        assert!(restored.activate(Action::Save, false).is_empty());
        restored.refresh();
        restored.update("/api/notes/read?path=doc.md", 200, doc);
        assert_eq!(restored.doc.as_ref().unwrap().body.text, "clean!");
        assert!(matches!(restored.activate(Action::Save, false).first(), Some(Effect::Put(..))));
    }

    #[test]
    fn save_acknowledges_only_submitted_edits() {
        let mut n = draft();
        n.input(Input::Text("Café Привіт🌱".into()));
        n.input(Input::Left);
        n.input(Input::Backspace);
        n.input(Input::Delete);
        let put = n.input(Input::Shortcut('s'));
        assert!(
            matches!(&put[0],Effect::Put(path,body) if path=="/api/notes" && body==&json!({"path":"demo/test.md","revision":null,"body":"# test\n\nCafé Приві"}))
        );
        n.input(Input::Text("т".into()));
        n.input(Input::Escape);
        n.update("/api/notes", 200, json!({"path":"demo/test.md","revision":"first","commit_error":"failed"}));
        assert!(n.dirty());
        assert!(!n.doc.as_ref().unwrap().warning.is_empty());
        let second = n.input(Input::Shortcut('s'));
        assert!(
            matches!(&second[0],Effect::Put(_,body) if body["revision"]=="first" && body["body"]=="# test\n\nCafé Привіт")
        );
    }

    #[test]
    fn append_links_open_the_utf8_offset_or_end_without_losing_edits() {
        for (offset, expected) in [("6", "λ🙂!end"), ("end", "λ🙂end!"), ("2", "λ!🙂end"), ("500", "λ🙂end!")]
        {
            let mut notes = Notes::default();
            notes.enter(&format!("path=Inbox.md&offset={offset}"));
            notes.update(
                "/api/notes/read?path=Inbox.md",
                200,
                json!({"path":"Inbox.md","body":"λ🙂end","revision":"one"}),
            );
            notes.input(Input::Text("!".into()));
            notes.enter("path=Inbox.md&offset=0");
            assert_eq!(notes.doc.as_ref().unwrap().body.text, expected);
            assert!(notes.dirty());
        }
    }

    #[test]
    fn conflict_and_failed_reload_keep_draft() {
        let mut n = draft();
        n.input(Input::Shortcut('s'));
        n.update("/api/notes", 409, json!({"revision":"other"}));
        assert!(!n.doc.as_ref().unwrap().can_save());
        n.activate(Action::Compare, false);
        let url = "/api/notes/read?path=demo%2Ftest.md";
        n.update(url, 200, json!({"path":"demo/test.md","body":"remote","revision":"other"}));
        assert!(n.doc.as_ref().unwrap().conflict.as_ref().unwrap().show);
        n.activate(Action::Reload, false);
        assert!(n.confirm.is_some());
        n.activate(Action::Confirm, false);
        n.update(url, 503, Value::Null);
        n.enter("path=next.md");
        assert!(n.confirm.is_some());
        n.input(Input::Escape);
        assert!(matches!(&n.activate(Action::Copy,false)[0],Effect::Copy(body) if body=="# test\n\n"));
    }

    #[test]
    fn escape_clears_the_query_then_gives_the_keyboard_back_to_the_page() {
        let mut n = Notes::default();
        n.enter("");
        n.input(Input::Shortcut('n'));
        n.input(Input::Escape);
        assert!(n.focus == Focus::None);
        n.focus(Focus::Search);
        n.input(Input::Text("q".into()));
        assert_eq!(n.search.text, "q");
        let cleared = n.input(Input::Escape);
        assert!(n.search.text.is_empty() && n.focus == Focus::Search);
        assert!(cleared.iter().any(|e| matches!(e, Effect::Get(path) if path == "/api/notes?limit=200")));
        let released = n.input(Input::Escape);
        assert!(n.focus == Focus::None && matches!(released[0], Effect::Focus(false)));
        // Escape with nothing to leave never takes the field back.
        n.input(Input::Escape);
        assert!(n.focus == Focus::None);
    }

    #[test]
    fn late_responses_and_incomplete_reads_are_safe() {
        let mut n = Notes::default();
        n.enter("q=a&path=a.md");
        n.enter("q=b&path=b.md");
        n.update("/api/notes/search?q=a", 200, json!([{"path":"a.md"}]));
        n.update("/api/notes/read?path=a.md", 200, json!({"path":"a.md","body":"old","revision":"a"}));
        assert!(n.entries.is_empty() && n.doc.is_none());
        n.update(
            "/api/notes/read?path=b.md",
            200,
            json!({"path":"b.md","body":"masked","revision":"b","redacted":true}),
        );
        n.activate(Action::Layout(Mode::Edit), false);
        n.input(Input::Text("x".into()));
        assert!(!n.dirty());
        assert!(!n.input(Input::Shortcut('s')).iter().any(|effect| matches!(effect, Effect::Put(..))));
        assert!(new_path("demo/../note").is_none());
    }
}
