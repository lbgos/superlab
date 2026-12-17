//! Settings are also found by what the owner wants to do. Keep this separate
//! from prefix matching so a half-typed host or note doesn't find every control.
use super::{Row, fold};
use crate::shell::mods;

const SYNONYMS: &[&str] = &[
    "color colour colors colours",
    "dark night",
    "light day",
    "system automatic follow",
    "zoom scale size big bigger small smaller larger enlarge increase decrease",
    "sidebar rail",
    "collapse narrow hide",
    "show open",
    "icons icon",
    "tabs tab",
    "scheme palette theme",
    "highlight accent tint",
    "font typeface",
    "machine machines computer host hosts",
    "guest guests vm container",
    "name names rename",
    "resume reopen restore",
    "start startup launch",
    "refresh refreshing poll polling interval rate frequency often",
    "update updates updating",
    "automatic auto",
    "server hub host",
    "address url endpoint",
    "clear empty wipe delete reset remove erase",
    "cache snapshot",
    "speech spoken voice",
    "microphone mic",
    "dictate dictation transcription",
    "code t3",
    "warm loaded preload",
    "memory ram",
    "mods mod feature features plugins extensions",
    "enable disable turn",
    "previous last",
    "fast faster quick",
];

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|s| !s.is_empty())
}

#[derive(Clone, Default)]
pub(super) struct Vocabulary {
    words: Vec<String>,
    local: bool,
}

impl Row {
    pub(super) fn setting(&mut self, id: &str) {
        let mut terms = crate::settings::catalog::vocabulary(id);
        terms.push(' ');
        terms.push_str(&self.label_fold);
        for term in &self.terms {
            terms.push(' ');
            terms.push_str(term);
        }
        let mut tokens: Vec<_> = words(&fold(&terms)).map(str::to_owned).collect();
        let original = tokens.len();
        for group in SYNONYMS {
            if words(group).any(|word| tokens[..original].iter().any(|v| v == word)) {
                tokens.extend(words(group).map(str::to_owned));
            }
        }
        tokens.sort_unstable();
        tokens.dedup();
        self.setting = Vocabulary { words: tokens, local: crate::settings::catalog::ROWS.iter().any(|r| r.0 == id) };
    }
}

pub(super) fn query(text: &str) -> Vec<String> {
    let text = fold(text);
    words(&text)
        .filter(|w| {
            if *w == "i" {
                return text.contains("ctrl");
            }
            !matches!(
                *w,
                "a" | "an"
                    | "the"
                    | "to"
                    | "in"
                    | "on"
                    | "off"
                    | "it"
                    | "is"
                    | "my"
                    | "me"
                    | "where"
                    | "why"
                    | "how"
                    | "what"
                    | "do"
                    | "please"
                    | "so"
                    | "much"
                    | "using"
                    | "too"
                    | "only"
                    | "for"
                    | "another"
                    | "make"
                    | "switch"
                    | "change"
                    | "everything"
                    | "go"
                    | "stop"
                    | "setting"
                    | "settings"
                    | "set"
            )
        })
        .take(10)
        .map(str::to_owned)
        .collect()
}

// One insertion, deletion, substitution or adjacent transposition per word.
fn near(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a.len() < 3 || a.len().abs_diff(b.len()) > 1 || !a.is_ascii() || !b.is_ascii() {
        return false;
    }
    let (a, b) = if a.len() >= b.len() { (a.as_bytes(), b.as_bytes()) } else { (b.as_bytes(), a.as_bytes()) };
    let offset = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[offset..], &b[offset..]);
    if a.len() != b.len() {
        return &a[1..] == b;
    }
    a[1..] == b[1..] || a.len() >= 2 && a[0] == b[1] && b[0] == a[1] && a[2..] == b[2..]
}

pub(super) fn score(row: &Row, query: &[String]) -> Option<f32> {
    if row.setting.words.is_empty() || query.is_empty() {
        return None;
    }
    if row.target == "#/settings?tab=mods"
        && query.iter().any(|q| ["turn", "enable", "disable"].iter().any(|word| near(q, word)))
        && mods::optional().any(|entry| {
            let label = fold(entry.label);
            query.iter().all(|q| words(&label).any(|w| near(q, w)) || row.setting.words.iter().any(|w| near(q, w)))
        })
    {
        return Some(140.);
    }
    let mut quality = 0.;
    for token in query {
        if words(&row.label_fold).any(|w| w == token) {
            quality += 8.;
        } else if row.setting.words.binary_search(token).is_ok() {
            let label_synonym = SYNONYMS.iter().any(|group| {
                words(group).any(|w| w == token) && words(&row.label_fold).any(|label| words(group).any(|w| w == label))
            });
            quality += if label_synonym { 6. } else { 4. };
        } else if words(&row.label_fold).any(|w| near(token, w)) {
            quality += 2.;
        } else if !row.setting.words.iter().any(|w| near(token, w)) {
            return None;
        }
    }
    // For a generic value like “light”, prefer the app's controls. An
    // exact connected-app label or alias still outranks this word match.
    let base = if row.setting.local { 114. } else { 108. };
    Some(base + quality / query.len() as f32)
}
