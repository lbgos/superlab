//! The desktop has one UI thread. Keep its live registration mask independent of
//! any transient view (including headless voice searches and cached routes).
pub mod package;
use super::{Shell, restore::Last};
use crate::{paint::Icon, ui::Screen};
use std::{cell::Cell, time::Instant};

#[derive(Clone, Copy, PartialEq)]
pub enum Place {
    Core,
    Rail,
    Integration,
    Fleet,
    Footer,
    Utility,
}

pub struct Entry {
    pub page: Page,
    pub id: &'static str,
    pub label: &'static str,
    pub place: Place,
    pub icon: Icon,
    pub detail: &'static str,
    pub alt: Option<char>,
    pub go: Option<char>,
    pub route: &'static str,
    pub aliases: &'static [&'static str],
    pub sources: &'static [&'static str],
    pub settings: &'static [&'static str],
    pub(super) snapshot: fn(&mut Shell) -> Last,
    tick: Option<fn(&mut Shell, Instant) -> Option<Instant>>,
}

macro_rules! pages {
    ($($id:ident $(($field:ident:$ty:ty))? => $slug:literal,$label:literal,$place:ident,$icon:ident,
        $detail:literal,$alt:expr,$go:expr,$route:literal,$aliases:expr,$sources:expr,$settings:expr,
        $snapshot:expr,$tick:expr;)+) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(u8)]
        pub enum Page { $($id,)+ }
        #[derive(Default)]
        pub(super) struct Screens{
            pub fleet:crate::view::View,
            $($(pub $field:$ty,)?)+
        }
        impl Shell {
            pub(super) fn screen(&mut self)->&mut dyn Screen {
                if let Some(login)=&mut self.login{return login;}
                match self.route.page{
                    $($(Page::$id=>&mut self.screens.$field,)?)+
                    Page::Settings=>&mut self.settings,
                    Page::Browser|Page::Code=>&mut self.host,
                    Page::Hosts|Page::Workloads=>unreachable!("Fleet has a typed snapshot"),
                }
            }

            fn forget(&mut self,page:Page){
                match page{
                    $($(Page::$id=>self.screens.$field=Default::default(),)?)+
                    _=>{}
                }
            }
        }
        pub const PAGES:&[Entry]=&[$(Entry{page:Page::$id,id:$slug,label:$label,place:Place::$place,
            icon:Icon::$icon,detail:$detail,alt:$alt,go:$go,route:$route,aliases:$aliases,
            sources:$sources,settings:$settings,snapshot:$snapshot,tick:$tick},)+];
    }
}

// In display order. Alt digits retain their historical positions across toggles.
// Page(adapter), key, label, placement, icon, search detail, Alt, G, hash,
// aliases, search requests, settings, snapshot and optional active-page timer.
pages! {
    Hosts => "fleet","Fleet",Core,Fleet,"",Some('1'),Some('f'),"#/fleet",
        &["hosts",""],&["/api/status"],&[],|s|Last::Fleet(Box::new(s.screens.fleet.save())),None;
    Storage(storage:crate::storage::Storage) => "storage","Storage",Core,Database,"Homelab",Some('2'),Some('s'),"#/storage",
        &[],&[],&[],|s|Last::Storage(s.screens.storage.save()),None;
    Backups(backups:crate::backups::Backups) => "backups","Backups",Core,Clock,"Homelab",Some('3'),Some('b'),"#/backups",
        &[],&[],&[],|s|Last::Backups(s.screens.backups.save()),None;
    Forge(forge:crate::forge::Forge) => "forge","Forge",Rail,Layers,"Jobs and recipes",Some('4'),None,"#/jobs?view=queue",
        &[],&["/api/jobs?limit=100","/api/jobs/options"],&[],|s|Last::Forge(s.screens.forge.save()),Some(forge);
    Agents(ai:crate::ai::Ai) => "agents","AI",Rail,Agent,"Homelab",Some('5'),Some('a'),"#/agents",
        &["ai"],&[],&["ask"],|s|Last::Ai(Box::new(s.screens.ai.save())),Some(quotas);
    LocalModels(local_models:crate::local_models::Models) => "local-models","Local models",Integration,Compute,"AI",None,None,"#/local-models",
        &[],&[],&[],|s|Last::Ai(Box::new(s.screens.ai.save())),Some(local_models);
    Notes(notes:crate::notes::Notes) => "notes","Notes",Rail,Document,"Homelab",Some('6'),Some('n'),"#/notes",
        &[],&[],&[],|s|Last::Notes(s.screens.notes.snapshot()),None;
    Maintenance(maintenance:crate::maintenance::Maintenance) => "maintenance","Maintenance",Rail,Maintenance,"Homelab",Some('7'),Some('m'),"#/maintenance",
        &[],&[],&[],|s|Last::Maintenance(s.screens.maintenance.save()),None;
    Home(home:crate::home::Home) => "home","Home",Integration,Home,"",None,Some('h'),"#/home",
        &[],&[],&["highlights"],|_|Last::Home,Some(home);
    Code => "code","T3 Code",Rail,Code,"",Some('8'),Some('c'),"#/code",
        &[],&[],&["address","warm","open-code","code"],|_|Last::Code,None;
    Bots(bots:crate::bots::Bots) => "bots","Bots",Rail,Chat,"",Some('9'),Some('o'),"#/bots",
        &[],&["/api/bots"],&[],|_|Last::Bots,Some(bots);
    Browser => "browser","Browser",Rail,Globe,"",Some('0'),Some('w'),"#/browser",
        &[],&[],&["browser","spaces","tabs","blocking","engine","degoog"],|_|Last::Browser,None;
    Workloads => "jobs","Workloads",Fleet,Layers,"Fleet",None,Some('j'),"#/jobs",
        &["workloads"],&[],&[],|s|Last::Fleet(Box::new(s.screens.fleet.save())),Some(workloads);
    Activity(activity:crate::activity::Activity) => "activity","Activity",Footer,Activity,"Homelab",Some('r'),Some('p'),"#/activity",
        &["approvals"],&[],&[],|_|Last::Activity,None;
    Settings => "settings","Settings",Utility,Settings,"",None,Some(','),"#/settings",
        &[],&[],&[],|s|Last::Settings(s.settings.snapshot()),None;
}

thread_local! {
    static ACTIVE:Cell<u64>=const{Cell::new(u64::MAX)};
}

impl Entry {
    pub fn optional(&self) -> bool {
        !matches!(self.place, Place::Core | Place::Utility)
    }
}
impl Page {
    pub fn entry(self) -> &'static Entry {
        &PAGES[self as usize]
    }
    pub fn enabled(self) -> bool {
        ACTIVE.get() & (1 << self as u8) != 0
    }
    pub fn label(self) -> &'static str {
        self.entry().label
    }
    pub fn shortcut(c: char) -> Option<Self> {
        PAGES.iter().find(|e| e.go == Some(c) && e.page.enabled()).map(|e| e.page)
    }
    pub fn fleet(self) -> bool {
        self == Self::Hosts || self.entry().place == Place::Fleet
    }
    pub fn guest(self) -> bool {
        matches!(self, Self::Browser | Self::Code)
    }
    pub fn section(self) -> Self {
        if self.fleet() { Self::Hosts } else { self }
    }
}

pub fn activate(enabled: Option<&[String]>) {
    let mut mask = 0;
    for entry in PAGES {
        if !entry.optional() || enabled.is_none_or(|list| list.iter().any(|id| id == entry.id)) {
            mask |= 1 << entry.page as u8;
        }
    }
    ACTIVE.set(mask);
}

pub fn settings_allowed(id: &str) -> bool {
    PAGES.iter().all(|entry| entry.page.enabled() || !entry.settings.contains(&id))
}

pub fn optional() -> impl Iterator<Item = &'static Entry> {
    PAGES.iter().filter(|e| e.optional())
}

fn workloads(s: &mut Shell, now: Instant) -> Option<Instant> {
    let due = s.refresh_at?;
    if !s.visible() {
        return None;
    }
    if due > now {
        return Some(due);
    }
    s.refresh();
    None
}

fn local_models(s: &mut Shell, now: Instant) -> Option<Instant> {
    if !s.window_focused {
        return None;
    }
    let next = s.screens.local_models.next?;
    if next > now {
        return Some(next);
    }
    if s.mapped() {
        s.refresh();
    }
    None
}

fn forge(s: &mut Shell, now: Instant) -> Option<Instant> {
    if !s.window_focused || s.in_flight != 0 {
        return None;
    }
    let due = s.screens.forge.deadline()?;
    if due > now {
        return Some(due);
    }
    if s.mapped() {
        let effects = s.screens.forge.poll();
        s.effects(effects, false);
    }
    // The list reply sets the next deadline. Mapping or refocusing the
    // window wakes the event loop if the request was suppressed.
    None
}

fn quotas(s: &mut Shell, now: Instant) -> Option<Instant> {
    if s.screens.ai.quota_deadline().is_some_and(|t| t <= now)
        && let Some(effect) = s.screens.ai.poll_quotas()
    {
        s.effects(vec![effect], false);
    }
    s.screens.ai.quota_deadline()
}
fn home(s: &mut Shell, now: Instant) -> Option<Instant> {
    if s.resuming || !s.page_visible {
        return None;
    }
    if s.screens.home.deadline().is_some_and(|t| t <= now) {
        let effects = s.screens.home.poll();
        s.effects(effects, false);
    }
    s.screens.home.deadline()
}
fn bots(s: &mut Shell, now: Instant) -> Option<Instant> {
    if s.screens.bots.deadline().is_some_and(|t| t <= now) {
        let effects = s.screens.bots.poll();
        s.effects(effects, false);
    }
    s.screens.bots.deadline()
}

impl Shell {
    pub(super) fn page_timer(&mut self, now: Instant) -> Option<Instant> {
        if self.login.is_some() || self.overlay() || !self.route.page.enabled() {
            return None;
        }
        self.route.page.entry().tick?(self, now)
    }

    pub(super) fn sync_mods(&mut self) {
        let Some(page) = self.settings.changed_mod.take() else { return };
        self.settings.home_available = Page::Home.enabled() && self.chrome.home;
        if !page.enabled() {
            self.history.retain(|r| r.page.enabled());
            self.forget(page);
            if page == Page::Notes {
                self.notes_save = Default::default();
            }
            if page == Page::Bots {
                self.bots_send = Default::default();
            }
        }
        if page.guest() {
            self.host.set_feature(page == Page::Code, page.enabled());
            self.chrome.spaces = false;
            self.chrome.drag = None;
        }
        self.redraw = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{search::Search, shell::route::Route, ui::Effect};

    #[test]
    fn page_routes_voice_search_sources_and_controls_follow_the_same_switch() {
        for e in optional() {
            let others: Vec<_> =
                optional().filter(|other| other.page != e.page).map(|other| other.id.to_owned()).collect();
            activate(Some(&others));
            assert!(!e.page.enabled());
            for alias in e.aliases.iter().chain([&e.id]) {
                assert!(Route::parse(alias).is_none(), "{alias}");
            }
            assert!(Route::parse(e.route).is_none());
            if let Some(go) = e.go {
                assert!(Page::shortcut(go).is_none());
            }
            assert!(e.settings.iter().all(|id| !settings_allowed(id)));
            let mut palette = Search::default();
            let effects = palette.enter(e.label);
            assert!(palette.voice_target().is_none(), "{}", e.label);
            assert!(!effects.iter().any(|effect| matches!(effect,Effect::Get(p) if e.sources.contains(&p.as_str()) || (e.page==Page::Notes && p.starts_with("/api/notes")))));
            activate(None);
            assert_eq!(Route::parse(e.route).unwrap().page, e.page);
            if let Some(go) = e.go {
                assert_eq!(Page::shortcut(go), Some(e.page));
            }
            assert!(e.settings.iter().all(|id| settings_allowed(id)));
            let effects = palette.enter(e.label);
            assert!(
                e.sources
                    .iter()
                    .all(|source| effects.iter().any(|effect| matches!(effect,Effect::Get(p) if p == source)))
            );
            if e.place != Place::Integration {
                assert_eq!(palette.voice_target(), Some(e.route), "{}", e.label);
            }
        }
    }
}
