use crate::{
    paint::*,
    shell::header,
    storage::shared::ellipsis,
    ui::{Area, Effect, Input, Screen},
};
use serde::Deserialize;
use serde_json::Value;

const FIRST: &str = "/api/activity?limit=200";
const LINE: i32 = 36;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    NoteAppend,
    Maintenance,
    Job,
    Incident,
    Power,
}

impl Kind {
    fn subject(&self) -> (&'static str, &'static str) {
        match self {
            Self::NoteAppend => ("Note", "#/notes?path=Inbox.md"),
            Self::Maintenance => ("Maintenance", "#/maintenance"),
            Self::Job => ("Job", "#/jobs?view=queue"),
            Self::Power => ("Power", "#/fleet"),
            Self::Incident => ("Incident", "#/fleet"),
        }
    }
}

#[derive(Deserialize)]
struct Entry {
    at: Option<libc::time_t>,
    offset: Option<usize>,
    agent: String,
    kind: Kind,
    summary: String,
    result: String,
}

#[derive(Deserialize)]
struct Page {
    entries: Vec<Entry>,
    next: Option<String>,
}

#[derive(Default)]
pub struct Activity {
    rows: Vec<Entry>,
    next: Option<String>,
    loading: Option<String>,
    message: Option<(&'static str, u32)>,
    area: Option<Area>,
    scroll: i32,
    restoring: Option<(i32, u8)>,
    selected: Option<usize>,
}

impl Activity {
    pub(crate) fn position(&self) -> i32 {
        self.restoring.map_or(self.scroll, |(scroll, _)| scroll)
    }

    pub(crate) fn restore_position(&mut self, scroll: i32) {
        // A fresh log can have different cursors. Follow only new replies,
        // with a hard limit even if a server keeps repeating the same page.
        if scroll > 0 && crate::shell::restore::offset(scroll) {
            self.restoring = Some((scroll, 100));
        }
    }

    fn more(&mut self, cursor: &str) -> Vec<Effect> {
        let query = url::form_urlencoded::Serializer::new(String::new()).append_pair("before", cursor).finish();
        self.load(format!("{FIRST}&{query}"))
    }

    fn load(&mut self, path: String) -> Vec<Effect> {
        self.loading = Some(path.clone());
        vec![Effect::Get(path)]
    }

    fn hit(&self, x: i32, y: i32) -> Option<usize> {
        let a = self.area?;
        if !a.contains(x, y) {
            return None;
        }
        let i = ((self.scroll + y - a.y) / LINE) as usize;
        (i < self.rows.len()).then_some(i)
    }

    fn open(&self, index: Option<usize>) -> Vec<Effect> {
        let Some(row) = index.and_then(|i| self.rows.get(i)) else { return vec![] };
        let (_, path) = row.kind.subject();
        let link = if matches!(row.kind, Kind::NoteAppend) {
            let offset = row.offset.map_or_else(|| "end".into(), |n| n.to_string());
            format!("{path}&offset={offset}")
        } else {
            path.into()
        };
        vec![Effect::Navigate(link)]
    }

    fn max_scroll(&self, height: i32) -> i32 {
        (self.rows.len() as i32 * LINE - height).max(0)
    }
}

impl Screen for Activity {
    fn enter(&mut self, _: &str) -> Vec<Effect> {
        // Requests from the previous visit were retired with its route scope.
        self.loading = None;
        self.restoring = None;
        self.refresh()
    }

    fn refresh(&mut self) -> Vec<Effect> {
        if self.loading.is_some() {
            return vec![];
        }
        self.scroll = 0;
        self.selected = None;
        self.load(FIRST.into())
    }

    fn update(&mut self, path: &str, status: u16, data: Value) -> Vec<Effect> {
        if self.loading.as_deref() != Some(path) {
            return vec![];
        }
        self.loading = None;
        let restoring = self.restoring.take();
        if status == 404 {
            self.rows.clear();
            self.next = None;
            self.message = Some(("This hub has no activity log.", DIM));
        } else if status == 200
            && let Ok(page) = serde_json::from_value::<Page>(data)
        {
            if path == FIRST {
                self.rows.clear();
                self.selected = None;
            }
            let advanced = !page.entries.is_empty();
            self.rows.extend(page.entries);
            self.next = page.next;
            self.message = self.rows.is_empty().then_some(("No activity.", DIM));
            if let Some((scroll, remaining)) = restoring {
                self.scroll = scroll;
                if advanced
                    && remaining > 0
                    && scroll > self.max_scroll(self.area.map_or(1080, |a| a.h))
                    && let Some(cursor) = self.next.clone()
                {
                    self.restoring = Some((scroll, remaining - 1));
                    return self.more(&cursor);
                }
            }
        } else {
            let error = if self.rows.is_empty() { "Could not load activity." } else { "Activity out of date." };
            self.message = Some((error, WARN));
        }
        vec![Effect::Redraw]
    }

    fn clickable(&self, x: i32, y: i32) -> bool {
        self.hit(x, y).is_some()
    }

    fn click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        self.open(self.hit(x, y))
    }

    fn input(&mut self, event: Input) -> Vec<Effect> {
        let Some(a) = self.area.filter(|_| !self.rows.is_empty()) else { return vec![] };
        self.restoring = None;
        let last = self.rows.len() - 1;
        let first = ((self.scroll + LINE - 1) / LINE) as usize;
        match event {
            Input::Enter => return self.open(self.selected.or(Some(first))),
            Input::Scroll(dy) => {
                self.selected = None;
                self.scroll = self.scroll.saturating_add(dy).clamp(0, self.max_scroll(a.h));
            }
            Input::Home => self.selected = Some(0),
            Input::End => self.selected = Some(last),
            Input::Down | Input::Tab => self.selected = Some(self.selected.map_or(first, |i| i + 1).min(last)),
            Input::Up => self.selected = Some(self.selected.unwrap_or(first).saturating_sub(1)),
            Input::Escape | Input::Blur => self.selected = None,
            _ => return vec![],
        }
        if let Some(i) = self.selected {
            let y = i as i32 * LINE;
            self.scroll = self.scroll.min(y).max(y + LINE - a.h);
        }
        if self.scroll + 4 * LINE >= self.max_scroll(a.h)
            && self.loading.is_none()
            && let Some(cursor) = self.next.clone()
        {
            return self.more(&cursor);
        }
        vec![Effect::Redraw]
    }

    fn draw(&mut self, c: &mut Canvas, area: Area) {
        let strip = header::strip(c, area);
        let mut a = header::inset(Area { y: area.y + strip, h: area.h - strip, ..area });
        header::hero(c, a, "Activity", &[], 0);
        let title = header::hero_height(a);
        a.y += title;
        a.h -= title;
        if let Some((message, ink)) = self.message.or_else(|| self.rows.is_empty().then_some(("Loading…", DIM))) {
            c.text(a.x, a.y + 23, BODY, ink, message, a.w);
            a.y += LINE;
            a.h -= LINE;
        }
        self.area = Some(a);
        c.motion.rows(a, self.rows.iter().map(|r| (r.at, &r.summary, &r.agent)));
        let max = self.max_scroll(a.h);
        self.scroll = self.scroll.min(max);
        c.set_clip(Some(a));
        let mut y = a.y - self.scroll % LINE;
        for (i, row) in self.rows.iter().enumerate().skip((self.scroll / LINE) as usize) {
            if y >= a.y + a.h {
                break;
            }
            let line = Area { y, h: LINE, ..a };
            if c.target(line) != Feedback::Idle || self.selected == Some(i) {
                c.rect(a.x, y, a.w, LINE, PANEL);
            }
            row.draw(c, line);
            c.rect(a.x, y + LINE - 1, a.w, 1, EDGE);
            y += LINE;
        }
        c.set_clip(None);
        if max > 0 {
            let h = (a.h * a.h / (max + a.h)).max(16);
            let dy = (i64::from(a.h - h) * i64::from(self.scroll) / i64::from(max)) as i32;
            c.rect(area.x + area.w - 5, a.y + dy, 3, h, mix(EDGE, DIM, 0.5));
        }
    }
}

impl Entry {
    fn draw(&self, c: &mut Canvas, a: Area) {
        let compact = a.w < 640;
        let gap = if compact { 6 } else { 16 };
        let time = if compact { 44 } else { 112 };
        let agent = a.w / 6;
        let kind = if compact { 74 } else { 102 };
        let result = if compact { 0 } else { 104 };
        let y = baseline(a.y, a.h, BODY);
        let mut x = a.x;
        c.text(x, y, BODY, DIM, &stamp(self.at, compact), time);
        x += time + gap;
        ellipsis(c, x, y, SUB, &self.agent, agent);
        x += agent + gap;
        ellipsis(c, x, y, SUB, self.kind.subject().0, kind);
        x += kind + gap;
        let warn = matches!(self.result.as_str(), "unconfirmed" | "failed" | "unknown");
        ellipsis(c, x, y, if compact && warn { WARN } else { WHITE }, &self.summary, a.x + a.w - x - result);
        if !compact {
            let w = c.measure(BODY, &self.result);
            c.text(a.x + a.w - w, y, BODY, if warn { WARN } else { DIM }, &self.result, w);
        }
    }
}

fn stamp(at: Option<libc::time_t>, compact: bool) -> String {
    let Some(t) = at else { return "—".into() };
    let mut out = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: localtime_r initializes the caller's struct on success.
    let tm = unsafe {
        if libc::localtime_r(&t, out.as_mut_ptr()).is_null() {
            return "—".into();
        }
        out.assume_init()
    };
    if compact {
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    } else {
        format!("{:02}-{:02}   {:02}:{:02}", tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn page(count: usize) -> Value {
        let rows = (0..count)
            .map(|i| {
                let kind = ["note_append", "maintenance", "job", "incident"][i % 4];
                json!({"kind":kind, "at":null, "agent":"a".repeat(48), "summary":"λ".repeat(160),
                    "result":if i%4==0 {"unconfirmed"} else {"recorded"}})
            })
            .collect::<Vec<_>>();
        json!({"entries":rows,"next":"1.0.4"})
    }

    #[test]
    fn power_entries_do_not_hide_other_activity() {
        let mut data = page(1);
        data["entries"].as_array_mut().unwrap().push(json!({
            "kind":"power","agent":"admin","summary":"restart node/101","result":"failed","at":123
        }));
        let mut log = Activity::default();
        log.enter("");
        log.update(FIRST, 200, data);
        assert_eq!(log.rows.len(), 2);
        assert!(matches!(log.open(Some(1)).as_slice(), [Effect::Navigate(path)] if path == "#/fleet"));
    }

    #[test]
    fn restart_reloads_an_offset_beyond_the_first_page_and_allows_user_override() {
        let mut log = Activity { area: Some(Area { x: 0, y: 0, w: 340, h: 300 }), ..Default::default() };
        log.restore_position(7500);
        log.refresh();
        let effects = log.update(FIRST, 200, page(200));
        let [Effect::Get(path)] = &effects[..] else { panic!() };
        assert_eq!(path, "/api/activity?limit=200&before=1.0.4");
        log.update(path, 200, page(100));
        assert_eq!(log.scroll, 7500);
        assert!(log.restoring.is_none());
        log.restore_position(7500);
        log.refresh();
        log.update(FIRST, 200, page(200));
        log.input(Input::Home);
        log.update(path, 200, page(100));
        assert_eq!(log.scroll, 0);
    }

    #[test]
    fn cursor_is_opaque_and_only_one_page_can_be_in_flight() {
        let mut log = Activity::default();
        log.enter("");
        log.update(FIRST, 200, page(200));
        log.area = Some(Area { x: 0, y: 0, w: 340, h: 300 });
        let effects = log.input(Input::Scroll(9000));
        let [Effect::Get(path)] = &effects[..] else { panic!() };
        assert_eq!(path, "/api/activity?limit=200&before=1.0.4");
        assert!(matches!(&log.input(Input::End)[..], [Effect::Redraw]));
        log.update(path, 500, Value::Null);
        assert_eq!(log.rows.len(), 200);
        assert_eq!(log.message.unwrap().1, WARN);
        log.input(Input::End);
        log.update(path, 200, page(100));
        assert_eq!(log.rows.len(), 300);
        assert!(log.message.is_none());
    }

    #[test]
    fn empty_legacy_and_failed_reads_are_distinct() {
        let mut log = Activity::default();
        for (status, value, label) in [
            (200, page(0), "No activity."),
            (404, Value::Null, "This hub has no activity log."),
            (500, Value::Null, "Could not load activity."),
            (200, json!({}), "Could not load activity."),
        ] {
            log.enter("");
            log.update(FIRST, status, value);
            assert_eq!(log.message.unwrap().0, label);
        }
    }

    #[test]
    fn every_row_has_the_same_single_line_hit_and_keyboard_destination() {
        let mut log = Activity::default();
        let mut c = Canvas::new();
        let mut data = page(200);
        data["entries"][0]["offset"] = json!(42);
        log.enter("");
        log.update(FIRST, 200, data);
        for width in [340, 1440] {
            log.scroll = 0;
            log.selected = None;
            c.start(width, 480, 1.);
            log.draw(&mut c, Area { x: 0, y: 0, w: width as i32, h: 480 });
            for i in 0..200 {
                log.input(Input::Down);
                c.start(width, 480, 1.);
                log.draw(&mut c, Area { x: 0, y: 0, w: width as i32, h: 480 });
                let a = log.area.unwrap();
                let y = a.y + i * LINE - log.scroll;
                let link = match i % 4 {
                    0 if i == 0 => "#/notes?path=Inbox.md&offset=42",
                    0 => "#/notes?path=Inbox.md&offset=end",
                    1 => "#/maintenance",
                    2 => "#/jobs?view=queue",
                    _ => "#/fleet",
                };
                for effects in [log.input(Input::Enter), log.click(a.x, y), log.click(a.x + a.w - 1, y + LINE - 1)] {
                    assert!(matches!(&effects[..], [Effect::Navigate(path)] if path == link), "{width} row {i}");
                }
            }
        }
    }
}
