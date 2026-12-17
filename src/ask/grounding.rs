//! Validate the complete reply before returning any of it. Keep compound
//! identifiers, IPs, dates and decimal values intact: their parts are not proof.
use std::collections::HashSet;

fn terms(s: &str) -> impl Iterator<Item = &str> + Clone {
    s.split(|c: char| !c.is_alphanumeric() && !"-_.:@%".contains(c))
        .map(|w| w.trim_matches(['.', ':', '_', '@']))
        .filter(|w| w.chars().any(char::is_alphanumeric))
}

// Closed set of connective words. All other terms need a source. Include
// ordinary verb inflections only for prose, never for names or identifiers.
fn connective(w: &str) -> bool {
    const LINKS: &str = "a an the is was are were be been has had have do does did it its s this that they their \
        you your to for by on at with as in of from into and or so but while before after then now per must \
        should can only not no yes currently using any each all both every also still there here where when \
        first next then need needs needed take taking get getting obtain use used make made begin start";
    LINKS.split_ascii_whitespace().any(|link| link == w)
}

fn stem(w: &str) -> &str {
    for suffix in ["ing", "ied", "ed", "es", "s", "e"] {
        if let Some(v) = w.strip_suffix(suffix)
            && v.len() >= 3
        {
            return v;
        }
    }
    w
}

pub(super) fn supported(text: &str, question: &str, citations: &str) -> bool {
    let words = terms(question).chain(terms(citations));
    let known: HashSet<_> = words.clone().map(str::to_lowercase).collect();
    let roots: HashSet<_> = words.filter(|w| w.bytes().all(|b| b.is_ascii_lowercase())).map(stem).collect();
    terms(text).all(|word| {
        let lower = word.to_lowercase();
        known.contains(&lower)
            || connective(&lower)
            || (word.bytes().all(|b| b.is_ascii_lowercase()) && roots.contains(stem(word)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ordinary_inflection_and_connectives_are_not_new_names() {
        assert!(supported("It now runs on host-3.", "Where does it run?", "host-3"));
        assert!(supported("Take a snapshot before any restart.", "Can it restart?", "Snapshots required. snapshot"));
        assert!(!supported("Take a snapshot on Solaris.", "Can it restart?", "snapshot"));
    }

    #[test]
    fn identifiers_are_atomic_and_cannot_be_assembled_from_spare_digits() {
        let source = "Mira hosts gate-22 at 10.0.0.5 on 2025-10-20. Room 21.";
        assert!(supported("Mira hosts gate-22.", "", source));
        assert!(supported("Mira hosts gate-23.", "Who hosts gate-23?", source));
        for answer in
            ["Miro", "gate-21", "2025-10-21", "10.0.0.21", "2025", "Miras", "ghostbox", "The server is healthy."]
        {
            assert!(!supported(answer, "", source), "{answer}");
        }
    }
}
