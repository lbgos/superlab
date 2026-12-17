use super::{Host, Page};
use crate::{
    engine::Command,
    ui::{Area, Effect, Input, Screen},
};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};
use winit::{
    event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent},
    keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey},
    window::CursorIcon,
};

pub(super) const MAX_CLIPBOARD: usize = 1 << 20;
const MAX_PNG: usize = 32 << 20;

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}

impl Bounds {
    pub fn new(area: Area, scale: f32) -> Option<Self> {
        let px = |v: i32| (v as f32 * scale).round() as i32;
        let (x, y) = (px(area.x), px(area.y));
        let width = px(area.x + area.w) - x;
        let height = px(area.y + area.h) - y;
        (width > 0 && height > 0).then_some(Self {
            x,
            y,
            width: width as u32,
            height: height as u32,
            scale: scale.into(),
        })
    }

    pub(super) fn on_canvas(area: Area, c: &crate::paint::Canvas) -> Option<Self> {
        let mut bounds = Self::new(area, c.scale)?;
        // The canvas counts whole layout units. A pane at the window edge
        // still owns the remaining device pixels at fractional scale.
        if area.x + area.w == c.width() {
            bounds.width = (c.frame.width() as i32 - bounds.x) as u32;
        }
        if area.y + area.h == c.height() {
            bounds.height = (c.frame.height() as i32 - bounds.y) as u32;
        }
        Some(bounds)
    }

    fn contains(self, x: f64, y: f64) -> bool {
        x >= 0. && y >= 0. && x < self.width as f64 && y < self.height as f64
    }
}

struct Click {
    when: Instant,
    button: u8,
    count: u8,
    x: f64,
    y: f64,
}

#[derive(Default)]
pub(super) struct Pointer {
    position: Option<(f64, f64)>,
    inside: Option<u64>,
    buttons: u8,
    dismiss_middle: bool,
    last: Option<Click>,
    modifiers: ModifiersState,
    keys: HashSet<PhysicalKey>,
}

impl Pointer {
    pub fn reset(&mut self) {
        self.inside = None;
        self.buttons = 0;
        self.last = None;
        self.keys.clear();
    }

    // Only forward repeats and releases for presses delivered to this guest.
    fn owns_key(&mut self, key: PhysicalKey, state: ElementState, repeat: bool) -> bool {
        match state {
            ElementState::Released => self.keys.remove(&key),
            ElementState::Pressed if repeat => self.keys.contains(&key),
            ElementState::Pressed => {
                self.keys.insert(key);
                true
            }
        }
    }

    fn count(&mut self, button: u8, x: f64, y: f64, scale: f64) -> u8 {
        let count = match &self.last {
            Some(last)
                if last.button == button
                    && last.count < 3
                    && last.when.elapsed() <= Duration::from_millis(500)
                    && (last.x - x).abs().max((last.y - y).abs()) <= scale * 4. =>
            {
                last.count + 1
            }
            _ => 1,
        };
        self.last = Some(Click { when: Instant::now(), button, count, x, y });
        count
    }
}

fn flags(m: ModifiersState) -> u8 {
    m.alt_key() as u8 | (m.control_key() as u8) << 1 | (m.super_key() as u8) << 2 | (m.shift_key() as u8) << 3
}

fn shell_shortcut(page: Option<Page>, modifiers: u8, key: Option<char>) -> bool {
    if !matches!(modifiers & !8, 2 | 4) {
        return false;
    }
    // The shell handles app zoom and browser chrome before page input.
    matches!(key, Some('+' | '=' | '-' | '0' | 'k' | 'b' | ','))
        || (page == Some(Page::Browser) && key.is_some_and(|c| "dltrw[]\\\t123456789".contains(c)))
}

fn clipboard_cut(modifiers: u8, key: Option<char>, logical: &Key) -> Option<bool> {
    match (modifiers, key, logical) {
        (2 | 4, Some('c'), _) | (2 | 4, _, Key::Named(NamedKey::Insert)) => Some(false),
        (2 | 4, Some('x'), _) | (8, _, Key::Named(NamedKey::Delete)) => Some(true),
        _ => None,
    }
}

fn key_command(event: &KeyEvent, modifiers: u8) -> Command {
    let key = match &event.logical_key {
        Key::Character(s) => s.to_string(),
        Key::Named(NamedKey::Space) => " ".into(),
        Key::Named(NamedKey::Super) => "Meta".into(),
        Key::Named(k) => format!("{k:?}"),
        Key::Dead(_) => "Dead".into(),
        Key::Unidentified(_) => "Unidentified".into(),
    };
    let code = match event.physical_key {
        PhysicalKey::Code(KeyCode::SuperLeft) => "MetaLeft".into(),
        PhysicalKey::Code(KeyCode::SuperRight) => "MetaRight".into(),
        PhysicalKey::Code(code) => format!("{code:?}"),
        _ => String::new(),
    };
    let down = event.state.is_pressed();
    let text =
        if down && modifiers & 7 == 0 { event.text.as_deref().unwrap_or_default().to_owned() } else { String::new() };
    Command::Key { key, code, text, down, repeat: event.repeat, modifiers }
}

impl Host {
    pub(super) fn invalidate_input(&mut self) {
        self.input_epoch = self.input_epoch.wrapping_add(1);
    }

    /// A clipboard read can outlive a click, tab switch, overlay or navigation.
    /// Never deliver the reply to whichever editor happens to be focused later.
    pub fn paste_target(&self) -> Option<u64> {
        (self.window_focused && (self.focused || self.popup.is_some()) && self.input_surface().is_some())
            .then_some(self.input_epoch)
    }

    pub fn paste(&mut self, target: u64, text: String) {
        if self.paste_target() == Some(target)
            && !text.is_empty()
            && text.len() <= MAX_CLIPBOARD
            && let Some((id, _)) = self.input_surface()
        {
            self.engine.send(id, Command::Paste(text));
        }
    }

    /// Marks the page's focused element for a dictation starting now. Returns the input epoch and mark.
    pub fn mark_dictation(&mut self) -> Option<(u64, u64)> {
        let epoch = self.paste_target()?;
        let (id, _) = self.input_surface()?;
        self.dictation.0 += 1;
        self.engine.send(id, Command::Mark(self.dictation.0));
        Some((epoch, self.dictation.0))
    }

    pub fn voice_focus(&self, (epoch, mark): (u64, u64)) -> Option<crate::engine::VoiceFocus> {
        let (id, focus) = self.marked?;
        (id == mark && self.dictation.0 == mark && self.paste_target() == Some(epoch)).then_some(focus)
    }

    /// Types the text into the marked element if it still has focus. The page answers later,
    /// through `dictated`. False when the page or its input changed already.
    pub fn dictate(&mut self, (epoch, mark): (u64, u64), text: String) -> bool {
        if self.paste_target() == Some(epoch)
            && !text.is_empty()
            && text.len() <= MAX_CLIPBOARD
            && let Some((id, _)) = self.input_surface()
        {
            self.engine.send(id, Command::Dictate(mark, text));
            return true;
        }
        false
    }

    /// Whether the page typed or refused the last dictation, once.
    pub fn dictated(&mut self) -> Option<bool> {
        self.dictation.1.take()
    }

    pub fn paste_png(&mut self, target: u64, png: Vec<u8>) {
        // The worker and engine validate image dimensions at decode time.
        if self.paste_target() == Some(target)
            && !png.is_empty()
            && png.len() <= MAX_PNG
            && let Some((id, _)) = self.input_surface()
        {
            self.engine.send(id, Command::PastePng(png));
        }
    }

    pub(super) fn copy(&self, id: u64, text: String, effects: &mut Vec<Effect>) {
        if self.paste_target().is_some()
            && self.input_surface().is_some_and(|(active, _)| active == id)
            && !text.is_empty()
            && text.len() <= MAX_CLIPBOARD
        {
            effects.push(Effect::Copy(text));
        }
    }

    fn pointer_surface(&self) -> Option<(u64, Bounds)> {
        if self.popup.is_none()
            && self.pointer.buttons == 0
            && let Some((x, y)) = self.pointer.position
            && let Some((id, b)) = self.companion
            && b.contains(x - f64::from(b.x), y - f64::from(b.y))
        {
            return Some((id, b));
        }
        self.input_surface()
    }

    /// The cursor the page chose, while the pointer is over the page or popup that takes input.
    pub fn cursor(&self) -> Option<CursorIcon> {
        let (id, bounds) = self.pointer_surface()?;
        let (x, y) = self.pointer.position?;
        let icon = *self.cursors.get(&id)?;
        bounds.contains(x - f64::from(bounds.x), y - f64::from(bounds.y)).then_some(icon)
    }

    pub fn blur(&mut self) {
        self.focus(false);
        self.pointer.reset();
    }

    pub(super) fn focus(&mut self, focused: bool) {
        if self.focused != focused {
            self.invalidate_input();
            self.focused = focused;
            if let Some((id, _)) = self.visible {
                self.engine.send(id, Command::Focus(focused && self.window_focused));
            }
        }
    }

    /// Returns true for input delivered to the guest. The shell tracks cursor and modifier
    /// updates even when the guest consumes the event.
    pub fn window_event(&mut self, event: &WindowEvent) -> bool {
        match event {
            WindowEvent::ModifiersChanged(m) => self.pointer.modifiers = m.state(),
            WindowEvent::CursorMoved { position, .. } => self.pointer.position = Some((position.x, position.y)),
            // A drag keeps its last position while the pointer is outside the window.
            WindowEvent::CursorLeft { .. } if self.pointer.buttons == 0 => self.pointer.position = None,
            WindowEvent::Focused(active) => {
                self.window_focused = *active;
                if !active {
                    self.invalidate_input();
                    self.pending_action = None;
                    self.close_popup();
                    self.pointer = Pointer::default();
                    self.end_pair();
                    self.pause_local();
                }
                // Keep the focused editor across Alt+Tab without accepting input while inactive.
                if self.focused
                    && let Some((id, _)) = self.visible
                {
                    self.engine.send(id, Command::Focus(*active));
                }
                return false;
            }
            // A side button belongs to the active guest, even over its toolbar
            // or while loading. Empty history must never pop a shell route.
            WindowEvent::MouseInput { button: button @ (MouseButton::Back | MouseButton::Forward), state, .. }
                if !self.popup_open() =>
            {
                if state.is_pressed()
                    && self.window_focused
                    && !self.basic_prompt()
                    && self.popup.is_none()
                    && !(self.page == Some(Page::Browser) && self.browser.overlay())
                    && let Some((id, _)) = self.visible
                {
                    self.invalidate_input();
                    self.engine.send(id, if *button == MouseButton::Back { Command::Back } else { Command::Forward });
                }
                return true;
            }
            _ => {}
        }
        if self.basic_prompt() {
            return false;
        }
        // A middle press that dismissed an extension must not close the rail tab
        // underneath it when the shell handles the corresponding release.
        if let WindowEvent::MouseInput { button: MouseButton::Middle, state, .. } = event {
            if state.is_pressed() {
                self.pointer.dismiss_middle = self.popup.is_some();
            } else if std::mem::take(&mut self.pointer.dismiss_middle) && self.popup.is_none() {
                return true;
            }
        }
        // Pages show hover in an inactive window, like any browser. Other input waits for focus.
        let hover = matches!(event, WindowEvent::CursorMoved { .. } | WindowEvent::CursorLeft { .. });
        if (!self.window_focused && !hover) || (self.page == Some(Page::Browser) && self.browser.overlay()) {
            return false;
        }
        let popup = self.popup.is_some();
        if popup
            && let WindowEvent::KeyboardInput { event, .. } = event
            && event.logical_key == Key::Named(NamedKey::Escape)
        {
            if event.state.is_pressed() {
                self.close_popup();
            }
            return true;
        }
        let surface = if matches!(event, WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. }) || hover {
            self.pointer_surface()
        } else {
            self.input_surface()
        };
        let Some((id, bounds)) = surface else {
            if popup && matches!(event, WindowEvent::MouseInput { state: ElementState::Pressed, .. }) {
                self.close_popup();
            }
            return popup
                && matches!(
                    event,
                    WindowEvent::MouseInput { .. }
                        | WindowEvent::KeyboardInput { .. }
                        | WindowEvent::MouseWheel { .. }
                        | WindowEvent::Ime(_)
                );
        };
        let (x, y) = self.pointer.position.map_or((-1., -1.), |(x, y)| (x - bounds.x as f64, y - bounds.y as f64));
        let inside = bounds.contains(x, y);
        let modifiers = flags(self.pointer.modifiers);
        let browser = self.page == Some(Page::Browser) && !popup;
        let command = match event {
            WindowEvent::CursorLeft { .. } if self.pointer.buttons != 0 => return true,
            WindowEvent::CursorMoved { .. } | WindowEvent::CursorLeft { .. } => {
                if let Some(old) = self.pointer.inside
                    && old != id
                {
                    self.engine.send(old, Command::Move { x: -1., y: -1., modifiers });
                }
                if inside || self.pointer.inside == Some(id) || self.pointer.buttons != 0 {
                    self.engine.send(id, Command::Move { x, y, modifiers });
                }
                self.pointer.inside = inside.then_some(id);
                return inside || self.pointer.buttons != 0;
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let down = state.is_pressed();
                if down && inside && !popup && self.companion.is_some_and(|(other, _)| other == id) {
                    let Some((&key, _)) = self.guests.iter().find(|(_, guest)| guest.id == id) else {
                        return true;
                    };
                    self.browser.switch_tab(key);
                    self.drain_browser_commands();
                }
                if down && !inside {
                    self.invalidate_input();
                    if popup {
                        self.close_popup();
                    }
                    return popup;
                }
                let button = match button {
                    MouseButton::Left => 0,
                    MouseButton::Middle => 1,
                    MouseButton::Right => 2,
                    _ => return false,
                };
                let count = if down {
                    self.invalidate_input();
                    if browser && !self.focused {
                        self.browser.input(Input::Blur);
                    }
                    if !popup {
                        self.focus(true);
                    }
                    self.pointer.buttons |= 1 << button;
                    self.pointer.count(button, x, y, bounds.scale)
                } else if self.pointer.buttons & (1 << button) != 0 {
                    self.pointer.buttons &= !(1 << button);
                    self.pointer.last.as_ref().map_or(1, |last| last.count)
                } else {
                    return false;
                };
                Command::Button { x, y, button, down, count, modifiers }
            }
            WindowEvent::MouseWheel { delta, .. } if inside => {
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => {
                        (-*x as f64 * 48. * bounds.scale, -*y as f64 * 48. * bounds.scale)
                    }
                    MouseScrollDelta::PixelDelta(p) => (-p.x, -p.y),
                };
                Command::Scroll { x, y, dx, dy, modifiers }
            }
            WindowEvent::MouseWheel { .. } if popup => return true,
            WindowEvent::KeyboardInput { event, .. } if self.focused || popup => {
                let code = event.physical_key;
                let character = crate::shell::character(&event.logical_key, code);
                if let Some(cut) = clipboard_cut(modifiers, character, &event.logical_key) {
                    if event.state.is_pressed() && !event.repeat {
                        self.engine.send(id, Command::Copy { cut });
                    }
                    return true;
                }
                if shell_shortcut(self.page, modifiers, character) {
                    return false;
                }
                if browser
                    && let Some(nav) = match (modifiers, code) {
                        (1, PhysicalKey::Code(KeyCode::ArrowLeft)) => Some(Command::Back),
                        (1, PhysicalKey::Code(KeyCode::ArrowRight)) => Some(Command::Forward),
                        (0, PhysicalKey::Code(KeyCode::F5)) => Some(Command::Reload),
                        _ => None,
                    }
                {
                    if event.state.is_pressed() && !event.repeat {
                        self.invalidate_input();
                        self.engine.send(id, nav);
                    }
                    return true;
                }
                if !self.pointer.owns_key(code, event.state, event.repeat) {
                    return true;
                }
                if event.state.is_pressed()
                    && matches!(code, PhysicalKey::Code(KeyCode::Tab | KeyCode::Enter | KeyCode::Escape))
                {
                    self.invalidate_input();
                }
                key_command(event, modifiers)
            }
            WindowEvent::Ime(Ime::Commit(s)) if self.focused || popup => Command::Text(s.clone()),
            WindowEvent::Ime(_) if self.focused || popup => return true,
            _ => return false,
        };
        self.engine.send(id, command);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dismissal_does_not_forward_overlay_keys() {
        use ElementState::{Pressed, Released};
        let mut input = Pointer::default();
        let key = KeyCode::KeyK.into();
        assert!(input.owns_key(key, Pressed, false));
        assert!(input.owns_key(key, Pressed, true));
        input.reset();
        assert!(!input.owns_key(key, Pressed, true));
        assert!(!input.owns_key(key, Released, false));
        assert!(!input.owns_key(KeyCode::Escape.into(), Released, false));
        assert!(input.owns_key(key, Pressed, false));
        assert!(input.owns_key(key, Released, false));
    }

    #[test]
    fn browser_chrome_shortcuts_are_available_inside_tabs() {
        for key in ['d', '\t', ']', '9', 'w', 't'] {
            assert!(shell_shortcut(Some(Page::Browser), 2, Some(key)));
            assert!(!shell_shortcut(Some(Page::Browser), 0, Some(key)));
            assert!(!shell_shortcut(Some(Page::Code), 2, Some(key)));
        }
        assert!(shell_shortcut(Some(Page::Browser), 10, Some('t')));
        assert!(!shell_shortcut(Some(Page::Browser), 2, Some('c')));
        for key in ['+', '-', '0'] {
            assert!(shell_shortcut(Some(Page::Code), 2, Some(key)));
        }
    }

    #[test]
    fn clipboard_keys_leave_unmodified_and_altgr_edits_to_the_guest() {
        let insert = Key::Named(NamedKey::Insert);
        let delete = Key::Named(NamedKey::Delete);
        assert_eq!(clipboard_cut(2, None, &insert), Some(false));
        assert_eq!(clipboard_cut(8, None, &delete), Some(true));
        assert_eq!(clipboard_cut(0, None, &delete), None);
        assert_eq!(clipboard_cut(3, Some('c'), &Key::Character("c".into())), None);
        for (ch, cut) in [('c', false), ('x', true)] {
            assert_eq!(clipboard_cut(2, Some(ch), &Key::Character(ch.to_string().into())), Some(cut));
        }
    }

    #[test]
    fn side_buttons_stay_in_the_guest_and_navigate_only_on_press() {
        let mut host = Host::new(std::env::temp_dir(), || {});
        host.window_event(&WindowEvent::Focused(true));
        let device_id = winit::event::DeviceId::dummy();
        for page in [Page::Code, Page::Browser] {
            host.page = Some(page);
            for button in [MouseButton::Back, MouseButton::Forward] {
                let event = |state| WindowEvent::MouseInput { device_id, state, button };
                host.visible = None;
                assert!(host.window_event(&event(ElementState::Pressed)));
                host.visible = Some((1, Bounds { x: 220, y: 0, width: 800, height: 600, scale: 1. }));
                for x in [20., 520.] {
                    host.pointer.position = Some((x, 100.));
                    let epoch = host.input_epoch;
                    assert!(host.window_event(&event(ElementState::Pressed)));
                    assert!(host.window_event(&event(ElementState::Released)));
                    assert_eq!(host.input_epoch, epoch + 1);
                }
                host.window_event(&WindowEvent::Focused(false));
                let epoch = host.input_epoch;
                assert!(host.window_event(&event(ElementState::Pressed)));
                assert_eq!(host.input_epoch, epoch);
                host.window_event(&WindowEvent::Focused(true));
            }
        }
    }

    #[test]
    fn hover_reaches_an_inactive_window_and_a_drag_keeps_its_position_outside() {
        use winit::event::DeviceId;
        let mut host = Host::new(std::env::temp_dir(), || {});
        host.page = Some(Page::Code);
        host.visible = Some((1, Bounds { x: 10, y: 10, width: 100, height: 80, scale: 1. }));
        host.cursors.insert(1, CursorIcon::Text);
        // Another page's later report leaves this page its cursor.
        host.cursors.insert(2, CursorIcon::Pointer);
        let device_id = DeviceId::dummy();
        let at = |x: f64, y: f64| WindowEvent::CursorMoved { device_id, position: (x, y).into() };
        let left = |state| WindowEvent::MouseInput { device_id, state, button: MouseButton::Left };
        host.window_event(&WindowEvent::Focused(false));
        assert!(host.window_event(&at(20., 20.)));
        assert_eq!(host.cursor(), Some(CursorIcon::Text));
        assert!(!host.window_event(&left(ElementState::Pressed)));
        host.window_event(&WindowEvent::Focused(true));
        assert!(host.window_event(&left(ElementState::Pressed)));
        assert!(host.window_event(&at(300., 20.)));
        assert_eq!(host.cursor(), None);
        assert!(host.window_event(&WindowEvent::CursorLeft { device_id }));
        assert_eq!(host.pointer.position, Some((300., 20.)));
        assert!(host.window_event(&left(ElementState::Released)));
        assert!(!host.window_event(&WindowEvent::CursorLeft { device_id }));
        assert_eq!(host.pointer.position, None);
    }

    #[test]
    fn code_and_browser_route_hover_capture_and_keyboard_independently() {
        use crate::shell::route::Page as Route;
        use winit::event::DeviceId;
        let mut host = Host::new(std::env::temp_dir(), || {});
        host.page = Some(Page::Code);
        let scale = 4. / 3.;
        let left = Bounds::new(Area { x: 220, y: 0, w: 1176, h: 1080 }, scale).unwrap();
        let right = Bounds::new(Area { x: 1404, y: 36, w: 1176, h: 1044 }, scale).unwrap();
        host.visible = Some((11, left));
        host.companion = Some((12, right));
        let at = |x, y| WindowEvent::CursorMoved { device_id: DeviceId::dummy(), position: (x, y).into() };
        let click = |state| WindowEvent::MouseInput { device_id: DeviceId::dummy(), button: MouseButton::Left, state };
        assert!(host.window_event(&at(600., 300.)));
        assert!(host.window_event(&click(ElementState::Pressed)));
        assert!(host.window_event(&at(2100., 300.)));
        assert_eq!(host.pointer_surface().unwrap().0, 11);
        assert!(host.window_event(&click(ElementState::Released)));
        assert_eq!(host.pointer_surface().unwrap().0, 12);
        assert_eq!(host.input_surface().unwrap().0, 11);
        let epoch = host.paste_target().unwrap();
        host.pane_focus(Route::Browser, false);
        assert_eq!(host.input_surface().unwrap().0, 12);
        assert_ne!(host.paste_target(), Some(epoch));
        assert!(host.window_event(&click(ElementState::Pressed)));
        assert!(host.window_event(&click(ElementState::Released)));
        assert!(!host.window_event(&at(1867., 300.)));
        assert!(!host.window_event(&at(2100., 30.)));
        host.pane_focus(Route::Code, false);
        assert_eq!(host.input_surface().unwrap().0, 11);
    }

    #[test]
    fn pointer_and_blit_share_fractional_pixel_edges() {
        let b = Bounds::new(Area { x: 7, y: 14, w: 31, h: 57 }, 1.5).unwrap();
        assert_eq!((b.x, b.y, b.width, b.height), (11, 21, 46, 86));
        assert!(!b.contains(-0.1, 0.));
        assert!(b.contains(45.9, 85.9));
        assert!(!b.contains(46., 85.9));
        assert_eq!(flags(ModifiersState::CONTROL | ModifiersState::SHIFT), 10);
    }
}
