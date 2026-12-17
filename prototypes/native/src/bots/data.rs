use serde::Deserialize;
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('.')
        && !id.contains("..")
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}

pub(super) fn requested(query: &str) -> Option<String> {
    let params = query.trim_start_matches('?').split('&').filter_map(|p| p.split_once('='));
    ["bot", "thread"].into_iter().find_map(|name| {
        let (_, value) = params.clone().find(|&(key, _)| key == name)?;
        // A malformed deep link must not fall through to an unrelated main chat.
        let mut decoded = String::new();
        let mut bytes = value.bytes();
        while let Some(b) = bytes.next() {
            let b = if b == b'%' {
                let mut digit = || char::from(bytes.next()?).to_digit(16);
                let (Some(a), Some(b)) = (digit(), digit()) else { return Some(String::new()) };
                (a * 16 + b) as u8
            } else {
                b
            };
            decoded.push(b as char);
            if decoded.len() > 128 {
                return Some(String::new());
            }
        }
        Some(if valid_id(&decoded) { decoded } else { String::new() })
    })
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Bot {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub kind: Option<String>,
    pub state: String,
    pub preview: Option<String>,
    pub description: Option<String>,
    pub model: Option<String>,
    pub worker_model: Option<String>,
    pub created_at: Option<String>,
    pub notified_at: Option<String>,
    pub resumes_at: Option<String>,
    pub unread: bool,
    pub unread_count: Option<u32>,
    pub stopped: bool,
    pub stop_reason: Option<String>,
    pub muted: bool,
    pub main: bool,
    pub standalone: bool,
    pub tokens_today: Option<f64>,
    pub daily_token_cap: Option<f64>,
    pub note_count: Option<u64>,
    pub grants: Vec<Grant>,
    pub pending_requests: Option<u32>,
}

#[derive(Deserialize)]
pub(super) struct Grant {
    pub environment: String,
    pub access: String,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Diagnostic {
    pub id: String,
    pub label: String,
    pub state: String,
    pub detail: String,
    pub link_access: String,
    pub writes: bool,
}

#[derive(Default)]
pub(super) struct Roster {
    pub bots: Vec<Bot>,
    pub send: bool,
    pub stop: bool,
    pub readiness: Option<Vec<Diagnostic>>,
    pub environments: Option<Vec<Diagnostic>>,
}

impl Roster {
    pub fn parse(mut body: Value) -> Option<Self> {
        if body.get("v").is_some_and(|v| v != 1) {
            return None;
        }
        let diagnostics = |mut items: Value| {
            Some(
                items
                    .as_array_mut()?
                    .drain(..)
                    .filter_map(|v| serde_json::from_value::<Diagnostic>(v).ok())
                    .filter(|d| !d.id.is_empty())
                    .collect(),
            )
        };
        let mut bots: Vec<_> = body
            .get_mut("bots")?
            .as_array_mut()?
            .drain(..)
            .filter_map(|v| serde_json::from_value::<Bot>(v).ok())
            .filter(|b| valid_id(&b.id) && !b.name.trim().is_empty())
            .collect();
        bots.sort_by_cached_key(|b| {
            let activity = time(&b.notified_at).or_else(|| time(&b.created_at));
            (!b.main, std::cmp::Reverse(activity), b.name.to_lowercase())
        });
        Some(Self {
            bots,
            send: body["capabilities"]["send"] == true,
            stop: body["capabilities"]["stop"] == true,
            readiness: diagnostics(body["readiness"].take()),
            environments: diagnostics(body["environments"].take()),
        })
    }

    pub fn find(&self, id: &str) -> Option<&Bot> {
        self.bots.iter().find(|b| b.id == id)
    }

    pub fn matches(&self, search: &str) -> Vec<usize> {
        let q = search.trim().to_lowercase();
        if q.is_empty() {
            return (0..self.bots.len()).collect();
        }
        let mut rows = vec![];
        for (i, b) in self.bots.iter().enumerate() {
            let name = b.name.to_lowercase();
            let rank = if name.starts_with(&q) {
                0
            } else if name.contains(&q) {
                1
            } else if b.description.iter().chain(&b.model).any(|v| v.to_lowercase().contains(&q)) {
                2
            } else {
                continue;
            };
            rows.push((rank, name, i));
        }
        rows.sort();
        rows.into_iter().map(|(_, _, i)| i).collect()
    }
}

impl Bot {
    pub fn subtitle(&self, now: i64) -> String {
        if !self.stopped {
            return self
                .description
                .as_ref()
                .filter(|s| !s.is_empty())
                .or(self.model.as_ref())
                .cloned()
                .unwrap_or_default();
        }
        let Some(t) = time(&self.resumes_at) else { return "Stopped".into() };
        let until = if day(t) == day(now) { clock(t) } else { stamp(t) };
        format!("Stopped until {until}")
    }
}

#[derive(Default, Deserialize, PartialEq)]
pub(super) struct Conversation {
    pub bot: String,
    pub messages: Vec<Message>,
    #[serde(default)]
    pub earlier: bool,
    pub cursor: Option<String>,
    #[serde(default)]
    pub sequence: u64,
    #[serde(skip)]
    pub history: usize,
    #[serde(skip)]
    pub history_cursor: Option<Option<String>>,
    #[serde(skip)]
    pub revision: u64,
    #[serde(skip)]
    pub running: bool,
    #[serde(skip)]
    pub run_id: Option<String>,
    #[serde(skip)]
    pub force_stop_available: bool,
}

#[derive(Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Message {
    pub turn_id: Option<String>,
    pub command_id: Option<String>,
    pub expires_at: Option<u64>,
    pub card: Option<String>,
    pub target: Option<String>,
    pub value: Option<String>,
    #[serde(rename = "ref")]
    pub reference: Option<String>,
    pub mime: Option<String>,
    pub size: Option<u64>,
    pub id: String,
    #[serde(rename = "clientMessageId")]
    pub client_id: Option<String>,
    pub message_id: Option<String>,
    pub reaction: Option<String>,
    pub bot_reaction: Option<String>,
    pub kind: String,
    pub sender_id: Option<String>,
    pub label: Option<String>,
    pub status: Option<String>,
    pub tool: Option<String>,
    pub name: Option<String>,
    pub from: String,
    pub via: Option<String>,
    pub sender: Option<String>,
    pub text: Option<String>,
    pub at: Option<String>,
    pub streaming: bool,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MessageHit {
    pub thread_id: String,
    pub snippet: String,
    source: String,
    message_id: Option<String>,
    message_created_at: Option<String>,
}

impl MessageHit {
    pub fn position(&self, chat: &Conversation) -> Option<usize> {
        if let Some(id) = &self.message_id
            && let Some(i) = chat.messages.iter().position(|m| m.message_id.as_ref() == Some(id))
        {
            return Some(i);
        }
        // Older history pages carry timestamps and redacted text but no message ids.
        chat.messages.iter().position(|m| {
            if m.message_id.is_some() && self.message_id.is_some() || (m.from == "bot") != (self.source == "assistant")
            {
                return false;
            }
            if let Some(at) = &self.message_created_at {
                return m.at.as_ref() == Some(at);
            }
            let text = self.snippet.trim_matches('…').trim();
            !text.is_empty() && m.text.as_ref().is_some_and(|s| s.contains(text))
        })
    }
}

impl Conversation {
    pub fn before(&self) -> Option<&str> {
        self.history_cursor.as_ref().unwrap_or(&self.cursor).as_deref().filter(|s| {
            self.earlier
                && (1..=4096).contains(&s.len())
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
    }

    pub fn prepend(&mut self, mut page: Self) {
        let known: std::collections::HashSet<_> = self.messages.iter().map(|m| &m.id).collect();
        page.messages.retain(|m| !m.id.is_empty() && !known.contains(&m.id));
        self.history += page.messages.len();
        self.history_cursor = Some(page.cursor.filter(|_| page.earlier));
        page.messages.append(&mut self.messages);
        self.messages = page.messages;
    }
}

impl Message {
    pub fn author(&self) -> String {
        match self.from.as_str() {
            "bot" => "Writing".into(),
            "owner" if self.via.as_deref() == Some("telegram") => "You · Telegram".into(),
            "owner" => "You".into(),
            "agent" => self.sender.as_ref().map_or_else(|| "Another agent".into(), |s| format!("{s} (bot)")),
            "linked" => "Agent in a linked environment".into(),
            "scheduled" => "Scheduled task".into(),
            "service" if self.via.as_deref() == Some("mcp") => "Sent over MCP".into(),
            "service" => "Bots server".into(),
            _ => "Unknown sender".into(),
        }
    }
}

// The server sends ISO instants. Keep the same UTC clock as the native fleet view.
pub(super) fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64
}

fn year_start(y: i64) -> i64 {
    let y = y - 1;
    365 * y + y / 4 - y / 100 + y / 400 - 719162
}

fn months(y: i64) -> [i64; 12] {
    [31, year_start(y + 1) - year_start(y) - 337, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
}

pub(super) fn time(value: &Option<String>) -> Option<i64> {
    let s = value.as_deref()?;
    if !s.is_ascii() || s.len() < 10 || &s[4..5] != "-" || &s[7..8] != "-" {
        return None;
    }
    let number = |s: &str| s.parse::<u32>().ok().map(i64::from);
    let y = number(&s[..4])?;
    let m = number(&s[5..7])? as usize;
    let d = number(&s[8..10])?;
    if y == 0 || !(1..=12).contains(&m) || !(1..=months(y)[m - 1]).contains(&d) {
        return None;
    }
    let days = year_start(y) + months(y)[..m - 1].iter().sum::<i64>() + d - 1;
    if s.len() == 10 {
        return Some(days * 86400);
    }
    let hm = |s: &str| {
        let (h, m) = s.split_once(':')?;
        let (h, m) = (number(h)?, number(m)?);
        (h < 24 && m < 60).then_some(h * 3600 + m * 60)
    };
    let s = s[10..].strip_prefix('T')?;
    let (s, offset) = if let Some(i) = s.find(['+', '-']) {
        (&s[..i], hm(&s[i + 1..])? * if s.as_bytes()[i] == b'-' { -1 } else { 1 })
    } else {
        (s.strip_suffix('Z').unwrap_or(s), 0)
    };
    let seconds = match s.get(5..)? {
        "" => 0,
        rest => number(rest.strip_prefix(':')?.split('.').next()?)?,
    };
    (seconds < 60).then_some(days * 86400 + hm(&s[..5])? + seconds - offset)
}

pub(super) fn day(t: i64) -> i64 {
    t.div_euclid(86400)
}

pub(super) fn clock(t: i64) -> String {
    format!("{}:{:02}", t.rem_euclid(86400) / 3600, t.rem_euclid(3600) / 60)
}

fn date(t: i64) -> String {
    let d = day(t);
    let mut y = 1970 + (d * 400).div_euclid(146097);
    while d < year_start(y) {
        y -= 1;
    }
    while d >= year_start(y + 1) {
        y += 1;
    }
    let mut n = d - year_start(y);
    for (days, month) in
        months(y).into_iter().zip(["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"])
    {
        if n < days {
            return format!("{month} {}", n + 1);
        }
        n -= days;
    }
    unreachable!()
}

pub(super) fn stamp(t: i64) -> String {
    format!("{}, {}", date(t), clock(t))
}

pub(super) fn relative(t: i64, now: i64) -> String {
    match day(now) - day(t) {
        0 => clock(t),
        1 => "Yesterday".into(),
        2..=6 => ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][day(t).rem_euclid(7) as usize].into(),
        _ => date(t),
    }
}
