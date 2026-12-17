//! Read-only log of what agents did through the hub, newest first: recorded job,
//! maintenance and incident requests (with approvals and rejections from before review was
//! removed) and Inbox.md appends. Every field is one line of plain text built from
//! validated values; note text is never copied into the log.

use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::mcp::{LABEL_MAX, Request, Status, invisible, label_text};

pub const DEFAULT_LIMIT: usize = 50;
pub const MAX_LIMIT: usize = 200;
const SUMMARY: usize = 160;
/// Shown when the client sent no usable `clientInfo.name`.
const UNKNOWN_AGENT: &str = "agent";
/// Sources, in their order at equal times.
const APPEND: i64 = 0;
const REQUEST: i64 = 1;
const POWER: i64 = 3;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    /// `proposal:<n>` (the id MCP returned) or `inbox:<n>`.
    pub id: String,
    /// Unix seconds; null for appends logged before times were kept.
    pub at: Option<i64>,
    /// `job`, `maintenance`, `incident` or `note_append`.
    pub kind: String,
    pub summary: String,
    /// `recorded`, `approved` or `rejected` for requests; `written` or `unconfirmed` for appends.
    pub result: String,
    /// Self-reported by the client; display text, not an identity.
    pub agent: String,
    /// Verified start of the appended bytes in Inbox.md, if recorded at confirmation.
    pub offset: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct Page {
    pub entries: Vec<Entry>,
    /// Pass as `before` for the next page; null on the last page.
    pub next: Option<String>,
}

/// A position in the order: time (0 when unknown), source, row id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor(i64, i64, i64);

impl Cursor {
    pub fn parse(s: &str) -> Result<Self> {
        let n: Vec<i64> = s.split('.').map(str::parse).collect::<Result<_, _>>().context("invalid cursor")?;
        match n[..] {
            [t, src, id] if t >= 0 && matches!(src, APPEND | REQUEST | POWER) && id >= 0 => Ok(Self(t, src, id)),
            _ => anyhow::bail!("invalid cursor"),
        }
    }

    fn encode(self) -> String {
        format!("{}.{}.{}", self.0, self.1, self.2)
    }
}

/// Up to `limit` (1 to [`MAX_LIMIT`]) entries older than `before`. Legacy note proposals are
/// left out: the ones the hub wrote are listed as appends, the rest never took effect.
pub fn list(conn: &Connection, before: Option<Cursor>, limit: usize) -> Result<Page> {
    anyhow::ensure!((1..=MAX_LIMIT).contains(&limit), "limit must be 1-{MAX_LIMIT}");
    let (t, src, id) = before.map_or((None, None, None), |c| (Some(c.0), Some(c.1), Some(c.2)));
    // Standalone MCP databases need not have the console's power schema.
    let power = if conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_temp_master WHERE type='view' AND name='power_results')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        "UNION ALL SELECT 3, id, started_at, 'power', replace(action,'_', ' ') || ' ' || coalesce(nullif(target_name,''),target), state,
             'admin', NULL, NULL, NULL FROM power_results"
    } else {
        ""
    };
    let mut st = conn.prepare(&format!(
        "SELECT src, rid, at, kind, payload, status, agent, entry_len, written, entry_offset FROM (
            SELECT ?5 AS src, id AS rid, created AS at, kind, payload, status, agent,
                   NULL AS entry_len, NULL AS written, NULL AS entry_offset
              FROM proposals WHERE kind != 'note_append'
            UNION ALL
            SELECT ?6, rowid, created, 'note_append', NULL, NULL, agent, entry_len, written, entry_offset
              FROM note_appends {power})
         WHERE ?1 IS NULL OR (coalesce(at, 0), src, rid) < (?1, ?2, ?3)
         ORDER BY coalesce(at, 0) DESC, src DESC, rid DESC
         LIMIT ?4",
    ))?;
    // One extra row tells whether another page exists.
    let rows = st.query_map(params![t, src, id, limit as i64 + 1, REQUEST, APPEND], |r| {
        Ok(Row {
            src: r.get(0)?,
            rid: r.get(1)?,
            at: r.get(2)?,
            kind: r.get(3)?,
            payload: r.get(4)?,
            status: r.get(5)?,
            agent: r.get(6)?,
            entry_len: r.get(7)?,
            written: r.get(8)?,
            entry_offset: r.get(9)?,
        })
    })?;
    let mut rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    let more = rows.len() > limit;
    rows.truncate(limit);
    let next = rows.last().filter(|_| more).map(|r| Cursor(r.at.unwrap_or(0), r.src, r.rid).encode());
    Ok(Page { entries: rows.into_iter().map(Row::entry).collect(), next })
}

struct Row {
    src: i64,
    rid: i64,
    at: Option<i64>,
    kind: String,
    payload: Option<String>,
    status: Option<String>,
    agent: Option<String>,
    entry_len: Option<i64>,
    written: Option<bool>,
    entry_offset: Option<i64>,
}

impl Row {
    fn entry(self) -> Entry {
        let agent = self.agent.map(|a| label_text(&a, LABEL_MAX)).filter(|a| !a.is_empty());
        let agent = agent.unwrap_or_else(|| UNKNOWN_AGENT.into());
        if self.src == POWER {
            return Entry {
                id: format!("power:{}", self.rid),
                at: self.at,
                kind: self.kind,
                summary: line(&self.payload.unwrap_or_default(), SUMMARY),
                result: self.status.unwrap_or_default(),
                agent,
                offset: None,
            };
        }
        if self.src == APPEND {
            return Entry {
                id: format!("inbox:{}", self.rid),
                at: self.at,
                kind: "note_append".into(),
                summary: match self.entry_len {
                    Some(n) => format!("Inbox.md, {n} bytes"),
                    None => "Inbox.md".into(),
                },
                result: if self.written == Some(true) { "written" } else { "unconfirmed" }.into(),
                agent,
                offset: self.entry_offset,
            };
        }
        let payload: Value = self.payload.as_deref().and_then(|p| serde_json::from_str(p).ok()).unwrap_or_default();
        let request = serde_json::from_value::<Request>(json!({ "kind": self.kind, "payload": payload }));
        let status = self.status.as_deref().and_then(|s| Status::parse(s).ok());
        Entry {
            id: format!("proposal:{}", self.rid),
            at: self.at,
            kind: line(&self.kind, 32),
            summary: request.map_or_else(|_| "unreadable request".into(), |r| summary(&r)),
            result: status.map_or("unknown", Status::as_str).into(),
            agent,
            offset: None,
        }
    }
}

/// One line from the request's validated fields. Job argument values are left out; any
/// field that looks like a credential reads [`crate::mcp::WITHHELD`].
fn summary(r: &Request) -> String {
    let r = &r.screened();
    let s = match r {
        Request::Job(j) if j.args.is_empty() => j.name.clone(),
        Request::Job(j) => format!("{} (args: {})", j.name, j.args.keys().cloned().collect::<Vec<_>>().join(", ")),
        Request::Maintenance(m) => match &m.window {
            Some(w) => format!("{} {} in {}: {}", m.action, m.target, w, m.reason),
            None => format!("{} {}: {}", m.action, m.target, m.reason),
        },
        Request::Incident(i) => {
            format!("{}: {}", serde_json::to_value(i.severity).unwrap_or_default().as_str().unwrap_or("?"), i.title)
        }
        Request::NoteAppend(_) => "Inbox.md".into(),
    };
    line(&s, SUMMARY)
}

/// `s` as inert single-line text: whitespace controls become spaces, other invisible
/// characters ([`invisible`]) are dropped, runs of whitespace collapse, at most `max` chars.
fn line(s: &str, max: usize) -> String {
    let flat: String =
        s.chars().filter_map(|c| if c.is_whitespace() { Some(' ') } else { (!invisible(c)).then_some(c) }).collect();
    let words = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    if words.chars().count() <= max {
        return words;
    }
    let mut out: String = words.chars().take(max - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Requests and appends in every state the database can hold after earlier binaries:
    /// rows without time, label or entry length, decided history, a legacy note proposal
    /// and an unreadable payload.
    fn fixture() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::mcp::init_schema(&conn).unwrap();
        conn.execute_batch(
            r#"INSERT INTO proposals(id,kind,payload,payload_sha,idem_key,submitter,status,created,agent) VALUES
                 (1,'job','{"name":"backup","args":{"host":"hvx3","days":"7"}}','a','k1','mcp','pending',100,NULL),
                 (2,'incident','{"title":"Disk\nfull \u202e<script>","severity":"high","summary":"x"}','b','k2','mcp','pending',300,'codex 1'),
                 (4,'note_append','{"path":"Inbox.md","text":"secret plan"}','d','k4','mcp','pending',250,NULL),
                 (5,'job','not json','e','k5','mcp','pending',50,NULL),
                 (6,'job','{"name":"p\u200bassword-reset","args":{"secret":"1"}}','f','k6','mcp','pending',40,NULL);
               INSERT INTO proposals(id,kind,payload,payload_sha,idem_key,submitter,status,created,reviewer,review_note,reviewed)
                 VALUES(3,'maintenance','{"target":"hvx1","action":"reboot","reason":"kernel\nupdate","window":"sat 02:00"}',
                        'c','k3','mcp','approved',200,'admin','fine',210);
               INSERT INTO note_appends(idem_key,payload_sha,result_rev,result_len,written) VALUES('n1','s','r',10,1);
               INSERT INTO note_appends(idem_key,payload_sha,result_rev,result_len,written,entry_len,created,agent,pre_size,entry_offset)
                 VALUES('n2','s','',0,1,12,300,'<b>x</b>',1230,1234),('n3','s','',0,0,5,NULL,NULL,1246,NULL);"#,
        )
        .unwrap();
        conn
    }

    fn entry(id: &str, at: Option<i64>, kind: &str, summary: &str, result: &str, agent: &str) -> Entry {
        Entry {
            id: id.into(),
            at,
            kind: kind.into(),
            summary: summary.into(),
            result: result.into(),
            agent: agent.into(),
            offset: None,
        }
    }

    #[test]
    fn lists_everything_newest_first_as_inert_text() {
        let conn = fixture();
        let page = list(&conn, None, 50).unwrap();
        assert_eq!(page.next, None);
        assert_eq!(
            page.entries,
            [
                entry("proposal:2", Some(300), "incident", "high: Disk full <script>", "recorded", "codex 1"),
                Entry {
                    offset: Some(1234),
                    ..entry("inbox:2", Some(300), "note_append", "Inbox.md, 12 bytes", "written", "b x /b")
                },
                entry(
                    "proposal:3",
                    Some(200),
                    "maintenance",
                    "reboot hvx1 in sat 02:00: kernel update",
                    "approved",
                    "agent"
                ),
                entry("proposal:1", Some(100), "job", "backup (args: days, host)", "recorded", "agent"),
                entry("proposal:5", Some(50), "job", "unreadable request", "recorded", "agent"),
                // Stored by an earlier binary without screening; withheld when shown.
                entry("proposal:6", Some(40), "job", "[withheld] (args: withheld-0)", "recorded", "agent"),
                // Appends logged before times were kept come last, newest receipt first.
                entry("inbox:3", None, "note_append", "Inbox.md, 5 bytes", "unconfirmed", "agent"),
                entry("inbox:1", None, "note_append", "Inbox.md", "written", "agent"),
            ]
        );
        let json = serde_json::to_string(&page.entries).unwrap();
        assert!(!json.contains("secret plan") && !json.contains("hvx3") && !json.contains('\u{202e}'));
        assert!(page.entries.iter().all(|e| !e.summary.chars().any(char::is_control)));
    }

    #[test]
    fn pages_cover_every_entry_once() {
        let conn = fixture();
        let (mut seen, mut before, mut pages) = (vec![], None, 0);
        loop {
            let page = list(&conn, before, 3).unwrap();
            pages += 1;
            seen.extend(page.entries.into_iter().map(|e| e.id));
            match page.next {
                Some(c) => before = Some(Cursor::parse(&c).unwrap()),
                None => break,
            }
        }
        assert_eq!(pages, 3);
        let all: Vec<_> = list(&conn, None, 50).unwrap().entries.into_iter().map(|e| e.id).collect();
        assert_eq!(seen, all);
        assert_eq!(list(&conn, Some(Cursor::parse("200.1.3").unwrap()), 2).unwrap().entries[0].id, "proposal:1");
        // A last page that is exactly full advertises no next page.
        let whole = list(&conn, None, 8).unwrap();
        assert_eq!((whole.entries.len(), whole.next), (8, None));
        let first = list(&conn, None, 4).unwrap();
        let second = list(&conn, Some(Cursor::parse(first.next.as_deref().unwrap()).unwrap()), 4).unwrap();
        assert_eq!((second.entries.len(), second.next), (4, None));
        assert!(list(&conn, None, 0).is_err() && list(&conn, None, MAX_LIMIT + 1).is_err());
        assert_eq!(list(&conn, None, MAX_LIMIT).unwrap().entries.len(), 8);
        for bad in ["", "x", "1.2.3", "-1.0.0", "1.0", "1.0.0.0", "1.1.-4"] {
            assert!(Cursor::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn summary_text_is_one_bounded_line() {
        assert_eq!(line("a\r\n\tb\u{200b}c\u{2066}d\u{7}\u{85}e", 20), "a bcd e");
        let hidden =
            "x\u{ad}\u{61c}\u{180e}\u{fe0f}\u{fe00}\u{feff}\u{fff9}\u{e0001}\u{e0041}\u{e007f}\u{1d173}\u{110bd}y";
        assert_eq!(line(hidden, 20), "xy");
        assert_eq!(line("café 👍🏽 日本", 20), "café 👍🏽 日本");
        assert_eq!(line(&"é".repeat(300), 5), "éééé…");
        assert_eq!(line("short", 5), "short");
    }
}
