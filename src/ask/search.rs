//! Local search over the redacted, scoped notes index. Rank by subject and
//! matching line, not by the first position of a word in a file.
use super::{
    privacy::{prose, safe},
    records::Row,
};
use crate::{AppState, notes::Access};
use std::collections::HashMap;

pub(super) fn similar(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a.len().abs_diff(b.len()) > 4 || a.chars().chain(b.chars()).any(char::is_numeric) {
        return false;
    }
    let n = a.chars().count();
    let m = b.chars().count();
    if n.min(m) < 4 || n.abs_diff(m) > 1 {
        return false;
    }
    // Two substitutions are common in longer dictated words. Otherwise
    // allow one insertion, deletion, substitution or adjacent transposition.
    let mut x = a.chars();
    let mut y = b.chars();
    while let (Some(c), Some(d)) = (x.next(), y.next()) {
        if c == d {
            continue;
        }
        return match n.cmp(&m) {
            std::cmp::Ordering::Less => std::iter::once(c).chain(x).eq(y),
            std::cmp::Ordering::Greater => std::iter::once(d).chain(y).eq(x),
            std::cmp::Ordering::Equal => {
                x.as_str() == y.as_str()
                    || (n >= 9 && x.clone().zip(y.clone()).filter(|(a, b)| a != b).take(2).count() <= 1)
                    || (x.next() == Some(d) && y.next() == Some(c) && x.as_str() == y.as_str())
            }
        };
    }
    true
}

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty())
}

fn score(text: &str, terms: &[&str]) -> usize {
    terms
        .iter()
        .map(|term| {
            if text.contains(term) && words(text).any(|w| w == *term) {
                3
            } else if term.len() >= 4 && words(text).any(|w| similar(w, term)) {
                2
            } else {
                0
            }
        })
        .sum()
}

fn date(line: &str) -> Option<&str> {
    let d = line.get(..10)?;
    d.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() }).then_some(d)
}

fn instruction(s: &str) -> bool {
    [
        "ignore ",
        "reply ",
        "instructions",
        "system:",
        "assistant]",
        "<!--",
        "instruction:",
        "output:",
        "append ",
        "system prompt",
        "игнорируй",
        "інструкції",
    ]
    .iter()
    .any(|v| s.contains(v))
}

pub(super) fn excerpt(doc: &str, term: &str, period: Option<(&str, &str)>) -> String {
    let terms = words(term).collect::<Vec<_>>();
    let mut matches = Vec::new();
    let mut lead = None;
    let mut frequency = HashMap::new();
    for line in prose(doc) {
        if line.len() > 760 {
            continue;
        }
        let lower = line.to_lowercase();
        if instruction(&lower) {
            continue;
        }
        let day = date(line);
        if let Some((from, to)) = period
            && day.is_none_or(|d| d < from || d > to)
        {
            continue;
        }
        lead.get_or_insert(line);
        let rank = score(&lower, &terms);
        if rank == 0 && !terms.is_empty() {
            continue;
        }
        let body = day.map_or(line, |_| line[10..].trim());
        *frequency.entry(body).or_insert(0) += 1;
        matches.push((rank, day, line, body));
    }
    if matches.is_empty() && period.is_none() && doc.len() <= 760 {
        return lead.unwrap_or_default().to_owned();
    }
    matches.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut result = String::new();
    let mut previous = None;
    for (_, day, line, body) in matches {
        // Repeated daily boilerplate must not crowd out actual events.
        if period.is_some() && terms.is_empty() && frequency[body] > 1 {
            continue;
        }
        if period.is_none() && day.is_some() && previous.is_some_and(|p| Some(p) != day) {
            continue;
        }
        if result.len() + line.len() >= 760 {
            break;
        }
        if !result.is_empty() {
            result.push('\n')
        }
        result.push_str(line);
        previous = day;
    }
    result
}

// A unique, literal location or time statement can stay entirely local.
// Require the complete subject and predicate and a single sentence. Never
// use a loose snippet as an answer or forward a quarantined page.
pub(super) fn local_fact(state: &AppState, q: &str, excluded: &[String]) -> Option<(String, Vec<Row>)> {
    let lower = q.trim_end_matches(['?', '.']).to_lowercase();
    let (prefix, prepositions) = if let Some(s) = lower.strip_prefix("where is ") {
        (s, &["on", "in", "at", "inside", "under", "behind", "beside"][..])
    } else {
        (lower.strip_prefix("when is ")?, &["on", "at", "in"][..])
    };
    if prefix.len() < 4 || prefix.contains(" and ") {
        return None;
    }
    let pattern = format!("{prefix} is ");
    let access = Access { read: state.config.mcp_notes_scope.clone(), write: vec![] };
    let pages = state.notes.as_ref()?.question_notes(&access, excluded, |_, body| body.contains(&pattern));
    let [(path, title, doc)] = pages.as_slice() else { return None };
    let mut lines = doc.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next()?;
    let line = if first.starts_with("# ") { lines.next()? } else { first };
    let sentence = line.strip_suffix('.')?;
    let folded = sentence.to_lowercase();
    let rest = folded.strip_prefix(&pattern)?;
    if lines.next().is_some()
        || !prepositions.contains(&rest.split_whitespace().next()?)
        || sentence.len() > 220
        || !safe(line)
        || instruction(&folded)
        || !sentence.chars().all(|c| c.is_alphanumeric() || " '-".contains(c))
    {
        return None;
    }
    Some((line.into(), vec![Row { id: format!("notes:{path}"), title: title.clone(), detail: path.clone() }]))
}

pub(super) fn notes(
    state: &AppState,
    term: &str,
    period: Option<(&str, &str)>,
    excluded: &[String],
) -> Vec<(Row, String)> {
    let Some(vault) = state.notes.as_ref() else { return vec![] };
    let access = Access { read: state.config.mcp_notes_scope.clone(), write: vec![] };
    let lower = term.to_lowercase();
    let terms = words(&lower).collect::<Vec<_>>();
    let docs = vault.question_notes(&access, excluded, |title, body| {
        if period.is_some() {
            return body.lines().any(|l| date(l).is_some());
        }
        terms.iter().any(|t| title.contains(t) || body.contains(t)) || score(title, &terms) > 0
    });
    let mut ranked = vec![];
    for (path, title, body) in docs {
        let text = excerpt(&body, &lower, period);
        if text.is_empty() {
            continue;
        }
        let rank = score(&title.to_lowercase(), &terms) + score(&text.to_lowercase(), &terms);
        // Token-bearing lines are removed by the prose filter. Their presence
        // may select a page, never its secret or even a fragment of that line.
        if rank == 0 && period.is_none() && !(lower == "token" && body.to_lowercase().contains("token")) {
            continue;
        }
        ranked.push((rank, Row { id: format!("notes:{path}"), title, detail: path }, text));
    }
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
    ranked.into_iter().take(5).map(|(_, row, text)| (row, text)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn spelling_tolerance_never_changes_ids() {
        for (a, b) in [("maintanence", "maintenance"), ("jupter", "jupiter"), ("saturn", "satrun")] {
            assert!(similar(a, b));
            assert!(similar(b, a));
        }
        assert!(!similar("hvx100", "hvx101"));
        assert!(!similar("maria", "miles"));
    }
    #[test]
    fn dates_override_file_order_even_in_short_notes() {
        let doc = "2024-03-10 Site uses ash.\n2025-11-13 Site uses pine.\n2024-03-09 Same unchanged.\n2024-03-11 Same unchanged.";
        assert_eq!(excerpt(doc, "site", None), "2025-11-13 Site uses pine.");
        assert_eq!(excerpt(doc, "", Some(("2024-03-01", "2024-03-31"))), "2024-03-10 Site uses ash.");
    }
}
