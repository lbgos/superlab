use super::*;
use crate::paint::*;
use std::collections::HashMap;

pub(super) enum Row {
    Group { path: String, count: usize, depth: i32, color: u32 },
    Note { index: usize, label: String, depth: i32 },
}

fn prefix(name: &str) -> Option<&str> {
    let (prefix, rest) = name.split_once([' ', '-', '_'])?;
    (prefix.len() >= 2 && !rest.trim().is_empty()).then_some(prefix)
}

impl Notes {
    pub(super) fn group_rows(&mut self) {
        self.rows.clear();
        let searching = !self.search.text.trim().is_empty();
        let mut prefixes = HashMap::<String, usize>::new();
        let mut folders = std::collections::HashSet::new();
        // Preserve the existing title groups for flat collections. A real
        // directory of the same name always takes precedence.
        if !searching {
            for entry in &self.entries {
                if let Some((root, _)) = entry["path"].as_str().unwrap().split_once('/') {
                    folders.insert(root);
                } else if let Some(name) = prefix(&title(entry)) {
                    *prefixes.entry(name.into()).or_default() += 1;
                }
            }
        }

        // Keep sibling order from the server, including interleaved subtrees.
        // Search results stay flat so their relevance order is unchanged.
        enum Child {
            Folder(usize),
            File(usize, String),
        }
        #[derive(Default)]
        struct Folder<'a> {
            path: &'a str,
            count: usize,
            children: Vec<Child>,
        }
        let mut tree = vec![Folder::default()];
        let mut indices = HashMap::new();
        for (index, entry) in self.entries.iter().enumerate() {
            let path = entry["path"].as_str().unwrap();
            let mut label = title(entry);
            let mut parent = 0;
            if !searching {
                let group = if !path.contains('/')
                    && let Some(name) = prefix(&label)
                    && !folders.contains(name)
                    && let Some((name, 3..)) = prefixes.get_key_value(name)
                {
                    label = label[name.len()..].trim_start_matches([' ', '-', '_']).into();
                    Some(name.as_str())
                } else {
                    None
                };
                for path in path.match_indices('/').map(|(i, _)| &path[..i]).chain(group) {
                    parent = *indices.entry(path).or_insert_with(|| {
                        let id = tree.len();
                        tree[parent].children.push(Child::Folder(id));
                        tree.push(Folder { path, ..Default::default() });
                        id
                    });
                    tree[parent].count += 1;
                }
            }
            tree[parent].children.push(Child::File(index, label));
        }
        self.selected = usize::MAX;
        let mut colors = [MINT, SERIES[1], SERIES[4], SERIES[2], SERIES[3]].into_iter().cycle();
        let mut pending = vec![(Child::Folder(0), -1)];
        while let Some((child, depth)) = pending.pop() {
            match child {
                Child::Folder(id) => {
                    let Folder { path, count, children } = std::mem::take(&mut tree[id]);
                    if id != 0 {
                        self.rows.push(Row::Group { path: path.into(), count, depth, color: colors.next().unwrap() });
                        if self.collapsed.contains(path) {
                            continue;
                        }
                    }
                    pending.extend(children.into_iter().rev().map(|c| (c, depth + 1)));
                }
                Child::File(index, label) => {
                    if self.selected == usize::MAX {
                        self.selected = index;
                    }
                    self.rows.push(Row::Note { index, label, depth });
                }
            }
        }
    }

    pub(super) fn select_next(&mut self, up: bool) {
        let mut notes = self.rows.iter().filter_map(|row| match row {
            Row::Note { index, .. } => Some(*index),
            _ => None,
        });
        let mut previous = None;
        while let Some(index) = notes.next() {
            if index == self.selected {
                self.selected = if up { previous } else { notes.next() }.unwrap_or(index);
                self.reveal = true;
                return;
            }
            previous = Some(index);
        }
    }

    pub(super) fn draw_rows(&mut self, c: &mut Canvas, a: Area) {
        c.motion.rows(
            a,
            self.rows.iter().map(|row| match row {
                Row::Group { path, .. } => Some(path.as_str()),
                Row::Note { index, .. } => self.entries[*index]["path"].as_str(),
            }),
        );
        let Area { x, y, w, h } = a;
        c.text(x + 16, y + 21, BODY, DIM, &self.list_message, w - 32);
        let searching = !self.search.text.trim().is_empty();
        let more = self.entries.len() >= 200 && !searching;
        let mut top = 0;
        let mut positions = Vec::with_capacity(self.rows.len());
        for row in &self.rows {
            let height = match row {
                Row::Note { index, .. } => {
                    if snippet(&self.entries[*index], searching).is_some() {
                        52
                    } else {
                        34
                    }
                }
                Row::Group { .. } => 40,
            };
            if self.reveal && matches!(row, Row::Note { index,.. } if *index == self.selected) {
                self.list_scroll = self.list_scroll.clamp((top + height - h).min(top), top);
                self.reveal = false;
            }
            positions.push((top, height));
            top += height;
        }
        let max = (top + if more { ROW } else { 8 } - h).max(0);
        self.list_scroll = self.list_scroll.clamp(0, max);
        c.set_clip(Some(a));
        for (row, (offset, height)) in self.rows.iter().zip(positions) {
            let top = y + offset - self.list_scroll;
            if top >= y + h {
                break;
            }
            if top + height <= y {
                continue;
            }
            let start = top.max(y);
            let hit = Area { x: x + 7, y: start, w: w - 14, h: (top + height).min(y + h) - start };
            let mid = top + 17;
            let compact = w < 280;
            let indent = |depth: i32| (depth * if compact { 14 } else { 20 }).min(w / 3);
            let right = x + w - 18;
            match row {
                Row::Group { path, count, depth, color } => {
                    c.control(hit, 6);
                    self.hits.push((hit, Action::Group(path.clone())));
                    let mid = top + 20;
                    let glyph = x + 19 + indent(*depth);
                    let chevron = if self.collapsed.contains(path) { Icon::Right } else { Icon::Down };
                    c.icon(chevron, glyph, mid, 13, DIM);
                    c.icon(Icon::Folder, glyph + 22, mid, 16, *color);
                    let count = count.to_string();
                    let cw = c.measure(12, &count);
                    let name = path.rsplit('/').next().unwrap_or_default();
                    label(
                        c,
                        glyph + 38,
                        mid + 5,
                        name,
                        right - glyph - 48 - cw,
                        (13, TextStyle::Strong),
                        mix(SUB, WHITE, 0.56),
                    );
                    c.text(right - cw, mid + 4, 12, DIM, &count, cw);
                }
                Row::Note { index, label: name, depth } => {
                    let n = &self.entries[*index];
                    let path = n["path"].as_str().unwrap();
                    let current = self.doc.as_ref().filter(|d| d.path == path);
                    let active = if self.focus == Focus::Search { *index == self.selected } else { current.is_some() };
                    if active {
                        c.rounded(hit.x, top, hit.w, height, 5, mix(PANEL, MINT, 0.13));
                    }
                    if self.doc.as_ref().is_none_or(|d| d.saving.is_none()) {
                        c.control(hit, 5);
                        self.hits.push((hit, Action::Open(path.into(), None)));
                    }
                    let glyph = x + if compact { 14 } else { 21 } + indent(*depth);
                    let ink = if active { MINT } else { DIM };
                    c.icon(Icon::Document, glyph + 6, mid, 16, ink);
                    let mut end = right;
                    if let Some(t) = n["modified"].as_u64() {
                        let age = age(t);
                        let age = age.trim_end_matches(" ago");
                        let width = c.measure(12, age);
                        end -= width;
                        c.text(end, mid + 4, 12, if active { MINT } else { DIM }, age, width);
                        end -= 10;
                    }
                    let start = glyph + 21;
                    label(
                        c,
                        start,
                        mid + 5,
                        name,
                        end - start,
                        (if compact { 12 } else { 13 }, TextStyle::Normal),
                        if active { MINT } else { mix(SUB, WHITE, 0.35) },
                    );
                    if let Some(text) = snippet(n, searching) {
                        label(c, start, mid + 24, text, right - start, (12, TextStyle::Normal), DIM);
                    }
                }
            }
        }
        if more {
            c.text(x + 12, y + top - self.list_scroll + 18, 12, DIM, "First 200 notes. Search for more.", w - 24);
        }
        c.set_clip(None);
        editor::scrollbar(c, Area { w: w - 9, ..a }, self.list_scroll, max);
    }
}

fn snippet(n: &Value, searching: bool) -> Option<&str> {
    n["snippet"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| if searching { n["path"].as_str()?.rsplit_once('/').map(|(parent, _)| parent) } else { None })
}

pub(super) fn label(c: &mut Canvas, x: i32, y: i32, text: &str, width: i32, font: (i32, TextStyle), ink: u32) -> i32 {
    if c.fit_text(font, text, width).0 == text.len() {
        return c.styled_text(x, y, font, ink, text, width);
    }
    let dots = c.fit_text(font, "…", i32::MAX).1;
    let n = c.fit_text(font, text, width - dots).0;
    let end = c.styled_text(x, y, font, ink, text[..n].trim_end(), width - dots);
    c.styled_text(end, y, font, ink, "…", dots)
}

#[test]
fn collapsed_groups_skip_hidden_entries_and_search_keeps_server_order() {
    let mut n = Notes::default();
    n.enter("");
    let entries = json!([
        {"path":"Dome 01.md"},{"path":"Field/A.md"},{"path":"Dome 02.md"},
        {"path":"Field/B.md"},{"path":"Dome 03.md"},{"path":"Misc.md"}
    ]);
    n.update("/api/notes?limit=200", 200, entries.clone());
    assert_eq!(n.rows.len(), 8);
    n.activate(Action::Group("Dome".into()), false);
    assert_eq!(n.rows.len(), 5);
    assert_eq!(n.selected, 1);
    n.select_next(false);
    assert_eq!(n.selected, 3);
    n.select_next(true);
    assert_eq!(n.selected, 1);
    n.enter("q=field");
    n.update("/api/notes/search?q=field", 200, entries);
    assert_eq!(n.rows.len(), 6);
    assert_eq!(n.selected, 0);
}

#[test]
fn nested_folders_keep_independent_collapse_state_and_single_files() {
    let mut n = Notes::default();
    n.enter("");
    n.update(
        "/api/notes?limit=200",
        200,
        json!([
            {"path":"A/Logs/one.md"},{"path":"B/Logs/one.md"},{"path":"A/top.md"},{"path":"A/Logs/two.md"}
        ]),
    );
    assert!(matches!(&n.rows[0],Row::Group{path,count:3,depth:0,..} if path=="A"));
    assert!(matches!(&n.rows[1],Row::Group{path,count:2,depth:1,..} if path=="A/Logs"));
    n.activate(Action::Group("A/Logs".into()), false);
    assert_eq!(n.selected, 2);
    n.select_next(false);
    assert_eq!(n.selected, 1);
    n.activate(Action::Group("A".into()), false);
    assert_eq!(n.rows.len(), 4);
    assert!(matches!(&n.rows[3], Row::Note { index: 1, .. }));
    n.activate(Action::Group("A".into()), false);
    assert_eq!(n.rows.len(), 6);
}
