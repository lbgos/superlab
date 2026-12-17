use super::*;
use crate::paint::TextStyle;
use serde_json::json;

pub(super) const ASK: &str = "/api/ask";

#[derive(Default)]
pub(super) struct Ask {
    pub enabled: bool,
    pub pending: bool,
    pub visible: Option<Answer>,
}

pub(super) struct Answer {
    text: String,
    lines: usize,
    pub rows: Vec<Row>,
}

fn plain(text: &str, limit: usize) -> String {
    text.chars().filter_map(|c|{
        if c.is_whitespace(){Some(' ')}
        else if c.is_control() || matches!(c,'\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}') {None}
        else {Some(c)}
    }).take(limit).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

fn source(item: &Value) -> Option<Row> {
    let id = item["id"].as_str()?;
    let (kind, target) = if let Some(host) = id.strip_prefix("fleet:host:") {
        (Kind::Host, query("#/fleet", &[("host", host)]))
    } else if let Some(guest) = id.strip_prefix("fleet:guest:") {
        let (host, _) = guest.split_once('/')?;
        (Kind::Guest, query("#/fleet", &[("host", host), ("guest", guest)]))
    } else if let Some(pool) = id.strip_prefix("fleet:storage:") {
        let (host, name) = pool.split_once(':')?;
        (Kind::Storage, query("#/storage", &[("pool", &format!("{host}/{name}"))]))
    } else {
        if !crate::shell::route::Page::Notes.enabled() {
            return None;
        }
        (Kind::Note, query("#/notes", &[("path", id.strip_prefix("notes:")?)]))
    };
    Some(Row::new(kind, &plain(item["title"].as_str()?, 160), &plain(item["detail"].as_str()?, 160), target))
}

impl Search {
    pub(super) fn ask(&mut self) -> Vec<Effect> {
        let question = self.field.text.trim().to_owned();
        if !self.ask.enabled || self.ask.pending || question.is_empty() {
            return vec![];
        }
        self.ask.pending = true;
        self.ask.visible = Some(Answer { text: "Checking…".into(), lines: 4, rows: vec![] });
        self.select(0);
        self.hits.clear();
        self.scroll = 0;
        vec![Effect::Post(ASK.into(), json!({"question":question})), Effect::Redraw]
    }

    pub(super) fn receive(&mut self, v: Value) -> Vec<Effect> {
        self.ask.pending = false;
        let Some(answer) = &mut self.ask.visible else { return vec![] };
        answer.text = plain(v["answer"].as_str().unwrap_or("Answer unavailable"), 300);
        let reading = v["reading"] == true;
        answer.lines = if reading { 6 } else { 4 };
        answer.rows = index::list(&v["rows"]).iter().take(if reading { 10 } else { 2 }).filter_map(source).collect();
        self.select(0);
        self.hits.clear();
        vec![Effect::Redraw]
    }

    pub(super) fn row(&self, i: usize) -> Option<&Row> {
        if let Some(answer) = &self.ask.visible {
            answer.rows.get(i)
        } else {
            self.ranked.shown.get(i).and_then(|&j| self.rows.get(j))
        }
    }

    pub(super) fn count(&self) -> usize {
        self.ask.visible.as_ref().map_or(self.ranked.shown.len(), |a| a.rows.len())
    }

    pub(super) fn lines(&self, c: &Canvas, width: i32) -> Vec<String> {
        let Some(answer) = &self.ask.visible else { return vec![] };
        let mut text = answer.text.as_str();
        let mut lines = vec![];
        while !text.is_empty() && lines.len() < answer.lines {
            let cap = text.char_indices().nth(96).map_or(text.len(), |(i, _)| i);
            let n = c.fit_text((15, TextStyle::Normal), &text[..cap], width).0;
            if n == text.len() || lines.len() + 1 == answer.lines || n == 0 {
                lines.push(text[..n].into());
                break;
            }
            let end = text[..n].rfind(' ').unwrap_or(n);
            lines.push(text[..end].into());
            text = text[end..].trim_start();
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_text_is_plain_and_bounded_when_rendered() {
        let mut search = Search::default();
        search.enter("gateway");
        search.update(STATUS, 200, json!({"ask_enabled":true}));
        search.ask();
        search.update(
            ASK,
            200,
            json!({"reading":true, "answer":format!("\u{1}\u{202e}{}", "草".repeat(8192)),
            "rows":[{"id":"notes:Route.md","title":"Route\u{7}","detail":"\u{202d}Route"}]}),
        );
        let a = search.ask.visible.as_ref().unwrap();
        for s in [&a.text, &a.rows[0].label, &a.rows[0].detail] {
            assert!(!s.chars().any(|c| c.is_control() || matches!(c, '\u{202d}' | '\u{202e}')));
            assert!(s.chars().count() <= 300);
        }
        let lines = search.lines(&Canvas::new(), 120);
        assert!(lines.len() <= 6 && lines.iter().all(|line| line.chars().count() <= 96));
    }

    #[test]
    fn only_explicit_questions_post_and_stale_results_do_not_reopen() {
        let mut s = Search::default();
        s.enter("hvx");
        assert!(s.input(Input::Shortcut('i')).is_empty());
        s.update(STATUS, 200, json!({"ask_enabled":true}));
        assert!(!s.input(Input::Text("2".into())).iter().any(|e| matches!(e, Effect::Post(..))));
        assert!(matches!(s.input(Input::Shortcut('i')).as_slice(),[Effect::Post(_,v),_] if v["question"]=="hvx2"));
        assert!(s.input(Input::Shortcut('i')).is_empty());
        s.input(Input::Backspace);
        s.update(ASK, 200, json!({"answer":"old","rows":[]}));
        assert!(s.ask.visible.is_none());
    }

    #[test]
    fn source_ids_only_open_native_pages() {
        let mut s = Search::default();
        s.enter("backup job");
        s.update(STATUS, 200, json!({"ask_enabled":true}));
        s.ask();
        s.update(
            ASK,
            200,
            json!({"answer":"quoted","rows":[
            {"id":"https://example.org","title":"bad","detail":"bad"},
            {"id":"notes:Plans/Jobs.md","title":"Jobs","detail":"Plans/Jobs.md"}]}),
        );
        assert_eq!(s.count(), 1);
        assert!(
            matches!(s.input(Input::Enter).as_slice(),[_,Effect::Navigate(url)] if url.starts_with("#/notes?path="))
        );
    }
}
