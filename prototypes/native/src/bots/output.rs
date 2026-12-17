use super::{Action, Area, Bots, Effect, Value};
use crate::paint::*;
use serde::Deserialize;
use serde_json::json;
use std::ops::Range;

const MAX_BYTES: usize = 256 * 1024;
const PREVIEW: usize = 8;
const LINE: i32 = 19;
const FONT: (i32, TextStyle) = (12, TextStyle::Mono);

#[derive(Deserialize, PartialEq)]
struct Tail {
    v: u8,
    text: String,
    running: bool,
    truncated: bool,
}

pub(super) struct Output {
    pub command: String,
    pub pending: Option<String>,
    tail: Option<Tail>,
    lines: Vec<(Range<usize>, u32)>,
    dirty: bool,
    failed: bool,
    pub expanded: bool,
}

impl Output {
    pub fn new(command: &str) -> Self {
        Self {
            command: command.into(),
            pending: None,
            tail: None,
            lines: vec![],
            dirty: false,
            failed: false,
            expanded: false,
        }
    }

    pub fn request(&mut self, bot: &str) -> Option<Effect> {
        if self.failed || self.pending.is_some() || self.tail.as_ref().is_some_and(|t| !t.running) {
            return None;
        }
        let path = Bots::tagged("/api/bots/native/call");
        self.pending = Some(path.clone());
        Some(Effect::Post(path, json!({"endpoint":"commandOutput","body":{"threadId":bot,"commandId":self.command}})))
    }

    pub fn receive(&mut self, status: u16, body: Value) -> bool {
        self.pending = None;
        let Some(mut tail) = serde_json::from_value::<Tail>(body)
            .ok()
            .filter(|t| status == 200 && t.v == 1 && t.text.len() <= MAX_BYTES)
        else {
            self.failed = true;
            return true;
        };
        if let std::borrow::Cow::Owned(masked) = super::mask::credentials(&tail.text) {
            tail.text = masked;
        }
        if self.tail.as_ref() == Some(&tail) {
            return false;
        }
        self.dirty = self.dirty || self.tail.as_ref().is_none_or(|t| t.text != tail.text);
        self.tail = Some(tail);
        true
    }

    pub fn layout(&mut self, c: &Canvas, width: i32, resized: bool) {
        if !resized && !self.dirty {
            return;
        }
        let Some(tail) = &self.tail else { return };
        self.lines.clear();
        self.dirty = false;
        let mut start = 0;
        let mut diff = false;
        for raw in tail.text.split_inclusive('\n') {
            let line = raw.trim_end_matches(['\r', '\n']);
            let color = if line.starts_with("diff --git ")
                || line.starts_with("--- ")
                || line.starts_with("+++ ")
                || line.starts_with("@@ ")
            {
                diff = true;
                DIM
            } else if diff && line.starts_with('+') {
                MINT
            } else if diff && line.starts_with('-') {
                WARN
            } else {
                SUB
            };
            let mut pos = start;
            let end = start + line.len();
            loop {
                let remaining = &tail.text[pos..end];
                let (n, _) = c.fit_text(FONT, remaining, width);
                let n = if n == 0 { remaining.chars().next().map_or(0, char::len_utf8) } else { n };
                self.lines.push((pos..pos + n, color));
                pos += n;
                if pos >= end {
                    break;
                }
            }
            start += raw.len();
        }
    }

    fn note(&self) -> Option<&'static str> {
        if self.failed {
            return Some("Output unavailable");
        }
        match &self.tail {
            None => Some("Loading output…"),
            Some(t) if t.truncated => Some("Earlier output truncated"),
            Some(t) if t.text.is_empty() => Some(if t.running { "Running…" } else { "No output" }),
            _ => None,
        }
    }

    fn count(&self) -> usize {
        if self.expanded { self.lines.len() } else { self.lines.len().min(PREVIEW) }
    }

    pub fn height(&self) -> i32 {
        LINE * (self.count() as i32 + i32::from(self.note().is_some()))
            + if self.lines.len() > PREVIEW { ROW } else { 0 }
    }

    pub fn draw(&self, c: &mut Canvas, view: Area, mut y: i32, slot: usize, hits: &mut Vec<(Area, Action)>) {
        let x = view.x + 22;
        let w = view.w - 22;
        let bottom = view.y + view.h;
        if let Some(note) = self.note() {
            c.text(x, y + 14, 12, if self.failed { WARN } else { DIM }, note, w);
            y += LINE;
        }
        let Some(tail) = &self.tail else { return };
        let offset = if tail.running { self.lines.len() - self.count() } else { 0 };
        let first = ((view.y - y) / LINE).max(0) as usize;
        for (i, (r, ink)) in self.lines[offset..].iter().take(self.count()).enumerate().skip(first) {
            let top = y + i as i32 * LINE;
            if top >= bottom {
                break;
            }
            c.styled_text(x, top + 14, FONT, *ink, &tail.text[r.clone()], w);
        }
        y += self.count() as i32 * LINE;
        if self.lines.len() > PREVIEW && y < bottom && y + ROW > view.y {
            let label = if self.expanded { "Show less".into() } else { format!("Show all {} lines", self.lines.len()) };
            let top = y.max(view.y);
            let hit = Area { x, y: top, w: (c.measure(BODY, &label) + 12).min(w), h: (y + ROW).min(bottom) - top };
            c.control(hit, 4);
            c.text(x + 4, y + 19, BODY, MINT, &label, w - 4);
            hits.push((hit, Action::Output(slot)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_tail_replaces_instead_of_appending_and_stops_on_completion() {
        let mut o = Output::new("x");
        assert!(o.request("a").is_some() && o.request("a").is_none());
        let body = |text: &str, running| json!({"v":1,"text":text,"running":running,"truncated":false});
        let c = Canvas::new();
        o.receive(200, body("old", true));
        o.layout(&c, 100, false);
        assert!(o.request("a").is_some());
        o.receive(200, body(&format!("--- a\n+++ b\n-ä\n+ї\n{}", "line\n".repeat(8)), false));
        o.layout(&c, 100, false);
        assert_eq!(o.lines.len(), 12);
        assert_eq!((o.lines[2].1, o.lines[3].1), (WARN, MINT));
        assert_eq!(o.height(), LINE * 8 + ROW);
        o.expanded = true;
        assert_eq!(o.height(), LINE * 12 + ROW);
        assert!(o.request("a").is_none());
        o.layout(&c, 1, true);
        let text = &o.tail.as_ref().unwrap().text;
        assert!(o.lines.iter().all(|(r, _)| text.get(r.clone()).is_some()));
    }

    #[test]
    fn hostile_tail_does_not_enter_the_view_or_repeat() {
        let mut o = Output::new("x");
        o.receive(200, json!({"v":1,"text":"ä".repeat(MAX_BYTES/2+1),"running":true,"truncated":false}));
        assert!(o.tail.is_none() && o.note().is_some() && o.request("a").is_none());
    }
}

#[cfg(test)]
#[test]
fn masks_credentials_before_wrapping_tool_output() {
    let mut o = Output::new("cmd");
    let text = "KEY=fake1 sky\nAuthorization: Bearer fake2\n{\"apiKey\":\"fake3\"}\n--password 'fake4 with spaces'\ntoken=fake5&ok=yes";
    assert!(o.receive(200, json!({"v":1,"text":text,"running":false,"truncated":false})));
    let masked = o.tail.unwrap().text;
    assert!(!masked.contains("fake") && !masked.contains("spaces"));
    assert!(masked.contains("sky") && masked.contains("ok=yes"));
}
