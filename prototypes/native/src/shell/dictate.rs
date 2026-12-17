//! Hold Right Ctrl to dictate into a field or speak a palette command. Release to transcribe, Esc to cancel.
mod command;

use super::{Job, Reply, Scope, Shell};
use crate::{
    dictation::{Failure, Recorder, Recording, spaced},
    engine::VoiceFocus,
    ui::{Input, Screen},
};
use std::time::{Duration, Instant};
use winit::{
    event::KeyEvent,
    keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey},
};

/// A Right Ctrl chord or tap ends before this and never opens the microphone.
const ARM: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Target {
    /// A native field, by the shell's focus generation.
    Field(u64),
    /// The element focused in a guest page, by the page's input epoch and the mark it keeps.
    Guest((u64, u64)),
    Command(u64),
}

#[derive(Default)]
pub(super) enum Dictation {
    #[default]
    Idle,
    Held(Instant, Target),
    Recording(Recording, Target, Scope),
    Waiting(Target, Scope),
    Resolving(Box<command::Lookup>, Scope),
}

#[derive(Default)]
pub(super) struct State {
    pub(super) now: Dictation,
    /// Match a release to its press even if a chord or Escape cancelled recording.
    held: Option<Target>,
    pub(super) heard: Option<String>,
    pub(super) recorder: Recorder,
}

impl Shell {
    // The sign-in and re-authentication fields take secrets: never dictated.
    fn dictation_target(&mut self) -> Option<Target> {
        if self.login.is_some()
            || self.proof.is_some()
            || self.host.basic_prompt()
            || self.settings.dictation().is_empty()
        {
            None
        } else if self.focused {
            Some(Target::Field(self.focus_id))
        } else if self.guest()
            && let Some(mark) = self.host.mark_dictation()
        {
            Some(Target::Guest(mark))
        } else if !self.settings.prefs().voice_commands || self.shutdown.is_some() || self.chrome.confirm.is_some() {
            None
        } else {
            Some(Target::Command(self.focus_id))
        }
    }

    // Check the original key-down mark without issuing a new one.
    fn command_current(&self, target: Target) -> bool {
        if self.focused
            || self.login.is_some()
            || self.proof.is_some()
            || self.shutdown.is_some()
            || self.chrome.confirm.is_some()
            || self.occluded
            || self.quit
        {
            return false;
        }
        match target {
            Target::Command(id) => id == self.focus_id && (!self.guest() || self.host.paste_target().is_none()),
            Target::Guest(mark) => self.guest() && self.host.voice_focus(mark) == Some(VoiceFocus::Page),
            Target::Field(_) => false,
        }
    }

    /// Recording or waiting for text, for the chrome's mark.
    pub(super) fn dictating(&self) -> Option<bool> {
        match self.dictation.now {
            Dictation::Recording(..) => Some(true),
            Dictation::Waiting(..) | Dictation::Resolving(..) => Some(false),
            _ => None,
        }
    }

    /// True when the key belongs to dictation and must reach neither a field nor a guest page.
    pub fn dictate(&mut self, key: &KeyEvent, mods: ModifiersState) -> bool {
        let escape = key.logical_key == Key::Named(NamedKey::Escape);
        self.push_to_talk(key.physical_key, escape, key.state.is_pressed(), key.repeat, mods)
    }

    fn push_to_talk(
        &mut self,
        key: PhysicalKey,
        escape: bool,
        pressed: bool,
        repeat: bool,
        mods: ModifiersState,
    ) -> bool {
        if pressed && self.dictation.heard.take().is_some() {
            self.redraw = true;
        }
        let talk = key == PhysicalKey::Code(KeyCode::ControlRight);
        if talk && !pressed {
            let Some(held) = self.dictation.held.take() else { return false };
            match std::mem::take(&mut self.dictation.now) {
                Dictation::Recording(recording, target, _) => self.transcribe(recording, target),
                Dictation::Held(..) => {}
                other => self.dictation.now = other,
            }
            return !matches!(held, Target::Command(_));
        }
        if talk {
            if repeat || self.dictation.held.is_some() {
                return matches!(self.dictation.held, Some(Target::Field(_) | Target::Guest(_)));
            }
            if !matches!(self.dictation.now, Dictation::Idle) {
                return false;
            }
            let Some(target) = self.dictation_target().filter(|_| (mods - ModifiersState::CONTROL).is_empty()) else {
                return false;
            };
            self.dictation.held = Some(target);
            self.dictation.now = Dictation::Held(Instant::now(), target);
            // With no field, keep passing the modifier through for taps and shortcuts.
            return !matches!(target, Target::Command(_));
        }
        if !pressed || matches!(self.dictation.now, Dictation::Idle) {
            return false;
        }
        if !escape && matches!(self.dictation.now, Dictation::Waiting(..)) {
            return false;
        }
        // Escape cancels and goes no further. Any other key makes the hold a chord and passes on.
        self.cancel_dictation();
        escape
    }

    pub(super) fn cancel_dictation(&mut self) {
        if !matches!(std::mem::take(&mut self.dictation.now), Dictation::Idle) {
            self.redraw = true;
        }
    }

    pub(super) fn dictation_blur(&mut self) {
        self.dictation.held = None;
        self.cancel_dictation();
    }

    /// Opens the microphone once the hold outlasts a chord, and ends a recording at its time limit.
    /// A hidden window never records. Returns when to look again.
    pub(super) fn dictation_deadline(&mut self, now: Instant) -> Option<Instant> {
        if self.occluded {
            self.cancel_dictation();
            return None;
        }
        if let Dictation::Recording(recording, ..) = &self.dictation.now {
            let deadline = recording.deadline();
            if now < deadline {
                return Some(deadline);
            }
            if let Dictation::Recording(recording, target, _) = std::mem::take(&mut self.dictation.now) {
                self.transcribe(recording, target);
            }
            return None;
        }
        let Dictation::Held(since, target) = self.dictation.now else { return None };
        if now < since + ARM {
            return Some(since + ARM);
        }
        // No mark for a password, an inaccessible frame or a page that never replied.
        // Only record after a positive identification of the key-down target.
        if let Target::Guest(mark) = target
            && (self.host.voice_focus(mark).is_none()
                || !self.settings.prefs().voice_commands && self.host.voice_focus(mark) == Some(VoiceFocus::Page))
        {
            self.cancel_dictation();
            self.notice = Failure::Moved.message();
            return None;
        }
        let scope = Scope::default();
        self.redraw = true;
        self.notice = None;
        self.dictation.heard = None;
        self.dictation.now = match self.dictation.recorder.start(self.worker.recorded(&scope)) {
            Ok(recording) => Dictation::Recording(recording, target, scope),
            Err(failure) => {
                self.notice = failure.message();
                Dictation::Idle
            }
        };
        None
    }

    fn transcribe(&mut self, mut recording: Recording, target: Target) {
        self.redraw = true;
        recording.interrupt();
        let scope = Scope::default();
        self.worker.send(&scope, Job::Transcribe(self.settings.dictation().to_owned(), recording));
        self.dictation.now = Dictation::Waiting(target, scope);
    }

    pub(super) fn dictation_reply(&mut self, ticket: &std::sync::Weak<()>, reply: Reply) {
        match (std::mem::take(&mut self.dictation.now), reply) {
            (Dictation::Recording(recording, target, scope), Reply::Recorded) if scope.owns(ticket) => {
                // The recorder ended while the key was held: at the length limit, or because it failed.
                self.transcribe(recording, target);
            }
            (Dictation::Waiting(target, scope), Reply::Dictation(result)) if scope.owns(ticket) => {
                self.redraw = true;
                if let Err(failure) = result.and_then(|text| self.insert(target, text)) {
                    self.notice = failure.message();
                }
            }
            (Dictation::Resolving(mut lookup, scope), Reply::Response(path, status, body)) if scope.owns(ticket) => {
                lookup.palette.update(&path, status, body);
                lookup.pending -= 1;
                if lookup.pending == 0 {
                    self.finish_lookup(&lookup);
                } else {
                    self.dictation.now = Dictation::Resolving(lookup, scope);
                }
            }
            (now, _) => self.dictation.now = now,
        }
    }

    fn insert(&mut self, target: Target, text: String) -> Result<(), Failure> {
        match target {
            Target::Field(id) if self.focused && id == self.focus_id => {
                let before = if let Some(search) = &self.search {
                    search.before_caret()
                } else if self.fleet() {
                    None
                } else {
                    self.screen().before_caret()
                };
                self.input(Input::Text(spaced(before, text.replace('\t', " "))))
            }
            _ if self.settings.prefs().voice_commands && self.command_current(target) => {
                self.voice_command(target, text)
            }
            Target::Guest(mark)
                if self.guest()
                    && !self.focused
                    && self.host.voice_focus(mark) == Some(VoiceFocus::Editor)
                    && self.host.dictate(mark, text) => {}
            _ => return Err(Failure::Moved),
        }
        Ok(())
    }

    /// A guest page refused the text: its element lost focus, stopped taking text, or takes a password.
    pub(super) fn dictation_refused(&mut self) {
        if self.host.dictated() == Some(false) {
            self.notice = Failure::Moved.message();
            self.redraw = true;
        }
    }
}

#[cfg(test)]
mod tests;
