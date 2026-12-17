use crate::paint::{Canvas, EDGE, PANEL, WHITE};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use winit::{
    dpi::PhysicalSize,
    keyboard::{Key, KeyCode, ModifiersState, PhysicalKey},
};

const STEPS: [u16; 9] = [67, 75, 80, 90, 100, 110, 125, 150, 175];

pub struct Zoom {
    path: PathBuf,
    saved: u16,
    pub until: Option<Instant>,
}

pub fn shortcut(key: &Key, physical: PhysicalKey, mods: ModifiersState) -> Option<char> {
    if !(mods.control_key() || mods.super_key()) || mods.alt_key() {
        return None;
    }
    if let Key::Character(s) = key {
        match s.as_str() {
            "+" | "=" => return Some('+'),
            "-" | "−" => return Some('-'),
            "0" => return Some('0'),
            _ => {}
        }
    }
    match physical {
        PhysicalKey::Code(KeyCode::Equal | KeyCode::NumpadAdd | KeyCode::NumpadEqual) => Some('+'),
        PhysicalKey::Code(KeyCode::Minus | KeyCode::NumpadSubtract) => Some('-'),
        PhysicalKey::Code(KeyCode::Digit0 | KeyCode::Numpad0) => Some('0'),
        _ => None,
    }
}

impl Zoom {
    pub fn load(root: &Path) -> Self {
        let path = root.join("zoom");
        let saved = fs::read_to_string(&path)
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .filter(|n| STEPS.contains(n))
            .unwrap_or(100);
        Self { path, saved, until: None }
    }

    // Clamp only the displayed zoom when a smaller window cannot fit
    // the minimum layout. Restore the preference as the window grows.
    pub fn limit(size: PhysicalSize<u32>, dpi: f64) -> u16 {
        let size = size.to_logical::<f64>(dpi);
        let limit = ((size.width / 340.).min(size.height / 280.) * 100.).floor() as u16;
        STEPS.into_iter().rev().find(|&p| p <= limit).unwrap_or(STEPS[0])
    }

    pub fn percent(&self, size: PhysicalSize<u32>, dpi: f64) -> u16 {
        self.saved.min(Self::limit(size, dpi))
    }

    pub fn scale(&self, size: PhysicalSize<u32>, dpi: f64) -> f64 {
        dpi * f64::from(self.percent(size, dpi)) / 100.
    }

    pub fn change(&mut self, ch: char, size: PhysicalSize<u32>, dpi: f64) -> bool {
        let limit = Self::limit(size, dpi);
        let current = self.saved.min(limit);
        let next = match ch {
            '+' => STEPS.into_iter().find(|&n| n > current && n <= limit).unwrap_or(current),
            '-' => STEPS.into_iter().rev().find(|&n| n < current).unwrap_or(current),
            _ => 100,
        };
        if self.saved != next && (next != current || ch == '0') {
            let tmp = self.path.with_extension(std::process::id().to_string());
            if fs::write(&tmp, next.to_string()).and_then(|()| fs::rename(tmp, &self.path)).is_err() {
                return false;
            }
            self.saved = next;
        }
        self.until = Some(Instant::now() + Duration::from_millis(900));
        true
    }

    pub fn draw(&self, canvas: &mut Canvas, size: PhysicalSize<u32>, dpi: f64) {
        if self.until.is_some() {
            let text = format!("{}%", self.percent(size, dpi));
            let width = canvas.measure(13, &text);
            let x = canvas.width() - width - 34;
            canvas.rounded(x, 12, width + 22, 28, 7, EDGE);
            canvas.rounded(x + 1, 13, width + 20, 26, 6, PANEL);
            canvas.text(x + 11, 31, 13, WHITE, &text, width + 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_and_keypad_zoom() {
        use KeyCode::*;
        let ctrl = ModifiersState::CONTROL;
        for (text, code, expected) in [
            ("+", BracketRight, '+'),
            ("=", Equal, '+'),
            ("", NumpadAdd, '+'),
            ("-", Slash, '-'),
            ("", NumpadSubtract, '-'),
            ("à", Digit0, '0'),
            ("0", Numpad0, '0'),
        ] {
            let key = Key::Character(text.into());
            assert_eq!(shortcut(&key, code.into(), ctrl), Some(expected));
            assert_eq!(shortcut(&key, code.into(), ctrl | ModifiersState::ALT), None);
            assert_eq!(shortcut(&key, code.into(), ModifiersState::empty()), None);
        }
    }

    #[test]
    fn dpi_fit_and_manual_preference_survive_resize() {
        let mut zoom = Zoom { path: PathBuf::new(), saved: 100, until: None };
        let laptop = PhysicalSize::new(1230, 704);
        assert_eq!(zoom.percent(laptop, 1.375), 100);
        assert_eq!(zoom.percent(laptop, 1.), 100);
        zoom.saved = 175;
        assert_eq!(zoom.percent(laptop, 1.375), 175);
        assert_eq!(zoom.percent(PhysicalSize::new(340, 280), 1.), 100);
        assert_eq!(zoom.percent(PhysicalSize::new(510, 420), 1.), 150);
        assert_eq!(zoom.percent(PhysicalSize::new(2560, 1600), 1.375), 175);
    }
}
