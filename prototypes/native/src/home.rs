mod draw;
mod energy;
use crate::{
    paint::Canvas,
    popup::readout::Readout,
    storage::shared::title_case as display,
    ui::{Area, Effect, Input, Screen},
};
pub(crate) use energy::Highlight;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::{Duration, Instant},
};

pub const API: &str = "/api/home";
const CONTROL: &str = "/api/home/control";
const HISTORY: &str = "/api/home/history/";
const ORDER: [&str; 9] =
    ["sensor", "binary_sensor", "light", "switch", "number", "select", "button", "scene", "climate"];

#[derive(Deserialize)]
struct Entity {
    entity_id: String,
    area: Option<String>,
    state: String,
    attributes: Value,
    disabled: bool,
    #[serde(default)]
    limited: bool,
}

impl Entity {
    fn domain(&self) -> &str {
        self.entity_id.split_once('.').map_or("", |p| p.0)
    }
    fn name(&self) -> String {
        self.attributes["friendly_name"].as_str().filter(|s| !s.is_empty() && *s != self.entity_id).map_or_else(
            || display(&self.entity_id.split_once('.').map_or("", |p| p.1).replace('_', " ")),
            str::to_owned,
        )
    }
    fn area(&self) -> &str {
        self.area.as_deref().map(str::trim).filter(|a| !a.is_empty()).unwrap_or("Unassigned")
    }
    fn class(&self) -> &str {
        self.attributes["device_class"].as_str().unwrap_or("")
    }
    fn unit(&self) -> &str {
        self.attributes["unit_of_measurement"].as_str().unwrap_or("")
    }
    fn available(&self) -> bool {
        self.state != "unavailable"
    }
    fn is_reading(&self) -> bool {
        matches!(self.domain(), "sensor" | "binary_sensor")
    }
    fn reading(&self) -> String {
        if !self.available() || self.state == "unknown" {
            return display(&self.state);
        }
        if self.domain() == "climate"
            && let Some(t) = self.attributes["temperature"].as_f64()
        {
            return format!("{}   {t}°", display(&self.state));
        }
        if !self.unit().is_empty() {
            return format!("{} {}", self.state, self.unit());
        }
        match self.state.as_str() {
            "on" | "off" | "closed" | "open" => display(&self.state),
            _ => self.state.clone(),
        }
    }
    fn control(&self) -> Option<&'static str> {
        if self.limited {
            return None;
        }
        Some(match self.domain() {
            "switch" | "light" => {
                if self.state == "on" {
                    "Turn off"
                } else {
                    "Turn on"
                }
            }
            "number" | "climate" => "Set",
            "select" => "Choose",
            "button" => "Press",
            "scene" => "Activate",
            _ => return None,
        })
    }
}

#[derive(Deserialize)]
struct Outage {
    since: u64,
    reason: String,
}

#[derive(Default, PartialEq, Eq)]
enum Connection {
    #[default]
    Checking,
    Verified,
    Retrying(u16),
}

#[derive(Deserialize)]
struct Snapshot {
    outage: Option<Outage>,
    revision: u64,
    stale: bool,
    entities: Vec<Entity>,
}
#[derive(Clone, Copy, Deserialize, PartialEq)]
struct Sample {
    at: u64,
    value: f64,
}

#[derive(Clone)]
enum Action {
    Pin(String),
    Drag(usize),
    Refresh,
    Search,
    Clear,
    Apply,
    Detail(String),
    Close,
    Control(String),
    Adjust(i32),
}

struct Edit {
    id: String,
    value: String,
    choices: Vec<String>,
    replace: bool,
    step: f64,
}

impl Edit {
    fn new(e: &Entity) -> Self {
        let value = if e.domain() == "climate" {
            e.attributes["temperature"].as_f64().map(|n| n.to_string()).unwrap_or_default()
        } else {
            e.state.clone()
        };
        let choices = serde_json::from_value(e.attributes["options"].clone()).unwrap_or_default();
        let step =
            e.attributes[if e.domain() == "climate" { "target_temp_step" } else { "step" }].as_f64().unwrap_or(1.);
        Self { id: e.entity_id.clone(), value, choices, step, replace: true }
    }
    fn adjust(&mut self, dir: i32) {
        if self.choices.is_empty() {
            if let Ok(v) = self.value.parse::<f64>() {
                self.value = (((v + dir as f64 * self.step) * 1e6).round() / 1e6).to_string();
            }
        } else {
            let i = self.choices.iter().position(|s| s == &self.value).unwrap_or(0);
            let j = (i as i32 + dir).rem_euclid(self.choices.len() as i32);
            self.value.clone_from(&self.choices[j as usize]);
        }
        self.replace = true;
    }
}

#[derive(Clone, Copy)]
struct Drag {
    from: usize,
    cursor: (i32, i32),
}

#[derive(Default)]
pub struct Home {
    // Legacy deep links and restart snapshots anchor Overview at the first pin.
    pub(crate) pinned: bool,
    pins: Vec<String>,
    pins_changed: bool,
    drag: Option<Drag>,
    slots: Vec<(Area, usize)>,
    snapshot: Option<Snapshot>,
    connection: Connection,
    shown: bool,
    next: Option<Instant>,
    scroll: i32,
    query: crate::notes::Editor,
    searching: bool,
    checked: u64,
    detail: Option<String>,
    detail_page: crate::storage::shared::Page,
    highlights: Option<Vec<Highlight>>,
    samples: HashMap<String, Vec<Sample>>,
    queue: VecDeque<String>,
    fetching: Option<String>,
    hits: Vec<(Area, Action)>,
    hints: draw::Hints,
    menu: Option<draw::Menu>,
    hover: Option<Readout>,
    pub(crate) hover_dirty: bool,
    edit: Option<Edit>,
    pending: Option<String>,
    failed: Option<String>,
}

pub(crate) fn readings(body: Value) -> Vec<(String, String)> {
    let Ok(snapshot) = serde_json::from_value::<Snapshot>(body) else { return vec![] };
    let mut entities: Vec<_> = snapshot
        .entities
        .into_iter()
        .filter(|e| !e.disabled && e.is_reading())
        .map(|e| (format!("{} · {}", e.name(), e.area()), e.entity_id))
        .collect();
    entities.sort();
    entities
}

#[derive(serde::Serialize, Deserialize)]
pub(crate) struct Position {
    #[serde(default)]
    pinned: bool,
    scroll: i32,
}

impl Home {
    pub(crate) fn position(&self) -> Position {
        Position { pinned: self.pinned, scroll: self.scroll }
    }

    pub(crate) fn restore_position(&mut self, position: Position) {
        self.pinned = position.pinned;
        if self.pinned {
            self.scroll = 0;
        } else if crate::shell::restore::offset(position.scroll) {
            self.scroll = position.scroll;
        }
    }

    pub(crate) fn load_pins(&mut self, saved: &[String]) {
        let mut seen = HashSet::new();
        self.pins = saved.iter().filter(|id| seen.insert(id.as_str())).cloned().collect();
        self.pins_changed = false;
    }

    pub(crate) fn save_pins(&mut self, settings: &mut crate::settings::Settings) -> Option<&'static str> {
        if std::mem::take(&mut self.pins_changed) {
            settings.set_home_pins(&self.pins);
            if settings.home_pins() != self.pins {
                self.load_pins(settings.home_pins());
                return Some(settings.status.map_or("Could not save pinned readings", |s| s.0));
            }
        }
        None
    }

    pub(crate) fn dragging_pin(&self) -> bool {
        self.drag.is_some()
    }

    fn slot_at(&self, (x, y): (i32, i32)) -> Option<usize> {
        self.slots.iter().find(|(a, _)| a.contains(x, y)).map(|(_, i)| *i)
    }

    pub(crate) fn release_pin(&mut self, at: Option<(i32, i32)>) {
        if let Some(drag) = self.drag.take()
            && let Some(to) = at.and_then(|pos| self.slot_at(pos))
            && to != drag.from
        {
            let id = self.pins.remove(drag.from);
            self.pins.insert(to, id);
            self.pins_changed = true;
        }
    }

    pub(crate) fn dismiss_menu(&mut self) {
        self.menu = None;
        self.drag = None;
    }
    fn hover(&mut self, x: i32, y: i32) {
        let next = if self.menu.is_none() { self.hints.at(self, x, y) } else { None };
        if next != self.hover {
            self.hover = next;
            self.hover_dirty = true;
        }
    }

    pub(crate) fn draw_hover(&mut self, c: &mut Canvas, cursor: (i32, i32)) {
        self.hover_dirty = false;
        if self.menu.is_some() || self.drag.is_some() {
            return;
        }
        self.hover = self.hints.at(self, cursor.0, cursor.1);
        // Only the marker and tooltip move while scrubbing within a card.
        let chart = self.hover.as_ref().filter(|r| self.detail.is_some() && r.marker.is_some());
        c.begin_readout(chart.map(|r| r.area));
        if let Some(hover) = &self.hover {
            hover.draw(c, cursor);
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.next.filter(|_| self.shown)
    }
    pub fn poll(&mut self) -> Vec<Effect> {
        if !self.shown {
            return vec![];
        }
        self.next = None;
        let path = self.snapshot.as_ref().map_or_else(|| API.to_owned(), |s| format!("{API}?since={}", s.revision));
        vec![Effect::Get(path)]
    }
    fn entity(&self, id: &str) -> Option<&Entity> {
        self.snapshot.as_ref()?.entities.iter().find(|e| e.entity_id == id)
    }
    fn live(&self) -> bool {
        self.connection == Connection::Verified && self.snapshot.as_ref().is_some_and(|s| !s.stale)
    }
    fn status(&self) -> &'static str {
        match self.connection {
            Connection::Checking => "Checking",
            Connection::Retrying(_) => "Retrying hub",
            Connection::Verified if self.live() => "Live",
            Connection::Verified
                if self.snapshot.as_ref().is_some_and(|s| s.outage.is_some() || !s.entities.is_empty()) =>
            {
                "Stale"
            }
            Connection::Verified => "Connecting",
        }
    }
    fn reason(&self) -> String {
        match self.connection {
            Connection::Checking => "Checking saved readings with the hub".into(),
            Connection::Retrying(0) => "Hub unreachable · Controls disabled".into(),
            Connection::Retrying(200) => "Invalid hub response · Controls disabled".into(),
            Connection::Retrying(code) => format!("Hub returned HTTP {code} · Controls disabled"),
            Connection::Verified if self.live() => "Home Assistant is connected".into(),
            Connection::Verified => self
                .snapshot
                .as_ref()
                .and_then(|s| s.outage.as_ref())
                .map_or_else(|| "Waiting for Home Assistant".into(), |o| format!("{} · Controls disabled", o.reason)),
        }
    }
    fn outage_since(&self) -> Option<u64> {
        match self.connection {
            Connection::Verified => self.snapshot.as_ref()?.outage.as_ref().map(|o| o.since),
            Connection::Retrying(_) if self.checked != 0 => Some(self.checked),
            _ => None,
        }
    }
    fn submit(&mut self, id: String, service: &str, data: Value) -> Vec<Effect> {
        if !self.live()
            || self.pending.is_some()
            || !self.entity(&id).is_some_and(|e| e.available() && e.control().is_some())
        {
            return vec![Effect::Focus(false)];
        }
        self.failed = None;
        self.pending = Some(id.clone());
        vec![Effect::Focus(false), Effect::Post(CONTROL.into(), json!({"entity_id":id,"service":service,"data":data}))]
    }
    fn commit(&mut self) -> Vec<Effect> {
        let Some(edit) = self.edit.take() else { return vec![] };
        let Some(e) = self.entity(&edit.id) else { return vec![Effect::Focus(false)] };
        if e.domain() == "select" {
            return self.submit(edit.id, "select_option", json!({"option":edit.value}));
        }
        let Some(v) = edit.value.parse::<f64>().ok().filter(|v| v.is_finite()) else {
            self.failed = Some(edit.id);
            return vec![Effect::Focus(false)];
        };
        if e.domain() == "climate" {
            self.submit(edit.id, "set_temperature", json!({"temperature":v}))
        } else {
            self.submit(edit.id, "set_value", json!({"value":v}))
        }
    }
    // One outstanding history request keeps controls and live reads responsive.
    fn history(&mut self) -> Vec<Effect> {
        if !self.shown || self.fetching.is_some() {
            return vec![];
        }
        if let Some(id) = self.queue.pop_front() {
            let path = format!("{HISTORY}{id}");
            self.fetching = Some(id);
            return vec![Effect::Get(path)];
        }
        vec![]
    }

    fn schedule(&mut self, snap: &Snapshot, full: bool) {
        let ids: HashSet<_> = snap.entities.iter().filter(|e| e.domain() == "sensor").map(|e| &e.entity_id).collect();
        self.samples.retain(|k, _| ids.contains(k));
        self.queue.retain(|id| ids.contains(id));
        let old: HashMap<_, _> =
            self.snapshot.iter().flat_map(|s| &s.entities).map(|e| (&e.entity_id, &e.state)).collect();
        for e in &snap.entities {
            if e.domain() == "sensor"
                && e.state.parse::<f64>().is_ok_and(f64::is_finite)
                && (full || old.get(&e.entity_id).copied() != Some(&e.state))
                && !self.queue.contains(&e.entity_id)
            {
                self.queue.push_back(e.entity_id.clone());
            }
        }
        if full && !self.pins.is_empty() {
            self.queue
                .make_contiguous()
                .sort_by_cached_key(|id| self.pins.iter().position(|pin| pin == id).unwrap_or(usize::MAX));
        }
    }
}

impl Screen for Home {
    fn visibility(&mut self, shown: bool) -> Vec<Effect> {
        self.shown = shown;
        self.connection = Connection::Checking;
        self.next = shown.then(Instant::now);
        vec![]
    }
    fn popup_open(&self) -> bool {
        self.detail.is_some() || self.menu.is_some()
    }
    fn enter(&mut self, query: &str) -> Vec<Effect> {
        self.pinned = query == "pinned" || crate::shell::route::param(query, "tab") == "pinned";
        self.scroll = 0;
        self.query = Default::default();
        self.drag = None;
        self.slots.clear();
        self.detail = None;
        // Only the hub can declare the HA stream stale. Revalidate the
        // cached revision before enabling controls.
        self.connection = Connection::Checking;
        self.hits.clear();
        self.menu = None;
        self.hints = Default::default();
        self.hover = None;
        self.hover_dirty = false;
        self.searching = false;
        self.highlights = Some(crate::settings::config::Config::load().home_highlights);
        self.pending = None;
        if let Some(id) = self.fetching.take()
            && !self.queue.contains(&id)
        {
            self.queue.push_front(id);
        }
        self.edit = None;
        self.next = Some(Instant::now());
        vec![]
    }
    fn refresh(&mut self) -> Vec<Effect> {
        if !self.shown {
            return vec![];
        }
        self.next = None;
        vec![Effect::Get(API.into())]
    }
    fn update(&mut self, path: &str, status: u16, body: Value) -> Vec<Effect> {
        if path == CONTROL {
            let target = self.pending.take();
            if !(200..300).contains(&status) {
                self.failed = target;
            }
            return vec![];
        }
        if let Some(id) = path.strip_prefix(HISTORY) {
            self.fetching = None;
            if status == 200
                && self.entity(id).is_some()
                && let Ok(samples) = serde_json::from_value(body)
            {
                self.samples.insert(id.into(), samples);
            }
            return self.history();
        }
        let now = crate::shell::header::now();
        self.next = Some(Instant::now() + Duration::from_millis(300));
        if status == 204 && self.snapshot.is_some() {
            let redraw =
                self.connection != Connection::Verified || self.outage_since().is_some() && now != self.checked;
            self.connection = Connection::Verified;
            self.checked = now;
            let mut effects = self.history();
            if redraw {
                effects.push(Effect::Redraw);
            }
            return effects;
        }
        if status == 200
            && let Ok(mut snap) = serde_json::from_value::<Snapshot>(body)
        {
            self.checked = now;
            self.connection = Connection::Verified;
            snap.entities.retain(|e| !e.disabled);
            snap.entities.sort_by_cached_key(|e| {
                (
                    e.area() == "Unassigned",
                    e.area().to_string(),
                    e.control().is_some(),
                    ORDER.iter().position(|d| *d == e.domain()).unwrap_or(ORDER.len()),
                    e.domain().to_string(),
                    match e.class() {
                        "temperature" => 0,
                        "humidity" | "moisture" => 1,
                        "power" => 3,
                        _ => 2,
                    },
                    e.name(),
                )
            });
            self.highlights.get_or_insert_with(|| crate::settings::config::Config::load().home_highlights);
            self.schedule(&snap, path == API);
            self.snapshot = Some(snap);
        } else {
            self.connection = Connection::Retrying(status);
            self.next = Some(Instant::now() + Duration::from_millis(500));
        }
        if self.detail.as_deref().is_some_and(|id| self.entity(id).is_none()) {
            self.detail = None
        }
        if self
            .edit
            .as_ref()
            .is_some_and(|edit| !self.live() || !self.entity(&edit.id).is_some_and(|e| e.available() && !e.limited))
        {
            self.edit = None;
            return vec![Effect::Focus(false)];
        }
        self.history()
    }
    fn clickable(&self, x: i32, y: i32) -> bool {
        if let Some(menu) = &self.menu {
            return menu.contains(x, y);
        }
        self.hits.iter().any(|(a, _)| a.contains(x, y))
    }
    fn secondary_click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        self.drag = None;
        let id = self.hits.iter().rev().find_map(|(a, action)| match action {
            Action::Detail(id) if a.contains(x, y) => Some(id.clone()),
            _ => None,
        });
        self.menu = self.hints.at(self, x, y).map(|r| draw::Menu::new(x, y, r.tip.text, id));
        self.hover = None;
        vec![Effect::Redraw]
    }
    fn click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        self.drag = None;
        let hit = if let Some(menu) = self.menu.take() {
            if menu.copy_at(x, y) {
                return menu.accept();
            }
            let Some(id) = menu.pin_at(x, y) else { return vec![Effect::Redraw] };
            Some(Action::Pin(id))
        } else {
            self.hits.iter().rev().find(|(a, _)| a.contains(x, y)).map(|(_, act)| act.clone())
        };
        if matches!(hit, Some(Action::Apply)) {
            return self.commit();
        }
        if let Some(Action::Adjust(dir)) = hit
            && let Some(edit) = &mut self.edit
        {
            edit.adjust(dir);
            return vec![];
        }
        self.edit = None;
        self.searching = false;
        let mut effects = vec![Effect::Focus(false)];
        match hit {
            Some(Action::Pin(id)) => {
                if let Some(i) = self.pins.iter().position(|pin| pin == &id) {
                    self.pins.remove(i);
                } else if self.entity(&id).is_some() {
                    self.pins.push(id);
                } else {
                    return effects;
                }
                self.pins_changed = true;
                effects.push(Effect::Redraw);
                self.hits.clear();
                self.hover = None;
            }
            Some(Action::Drag(from)) => {
                self.drag = Some(Drag { from, cursor: (x, y) });
                self.hover = None;
            }
            Some(Action::Search) => {
                self.searching = true;
                self.query.click(x, y);
                return vec![Effect::Focus(true)];
            }
            Some(Action::Clear) => {
                self.query = Default::default();
                self.scroll = 0;
            }
            Some(Action::Refresh) => effects.extend(self.refresh()),
            Some(Action::Close) => self.detail = None,
            Some(Action::Detail(id)) if self.entity(&id).is_some() => {
                if id.starts_with("sensor.") && self.fetching.as_ref() != Some(&id) {
                    self.queue.retain(|k| k != &id);
                    self.queue.push_front(id.clone());
                    effects.extend(self.history());
                }
                self.detail_page = Default::default();
                self.detail = Some(id);
                self.hits.clear();
            }
            Some(Action::Control(id)) if self.pending.is_none() && self.live() => {
                let Some(e) = self.entity(&id).filter(|e| e.available() && e.control().is_some()) else {
                    return effects;
                };
                let service = match e.domain() {
                    "switch" | "light" => {
                        if e.state == "on" {
                            "turn_off"
                        } else {
                            "turn_on"
                        }
                    }
                    "button" => "press",
                    "scene" => "turn_on",
                    "select" | "number" | "climate" => {
                        self.edit = Some(Edit::new(e));
                        self.failed = None;
                        return vec![Effect::Focus(true)];
                    }
                    _ => return effects,
                };
                return self.submit(id, service, json!({}));
            }
            _ => {}
        }
        effects
    }
    fn before_caret(&self) -> Option<char> {
        self.searching.then(|| self.query.before_caret()).flatten()
    }
    fn input(&mut self, event: Input) -> Vec<Effect> {
        if let Some(drag) = self.drag {
            match event {
                Input::Hover(x, y) => {
                    self.drag = Some(Drag { cursor: (x, y), ..drag });
                    if self.slot_at(drag.cursor) != self.slot_at((x, y)) {
                        return vec![Effect::Redraw];
                    }
                    return vec![];
                }
                Input::Blur | Input::Escape => {
                    self.drag = None;
                    return vec![Effect::Redraw];
                }
                Input::Scroll(_) => {}
                _ => return vec![],
            }
        }
        if self.menu.is_some() {
            match event {
                Input::Shortcut('c') | Input::Enter => return self.menu.take().unwrap().accept(),
                Input::Blur | Input::Escape | Input::Scroll(_) => {
                    self.menu = None;
                    if !matches!(event, Input::Blur) {
                        return vec![Effect::Redraw];
                    }
                }
                _ => return vec![],
            }
        }
        match event {
            Input::Hover(x, y) => self.hover(x, y),
            Input::Shortcut('c') => {
                if self.searching && !self.query.text.is_empty() {
                    let (_, effects) = self.query.input(event, false, true);
                    if !effects.is_empty() {
                        return effects;
                    }
                }
                let text = self
                    .hover
                    .as_ref()
                    .map(|r| r.tip.text.clone())
                    .or_else(|| self.edit.as_ref().map(|e| e.value.clone()));
                return text.map(Effect::Copy).into_iter().collect();
            }
            Input::Blur | Input::Escape => {
                self.hover = None;
                self.searching = false;
                if matches!(event, Input::Escape) && self.detail.is_none() && self.edit.is_none() {
                    self.query = Default::default();
                }
                if self.edit.take().is_none() && matches!(event, Input::Escape) {
                    self.detail = None
                }
                return vec![Effect::Focus(false)];
            }
            _ if self.detail.is_some() => return self.detail_page.input(event),
            Input::Scroll(d) => {
                self.pinned = false;
                self.scroll = self.scroll.saturating_add(d).max(0);
            }
            Input::Shortcut('f') => {
                self.edit = None;
                self.searching = true;
                self.query.input(Input::Shortcut('a'), false, true);
                return vec![Effect::Focus(true)];
            }
            Input::Enter if self.searching => {
                self.searching = false;
                return vec![Effect::Focus(false)];
            }
            _ if self.searching => {
                let (changed, effects) = self.query.input(event, false, true);
                if changed {
                    self.scroll = 0;
                }
                return effects;
            }
            _ => {
                if let Some(edit) = &mut self.edit {
                    match event {
                        Input::Text(text)
                            if edit.choices.is_empty()
                                && text.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | '-')) =>
                        {
                            if edit.replace {
                                edit.value.clear();
                                edit.replace = false;
                            }
                            if edit.value.len() + text.len() <= 16 {
                                edit.value.push_str(&text);
                            }
                        }
                        Input::Backspace | Input::Delete if edit.choices.is_empty() => {
                            edit.value.pop();
                            edit.replace = false;
                        }
                        Input::Up | Input::Right => {
                            edit.adjust(if edit.choices.is_empty() || matches!(event, Input::Right) { 1 } else { -1 })
                        }
                        Input::Down | Input::Left => {
                            edit.adjust(if edit.choices.is_empty() || matches!(event, Input::Left) { -1 } else { 1 })
                        }
                        _ => {}
                    }
                }
            }
        }
        vec![]
    }
    fn draw(&mut self, c: &mut Canvas, area: Area) {
        let mut hints = std::mem::take(&mut self.hints);
        hints.begin();
        draw::page(self, c, area, &mut hints);
        self.hints = hints;
        if let Some(menu) = &mut self.menu {
            menu.draw(c, &self.pins);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_are_hidden_and_every_other_row_is_reachable_with_its_unit() {
        let entities: Vec<_> = (0..40)
            .map(|i| {
                json!({
                    "entity_id":format!("sensor.voltage_{i}"), "area": format!("Room {}",i/10),
                    "disabled": i==14 || i==19, "state":format!("{i}"), "attributes":{"unit_of_measurement":"V"}
                })
            })
            .collect();
        let mut page = Home::default();
        page.update(API, 200, json!({"entities":entities,"stale":false,"revision":1}));
        let mut c = Canvas::new();
        for (w, h) in [(1440, 900), (390, 844), (340, 420)] {
            let area = Area { x: 0, y: 0, w, h };
            let mut reached = HashSet::new();
            page.scroll = 0;
            for _ in 0..12 {
                c.start(w as u32, h as u32, 1.);
                page.draw(&mut c, area);
                for (a, hit) in &page.hits {
                    if let Action::Detail(id) = hit {
                        let e = page.entity(id).unwrap();
                        assert!(!e.disabled);
                        assert_eq!(e.reading(), format!("{} V", e.state));
                        assert!(a.y >= crate::shell::chrome::head(h));
                        reached.insert(id.clone());
                    }
                }
                page.input(Input::Scroll(240));
            }
            assert_eq!(reached.len(), 38);
        }
    }

    fn draw(page: &mut Home, c: &mut Canvas) {
        c.start(1280, 900, 1.);
        page.draw(c, Area { x: 0, y: 0, w: 1280, h: 900 });
    }

    fn tap(page: &mut Home, filter: impl Fn(&Action) -> bool) -> Vec<Effect> {
        let a = page.hits.iter().find(|(_, action)| filter(action)).unwrap().0;
        page.click(a.x + a.w / 2, a.y + a.h / 2)
    }

    #[test]
    fn pin_from_overview_and_unpin_without_changing_highlights_or_opening_details() {
        let mut page = Home::default();
        let mut c = Canvas::new();
        page.highlights = Some(vec![Highlight::reading("sensor.battery".into())]);
        page.update(API, 200, json!({"revision":1,"stale":false,"entities":[
            {"entity_id":"sensor.battery","area":"Office","state":"72","disabled":false,"attributes":{"unit_of_measurement":"%"}},
            {"entity_id":"binary_sensor.door","area":"Office","state":"off","disabled":false,"attributes":{}},
            {"entity_id":"light.desk","area":"Office","state":"on","disabled":false,"attributes":{}}
        ]}));
        draw(&mut page, &mut c);
        let ids: Vec<_> = page
            .hits
            .iter()
            .filter_map(|(_, a)| match a {
                Action::Pin(id) => Some(id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(ids, ["sensor.battery", "sensor.battery", "binary_sensor.door", "light.desk"]);
        tap(&mut page, |a| matches!(a, Action::Pin(id) if id == "binary_sensor.door"));
        assert!(page.detail.is_none() && page.pins_changed);
        assert_eq!(page.pins, ["binary_sensor.door"]);
        assert_eq!(page.highlights.as_ref().unwrap()[0].entity_id, "sensor.battery");
        draw(&mut page, &mut c);
        tap(&mut page, |a| matches!(a, Action::Pin(_)));
        assert!(page.pins.is_empty() && page.detail.is_none());
        draw(&mut page, &mut c);
        tap(&mut page, |a| matches!(a, Action::Pin(id) if id == "sensor.battery"));
        assert_eq!(page.pins, ["sensor.battery"]);
    }

    #[test]
    fn overview_starts_with_saved_pins_and_unpinning_a_phone_returns_it_to_its_room() {
        let mut page = Home::default();
        let mut c = Canvas::new();
        let phone = "sensor.oneplus_battery";
        let pins = [phone, "light.desk"].map(String::from);
        page.load_pins(&pins);
        page.update(API, 200, json!({"revision":1,"stale":false,"entities":[
            {"entity_id":phone,"area":"Office","state":"72","disabled":false,
             "attributes":{"friendly_name":"OnePlus battery","unit_of_measurement":"%","device_class":"battery"}},
            {"entity_id":"light.desk","area":"Office","state":"off","disabled":false,"attributes":{}},
            {"entity_id":"sensor.hall","area":"Hall","state":"22","disabled":false,"attributes":{"unit_of_measurement":"°C"}}
        ]}));
        let details = |p: &Home| {
            p.hits
                .iter()
                .filter_map(|(_, a)| match a {
                    Action::Detail(id) => Some(id.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        for query in ["", "tab=pinned", "pinned"] {
            page.scroll = 200;
            page.enter(query);
            assert_eq!(page.scroll, 0);
            draw(&mut page, &mut c);
            assert_eq!(details(&page)[..2], pins);
        }
        let old = json!({"pinned":true,"expanded":["Office"],"scroll":300});
        page.restore_position(serde_json::from_value(old).unwrap());
        assert_eq!(page.scroll, 0);
        tap(&mut page, |a| matches!(a, Action::Pin(id) if id == phone));
        assert_eq!(page.pins, ["light.desk"]);
        assert!(page.pins_changed && page.detail.is_none());
        draw(&mut page, &mut c);
        assert_eq!(details(&page), ["light.desk", "sensor.hall", "sensor.hall", phone, "light.desk"]);
        tap(&mut page, |a| matches!(a, Action::Pin(id) if id == "light.desk"));
        draw(&mut page, &mut c);
        assert!(page.pins.is_empty());
        assert_eq!(details(&page), ["sensor.hall", "sensor.hall", phone, "light.desk"]);
    }

    #[test]
    fn hovering_a_row_reveals_its_pin_inside_the_rounded_target() {
        let mut page = Home::default();
        let mut c = Canvas::new();
        page.update(
            API,
            200,
            json!({"revision":1,"stale":false,"entities":[
                {"entity_id":"light.desk","area":"Office","state":"off","disabled":false,"attributes":{}}
            ]}),
        );
        draw(&mut page, &mut c);
        let area = |test: fn(&Action) -> bool| page.hits.iter().find(|(_, a)| test(a)).unwrap().0;
        let row = area(|a| matches!(a, Action::Detail(_)));
        let pin = area(|a| matches!(a, Action::Pin(_)));
        let pixel = |c: &Canvas, x, y| c.frame.pixel(x as u32, y as u32).unwrap();
        let corner = pixel(&c, row.x, row.y);
        let mid = row.y + row.h / 2;
        assert!(c.hover(Some((row.x + 5, mid))));
        draw(&mut page, &mut c);
        assert_eq!(pixel(&c, row.x, row.y), corner);
        assert_ne!(pixel(&c, row.x + 2, mid), corner);
        let background = pixel(&c, pin.x, mid);
        assert!((pin.x..pin.x + pin.w).any(|x| pixel(&c, x, mid) != background));
        page.click(pin.x + pin.w / 2, mid);
        assert_eq!(page.pins, ["light.desk"]);
        assert!(page.detail.is_none() && page.pending.is_none());
    }

    #[test]
    fn context_menu_toggles_the_clicked_entity_even_on_a_control_or_a_missing_pin() {
        let mut page = Home::default();
        let mut c = Canvas::new();
        page.update(
            API,
            200,
            json!({"revision":1,"stale":false,"entities":[
                {"entity_id":"light.desk","area":"Office","state":"off","disabled":false,"attributes":{}}
            ]}),
        );
        for present in [true, false] {
            if !present {
                page.update(API, 200, json!({"revision":2,"stale":false,"entities":[]}));
            }
            draw(&mut page, &mut c);
            let a =
                page.hits
                    .iter()
                    .find(|(_, action)| {
                        if present { matches!(action, Action::Control(_)) } else { matches!(action, Action::Detail(_)) }
                    })
                    .unwrap()
                    .0;
            let (x, y) = (a.x + 12, a.y + 12);
            page.secondary_click(x, y);
            draw(&mut page, &mut c);
            let effects = page.click(x + 12, y + 12 + crate::paint::ROW);
            assert!(matches!(effects.last(), Some(Effect::Redraw)));
            assert!(page.detail.is_none() && page.pending.is_none());
            assert_eq!(page.pins.contains(&"light.desk".into()), present);
        }
    }

    #[test]
    fn pinned_chart_and_summary_copy_only_the_visible_day() {
        let mut page = Home::default();
        let mut c = Canvas::new();
        page.load_pins(&["sensor.temp".into()]);
        page.enter("tab=pinned");
        page.update(API, 200, json!({"revision":1,"stale":false,"entities":[
            {"entity_id":"sensor.temp","area":"Office","state":"20.1","disabled":false,"attributes":{"unit_of_measurement":"°C"}}
        ]}));
        let at = crate::shell::header::now() - 60;
        page.update(
            "/api/home/history/sensor.temp",
            200,
            json!([
                {"at":at-86400,"value":99.0},{"at":at-1800,"value":20.0},{"at":at,"value":20.1}
            ]),
        );
        draw(&mut page, &mut c);
        let a = page.hits.iter().find(|(_, action)| matches!(action, Action::Detail(_))).unwrap().0;
        page.input(Input::Hover(a.x + 186, a.y + a.h - 22));
        assert!(matches!(&page.input(Input::Shortcut('c'))[..], [Effect::Copy(s)] if s == "20.05 °C"));
        page.input(Input::Hover(a.x + a.w - 58, a.y + 75));
        assert!(page.hover.as_ref().is_some_and(|r| r.marker.is_some()));
        tap(&mut page, |a| matches!(a, Action::Detail(_)));
        assert_eq!(page.detail.as_deref(), Some("sensor.temp"));
    }

    #[test]
    fn dragging_a_pin_can_reach_a_row_below_the_viewport() {
        let mut page = Home::default();
        let mut c = Canvas::new();
        page.load_pins(&["sensor.a", "sensor.b", "sensor.c", "sensor.d"].map(String::from));
        page.enter("tab=pinned");
        page.update(API, 200, json!({"revision":1,"stale":false,"entities":[]}));
        let short = Area { x: 0, y: 0, w: 1280, h: 300 };
        c.start(1280, 300, 1.);
        page.draw(&mut c, short);
        assert_eq!(page.slots.len(), 2);
        tap(&mut page, |a| matches!(a, Action::Drag(0)));
        page.input(Input::Scroll(300));
        c.start(1280, 300, 1.);
        page.draw(&mut c, short);
        let (a, i) = page.slots.last().unwrap();
        assert_eq!(*i, 3);
        page.release_pin(Some((a.x + 30, a.y + 30)));
        assert_eq!(page.pins, ["sensor.b", "sensor.c", "sensor.d", "sensor.a"]);
    }

    #[test]
    fn pin_grid_can_move_across_columns_and_rows_and_cancel_outside_the_grid() {
        let mut page = Home::default();
        let mut c = Canvas::new();
        page.load_pins(&["sensor.a", "sensor.b", "sensor.c", "sensor.d", "sensor.a"].map(String::from));
        page.enter("tab=pinned");
        page.update(API, 200, json!({"revision":1,"stale":false,"entities":[]}));
        draw(&mut page, &mut c);
        assert_eq!(page.slots.len(), 4, "missing readings should remain manageable");
        assert_eq!(page.slots[0].0.y, page.slots[1].0.y);
        assert!(page.slots[0].0.y < page.slots[2].0.y);
        assert_eq!(page.slots[2].0.y, page.slots[3].0.y);
        for (from, to, expected) in [
            (0, 1, ["sensor.b", "sensor.a", "sensor.c", "sensor.d"]),
            (1, 3, ["sensor.b", "sensor.c", "sensor.d", "sensor.a"]),
            (3, 0, ["sensor.a", "sensor.b", "sensor.c", "sensor.d"]),
        ] {
            tap(&mut page, |a| matches!(a, Action::Drag(i) if *i == from));
            let target = page.slots[to].0;
            let at = (target.x + 60, target.y + 60);
            assert!(matches!(page.input(Input::Hover(at.0, at.1)).as_slice(), [Effect::Redraw]));
            draw(&mut page, &mut c);
            page.release_pin(Some(at));
            assert_eq!(page.pins, expected);
            draw(&mut page, &mut c);
        }
        page.pins_changed = false;
        tap(&mut page, |a| matches!(a, Action::Drag(0)));
        page.release_pin(Some((-1, -1)));
        tap(&mut page, |a| matches!(a, Action::Drag(0)));
        page.input(Input::Escape);
        assert!(!page.dragging_pin() && !page.pins_changed);
    }

    #[test]
    fn copy_tracks_visible_readings_and_freezes_the_context_menu_sample() {
        let mut page = Home::default();
        let mut c = Canvas::new();
        let name = "Bedroom humidity sensor above the desk beside the window";
        page.update(
            API,
            200,
            json!({"revision":1,"stale":false,"entities":[
                {"entity_id":"sensor.humidity","area":"Bedroom","state":"45.200","disabled":false,
                 "attributes":{"device_class":"humidity","friendly_name":name,"unit_of_measurement":"%"}}
            ]}),
        );
        let at = crate::shell::header::now() - 3600;
        page.update("/api/home/history/sensor.humidity", 200, json!([{"at":at,"value":43.12345}]));
        draw(&mut page, &mut c);
        let rows: Vec<_> = page.hits.iter().filter_map(|(a, t)| matches!(t, Action::Detail(_)).then_some(*a)).collect();
        let [card, row] = rows[..] else { panic!("expected a metric and room row") };
        let copy = |p: &mut Home, x, y| {
            p.input(Input::Hover(x, y));
            let effects = p.input(Input::Shortcut('c'));
            let [Effect::Copy(text)] = &effects[..] else { panic!("missing copy at {x},{y}") };
            text.clone()
        };
        let y = row.y + row.h / 2;
        assert_eq!(copy(&mut page, row.x + 36, y), name);
        assert_eq!(copy(&mut page, row.x + 5, y), format!("{name} · 45.200 %"));
        assert_eq!(copy(&mut page, row.x + row.w - 46, y), "45.200 %");
        let expected = format!("{} · 43.12345 %", crate::forge::clock(at));
        assert_eq!(copy(&mut page, card.x + card.w * 3 / 4, card.y + card.h / 2), expected);
        let x = row.x + row.w * 3 / 4;
        assert_eq!(copy(&mut page, x, y), expected);
        page.draw_hover(&mut c, (x, y));
        let dot = page.hover.as_ref().unwrap().marker.as_ref().unwrap().x;
        page.input(Input::Hover(x + 2, y));
        assert!(page.hover_dirty, "the guide must follow the pointer across missing history");
        assert_eq!(page.hover.as_ref().unwrap().tip.text, expected);
        page.draw_hover(&mut c, (dot, y));
        page.input(Input::Hover(dot + 1, y));
        assert!(!page.hover_dirty, "a second pixel in the same sample needs no paint");
        page.secondary_click(x, y);
        page.update("/api/home/history/sensor.humidity", 200, json!([{"at":at,"value":1.2}]));
        draw(&mut page, &mut c);
        assert!(page.clickable(x + 20, y + 15));
        let effects = page.click(x + 20, y + 15);
        assert!(matches!(&effects[..],[Effect::Copy(text),Effect::Redraw] if text==&expected));
        assert!(page.detail.is_none() && page.menu.is_none());
        page.input(Input::Hover(-1, -1));
        assert!(page.input(Input::Shortcut('c')).is_empty());
        page.input(Input::Shortcut('f'));
        page.input(Input::Text("Bedroom".into()));
        page.input(Input::Shortcut('a'));
        assert_eq!(copy(&mut page, x, y), "Bedroom");
    }

    #[test]
    fn off_and_unavailable_lights_stay_visible_and_searchable_in_their_room() {
        let mut page = Home::default();
        page.update(API,200,json!({"stale":false,"revision":1,"entities":[
            {"entity_id":"light.lamp_1","area":"Bedroom","state":"off","disabled":false,"attributes":{"friendly_name":"Lamp 1"}},
            {"entity_id":"light.lamp_2","area":"Bedroom","state":"unavailable","disabled":false,"attributes":{"friendly_name":"Lamp 2"}}
        ]}));
        let mut c = Canvas::new();
        draw(&mut page, &mut c);
        let names = |p: &Home| {
            p.hits
                .iter()
                .filter_map(|(area, a)| {
                    if let Action::Detail(_) = a {
                        Some(p.hints.at(p, area.x + 4, area.y + 8).unwrap().tip.text)
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&page), ["Lamp 1 · Off", "Lamp 2 · Unavailable"]);
        assert!(page.hits.iter().any(|(_, a)| matches!(a, Action::Control(id) if id == "light.lamp_1")));
        assert!(!page.hits.iter().any(|(_, a)| matches!(a, Action::Control(id) if id == "light.lamp_2")));
        page.input(Input::Shortcut('f'));
        page.input(Input::Text("LAMP 2".into()));
        draw(&mut page, &mut c);
        assert_eq!(names(&page), ["Lamp 2 · Unavailable"]);
        tap(&mut page, |a| matches!(a, Action::Clear));
        draw(&mut page, &mut c);
        assert_eq!(names(&page), ["Lamp 1 · Off", "Lamp 2 · Unavailable"]);
    }

    #[test]
    fn editing_needs_a_click_to_send_and_rechecks_permissions() {
        let mut page = Home::default();
        let mut c = Canvas::new();
        let snapshot = |limited| {
            json!({"stale":false,"revision":1,"entities":[
                {"entity_id":"select.mode","area":"Office","state":"Quiet","disabled":false,"limited":limited,"attributes":{"options":["Quiet","Auto"]}}
            ]})
        };
        page.update(API, 200, snapshot(false));
        draw(&mut page, &mut c);
        let control = |a: &Action| matches!(a, Action::Control(_));
        tap(&mut page, control);
        draw(&mut page, &mut c);
        assert!(tap(&mut page, |a| matches!(a, Action::Adjust(1))).is_empty());
        assert!(page.input(Input::Enter).is_empty());
        let sent = tap(&mut page, |a| matches!(a, Action::Apply));
        let [Effect::Focus(false), Effect::Post(path, body)] = &sent[..] else { panic!("expected one control") };
        assert_eq!(path, CONTROL);
        assert_eq!(body, &json!({"entity_id":"select.mode","service":"select_option","data":{"option":"Auto"}}));
        page.update(CONTROL, 200, Value::Null);
        page.enter("");
        draw(&mut page, &mut c);
        assert!(!page.hits.iter().any(|(_, a)| control(a)));
        page.update(API, 200, snapshot(false));
        draw(&mut page, &mut c);
        page.update(API, 200, snapshot(true));
        tap(&mut page, control);
        assert!(page.edit.is_none() && page.pending.is_none());
    }

    #[test]
    fn only_the_hub_can_mark_ha_stale_and_a_204_revalidates_controls() {
        let mut page = Home::default();
        page.visibility(true);
        page.update(API, 200, json!({"revision":7,"stale":false,"entities":[]}));
        for status in [0, 503, 200] {
            page.update("/api/home?since=7", status, Value::Null);
            assert_eq!(page.status(), "Retrying hub");
            assert!(!page.live() && !page.snapshot.as_ref().unwrap().stale);
            assert!(matches!(&page.poll()[..],[Effect::Get(path)] if path=="/api/home?since=7"));
            let effects = page.update("/api/home?since=7", 204, Value::Null);
            assert!(page.live() && matches!(&effects[..], [Effect::Redraw]));
        }
        page.enter("tab=pinned");
        assert_eq!(page.status(), "Checking");
        assert!(!page.live());
        page.update("/api/home?since=7", 204, Value::Null);
        assert!(page.live());
        page.update(
            API,
            200,
            json!({"revision":8,"stale":true,"entities":[],
            "outage":{"since":1200,"reason":"Stream interrupted"}}),
        );
        page.update("/api/home?since=8", 204, Value::Null);
        assert_eq!(page.status(), "Stale");
        assert!(page.reason().contains("Stream interrupted"));
        assert_eq!(page.outage_since(), Some(1200));
        assert!(!page.live());
    }

    #[test]
    fn hidden_home_suspends_both_conditional_reads_and_the_history_queue() {
        let mut page = Home::default();
        page.visibility(true);
        let reads = page.update(
            API,
            200,
            json!({"revision":42,"stale":false,"entities":[
                {"entity_id":"sensor.a","state":"1","attributes":{},"disabled":false},
                {"entity_id":"sensor.b","state":"2","attributes":{},"disabled":false}
            ]}),
        );
        assert!(matches!(&reads[..],[Effect::Get(path)] if path.ends_with("sensor.a")));
        page.visibility(false);
        assert!(page.update("/api/home/history/sensor.a", 200, json!([])).is_empty());
        assert!(page.deadline().is_none() && page.poll().is_empty() && page.refresh().is_empty());
        page.visibility(true);
        assert!(page.deadline().unwrap() <= Instant::now());
        let effects = page.update("/api/home?since=42", 204, Value::Null);
        assert!(matches!(effects.first(),Some(Effect::Get(path)) if path.ends_with("sensor.b")));
    }

    #[test]
    fn stale_snapshot_cancels_an_open_editor() {
        let mut page = Home::default();
        for stale in [false, true] {
            page.update(API,200,json!({"entities":[{"entity_id":"number.limit","area":null,"disabled":false,"state":"5","attributes":{"step":5}}],"stale":stale,"revision":1}));
            if !stale {
                page.edit = Some(Edit::new(page.entity("number.limit").unwrap()));
                page.input(Input::Text("45".into()));
            }
        }
        assert!(page.edit.is_none() && page.input(Input::Enter).is_empty());
    }
}
