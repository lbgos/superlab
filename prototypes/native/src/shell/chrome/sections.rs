use super::{Action, Chrome, Page};
use crate::{
    ai::Tab,
    paint::Icon,
    shell::{Screens, route::Route},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Child {
    Hosts,
    Workloads,
    Storage(bool),
    Forge(bool),
    Ai(Tab),
    LocalModels,
    Home(bool),
}

impl Child {
    pub(super) fn label(self) -> (&'static str, Icon) {
        match self {
            Self::Hosts => ("Hosts", Icon::Server),
            Self::Workloads => ("Workloads", Icon::Layers),
            Self::Storage(false) => ("All hosts", Icon::Rack),
            Self::Storage(true) => ("All pools", Icon::Drive),
            Self::Forge(false) => ("Jobs", Icon::Layers),
            Self::Forge(true) => ("Workers", Icon::Compute),
            Self::Ai(Tab::Usage) => ("Usage", Icon::Activity),
            Self::Ai(Tab::Quotas) => ("Quotas", Icon::Grid),
            Self::Ai(Tab::Running) => ("Running", Icon::Play),
            Self::LocalModels => ("Local models", Icon::Compute),
            Self::Home(_) => ("Overview", Icon::Grid),
        }
    }

    pub(in crate::shell) fn parent(self) -> Page {
        match self {
            Self::Hosts | Self::Workloads => Page::Hosts,
            Self::Storage(_) => Page::Storage,
            Self::Forge(_) => Page::Forge,
            Self::Ai(_) | Self::LocalModels => Page::Agents,
            Self::Home(_) => Page::Home,
        }
    }

    pub(in crate::shell) fn route(self) -> Option<Route> {
        Route::parse(self.link())
    }

    fn link(self) -> &'static str {
        match self {
            Self::Hosts => Page::Hosts.entry().route,
            Self::Workloads => Page::Workloads.entry().route,
            Self::LocalModels => Page::LocalModels.entry().route,
            Self::Ai(tab) => tab.route(),
            Self::Storage(false) => "#/storage?view=hosts",
            Self::Storage(true) => "#/storage?view=pools",
            Self::Forge(true) => "#/jobs?view=queue&tab=workers",
            Self::Forge(false) => Page::Forge.entry().route,
            Self::Home(_) => Page::Home.entry().route,
        }
    }

    pub(in crate::shell) fn current(screens: &Screens, page: Page) -> Option<Self> {
        Some(match page {
            Page::Hosts => Self::Hosts,
            Page::Workloads => Self::Workloads,
            Page::Storage => Self::Storage(screens.storage.list),
            Page::Forge => Self::Forge(screens.forge.workers),
            Page::Agents => Self::Ai(screens.ai.tab),
            Page::LocalModels => Self::LocalModels,
            Page::Home => Self::Home(false),
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Item {
    Page(Page),
    Child(Child),
}

impl Item {
    // The rail, right-click menu and Settings must agree on feature availability.
    pub(crate) fn available(home: bool, models: bool) -> impl Iterator<Item = Self> {
        super::destinations(home, models && !Page::Agents.enabled())
            .flat_map(move |page| {
                std::iter::once(Self::Page(page)).chain(Self::children(page, models).iter().copied().map(Self::Child))
            })
            .chain(Page::Activity.enabled().then_some(Self::Page(Page::Activity)))
    }

    pub(crate) fn parent(self) -> Page {
        match self {
            Self::Page(page) => page,
            Self::Child(child) => child.parent(),
        }
    }

    fn children(page: Page, models: bool) -> &'static [Child] {
        use Child::*;
        match page {
            Page::Hosts if Page::Workloads.enabled() => &[Hosts, Workloads],
            Page::Storage => &[Storage(false), Storage(true)],
            Page::Forge => &[Forge(false), Forge(true)],
            Page::Agents => {
                const AI: &[Child] = &[Ai(Tab::Usage), Ai(Tab::Quotas), Ai(Tab::Running), LocalModels];
                if models && Page::LocalModels.enabled() { AI } else { &AI[..3] }
            }
            _ => &[],
        }
    }

    // Keep registered destinations stable whether shown in a group or on their own.
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Page(page) => page.entry().id,
            Self::Child(Child::LocalModels) => Page::LocalModels.entry().id,
            Self::Child(Child::Workloads) => Page::Workloads.entry().id,
            Self::Child(child) => child.link(),
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Page(page) => page.label(),
            Self::Child(child) => child.label().0,
        }
    }
}

impl crate::settings::config::Sidebar {
    pub(crate) fn restore(&mut self, item: Option<Item>) {
        if let Some(item) = item {
            self.hidden.remove(item.id());
            if let Item::Child(child) = item {
                let id = child.parent().entry().id;
                self.hidden.remove(id);
                self.expanded.insert(id.into());
            }
        } else {
            self.hidden.clear();
        }
    }
}

pub(super) struct NavRow {
    page: Page,
    pub(super) active: bool,
    pub(super) child: Option<Child>,
    pub(super) last: bool,
    pub(super) disclosure: Option<bool>,
}

impl NavRow {
    pub(super) fn page(&self) -> Page {
        self.page
    }

    pub(super) fn action(&self) -> Action {
        self.child.map_or(Action::Go(self.page), Action::Child)
    }

    pub(super) fn root(page: Page, active: bool) -> Self {
        Self { page, active, child: None, last: false, disclosure: None }
    }
}

impl Chrome {
    pub(super) fn shown(&self, page: Page) -> bool {
        !self.sidebar.hidden.contains(page.entry().id)
    }

    pub(super) fn hidden_items(&self) -> impl Iterator<Item = Item> + '_ {
        Item::available(self.home, self.local_models).filter(|item| self.sidebar.hidden.contains(item.id()))
    }

    pub(in crate::shell) fn disclosure(&self, page: Page) -> Option<bool> {
        self.disclosures.iter().find(|(p, _)| *p == page).map(|(_, open)| *open)
    }

    pub(super) fn navigation(&mut self, page: Page, folded: bool, show_tabs: bool) -> Vec<NavRow> {
        self.disclosures.clear();
        let nested = !folded && Page::Agents.enabled();
        let mut rows = Vec::new();
        for parent in super::destinations(self.home, self.local_models && !nested) {
            if !self.shown(parent) || parent == Page::LocalModels && !self.shown(Page::Agents) && Page::Agents.enabled()
            {
                continue;
            }
            let current = page.section() == parent || nested && page == Page::LocalModels && parent == Page::Agents;
            let mut root = NavRow::root(parent, current);
            let mut children = Item::children(parent, self.local_models)
                .iter()
                .copied()
                .filter(|child| !self.sidebar.hidden.contains(Item::Child(*child).id()))
                .peekable();
            if !folded && (children.peek().is_some() || parent == Page::Browser && show_tabs) {
                let open = self.sidebar.expanded.contains(parent.entry().id);
                self.disclosures.push((parent, open));
                root.disclosure = Some(open);
            }
            let index = rows.len();
            let open = root.disclosure == Some(true);
            rows.push(root);
            if open {
                while let Some(child) = children.next() {
                    let active = current && self.selected_child == Some(child);
                    if active {
                        rows[index].active = false;
                    }
                    rows.push(NavRow {
                        page: parent,
                        child: Some(child),
                        last: children.peek().is_none(),
                        active,
                        disclosure: None,
                    });
                }
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        browser::Browser,
        paint::Canvas,
        shell::chrome::{OPEN, TAB},
    };

    #[test]
    fn selection_follows_the_visible_child_and_its_parent_when_collapsed_or_hidden() {
        let quotas = Child::Ai(Tab::Quotas);
        let mut chrome = Chrome { local_models: true, selected_child: Some(quotas), ..Default::default() };
        let current = |chrome: &mut Chrome| {
            chrome
                .navigation(Page::Agents, false, true)
                .into_iter()
                .filter(|r| r.active)
                .map(|r| r.action())
                .collect::<Vec<_>>()
        };
        assert_eq!(current(&mut chrome), [Action::Go(Page::Agents)]);
        chrome.sidebar.expanded.insert("agents".into());
        assert_eq!(current(&mut chrome), [Action::Child(quotas)]);
        chrome.sidebar.hidden.insert(Item::Child(quotas).id().into());
        assert_eq!(current(&mut chrome), [Action::Go(Page::Agents)]);
        assert!(!chrome.navigation(Page::Agents, false, true).iter().any(|r| r.child == Some(quotas)));
        chrome.sidebar.hidden.insert("agents".into());
        assert!(current(&mut chrome).is_empty());
        chrome.sidebar.restore(Some(Item::Child(quotas)));
        assert_eq!(current(&mut chrome), [Action::Child(quotas)]);
        assert_eq!(quotas.route().unwrap().query, "tab=quotas");
    }

    #[test]
    fn settings_recovers_a_fully_hidden_short_sidebar() {
        let mut chrome = Chrome { menu: true, home: true, local_models: true, ..Default::default() };
        let browser = Browser::new();
        let mut c = Canvas::new();
        c.start(340, 280, 1.);
        for page in super::super::destinations(true, true).chain([Page::Activity]) {
            chrome.sidebar.hidden.insert(page.entry().id.into());
        }
        let hidden: Vec<Item> = chrome.hidden_items().collect();
        assert!(hidden.contains(&Item::Page(Page::Maintenance)));
        assert!(hidden.contains(&Item::Child(Child::LocalModels)));
        assert!(hidden.contains(&Item::Page(Page::Activity)));
        let expected: Vec<Action> =
            hidden.iter().copied().map(|item| Action::Restore(Some(item))).chain([Action::Restore(None)]).collect();
        chrome.rail(&mut c, Page::Agents, &browser, OPEN, true);
        let settings = Action::Go(Page::Settings);
        assert_eq!(chrome.hit((42, 264)), Some(&settings));
        assert!(chrome.has_menu(&settings));
        assert!(!chrome.order.contains(&Action::Go(Page::Maintenance)));
        assert!(!chrome.order.contains(&Action::NewTab));
        chrome.tab_menu(&mut c, &browser, settings.clone(), 264, None);
        let hidden_pages = chrome
            .buttons
            .iter()
            .find(|(_, action)| *action == Action::HiddenPages)
            .map(|(area, _)| *area)
            .expect("Settings menu offers Hidden pages");
        assert!(hidden_pages.y >= 0 && hidden_pages.y + hidden_pages.h <= 280);
        assert_eq!(
            chrome.hit((hidden_pages.x + hidden_pages.w / 2, hidden_pages.y + hidden_pages.h / 2)),
            Some(&Action::HiddenPages)
        );
        chrome.toggle_hidden();
        assert!(chrome.hidden_open());
        chrome.tab_menu(&mut c, &browser, settings.clone(), 264, None);
        assert_eq!(chrome.order, expected);
        assert!(chrome.order.contains(&Action::Restore(Some(Item::Page(Page::Maintenance)))));
        chrome.step(winit::keyboard::NamedKey::End, false);
        assert_eq!(chrome.focus, Some(Action::Restore(None)));
        chrome.tab_menu(&mut c, &browser, settings.clone(), 264, None);
        let show_all = chrome
            .buttons
            .iter()
            .find(|(_, action)| *action == Action::Restore(None))
            .map(|(area, _)| *area)
            .expect("End scrolls Show all into view");
        assert!(show_all.y >= 0 && show_all.y + show_all.h <= 280);
        assert_eq!(chrome.focused_y(), Some(show_all.y + show_all.h / 2));
        assert_eq!(chrome.hit((show_all.x + 1, show_all.y + show_all.h / 2)), Some(&Action::Restore(None)));
        chrome.sidebar.restore(None);
        assert!(!chrome.has_menu(&settings));
        assert!(chrome.hidden_items().next().is_none());
        assert!(chrome.navigation(Page::Hosts, false, true).iter().any(|row| row.page() == Page::Maintenance));
    }

    #[test]
    fn hiding_and_restoring_pages_keeps_navigation_and_reveals_restored_children() {
        let mut chrome = Chrome { menu: true, ..Default::default() };
        let browser = crate::browser::sidebar::fixture(0);
        let mut c = Canvas::new();
        c.start(340, 280, 1.);
        let notes = Item::Page(Page::Notes);
        let maintenance = Item::Page(Page::Maintenance);
        chrome.sidebar.hidden.insert(notes.id().into());
        chrome.rail(&mut c, Page::Hosts, &browser, OPEN, true);
        let nav = chrome.navigation(Page::Hosts, false, true);
        assert!(nav.iter().any(|row| row.page() == Page::Hosts && row.active));
        assert!(!nav.iter().any(|row| row.page() == Page::Notes));
        assert_eq!(chrome.hidden_items().collect::<Vec<_>>(), vec![notes]);
        chrome.sidebar.restore(Some(notes));
        let nav = chrome.navigation(Page::Hosts, false, true);
        assert!(nav.iter().any(|row| row.page() == Page::Hosts && row.active));
        assert!(nav.iter().any(|row| row.page() == Page::Notes));
        let quotas = Item::Child(Child::Ai(Tab::Quotas));
        chrome.sidebar.hidden.insert("agents".into());
        chrome.sidebar.hidden.insert(quotas.id().into());
        chrome.sidebar.restore(Some(quotas));
        assert!(!chrome.sidebar.hidden.contains("agents"));
        assert!(!chrome.sidebar.hidden.contains(quotas.id()));
        assert!(chrome.sidebar.expanded.contains("agents"));
        chrome.sidebar.hidden.insert(notes.id().into());
        chrome.sidebar.hidden.insert(maintenance.id().into());
        chrome.sidebar.restore(None);
        assert!(chrome.hidden_items().next().is_none());
        assert!(chrome.navigation(Page::Hosts, false, true).iter().any(|row| row.page() == Page::Maintenance));
    }

    #[test]
    fn opening_a_group_in_a_two_row_pane_exposes_its_first_child_and_keyboard_reaches_the_rest() {
        let mut chrome = Chrome { menu: true, reveal: Some(Page::Agents), ..Default::default() };
        chrome.sidebar.expanded.insert("agents".into());
        chrome.divider.prepare(Some((2 * TAB) as u16));
        let mut c = Canvas::new();
        let browser = Browser::new();
        c.start(340, 280, 1.);
        chrome.rail(&mut c, Page::Hosts, &browser, OPEN, true);
        let shown = |chrome: &Chrome, target: Action| chrome.buttons.iter().any(|(_, action)| *action == target);
        assert!(shown(&chrome, Action::Go(Page::Agents)));
        assert!(shown(&chrome, Action::Child(Child::Ai(Tab::Usage))));
        chrome.buttons.clear();
        chrome.order.clear();
        chrome.focus = Some(Action::Child(Child::Ai(Tab::Running)));
        chrome.rail(&mut c, Page::Hosts, &browser, OPEN, true);
        assert_eq!(chrome.hit((45, chrome.focused_y().unwrap())), chrome.focus.as_ref());
    }
}
