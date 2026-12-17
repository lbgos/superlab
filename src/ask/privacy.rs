//! Last outbound check, shared by user questions, titles, fleet fields and
//! excerpts. The vault redactor and MCP append check are the first two gates.
use crate::{mcp, notes};

fn sensitive(s: &str) -> bool {
    if mcp::looks_secret(s) || notes::redact(s) != s {
        return true;
    }
    let lower = s.to_lowercase();
    if [
        "redacted",
        "token",
        "secret",
        "password",
        "passwd",
        "cookie",
        "api key",
        "api_key",
        "apikey",
        "credential",
        "authorization",
        "private key",
        "session",
        "admin proof",
        "bearer",
        "environment variable",
        "passphrase",
        "парол",
        "ключ",
        "токен",
        "секрет",
        "гасло",
        "код доступ",
        "пін",
        "пин",
    ]
    .iter()
    .any(|term| lower.contains(term))
    {
        return true;
    }
    lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| matches!(w, "pass" | "pwd" | "key" | "pin" | "psk" | "sid" | "auth" | "jwt" | "csrf" | "otp"))
        || s.split(|c: char| !c.is_ascii_alphanumeric() && !"-_".contains(c)).any(|word| {
            word.len() >= 32
                || word.len() >= 16 && word.bytes().all(|c| c.is_ascii_hexdigit())
                || word.len() >= 20 && word.bytes().any(|c| c.is_ascii_digit())
        })
}

pub(super) fn safe(text: &str) -> bool {
    !text.contains(['/', '\\', '$', '='])
        && !sensitive(text)
        && !text.split_whitespace().any(|w| w.len() > 40 || w.len() >= 20 && w.chars().any(|c| c.is_ascii_digit()))
}

fn without_session(line: &str) -> &str {
    let lower = line.to_ascii_lowercase();
    for (at, word) in lower.match_indices("sid").chain(lower.match_indices("session_id")) {
        if (at == 0 || lower[..at].ends_with(char::is_whitespace))
            && !lower[at + word.len()..].starts_with(char::is_alphanumeric)
        {
            return line[..at].trim_end();
        }
    }
    line
}

// Drop Markdown code and tables rather than sending adjacent cells without
// their labels. A credential heading can introduce a multi-line value, even
// after a blank line. Only a new section ends the quarantine.
pub(super) fn prose(doc: &str) -> impl Iterator<Item = &str> {
    let mut fence = None;
    let mut quarantine = false;
    doc.lines().filter_map(move |raw| {
        let line = raw.trim();
        let marker = line.trim_start_matches('>').trim_start();
        if let Some(open) = fence {
            if marker.starts_with(open) {
                fence = None
            }
            return None;
        }
        if let Some(mark) = ["```", "~~~"].into_iter().find(|m| marker.starts_with(m)) {
            fence = Some(mark);
            return None;
        }
        if line.starts_with('#') {
            quarantine = false
        }
        if quarantine
            || line.is_empty()
            || raw.starts_with("    ")
            || raw.starts_with('\t')
            || line.contains(['|', '`'])
        {
            return None;
        }
        let clean = without_session(line);
        if clean != line {
            quarantine = true
        }
        if !safe(clean) {
            quarantine = true;
            return None;
        }
        if clean.is_empty() || clean.starts_with('#') {
            return None;
        }
        // Standalone pieces of a wrapped opaque value have no safe context.
        if !clean.contains(char::is_whitespace) && clean.chars().all(|c| c.is_alphanumeric() || "-_+/=".contains(c)) {
            return None;
        }
        Some(clean)
    })
}
