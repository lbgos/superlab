//! Pointer, wheel and keyboard input for a page target. Chromium answers a mouse event once
//! the renderer has taken it, at its next frame. At most one move and one wheel event wait for
//! that answer: a newer move replaces the pending one and wheel deltas add up. Every other input
//! event first sends what is pending, so presses, releases and keys keep the user's order.
//! A page that loses focus or its view is told of the release of every button and key it holds.
use super::{Command, Result, cdp::Browser, page::Page};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

// An answer normally takes one frame, longer while the renderer is busy. After this, the pending
// event goes out anyway, so an answer that never comes cannot hold the pointer back.
const ANSWER: Duration = Duration::from_millis(250);

type Flight = Option<(u64, Instant)>;

fn due(flight: Flight) -> bool {
    flight.is_none_or(|(_, sent)| sent.elapsed() >= ANSWER)
}

#[derive(Clone, Copy, Default)]
struct Wheel {
    x: f64,
    y: f64,
    dx: f64,
    dy: f64,
    modifiers: u8,
}

/// CDP names and button masks, in the order of Command::Button.
const BUTTONS: [(&str, u8); 3] = [("left", 1), ("middle", 4), ("right", 2)];

/// The button a move is made with. Blink selects text, drags a scrollbar or starts a drag only
/// for a move that names its button. The held mask alone reads as a hover.
fn dragging(buttons: u8) -> &'static str {
    BUTTONS.iter().find(|(_, mask)| buttons & mask != 0).map_or("none", |(name, _)| name)
}

#[derive(Default)]
pub(super) struct Pointer {
    /// Pressed buttons as a CDP mask.
    buttons: u8,
    /// Where the page last saw the pointer.
    at: (f64, f64),
    moving: Flight,
    wheeling: Flight,
    next_move: Option<(f64, f64, u8)>,
    next_wheel: Option<Wheel>,
    /// Keys the page holds, as CDP key and code, in the order pressed.
    keys: Vec<(String, String)>,
    // Dispatch times while tracing, for the reply latency and queue depth.
    sent: Vec<(u64, &'static str, Instant)>,
}

impl Pointer {
    /// A hidden page has no pointer. Answers still due for it are ignored.
    pub fn hide(&mut self) {
        *self = Self { sent: std::mem::take(&mut self.sent), ..Self::default() };
    }

    /// When a pending move or wheel event goes out without an answer to the one in flight.
    pub fn deadline(&self) -> Option<Instant> {
        let at = |flight: Flight, pending: bool| flight.filter(|_| pending).map(|(_, sent)| sent + ANSWER);
        at(self.moving, self.next_move.is_some()).into_iter().chain(at(self.wheeling, self.next_wheel.is_some())).min()
    }

    /// Whether the page gets this key event. A release reaches it once, for a press it holds.
    fn key(&mut self, key: &str, code: &str, down: bool) -> bool {
        // A key without a code cannot be told from another one.
        if code.is_empty() {
            return true;
        }
        match (down, self.keys.iter().position(|(_, held)| held == code)) {
            (true, None) => self.keys.push((key.into(), code.into())),
            (false, Some(held)) => {
                self.keys.remove(held);
            }
            (false, None) => return false,
            (true, Some(_)) => {}
        }
        true
    }

    /// The newest held key and the modifiers still down once it is up.
    fn release_key(&mut self) -> Option<(String, String, u8)> {
        let (key, code) = self.keys.pop()?;
        let modifier = |key: &str| match key {
            "Alt" => 1,
            "Control" => 2,
            "Meta" => 4,
            "Shift" => 8,
            _ => 0,
        };
        Some((key, code, self.keys.iter().fold(0, |held, (key, _)| held | modifier(key))))
    }

    fn wheel(&mut self, wheel: Wheel) {
        let next = self.next_wheel.get_or_insert(Wheel { dx: 0., dy: 0., ..wheel });
        *next = Wheel { dx: next.dx + wheel.dx, dy: next.dy + wheel.dy, ..wheel };
    }

    /// Whether the pending wheel event was scrolled with other modifiers. That is another
    /// gesture, such as a zoom, and takes none of this distance.
    fn other_wheel(&self, modifiers: u8) -> bool {
        self.next_wheel.is_some_and(|wheel| wheel.modifiers != modifiers)
    }
}

impl Page {
    pub(super) fn input(&mut self, browser: &mut Browser, cmd: Command) -> Result<()> {
        match cmd {
            Command::Move { x, y, modifiers } => {
                self.pointer.next_move = Some((x, y, modifiers));
                if due(self.pointer.moving) {
                    self.send_move(browser)?;
                }
            }
            Command::Scroll { x, y, dx, dy, modifiers } => {
                if self.pointer.other_wheel(modifiers) {
                    self.send_wheel(browser)?;
                }
                self.pointer.wheel(Wheel { x, y, dx, dy, modifiers });
                if due(self.pointer.wheeling) {
                    self.flush(browser)?;
                }
            }
            Command::Button { x, y, button, down, count, modifiers } => {
                let Some(&(button, mask)) = BUTTONS.get(usize::from(button)) else { return Ok(()) };
                self.flush(browser)?;
                self.pointer.at = (x, y);
                if down {
                    self.pointer.buttons |= mask;
                } else {
                    self.pointer.buttons &= !mask;
                }
                let id = browser.send(
                    &self.session,
                    "Input.dispatchMouseEvent",
                    json!({"type":if down {"mousePressed"} else {"mouseReleased"}, "x":x, "y":y, "button":button,
                        "buttons":self.pointer.buttons, "clickCount":count, "modifiers":modifiers}),
                )?;
                self.sent(id, "button");
            }
            Command::Text(text) => {
                self.flush(browser)?;
                let id = browser.send(&self.session, "Input.insertText", json!({"text":text}))?;
                self.sent(id, "text");
            }
            Command::Key { key, code, text, down, repeat, modifiers } => {
                if !self.pointer.key(&key, &code, down) {
                    return Ok(());
                }
                self.flush(browser)?;
                let text = key_text(&key, text, down, modifiers);
                let kind = match (down, text.is_empty()) {
                    (false, _) => "keyUp",
                    (true, true) => "rawKeyDown",
                    (true, false) => "keyDown",
                };
                let id = browser.send(
                    &self.session,
                    "Input.dispatchKeyEvent",
                    json!({"type":kind, "key":key, "code":code, "text":text, "autoRepeat":repeat,
                        "modifiers":modifiers, "windowsVirtualKeyCode":virtual_key(&key, &code)}),
                )?;
                self.sent(id, "key");
            }
            _ => {}
        }
        Ok(())
    }

    /// Sends the pending move and wheel ahead of other input, even while earlier ones are in flight.
    fn flush(&mut self, browser: &mut Browser) -> Result<()> {
        self.send_move(browser)?;
        self.send_wheel(browser)
    }

    /// Releases the buttons and keys the page still holds, the buttons where it last saw the
    /// pointer. A page that loses focus or its view gets no release from the user and would keep
    /// dragging, selecting or waiting on a modifier. These are the releases the user's own would
    /// have been, so a click under way completes.
    pub(super) fn release_held(&mut self, browser: &mut Browser) -> Result<()> {
        if self.pointer.buttons != 0 {
            self.flush(browser)?;
        }
        let (x, y) = self.pointer.at;
        for (button, mask) in BUTTONS {
            if self.pointer.buttons & mask != 0 {
                self.pointer.buttons &= !mask;
                let id = browser.send(
                    &self.session,
                    "Input.dispatchMouseEvent",
                    json!({"type":"mouseReleased", "x":x, "y":y, "button":button,
                        "buttons":self.pointer.buttons, "clickCount":1, "modifiers":0}),
                )?;
                self.sent(id, "button");
            }
        }
        while let Some((key, code, modifiers)) = self.pointer.release_key() {
            let id = browser.send(
                &self.session,
                "Input.dispatchKeyEvent",
                json!({"type":"keyUp", "key":key, "code":code, "modifiers":modifiers,
                    "windowsVirtualKeyCode":virtual_key(&key, &code)}),
            )?;
            self.sent(id, "key");
        }
        Ok(())
    }

    /// Sends pending pointer input whose predecessor has gone unanswered too long.
    pub(super) fn expire_input(&mut self, browser: &mut Browser) -> Result<()> {
        if due(self.pointer.moving) {
            self.send_move(browser)?;
        }
        if due(self.pointer.wheeling) {
            self.send_wheel(browser)?;
        }
        Ok(())
    }

    fn send_move(&mut self, browser: &mut Browser) -> Result<()> {
        let Some((x, y, modifiers)) = self.pointer.next_move.take() else { return Ok(()) };
        let id = browser.send(
            &self.session,
            "Input.dispatchMouseEvent",
            json!({"type":"mouseMoved", "x":x, "y":y, "button":dragging(self.pointer.buttons),
                "buttons":self.pointer.buttons, "modifiers":modifiers}),
        )?;
        self.pointer.at = (x, y);
        self.pointer.moving = Some((id, Instant::now()));
        self.sent(id, "move");
        Ok(())
    }

    fn send_wheel(&mut self, browser: &mut Browser) -> Result<()> {
        let Some(Wheel { x, y, dx, dy, modifiers }) = self.pointer.next_wheel.take() else { return Ok(()) };
        let scale = self.scale();
        let id = browser.send(
            &self.session,
            "Input.dispatchMouseEvent",
            json!({"type":"mouseWheel", "x":x, "y":y, "deltaX":dx / scale, "deltaY":dy / scale, "modifiers":modifiers}),
        )?;
        self.pointer.wheeling = Some((id, Instant::now()));
        self.sent(id, "wheel");
        Ok(())
    }

    fn sent(&mut self, id: u64, kind: &'static str) {
        if crate::trace::on() {
            let sent = &mut self.pointer.sent;
            if sent.len() == 256 {
                sent.remove(0);
            }
            sent.push((id, kind, Instant::now()));
        }
    }

    /// Returns true for an answer to pointer or keyboard input, and sends what waited for it.
    pub(super) fn input_reply(&mut self, browser: &mut Browser, id: u64, packet: &Value) -> Result<bool> {
        let sent = &mut self.pointer.sent;
        let traced = sent.iter().position(|(sent, ..)| *sent == id).map(|i| sent.remove(i));
        if let Some((_, kind, at)) = traced {
            let ms = at.elapsed().as_secs_f64() * 1e3;
            let error = if packet.get("error").is_some() { " error" } else { "" };
            trace!("input {} {kind} {ms:.1}ms waiting {}{error}", self.id, sent.len());
        }
        if self.pointer.moving.is_some_and(|(moving, _)| moving == id) {
            self.pointer.moving = None;
            self.send_move(browser)?;
        } else if self.pointer.wheeling.is_some_and(|(wheeling, _)| wheeling == id) {
            self.pointer.wheeling = None;
            self.send_wheel(browser)?;
        } else {
            return Ok(traced.is_some());
        }
        Ok(true)
    }
}

// Like Chromium, only printable text and Enter produce a keypress. Control and command
// shortcuts never insert text.
fn key_text(key: &str, text: String, down: bool, modifiers: u8) -> String {
    if !down || modifiers & 6 != 0 {
        String::new()
    } else if key == "Enter" {
        "\r".into()
    } else if text.chars().any(char::is_control) {
        String::new()
    } else {
        text
    }
}

// Windows virtual key codes, which Blink uses for key commands. Letters and digits follow the
// active layout, like Chromium on Linux, so Ctrl+Z undoes on QWERTZ. Other layouts and printable
// symbols follow the physical key. Symbol bytes would collide with Delete, Insert or the arrows.
pub(super) fn virtual_key(key: &str, code: &str) -> u8 {
    if let [byte] = key.as_bytes()
        && byte.is_ascii_alphanumeric()
        && !code.starts_with("Numpad")
    {
        return byte.to_ascii_uppercase();
    }
    if let Some(s) = code.strip_prefix("Key").or_else(|| code.strip_prefix("Digit"))
        && s.len() == 1
    {
        return s.as_bytes()[0];
    }
    if let Some(n) = code.strip_prefix('F').and_then(|s| s.parse::<u8>().ok()).filter(|n| (1..=24).contains(n)) {
        return n + 111;
    }
    if let Some(n) = code.strip_prefix("Numpad").and_then(|s| s.parse::<u8>().ok()).filter(|n| *n <= 9) {
        return 96 + n;
    }
    match code {
        "Semicolon" => return 186,
        "Equal" => return 187,
        "Comma" => return 188,
        "Minus" => return 189,
        "Period" => return 190,
        "Slash" => return 191,
        "Backquote" => return 192,
        "BracketLeft" => return 219,
        "Backslash" | "IntlBackslash" => return 220,
        "BracketRight" => return 221,
        "Quote" => return 222,
        "NumpadMultiply" => return 106,
        "NumpadAdd" => return 107,
        "NumpadSubtract" => return 109,
        "NumpadDecimal" => return 110,
        "NumpadDivide" => return 111,
        "NumpadEnter" => return 13,
        _ => {}
    }
    match key {
        "Backspace" => 8,
        "Tab" => 9,
        "Enter" => 13,
        "Shift" => 16,
        "Control" => 17,
        "Alt" => 18,
        "Escape" => 27,
        " " => 32,
        "PageUp" => 33,
        "PageDown" => 34,
        "End" => 35,
        "Home" => 36,
        "ArrowLeft" => 37,
        "ArrowUp" => 38,
        "ArrowRight" => 39,
        "ArrowDown" => 40,
        "Insert" => 45,
        "Delete" => 46,
        "Meta" => 91,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_follow_the_layout_and_other_keys_the_physical_key() {
        // QWERTZ: the key labelled Z sits where QWERTY has Y.
        assert_eq!(virtual_key("z", "KeyY"), b'Z');
        assert_eq!(virtual_key("Z", "KeyY"), b'Z');
        // Cyrillic letters and AZERTY's unshifted digit row fall back to the physical key.
        assert_eq!(virtual_key("я", "KeyZ"), b'Z');
        assert_eq!(virtual_key("&", "Digit1"), b'1');
        assert_eq!(virtual_key("1", "Numpad1"), 97);
        assert_eq!(virtual_key("Dead", "Quote"), 222);
        assert_eq!(virtual_key("Enter", "NumpadEnter"), 13);
    }

    #[test]
    fn a_move_names_the_held_button_and_a_hover_names_none() {
        assert_eq!(dragging(0), "none");
        for (name, mask) in BUTTONS {
            assert_eq!(dragging(mask), name);
        }
        // Left leads while several are held: it is the one that selects.
        assert_eq!(dragging(1 | 2 | 4), "left");
        assert_eq!(dragging(2 | 4), "middle");
    }

    #[test]
    fn held_keys_are_released_newest_first_and_a_release_reaches_the_page_once() {
        let mut input = Pointer::default();
        for (key, code) in [("Control", "ControlLeft"), ("Shift", "ShiftLeft"), ("K", "KeyK")] {
            assert!(input.key(key, code, true));
        }
        // A repeat holds nothing more, and the user's own release leaves nothing to make up.
        assert!(input.key("K", "KeyK", true));
        assert!(input.key("k", "KeyK", false));
        assert!(input.key("Alt", "AltLeft", true));
        assert_eq!(input.release_key(), Some(("Alt".into(), "AltLeft".into(), 10)));
        assert_eq!(input.release_key(), Some(("Shift".into(), "ShiftLeft".into(), 2)));
        assert_eq!(input.release_key(), Some(("Control".into(), "ControlLeft".into(), 0)));
        assert_eq!(input.release_key(), None);
        // The user lets go afterwards: the page has had those releases.
        for code in ["AltLeft", "ShiftLeft", "ControlLeft", "KeyK"] {
            assert!(!input.key("", code, false));
        }
        assert!(input.key("Unidentified", "", false));
    }

    #[test]
    fn only_printable_text_and_enter_type() {
        assert_eq!(key_text("a", "a".into(), true, 8), "a");
        assert_eq!(key_text("é", "é".into(), true, 0), "é");
        assert_eq!(key_text("Enter", "\r".into(), true, 8), "\r");
        for (key, text) in [("Tab", "\t"), ("Escape", "\u{1b}"), ("Backspace", "\u{8}"), ("Delete", "\u{7f}")] {
            assert_eq!(key_text(key, text.into(), true, 0), "");
        }
        assert_eq!(key_text("a", "a".into(), true, 2), "");
        assert_eq!(key_text("a", "a".into(), false, 0), "");
    }

    #[test]
    fn wheel_distance_adds_up_only_under_the_same_modifiers() {
        let mut pointer = Pointer::default();
        let wheel = |dy, modifiers| Wheel { x: 1., y: 2., dx: 0., dy, modifiers };
        assert!(!pointer.other_wheel(2));
        pointer.wheel(wheel(10., 0));
        assert!(!pointer.other_wheel(0));
        pointer.wheel(wheel(5., 0));
        assert_eq!(pointer.next_wheel.unwrap().dy, 15.);
        assert!(pointer.other_wheel(2));
    }

    #[test]
    fn only_pending_input_behind_an_unanswered_event_has_a_deadline() {
        let mut pointer = Pointer::default();
        assert_eq!(pointer.deadline(), None);
        let sent = Instant::now() - Duration::from_millis(100);
        pointer.moving = Some((7, sent));
        assert_eq!(pointer.deadline(), None);
        assert!(!due(pointer.moving));
        pointer.next_move = Some((1., 2., 0));
        assert_eq!(pointer.deadline(), Some(sent + ANSWER));
        pointer.moving = Some((7, sent - ANSWER));
        assert!(due(pointer.moving));
    }

    #[test]
    fn wheel_deltas_add_up_at_the_newest_position() {
        let mut pointer = Pointer::default();
        pointer.wheel(Wheel { x: 1., y: 2., dx: 0., dy: 48., modifiers: 0 });
        pointer.wheel(Wheel { x: 3., y: 4., dx: -5., dy: 48., modifiers: 0 });
        let wheel = pointer.next_wheel.unwrap();
        assert_eq!((wheel.x, wheel.y, wheel.dx, wheel.dy), (3., 4., -5., 96.));
    }
}
