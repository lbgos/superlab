//! Track what is visible in each physical pane, independently of keyboard focus.
use super::{
    Area, Canvas, Page, Shell,
    chrome::{self, Child},
    header,
};

#[derive(Clone, Copy, PartialEq)]
struct View {
    section: Page,
    tab: u64,
}

#[derive(PartialEq)]
pub(super) struct Scene {
    left: View,
    right: Option<View>,
    popup: bool,
}

impl Shell {
    fn view(&self, page: Page) -> View {
        let child = Child::current(&self.screens, page);
        let tab = match child {
            Some(Child::Workloads) => 1,
            Some(Child::Storage(second) | Child::Forge(second) | Child::Home(second)) => second as u64,
            Some(Child::Ai(tab)) => tab as u64,
            Some(Child::LocalModels) => 3,
            _ if page == Page::Browser => self.host.browser.active_tab().unwrap_or_default(),
            _ => 0,
        };
        View { section: child.map_or(page, Child::parent), tab }
    }

    fn scene(&mut self) -> Scene {
        let page = self.route.page;
        let mut left = self.view(page);
        let mut right = self.other_page().map(|p| self.view(p));
        if let Some(other) = &mut right {
            if self.panes.right {
                std::mem::swap(&mut left, other);
            }
        } else if page == Page::Browser
            && let Some([a, b]) = self.host.browser.visible_pair()
        {
            left.tab = a;
            right = Some(View { tab: b, ..left });
        }
        let popup = self.overlay()
            || self.pane_menu_open()
            || page == Page::Settings
            || self.covered()
            || page.guest() && self.host.has_overlay();
        Scene { left, right, popup }
    }

    // Called before clearing the canvas. Only a change of scene needs the old pixels.
    pub fn start_frame(&mut self, c: &mut Canvas, w: u32, h: u32, scale: f32) {
        c.motion.paused = !self.window_focused || self.mapping.as_ref().is_some_and(|m| !m.clock_available());
        let next = self.login.is_none().then(|| self.scene());
        let last = std::mem::replace(&mut self.scene, next);
        let same_size = c.frame.width() == w && c.frame.height() == h && c.scale == scale;
        self.chrome.begin_fold(c, same_size && last == self.scene && self.scene.as_ref().is_some_and(|s| !s.popup));
        if let (Some(old), Some(new)) = (last, &self.scene)
            && same_size
            && !c.motion.disabled()
        {
            if old != *new {
                let all = Area { x: 0, y: 0, w: c.width(), h: c.height() };
                let area =
                    self.chrome.content(c, if self.split() { Page::Hosts } else { self.route.page }, &self.settings);
                if old.popup || new.popup {
                    c.crossfade(all, true);
                } else if old.right.is_some() != new.right.is_some() || old.left != new.left && old.right != new.right {
                    c.crossfade(area, false);
                } else {
                    let (from, to, pane) = if let (Some(a), Some(b)) = (old.right, new.right) {
                        let [left, right] = self.layout(area).sides;
                        if a != b { (a, b, right) } else { (old.left, new.left, left) }
                    } else {
                        (old.left, new.left, area)
                    };
                    if from.section == to.section && !to.section.guest() {
                        let mut top = chrome::head(all.h);
                        if to.section == Page::Home && pane.w < 570 {
                            top *= 2;
                        }
                        if matches!(to.section, Page::Storage | Page::Forge) {
                            top += header::hero_height(header::inset(Area { h: pane.h - top, ..pane }));
                        }
                        c.motion.tab(Area { y: pane.y + top, h: pane.h - top, ..pane }, to.tab > from.tab);
                    } else {
                        c.crossfade(pane, false);
                    }
                }
            }
        } else {
            c.motion.interrupt();
        }
        c.motion.lists(self.scene.as_ref().is_some_and(|s| !s.popup && s.right.is_none()));
        c.start(w, h, scale);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::Config;

    #[test]
    fn tab_order_is_shared_by_sidebar_and_strip_and_split_focus_is_stationary() {
        let config = Config { root: std::env::temp_dir(), hub: String::new(), code: None, bots: None, stdin: false };
        let mut shell = Shell::new(config, std::sync::Arc::new(|_| true));
        shell.login = None;
        shell.window_focused = true;
        shell.route = Page::Storage.into();
        let mut c = Canvas::new();
        shell.start_frame(&mut c, 1440, 900, 1.);
        assert!(!c.motion.sliding());
        shell.screens.storage.list = true;
        shell.start_frame(&mut c, 1440, 900, 1.);
        assert!(c.motion.interrupt());
        shell.panes.other = Some(super::super::panes::Pane::new(Page::Agents));
        shell.start_frame(&mut c, 1440, 900, 1.);
        assert!(c.motion.interrupt());
        shell.exchange();
        shell.start_frame(&mut c, 1440, 900, 1.);
        assert!(!c.motion.sliding());
        shell.screens.ai.tab = crate::ai::Tab::Running;
        shell.start_frame(&mut c, 1440, 900, 1.);
        assert!(c.motion.interrupt());
        shell.panes.other = None;
        shell.start_frame(&mut c, 1440, 900, 1.);
        assert!(c.motion.sliding());
        shell.window_focused = false;
        shell.start_frame(&mut c, 1440, 900, 1.);
        assert!(!c.motion.sliding());
    }
}
