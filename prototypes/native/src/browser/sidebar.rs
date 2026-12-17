//! Per-space tab presentation. The tab vector remains the source of order and identity.
use super::{Browser, Page, Tab, address};
use crate::{engine::TabIndicator, paint::Canvas};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Sidebar {
    groups: Vec<Group>,
    icons: HashMap<String, String>,
    #[serde(skip)]
    playing: HashSet<u64>,
    #[serde(skip)]
    images: HashMap<String, Pixmap>,
}

#[derive(Serialize, Deserialize)]
pub struct Group {
    pub name: String,
    pub tabs: Vec<u64>,
    pub collapsed: bool,
    pub color: usize,
}

fn image(data: &str) -> Option<Pixmap> {
    if data.len() != 3072 {
        return None;
    }
    let bytes = STANDARD.decode(data).ok()?;
    let mut image = Pixmap::new(24, 24)?;
    if image.data().len() != bytes.len() {
        return None;
    }
    for (pixel, [r, g, b, a]) in image.pixels_mut().iter_mut().zip(bytes.as_chunks::<4>().0) {
        *pixel = tiny_skia::ColorU8::from_rgba(*r, *g, *b, *a).premultiply();
    }
    Some(image)
}

impl Sidebar {
    pub(super) fn remove(&mut self, id: u64) {
        self.playing.remove(&id);
        self.ungroup(id);
    }

    fn ungroup(&mut self, id: u64) {
        self.groups.retain_mut(|g| {
            g.tabs.retain(|&t| t != id);
            !g.tabs.is_empty()
        });
    }

    pub(super) fn prune(&mut self, tabs: &[Tab], pins: &[Page]) {
        self.icons.retain(|url, _| tabs.iter().any(|t| &t.page.url == url) || pins.iter().any(|p| &p.url == url));
        self.images.retain(|url, _| self.icons.contains_key(url));
    }

    pub(super) fn validate(&mut self, tabs: &[Tab], pins: &[Page]) {
        let mut seen = HashSet::new();
        self.groups.retain_mut(|g| {
            g.name = address::label(&g.name, 40);
            if g.name.is_empty() {
                g.name = "Group".into();
            }
            g.tabs.retain(|id| tabs.iter().any(|t| t.id == *id) && seen.insert(*id));
            !g.tabs.is_empty()
        });
        self.prune(tabs, pins);
        self.icons.retain(|url, data| {
            let Some(icon) = image(data) else { return false };
            self.images.insert(url.clone(), icon);
            true
        });
    }
}

pub struct Pin<'a> {
    pub id: Option<u64>,
    pub url: &'a str,
    pub title: &'a str,
}

pub enum Row<'a> {
    Group(u64, &'a Group),
    Tab(u64, &'a str),
}

impl Row<'_> {
    pub fn id(&self) -> u64 {
        match self {
            Self::Group(id, _) | Self::Tab(id, _) => *id,
        }
    }

    pub fn selected(&self, active: Option<u64>) -> bool {
        match self {
            Self::Tab(id, _) => Some(*id) == active,
            Self::Group(_, g) => g.collapsed && active.is_some_and(|id| g.tabs.contains(&id)),
        }
    }
}

impl Browser {
    // Prefer this profile when a page is open in several spaces. A grouped
    // match can still be focused without taking it out of its folder.
    pub(super) fn pinned_tab(&self, page: &Page) -> Option<(usize, &Tab)> {
        let current = self.store.current;
        let others = (0..self.store.spaces.len()).filter(|&i| i != current);
        std::iter::once(current).chain(others).find_map(|i| {
            let space = &self.store.spaces[i];
            let tab = space.tabs.iter().filter(|t| t.page.same(page)).min_by_key(|t| {
                let grouped = space.sidebar.groups.iter().any(|g| g.tabs.contains(&t.id));
                (grouped, Some(t.id) != space.active)
            })?;
            Some((i, tab))
        })
    }

    // Only a global tile can target a tab outside the current space.
    pub(super) fn action_space(&self, id: u64) -> Option<usize> {
        let owner = self.store.find(id)?;
        if owner == self.store.current {
            return Some(owner);
        }
        let page = &self.store.spaces[owner].tabs.iter().find(|t| t.id == id)?.page;
        let pin = self.store.pins.iter().find(|p| p.same(page))?;
        self.pinned_tab(pin).filter(|(_, t)| t.id == id).map(|(i, _)| i)
    }

    /// A pin is a persistent page shortcut. Reuse the matching tab when it
    /// exists, leaving duplicates and navigations away from it in the list.
    pub fn sidebar_rows(&self) -> (Vec<Pin<'_>>, Vec<Row<'_>>) {
        let space = self.space();
        let mut pins = Vec::with_capacity(self.pin_count());
        let mut seen = HashSet::new();
        for p in &self.store.pins {
            let open = self.pinned_tab(p);
            let mut title = &p.title;
            if let Some((owner, t)) = open
                && owner == self.store.current
                && self.group(t.id).is_none()
            {
                seen.insert(t.id);
                title = &t.page.title;
            }
            pins.push(Pin { id: open.map(|(_, t)| t.id), url: &p.url, title });
        }
        // Folders precede loose tabs. The tab vector orders both the folders
        // (by first member) and their children, including after a drag.
        let mut rows = Vec::with_capacity(space.tabs.len() + space.sidebar.groups.len());
        for t in &space.tabs {
            if seen.contains(&t.id) {
                continue;
            }
            if let Some(g) = self.group(t.id) {
                rows.push(Row::Group(t.id, g));
                for child in &space.tabs {
                    if g.tabs.contains(&child.id) {
                        seen.insert(child.id);
                        if !g.collapsed {
                            rows.push(Row::Tab(child.id, &child.page.title));
                        }
                    }
                }
            }
        }
        rows.extend(space.tabs.iter().filter(|t| !seen.contains(&t.id)).map(|t| Row::Tab(t.id, &t.page.title)));
        (pins, rows)
    }

    pub fn unpin(&mut self, url: &str) {
        if let Some(pin) = self.store.pins.iter().find(|p| p.url == url) {
            self.toggle(pin.clone(), true);
        }
    }

    pub(super) fn prune_pin_icons(&mut self) {
        for space in &mut self.store.spaces {
            space.sidebar.prune(&space.tabs, &self.store.pins);
        }
    }

    pub fn indicator(&mut self, id: u64, state: TabIndicator) -> bool {
        let Some(i) = self.store.find(id) else { return false };
        let space = &mut self.store.spaces[i];
        let sidebar = &mut space.sidebar;
        match state {
            TabIndicator::Playing(true) => return sidebar.playing.insert(id),
            TabIndicator::Playing(false) => return sidebar.playing.remove(&id),
            TabIndicator::Icon(data) => {
                let Some(t) = space.tabs.iter().find(|t| t.id == id && t.page.web()) else { return false };
                let url = &t.page.url;
                if sidebar.icons.get(url) == Some(&data) {
                    return false;
                }
                let Some(icon) = image(&data) else { return false };
                sidebar.prune(&space.tabs, &self.store.pins);
                let first = sidebar.icons.insert(url.clone(), data).is_none();
                sidebar.images.insert(url.clone(), icon);
                // Animated favicons must not force a session fsync on each frame.
                if first {
                    self.save();
                }
            }
        }
        true
    }

    pub fn favicon(&self, c: &mut Canvas, url: &str, title: &str, x: i32, y: i32, size: i32) {
        let icon = self.space().sidebar.images.get(url).or_else(|| {
            self.store.pins.iter().find(|p| p.url == url)?;
            self.store.spaces.iter().find_map(|space| space.sidebar.images.get(url))
        });
        if let Some(image) = icon {
            let size = (size as f32 * c.scale).round();
            let scale = size / 24.;
            let transform = Transform::from_row(
                scale,
                0.,
                0.,
                scale,
                (x as f32 * c.scale - size / 2.).round(),
                (y as f32 * c.scale - size / 2.).round(),
            );
            let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() };
            c.frame.draw_pixmap(0, 0, image.as_ref(), &paint, transform, c.clip.as_ref());
        } else if url.is_empty() {
            c.icon(crate::paint::Icon::Globe, x, y, size, crate::paint::DIM);
        } else {
            super::site_mark(c, url, title, x, y, size);
        }
    }

    pub fn playing(&self, id: u64) -> bool {
        self.space().sidebar.playing.contains(&id)
    }
    pub fn loading(&self, id: u64) -> bool {
        self.space().tabs.iter().any(|t| t.id == id && t.runtime.loading)
    }
    pub fn group(&self, id: u64) -> Option<&Group> {
        self.space().sidebar.groups.iter().find(|g| g.tabs.contains(&id))
    }

    pub fn toggle_group(&mut self, id: u64) {
        let Some(g) = self.space_mut().sidebar.groups.iter_mut().find(|g| g.tabs.contains(&id)) else { return };
        g.collapsed = !g.collapsed;
        self.save();
    }

    pub fn group_tab(&mut self, id: u64) {
        let space = self.space_mut();
        if space.sidebar.groups.iter().any(|g| g.tabs.contains(&id)) {
            space.sidebar.ungroup(id);
        } else if let Some(tab) = space.tabs.iter().find(|t| t.id == id) {
            let name = tab.page.title.split(['·', '–', '|']).next().unwrap_or_default();
            let color = space.sidebar.groups.len();
            let name = if name.trim().is_empty() { "Group" } else { name };
            space.sidebar.groups.push(Group {
                name: address::label(name, 40),
                tabs: vec![id],
                collapsed: false,
                color,
            });
        }
        self.save();
    }

    pub fn drop_tab(&mut self, id: u64, before: Option<u64>, group: Option<u64>) -> Vec<crate::ui::Effect> {
        if !self.space().tabs.iter().any(|t| t.id == id)
            || before.is_some_and(|key| !self.space().tabs.iter().any(|t| t.id == key))
        {
            return vec![];
        }
        // Below the last child, the next visible row may be earlier in the
        // underlying tab vector. Insert after the folder's last member.
        let before = if let Some(g) = group.and_then(|key| self.group(key))
            && !before.is_some_and(|key| g.tabs.contains(&key))
        {
            let tabs = &self.space().tabs;
            tabs.iter().rposition(|t| g.tabs.contains(&t.id)).and_then(|last| tabs.get(last + 1)).map(|t| t.id)
        } else {
            before
        };
        let sidebar = &mut self.space_mut().sidebar;
        if !sidebar.groups.iter().any(|g| g.tabs.contains(&id) && group.is_some_and(|k| g.tabs.contains(&k))) {
            sidebar.ungroup(id);
            if let Some(g) = sidebar.groups.iter_mut().find(|g| group.is_some_and(|k| g.tabs.contains(&k))) {
                g.tabs.push(id);
            }
        }
        let effects = self.move_tab(id, before);
        if effects.is_empty() {
            self.save();
        }
        effects
    }

    pub fn pin_tab(&mut self, id: u64) {
        if let Some(t) = self.space().tabs.iter().find(|t| t.id == id && t.page.web()) {
            let page = t.page.clone();
            if self.pin_count() < super::PINS && !self.store.pins.iter().any(|p| p.same(&page)) {
                self.space_mut().sidebar.ungroup(id);
            }
            self.toggle(page, true);
        }
    }
}

#[cfg(test)]
pub(crate) fn fixture(count: u64) -> Browser {
    let mut browser = Browser {
        single: false,
        blocking: true,
        store: Default::default(),
        directory: None,
        chrome: Default::default(),
        commands: vec![],
    };
    for i in 1..=count {
        browser.open_url(format!("https://site{i}.example/"));
    }
    browser
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_reuse_open_tabs_and_survive_close() {
        let mut b = fixture(4);
        b.pin_tab(2);
        let (pins, rows) = b.sidebar_rows();
        assert_eq!(pins[0].id, Some(2));
        assert_eq!(rows.iter().map(Row::id).collect::<Vec<_>>(), [1, 3, 4]);
        b.close_tab(2);
        assert_eq!(b.sidebar_rows().0[0].id, None);
        b.reopen_tab();
        assert_eq!(b.sidebar_rows().0[0].id, b.active_tab());
        b.unpin("https://site2.example/");
        assert_eq!(b.sidebar_rows().1.len(), 4);
    }

    #[test]
    fn group_drag_selection_and_collapse_survive_restore() {
        let mut b = fixture(5);
        b.group_tab(2);
        b.drop_tab(5, Some(3), Some(2));
        assert_eq!(b.tabs().iter().map(|t| t.0).collect::<Vec<_>>(), [1, 2, 5, 3, 4]);
        b.toggle_group(2);
        let dir = std::env::temp_dir().join(format!("superlab-rail-{}", std::process::id()));
        b.store.save(&dir).unwrap();
        let mut restored = fixture(0);
        restored.store = super::super::Store::load(&dir).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        let (_, rows) = restored.sidebar_rows();
        assert_eq!(rows.iter().map(Row::id).collect::<Vec<_>>(), [2, 1, 3, 4]);
        assert!(matches!(rows[0], Row::Group(2, _)));
        assert!(rows[0].selected(restored.active_tab()));
        restored.toggle_group(2);
        restored.drop_tab(5, None, None);
        assert!(restored.group(5).is_none());
        assert_eq!(restored.tabs().last().unwrap().0, 5);
        restored.close_tab(2);
        assert!(restored.space().sidebar.groups.is_empty());
    }

    #[test]
    fn folders_are_listed_before_loose_tabs() {
        let mut b = fixture(5);
        b.group_tab(2);
        b.group_tab(4);
        b.drop_tab(3, Some(4), Some(2));
        let (_, rows) = b.sidebar_rows();
        assert_eq!(rows.iter().map(Row::id).collect::<Vec<_>>(), [2, 2, 3, 4, 4, 1, 5]);
        assert!(matches!(&rows[0], Row::Group(2, g) if g.tabs == [2, 3]));
        assert!(matches!(&rows[1], Row::Tab(2, _)));
        assert!(matches!(&rows[2], Row::Tab(3, _)));
        assert!(matches!(&rows[3], Row::Group(4, g) if g.tabs == [4]));
        assert!(matches!(&rows[4], Row::Tab(4, _)));
        assert!(matches!(&rows[5], Row::Tab(1, _)));
        assert!(matches!(&rows[6], Row::Tab(5, _)));
    }

    #[test]
    fn thumbnails_have_a_fixed_bound_and_media_is_transient() {
        let mut b = fixture(2);
        assert!(!b.indicator(1, TabIndicator::Icon("bad".into())));
        assert!(!b.indicator(1, TabIndicator::Icon("!".repeat(3072))));
        assert!(b.indicator(1, TabIndicator::Playing(true)));
        assert!(b.playing(1));
        let icon = STANDARD.encode([255; 24 * 24 * 4]);
        assert!(b.indicator(1, TabIndicator::Icon(icon.clone())));
        assert!(!b.indicator(1, TabIndicator::Icon(icon)));
        let mut sidebar: Sidebar = serde_json::from_value(serde_json::to_value(&b.space().sidebar).unwrap()).unwrap();
        assert!(sidebar.playing.is_empty());
        sidebar.validate(&b.space().tabs, &[]);
        assert_eq!(sidebar.images[b.tab_url(1)].width(), 24);
        sidebar.validate(&[], &[]);
        assert!(sidebar.icons.is_empty() && sidebar.images.is_empty());
        b.close_tab(1);
        assert!(!b.playing(1));
        assert!(!b.indicator(1, TabIndicator::Playing(true)));
    }
}
