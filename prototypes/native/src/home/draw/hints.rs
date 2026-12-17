use super::*;
use crate::popup::readout::{Readout, Tip};

enum Target {
    Text(Tip),
    Chart(history::Chart),
}

#[derive(Default)]
pub(in crate::home) struct Hints {
    items: Vec<(Area, Target)>,
    pub(super) traces: history::Traces,
    clip: Option<Area>,
}

impl Hints {
    pub(in crate::home) fn begin(&mut self) {
        self.traces.retain(|_, t| std::mem::take(&mut t.used));
        self.clear();
    }
    pub(super) fn clear(&mut self) {
        self.items.clear();
        self.clip = None;
    }
    pub(super) fn clip(&mut self, area: Area) {
        self.clip = Some(area);
    }
    fn add(&mut self, a: Area, t: Target) {
        let area = match self.clip {
            Some(clip) => visible(a, clip),
            None => Some(a),
        };
        if let Some(area) = area {
            self.items.push((area, t));
        }
    }
    pub(super) fn text(&mut self, area: Area, text: impl Into<String>, source: impl Into<String>) {
        self.add(area, Target::Text(Tip::new(text, source)));
    }
    pub(super) fn chart(&mut self, a: Area, chart: history::Chart) {
        self.add(a, Target::Chart(chart));
    }
    pub(in crate::home) fn at(&self, home: &Home, x: i32, y: i32) -> Option<Readout> {
        let &(area, ref t) = self.items.iter().rev().find(|(a, _)| a.contains(x, y))?;
        match t {
            Target::Text(tip) => Some(Readout { area, tip: tip.clone(), marker: None }),
            Target::Chart(chart) => chart.probe(home, area, x),
        }
    }
}
