use super::{Dictation, Job, Scope, Shell, State, Target};
use crate::{
    search::{
        Search,
        voice::{self, Command},
    },
    shell::route::{Page, Route},
    ui::{Effect, Input},
};
use std::sync::Weak;

pub(in crate::shell) struct Lookup {
    pub(super) palette: Search,
    pub(super) pending: usize,
    target: Target,
    heard: String,
}

impl State {
    pub(in crate::shell) fn resolving(&self, ticket: &Weak<()>) -> bool {
        matches!(&self.now, Dictation::Resolving(_, scope) if scope.owns(ticket))
    }
}

impl Shell {
    fn heard(&mut self, text: &str) {
        let line: String = text.chars().take(96).map(|c| if c.is_control() { ' ' } else { c }).collect();
        self.dictation.heard = Some(format!("Heard “{line}”"));
        self.redraw = true;
    }

    pub(super) fn voice_command(&mut self, target: Target, heard: String) {
        let query = match voice::parse(&heard) {
            Some(Command::Search(term)) => return self.palette_with(&term),
            Some(Command::NewNote) if !Page::Notes.enabled() => return self.heard(&heard),
            Some(Command::NewNote) => {
                self.navigate(Page::Notes.into(), true, false);
                self.input(Input::Shortcut('n'));
                return;
            }
            Some(Command::Lookup(query)) => query,
            None => return self.heard(&heard),
        };
        // Keep this palette off screen. Only use its reads, never auto-press Enter.
        let (palette, effects) = self.indexed_palette(&query);
        let mut lookup = Lookup { palette, pending: 0, target, heard };
        if lookup.palette.voice_target().is_none() {
            let scope = Scope::default();
            for effect in effects {
                if let Effect::Get(path) = effect
                    && lookup.palette.voice_source(&path)
                {
                    self.worker.send(&scope, Job::Request("GET", path, serde_json::Value::Null));
                    lookup.pending += 1;
                }
            }
            if lookup.pending > 0 {
                self.dictation.now = Dictation::Resolving(Box::new(lookup), scope);
                return;
            }
        }
        self.finish_lookup(&lookup);
    }

    pub(super) fn finish_lookup(&mut self, lookup: &Lookup) {
        self.redraw = true;
        if !self.command_current(lookup.target) {
            return;
        }
        if let Some(route) = lookup.palette.voice_target().and_then(Route::parse)
            && !(route.page == Page::Notes
                && !route.query.is_empty()
                && (self.screens.notes.dirty() || self.screens.notes.naming()))
        {
            self.navigate(route, true, false);
        } else {
            self.heard(&lookup.heard);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{shell::Config, ui::Screen};
    use std::sync::Arc;

    fn check_home(page: &str, space: &str, note: &str) {
        let root = std::env::temp_dir().join(format!("voice-home-{}-{page}", std::process::id()));
        let config = Config { root, hub: String::new(), code: None, bots: None, stdin: false };
        let mut shell = Shell::new(config, Arc::new(|_| true));
        shell.login = None;
        assert_eq!(shell.indexed_palette("home").0.voice_target(), None);
        shell.chrome.home = true;
        for (spoken, typed, expected) in [
            (page, "home", "#/home"),
            (space, "space home", "#/browser?space=default"),
            (note, "note:home", "#/notes?path=home.md"),
        ] {
            let Some(Command::Lookup(query)) = voice::parse(spoken) else { panic!("{spoken}") };
            for text in [query.as_str(), typed] {
                let (mut palette, effects) = shell.indexed_palette(text);
                for effect in effects {
                    if let Effect::Get(path) = effect
                        && path.starts_with("/api/notes/search")
                    {
                        palette.update(&path, 200, serde_json::json!([{"path":"home.md", "title":"Home"}]));
                    }
                }
                assert_eq!(palette.voice_target(), Some(expected), "{spoken} / {text}");
                assert!(
                    matches!(palette.input(Input::Enter).as_slice(),
                    [Effect::Focus(false), Effect::Navigate(route)] if route == expected),
                    "{spoken} / {text}"
                );
            }
        }
    }

    #[test]
    fn home_page_wins_in_english() {
        check_home("open home", "space home", "open note home");
    }

    #[test]
    fn home_page_wins_in_russian() {
        check_home("открой дом", "открой пространство home", "открой заметку home");
    }

    #[test]
    fn home_page_wins_in_ukrainian() {
        check_home("відкрий дім", "відкрий простір home", "відкрий нотатку home");
    }

    #[test]
    fn a_command_cannot_turn_into_text_when_a_field_gains_focus() {
        let root = std::env::temp_dir().join(format!("voice-focus-{}", std::process::id()));
        let config = Config { root, hub: String::new(), code: None, bots: None, stdin: false };
        let mut shell = Shell::new(config, Arc::new(|_| true));
        shell.login = None;
        shell.navigate(Page::Hosts.into(), false, false);
        shell.settings.set_dictation("http://127.0.0.1:1/transcribe");
        let target = shell.dictation_target().unwrap();
        assert!(matches!(target, Target::Command(_)));
        shell.palette();
        assert!(shell.insert(target, "open storage".into()).is_err());
        assert_eq!(shell.search.as_ref().unwrap().typed(), "");
        shell.close_overlay();
        assert!(shell.insert(target, "open storage".into()).is_err());
        assert_eq!(shell.route.page, Page::Hosts);
    }

    #[test]
    fn late_lookup_cannot_follow_focus_or_replace_an_unfinished_note_name() {
        let root = std::env::temp_dir().join(format!("voice-test-{}", std::process::id()));
        let config = Config { root, hub: String::new(), code: None, bots: None, stdin: false };
        let mut shell = Shell::new(config, Arc::new(|_| true));
        shell.login = None;
        shell.navigate(Page::Hosts.into(), false, false);
        shell.settings.set_dictation("http://127.0.0.1:1/transcribe");
        let (mut palette, effects) = shell.indexed_palette("note:plan");
        let path = effects
            .into_iter()
            .find_map(|e| match e {
                Effect::Get(p) if palette.voice_source(&p) => Some(p),
                _ => None,
            })
            .unwrap();
        palette.update(&path, 200, serde_json::json!([{"path":"draft.md","title":"Plan"}]));
        let mut lookup =
            Lookup { palette, pending: 0, target: shell.dictation_target().unwrap(), heard: "note plan".into() };
        shell.palette();
        shell.finish_lookup(&lookup);
        assert!(shell.search.is_some());
        shell.close_overlay();
        let target = shell.dictation_target().unwrap();
        shell.voice_command(target, "new note".into());
        shell.input(Input::Text("scratch".into()));
        shell.navigate(Page::Hosts.into(), true, false);
        lookup.target = shell.dictation_target().unwrap();
        shell.finish_lookup(&lookup);
        assert_eq!(shell.route.page, Page::Hosts);
        assert!(shell.screens.notes.naming());
        assert_eq!(shell.dictation.heard.as_deref(), Some("Heard “note plan”"));
    }
}
