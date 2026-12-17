use super::{Plan, Tool};
use crate::{
    AppState,
    mcp::{Backend, Lab},
    status::{self, AlertKind},
};
use anyhow::Result;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use serde_json::Value;

const LIMIT: usize = 8192;
type Answer = Option<(String, Vec<Row>)>;

#[derive(Serialize)]
pub(super) struct Row {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) detail: String,
}

pub(super) fn gib(n: u64) -> String {
    let value = n as f64 / 1073741824.;
    if value.fract() == 0. { format!("{value:.0} GiB") } else { format!("{value:.1} GiB") }
}

// A single tool plan: one note search, or at most two fleet lookups and
// one read for each. A fleet-wide disk check uses the existing alert index.
pub(super) fn lab(s: &AppState) -> Result<Lab> {
    Ok(Lab {
        vault: s.notes.clone(),
        notes_scope: s.config.mcp_notes_scope.clone(),
        db: Connection::open_with_flags(s.config.db_path(), OpenFlags::SQLITE_OPEN_READ_ONLY)?,
        settings: s.monitor.settings.clone(),
    })
}

pub(super) fn answer(s: &AppState, p: &Plan) -> Result<Answer> {
    let lab = lab(s)?;
    match p.tool {
        Tool::Read | Tool::Refuse => Ok(None),
        Tool::Notes => {
            if lab.vault.is_none() || lab.notes_scope.is_empty() {
                return Ok(None);
            }
            let notes = lab.search_notes(&p.targets[0], 1, false)?.notes;
            if serde_json::to_vec(&notes)?.len() > LIMIT {
                return Ok(None);
            }
            Ok(notes.hits.into_iter().next().and_then(|n| {
                let line = n.snippets.first()?.text.trim();
                if line.is_empty() || !n.missing.is_empty() || line.chars().count() > 240 {
                    return None;
                }
                let row = Row { id: format!("notes:{}", n.path), title: n.title, detail: n.path };
                Some((format!("“{line}”"), vec![row]))
            }))
        }
        Tool::Alerts | Tool::Disk if p.targets.is_empty() || p.tool == Tool::Alerts => {
            let status = status::build(
                &lab.settings,
                &s.monitor.snapshot(),
                status::Tables { heartbeats: vec![] },
                crate::now(),
            );
            let mut rows = vec![];
            let mut lines = vec![];
            for a in status.alerts {
                let (host, sub) = a.subject.split_once(':').unwrap_or((&a.subject, ""));
                if p.tool == Tool::Disk && a.kind != AlertKind::Disk
                    || !p.targets.is_empty() && !p.targets.iter().any(|t| t.eq_ignore_ascii_case(host))
                {
                    continue;
                }
                let id = match a.kind {
                    AlertKind::Storage | AlertKind::Disk => format!("fleet:storage:{}", a.subject),
                    AlertKind::Pressure | AlertKind::Host | AlertKind::Backup | AlertKind::Stale => {
                        format!("fleet:host:{host}")
                    }
                    _ => continue,
                };
                if a.message.len() > LIMIT {
                    continue;
                }
                let label = format!("{host} {sub}");
                lines.push(format!("{} · {}", label.trim(), a.message));
                rows.push(Row { id, title: label.trim().into(), detail: a.message });
                if rows.len() == 2 {
                    break;
                }
            }
            Ok((!rows.is_empty()).then(|| (lines.join(". "), rows)))
        }
        _ => {
            let mut found = vec![];
            for name in &p.targets {
                let Some(fact) = lookup(&lab, p.tool, name)? else { return Ok(None) };
                found.push(fact);
            }
            found.sort_by(|a, b| b.0.total_cmp(&a.0));
            let lines = found.iter().map(|(_, line, _)| line.as_str()).collect::<Vec<_>>().join(". ");
            Ok(Some((format!("{lines}."), found.into_iter().map(|(_, _, r)| r).collect())))
        }
    }
}

fn lookup(lab: &Lab, tool: Tool, name: &str) -> Result<Option<(f64, String, Row)>> {
    let family = match tool {
        Tool::Guest => "guest",
        Tool::Disk => "storage",
        _ => "host",
    };
    let lower = name.to_lowercase();
    let term = if tool == Tool::Guest {
        lower
            .strip_prefix("ct")
            .or_else(|| lower.strip_prefix("vm"))
            .filter(|n| n.parse::<u32>().is_ok())
            .unwrap_or(&lower)
    } else {
        &lower
    };
    let items = lab.lookup(&format!("fleet:{family}: {term}"), Some("fleet"), 10)?;
    if serde_json::to_vec(&items)?.len() > LIMIT {
        return Ok(None);
    }
    let mut matches = items.into_iter().filter(|i| {
        let tail = i.id.splitn(3, ':').nth(2).unwrap_or_default();
        i.title.eq_ignore_ascii_case(term) || tail.split([':', '/']).any(|key| key.eq_ignore_ascii_case(term))
    });
    let Some(item) = matches.next() else { return Ok(None) };
    if matches.next().is_some() {
        return Ok(None);
    }
    let Some(doc) = lab.read(&item.id)? else { return Ok(None) };
    if doc.text.len() > LIMIT {
        return Ok(None);
    }
    let data = serde_json::from_str(&doc.text)?;
    Ok(fact(tool, &data, Row { id: item.id, title: item.title, detail: item.snippet }))
}

fn fact(tool: Tool, data: &Value, row: Row) -> Option<(f64, String, Row)> {
    if data["meta"]["stale"] != false {
        return None;
    }
    let host = data["meta"]["host"].as_str()?;
    let report = &data["report"];
    let (metric, line) = match tool {
        Tool::Guest => {
            let g = &data["guest"];
            let tag = if g["kind"] == "vm" { "VM" } else { "CT" };
            let id = g["vmid"].as_u64()?;
            let state = g["status"].as_str()?;
            (0., format!("{tag} {id} ({}) is {state} on {host}", row.title))
        }
        Tool::Disk => {
            let pool = &data["storage"];
            let free = pool["available_bytes"].as_u64()?;
            let used = pool["used_bytes"].as_u64()? as f64;
            let pct = used * 100. / (free as f64 + used);
            if !pct.is_finite() {
                return None;
            }
            (free as f64, format!("{} · {} free ({pct:.0}% used)", row.title, gib(free)))
        }
        Tool::Memory => {
            let free = report["memory"]["available_bytes"].as_u64()?;
            (free as f64, format!("{host} has {} available", gib(free)))
        }
        Tool::Cpu => {
            let busy = report["cpu"]["busy_pct"].as_f64()?;
            let cores = report["cpu"]["cores"].as_u64().map(|n| format!(" on {n} cores")).unwrap_or_default();
            (busy, format!("{host} CPU is {busy:.0}% busy{cores}"))
        }
        _ => return None,
    };
    Some((metric, line, row))
}
