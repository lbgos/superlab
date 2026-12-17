use super::Row;
use std::collections::BTreeMap;

// Declaration order is the presentation order for unfiltered suggestions.
macro_rules! kinds {
    ($($kind:ident, $label:literal, $aliases:literal, $boost:literal;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
        pub(super) enum Kind { $($kind),* }

        impl Kind {
            pub fn parse(word: &str) -> Option<Self> {
                $(if $aliases.split_whitespace().any(|a| a.eq_ignore_ascii_case(word)) {
                    return Some(Self::$kind);
                })*
                None
            }

            pub fn label(self) -> &'static str {
                match self { $(Self::$kind => $label),* }
            }

            fn boost(self) -> f32 {
                match self { $(Self::$kind => $boost as f32),* }
            }
        }
    }
}

kinds! {
    Alert, "Alerts", "al alert alerts", 6;
    View, "Go to", "go view page", 5;
    Host, "Hosts", "h host hosts", 5;
    Guest, "Guests", "g guest guests vm ct lxc", 5;
    Workload, "Workloads", "w workload workloads group", 3;
    Storage, "Storage", "s pool storage", 2;
    Job, "Forge jobs", "j job jobs forge", 2;
    Repo, "Recipes", "r repo recipe recipes", 2;
    Agent, "Agent processes", "a agent agents proc", 1;
    Session, "Sessions", "session sessions beat", 1;
    Backup, "Backups", "b backup backups", 2;
    Note, "Notes", "n note notes", 2;
    Tab, "Tabs", "t tab tabs", 3;
    Pin, "Pinned", "pin pins pinned", 3;
    Bookmark, "Bookmarks", "bm bookmark bookmarks", 2;
    Space, "Spaces", "space spaces", 2;
    Bot, "Bots", "bot bots", 2;
    Code, "Code", "code", 2;
    Setting, "Settings", "set setting settings", 2;
}

#[derive(Default)]
pub(super) struct Query {
    pub kind: Option<Kind>,
    pub text: String,
    pub tokens: Vec<String>,
}

impl Query {
    pub fn parse(raw: &str) -> Self {
        let raw = raw.trim();
        let (kind, text) = if let Some((word, rest)) = raw.split_once(':')
            && let Some(k) = Kind::parse(word)
        {
            (Some(k), rest.trim_start())
        } else if let Some((word, rest)) = raw.split_once(char::is_whitespace)
            && word.eq_ignore_ascii_case("space")
        {
            (Some(Kind::Space), rest.trim_start())
        } else {
            (None, raw)
        };
        let mut tokens = vec![];
        for word in fold(text).split_whitespace() {
            if !tokens.iter().any(|t| t == word) {
                tokens.push(word.to_owned())
            }
            if tokens.len() == 8 {
                break;
            }
        }
        Self { kind, text: text.into(), tokens }
    }
}

pub(super) fn fold(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| !matches!(c, '\u{300}'..='\u{36f}'))
        .map(|ch| match ch {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
            'ç' | 'ć' | 'č' => 'c',
            'ď' => 'd',
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ě' | 'ę' => 'e',
            'ì' | 'í' | 'î' | 'ï' | 'ī' => 'i',
            'ñ' | 'ń' | 'ň' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ō' | 'ő' => 'o',
            'ř' => 'r',
            'ś' | 'š' | 'ş' => 's',
            'ť' => 't',
            'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' => 'u',
            'ý' | 'ÿ' => 'y',
            'ź' | 'ż' | 'ž' => 'z',
            _ => ch,
        })
        .collect()
}

pub(super) fn boundary(text: &str, i: usize) -> bool {
    let Some(prev) = text[..i].chars().next_back() else { return true };
    !prev.is_alphanumeric() || prev.is_numeric() != text[i..].chars().next().is_some_and(char::is_numeric)
}

pub(super) fn fuzzy(q: &str, t: &str) -> Option<(f32, Vec<usize>)> {
    let mut from = 0;
    let mut score = 26.;
    let mut positions = vec![];
    for ch in q.chars() {
        let mut i = from + t[from..].find(ch)?;
        if let Some((offset, _)) = t[i..].char_indices().take(6).find(|(j, c)| *c == ch && boundary(t, i + j)) {
            i += offset;
        }
        score -= t[from..i].chars().count() as f32 * if from == 0 { 0.4 } else { 1.5 };
        if boundary(t, i) {
            score += 4.
        }
        positions.push(i);
        from = i + ch.len_utf8();
    }
    (score > 10.).then_some((score.min(40.), positions))
}

fn score(q: &str, t: &str, loose: bool) -> f32 {
    if q == t {
        return 100.;
    }
    if t.starts_with(q) {
        return 84.;
    }
    if t.contains(q) {
        if t.match_indices(q).any(|(i, _)| boundary(t, i)) {
            return 66.;
        }
        return if q.chars().count() > 1 { 44. } else { 0. };
    }
    if loose && q.chars().count() > 2 { fuzzy(q, t).map_or(0., |v| v.0) } else { 0. }
}

fn relevance(r: &Row, q: &Query, filtered: bool) -> Option<f32> {
    if q.tokens.is_empty() {
        return (filtered || r.suggest > 0).then_some((r.suggest * 10 + r.boost) as f32);
    }
    let mut sum = 0.;
    for token in &q.tokens {
        let mut best = score(token, &r.label_fold, true);
        for term in &r.terms {
            best = best.max(score(token, term, true) * 0.95)
        }
        if best < 66. {
            best = best
                .max(score(token, &r.detail_fold, false) * 0.5)
                .max(score(token, &r.sub_fold, false) * 0.45)
                .max(score(token, &r.words, false) * 0.42);
        }
        if best == 0. && r.base == 0. {
            return None;
        }
        sum += best;
    }
    let phrase = q.tokens.join(" ");
    let mut result = sum / q.tokens.len() as f32;
    if r.label_fold == phrase || fold(&r.tag) == phrase {
        result += 30.
    } else if r.label_fold.starts_with(&phrase) {
        result += 10.
    }
    // Page labels have the same priority as their IDs, even when the two differ.
    if r.terms.contains(&phrase) || (r.kind == Kind::View && r.label_fold == phrase) {
        result += 24.
    }
    Some(result.max(r.base) + r.kind.boost() + r.boost as f32)
}

#[derive(Default)]
pub(super) struct Ranked {
    pub shown: Vec<usize>,
    pub counts: BTreeMap<Kind, usize>,
}

pub(super) fn rank(rows: &[Row], q: &Query, kind: Option<Kind>) -> Ranked {
    let mut result = Ranked::default();
    // A destination name (including a multi-word name such as T3 Code)
    // is already ranked by the palette. Expand only actual setting queries.
    let phrase = q.tokens.join(" ");
    let settings = if rows
        .iter()
        .any(|r| r.kind == Kind::View && (r.label_fold.starts_with(&phrase) || r.terms.contains(&phrase)))
    {
        vec![]
    } else {
        super::settings::query(&q.text)
    };
    let mut groups = BTreeMap::<Kind, Vec<(usize, f32)>>::new();
    for (i, r) in rows.iter().enumerate() {
        let score = relevance(r, q, kind.is_some());
        let semantic = super::settings::score(r, &settings);
        if let Some(score) = score.into_iter().chain(semantic).reduce(f32::max) {
            *result.counts.entry(r.kind).or_default() += 1;
            if kind.is_none_or(|k| k == r.kind) {
                groups.entry(r.kind).or_default().push((i, score))
            }
        }
    }
    if let Some(k) = kind {
        result.counts.entry(k).or_default();
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    for (_, group) in &mut groups {
        group.sort_by(|(i, a), (j, b)| b.total_cmp(a).then_with(|| rows[*i].label_fold.cmp(&rows[*j].label_fold)));
    }
    if !q.tokens.is_empty() {
        groups.sort_by(|a, b| b.1[0].1.total_cmp(&a.1[0].1))
    }
    let limit = if groups.len() <= 2 { 10 } else { 5 };
    for (k, group) in groups {
        let n = if kind.is_some() {
            60
        } else if k == Kind::View {
            12
        } else {
            limit
        };
        result.shown.extend(group.into_iter().take(n).map(|(i, _)| i));
    }
    result.shown.truncate(if kind.is_some() { 60 } else { 50 });
    result
}
