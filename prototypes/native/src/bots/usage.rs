use super::details::compact;
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct Day {
    day: String,
    #[serde(flatten)]
    totals: Totals,
    sources: Vec<Source>,
}

#[derive(Deserialize)]
struct Source {
    source: String,
    #[serde(flatten)]
    totals: Totals,
}

#[derive(Deserialize)]
struct Totals {
    tokens: u64,
    turns: u64,
}

impl Totals {
    fn label(&self) -> String {
        format!("{} · {}", compact(Some(self.tokens as f64)), crate::ui::count(self.turns, "turn"))
    }
}

pub(super) fn rows(mut days: Vec<Day>) -> Vec<(String, String)> {
    days.sort_by(|a, b| b.day.cmp(&a.day));
    let mut rows = vec![];
    for day in days.into_iter().take(7) {
        rows.push((day.day, day.totals.label()));
        for source in day.sources {
            rows.push((format!("   {}", source.source), source.totals.label()));
        }
    }
    rows
}
