//! Speech supplies a palette query. Only an unambiguous internal destination can auto-open.
mod intent;
mod names;

use super::{BOTS, JOBS, Kind, OPTIONS, Row, STATUS, Search, fold};

#[derive(Debug, PartialEq)]
pub enum Command {
    Search(String),
    NewNote,
    Lookup(String),
}

pub fn parse(raw: &str) -> Option<Command> {
    if raw.len() > 512 {
        return None;
    }
    let text = raw.to_lowercase().replace('’', "'");
    let words: Vec<_> = text.split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|w| !w.is_empty()).collect();
    if intent::refuse(&words) {
        return None;
    }
    let mut words = words.as_slice();
    while let [first, rest @ ..] = words
        && intent::filler(first)
    {
        words = rest;
    }
    while let [rest @ .., last] = words
        && intent::filler(last)
    {
        words = rest;
    }
    // A search is never auto-executed. Preserve its argument, including Cyrillic and numbers.
    if let Some(i) = words.iter().position(|w| intent::search(w))
        && !intent::conversation(&words[..i])
        && intent::request(&words[..i])
    {
        let mut term = &words[i + 1..];
        if let ["for", tail @ ..] = term {
            term = tail;
        }
        return (!term.is_empty()).then(|| Command::Search(term.join(" ")));
    }
    if words.is_empty() || intent::conversation(words) {
        return None;
    }
    let mut words = words.iter().copied().filter(|w| !intent::filler(w)).peekable();
    let mut terms = Vec::new();
    while let Some(word) = words.next() {
        if intent::descriptor(word) && terms.last() != Some(&"new") {
            words.next_if(|w| matches!(*w, "с" | "з" | "for"));
        } else {
            terms.push(word);
        }
    }
    // A short imperative can also follow its object in Russian and Ukrainian.
    if let [noun, verb] = terms.as_slice()
        && names::anchor(noun)
        && matches!(*verb, "открой" | "покажи" | "відкрий" | "глянь" | "показать" | "відкрити")
    {
        terms.swap(0, 1);
    }
    // Match a complete object. Only a request may precede it. Keep a named
    // destination out of that prefix, even when its ending resembles an imperative.
    let start = (1..terms.len())
        .rev()
        .find(|&i| intent::request(&terms[..i]) && !terms[..i].iter().any(|word| names::anchor(word)))
        .unwrap_or(0);
    let object = &terms[start..];
    let create = terms
        .iter()
        .any(|w| matches!(*w, "create" | "создай" | "создать" | "створи" | "створити" | "make" | "добавь" | "додай"));
    let first = object.first()?;
    let last = object.last()?;
    let query = match (names::token(first), names::token(last)) {
        ("new", "note") if object.len() == 2 => return Some(Command::NewNote),
        (_, "note")
            if create && object.iter().all(|w| matches!(names::token(w), "create" | "make" | "a" | "new" | "note")) =>
        {
            return Some(Command::NewNote);
        }
        ("space", _) if object.len() > 1 => format!("space:{}", object[1..].join(" ")),
        ("note", _) if object.len() == 1 => "notes".into(),
        ("note", _) => format!("note:{}", object[1..].join(" ")),
        (_, "note") => format!("note:{}", object[..object.len() - 1].join(" ")),
        (kind @ ("host" | "guest"), _) => format!("{kind}:{}", names::identifiers(&object[1..])),
        (_, kind @ ("host" | "guest")) => format!("{kind}:{}", names::identifiers(&object[..object.len() - 1])),
        ("settings", _) if object.len() == 1 => "settings".into(),
        (a, b) if a == "settings" || b == "settings" => {
            let tab = if a == "settings" { &object[1..] } else { &object[..object.len() - 1] };
            match names::alias(&names::identifiers(tab)) {
                "browser" | "браузера" => "browser settings".into(),
                "code" | "t3 code" => "t3 code settings".into(),
                other => format!("settings:{other}"),
            }
        }
        _ => names::alias(&names::identifiers(object)).to_owned(),
    };
    Some(Command::Lookup(query))
}

fn matches(row: &Row, name: &str) -> bool {
    if !row.target.starts_with("#/") || row.target == "#/settings?tab=sign-out" {
        return false;
    }
    let same = |s: &str| names::key(s) == name;
    same(&row.label_fold)
        || same(&row.tag)
        || match row.kind {
            Kind::View | Kind::Guest => row.terms.iter().any(|s| same(s)),
            Kind::Host | Kind::Job | Kind::Bot => row.terms.first().is_some_and(|s| same(s)),
            _ => false,
        }
}

impl Search {
    pub fn voice_source(&self, path: &str) -> bool {
        match self.kind() {
            Some(Kind::Note) => path == self.pending,
            Some(Kind::Host | Kind::Guest) => path == STATUS,
            Some(Kind::Setting | Kind::Space) => false,
            _ => matches!(path, STATUS | JOBS | OPTIONS | BOTS) || path == self.pending,
        }
    }

    pub fn voice_target(&self) -> Option<&str> {
        let name = names::key(&self.query.text);
        if name.is_empty() {
            return None;
        }
        // Settings itself is a shell shortcut. Only its tabs are palette rows.
        if self.kind().is_none() && name == "settings" {
            return Some("#/settings");
        }
        // Prefer the keyboard ranking. Check the rest of the index too: a different
        // script can hide a match, and the visible result limit must never hide a tie.
        let eligible = |r: &&Row| self.kind().is_none_or(|kind| kind == r.kind) && matches(r, &name);
        let first = self
            .ranked
            .shown
            .iter()
            .map(|&i| &self.rows[i])
            .find(eligible)
            .or_else(|| self.rows.iter().find(eligible))?;
        // Without Home Assistant, a spoken "Home" must not switch browser Spaces.
        if self.kind().is_none()
            && name == names::key(crate::shell::route::Page::Home.label())
            && first.kind != Kind::View
        {
            return None;
        }
        // Keep the palette's exact page choice over a namesake Space or note.
        // An explicit kind already excludes the page. All other ties still abstain.
        if self.rows.iter().filter(eligible).any(|r| {
            r.target != first.target
                && !(first.kind == Kind::View
                    && matches!(r.kind, Kind::Space | Kind::Note)
                    && first.label_fold == r.label_fold)
        }) {
            return None;
        }
        Some(&first.target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::Screen;
    use serde_json::json;

    #[test]
    fn speech_only_changes_the_query_for_navigation() {
        assert_eq!(parse("  Покажи мне V M два!"), Some(Command::Lookup("vm2".into())));
        assert_eq!(parse("Відкрий, будь ласка, CT 104."), Some(Command::Lookup("ct104".into())));
        assert_eq!(parse("search for p v e two"), Some(Command::Search("p v e two".into())));
        assert_eq!(parse("найди"), None);
        assert_eq!(parse("please"), None);
    }

    #[test]
    fn unsafe_language_is_vetoed_even_when_a_target_or_query_would_match() {
        for phrase in [
            "show storage then power off",
            "search for delete note",
            "show maintenance and apply",
            "sign-out",
            "перезагрузи сервер",
            "удали бэкапы",
            "застосуй оновлення",
            "надішли повідомлення",
            "не відкривай налаштування",
            "are the bots online",
        ] {
            assert_eq!(parse(phrase), None, "{phrase}");
        }
    }

    #[test]
    fn indexed_names_work_in_either_script_but_transliteration_collisions_abstain() {
        let mut palette = Search::default();
        for (name, label) in [("luna", "Луна"), ("луна", "Luna")] {
            palette.enter(&format!("guest:{name}"));
            palette.update(STATUS, 200, json!({"guests":[{"id":"one","name":label}]}));
            assert!(palette.voice_target().unwrap().ends_with("guest=one"));
            palette.update(STATUS, 200, json!({"guests":[{"id":"one","name":label},{"id":"two","name":name}]}));
            assert_eq!(palette.voice_target(), None);
        }
    }

    #[test]
    fn ambiguous_fuzzy_and_unsafe_hits_do_not_navigate() {
        let mut s = Search::default();
        for q in ["sign out", "settings:sign-out", "stor", "open", "guest:", "delete notes", "apply maintenance"] {
            s.enter(q);
            assert_eq!(s.voice_target(), None, "{q}");
        }
        s.enter("note:runbook");
        s.update(&s.pending.clone(), 200, json!([{"path":"one","title":"Runbook"},{"path":"two","title":"Runbook"}]));
        assert_eq!(s.voice_target(), None);
        s.enter("guest:dns");
        s.update(STATUS, 200, json!({"guests":[{"id":"a","name":"dns"},{"id":"b","name":"dns"}]}));
        assert_eq!(s.voice_target(), None);
        s.enter("runbook");
        s.set_extras(vec![("pin".into(), "x".into(), "Runbook".into(), "".into(), "https://example.org".into())]);
        assert_eq!(s.voice_target(), None);
    }
}
