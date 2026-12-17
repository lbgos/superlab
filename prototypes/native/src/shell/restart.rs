use super::{Page, Shell};
use crate::update::restart::{Candidate, Launch};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Pending {
    pub available: Option<Arc<Candidate>>,
    pub checking: bool,
    launch: Option<Box<Launch>>,
}

impl Pending {
    pub fn label(&self) -> Option<&'static str> {
        self.available.as_ref().map(|_| if self.checking { "Checking update…" } else { "Update ready · Restart" })
    }
}

impl Shell {
    fn can_restart(&self) -> Result<(), &'static str> {
        if self.login.is_some() || self.resuming || self.binding.is_none() {
            return Err("Sign in before restarting");
        }
        if self.screens.notes.dirty() || self.screens.notes.naming() {
            return Err("Save your note before restarting");
        }
        if self.screens.bots.unsaved_for_restart() {
            return Err("Finish your edits in Bots before restarting");
        }
        if self.dictating().is_some()
            || self.proof.is_some()
            || self.shutdown.is_some()
            || self.route.page == Page::Settings
            || self.host.has_overlay()
        {
            return Err("Finish the current action before restarting");
        }
        Ok(())
    }

    pub(super) fn request_restart(&mut self) {
        self.close_overlay();
        if let Err(message) = self.can_restart() {
            self.notice = Some(message);
            return;
        }
        let Some(build) = &self.restart.available else {
            self.notice = Some("Update no longer available");
            return;
        };
        if let Some(notify) = &self.settings.notify {
            self.restart.checking = build.check(notify.clone()).is_ok();
            if !self.restart.checking {
                self.notice = Some("Could not check update");
            }
        }
    }

    // Do not follow through on a delayed probe if the owner has started typing
    // or interacted with the window again.
    pub fn cancel_restart(&mut self) {
        if std::mem::take(&mut self.restart.checking) {
            self.redraw = true;
        }
    }

    pub(super) fn finish_restart(&mut self, build: Arc<Candidate>, launch: Option<Box<Launch>>) {
        if !self.restart.checking || !self.restart.available.as_ref().is_some_and(|b| Arc::ptr_eq(b, &build)) {
            return;
        }
        self.cancel_restart();
        let Some(launch) = launch.filter(|l| l.current(&build)) else {
            self.notice = Some("Could not verify update");
            return;
        };
        if let Err(message) = self.can_restart() {
            self.notice = Some(message);
        } else if !self.save_for_restart() {
            self.notice = Some("Could not save your session. Superlab stayed open.");
        } else {
            self.restart.launch = Some(launch);
            self.quit = true;
        }
    }

    pub fn take_restart(&mut self) -> Option<Box<Launch>> {
        self.restart.launch.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        browser::Browser,
        paint::Canvas,
        settings::Settings,
        shell::{Action, Chrome},
    };

    #[test]
    fn palette_restart_requires_an_explicit_local_selection() {
        use crate::{
            search::Search,
            ui::{Effect, Input, Screen},
        };
        let mut palette = Search::default();
        palette.enter("restart to update");
        palette.offer_restart(true);
        assert_eq!(palette.voice_target(), None);
        palette.offer_restart(false);
        assert!(!palette.input(Input::Enter).iter().any(|effect| matches!(effect, Effect::Restart)));
        palette.offer_restart(true);
        assert!(matches!(palette.input(Input::Enter).as_slice(), [Effect::Focus(false), Effect::Restart]));
    }

    #[test]
    fn restart_is_a_separate_footer_target_and_never_steals_focus() {
        let mut canvas = Canvas::new();
        let browser = Browser::new();
        let settings = Settings::default();
        for (w, h, x) in [(1440, 900, 110), (530, 340, 22)] {
            let mut chrome = Chrome::default();
            canvas.start(w, h, 1.);
            let area = chrome.layout(&mut canvas, Page::Hosts, &settings);
            let mut draw = |chrome: &mut Chrome| chrome.draw(&mut canvas, area, Page::Hosts, &settings, &browser);
            draw(&mut chrome);
            let h = h as i32;
            let settings_at = (x, h - 15);
            assert_eq!(chrome.hit(settings_at), Some(&Action::Go(Page::Settings)));
            chrome.focus = Some(Action::Go(Page::Settings));
            chrome.update = Some("Update ready · Restart");
            draw(&mut chrome);
            let restart = chrome.button_area(&Action::Restart).expect("update footer offers restart");
            let chip = (x, restart.y + restart.h / 2);
            assert_eq!(chrome.hit(chip), Some(&Action::Restart));
            assert_eq!(chrome.focus, Some(Action::Go(Page::Settings)));
            assert_eq!(chrome.hit(settings_at), Some(&Action::Go(Page::Settings)));
            chrome.update = None;
            draw(&mut chrome);
            assert_ne!(chrome.hit(chip), Some(&Action::Restart));
        }
    }
}
