//! Render the printable part of a build transcript before looking for credentials.
use std::borrow::Cow;

pub(super) fn clean(text: &str) -> Cow<'_, str> {
    if !text.contains(['\x1b', '\u{9b}', '\u{9d}', '\r', '\x08']) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let control = match c {
            '\x1b' => chars.next(),
            '\u{9b}' => Some('['),
            '\u{9d}' => Some(']'),
            '\n' => {
                out.push(c);
                continue;
            }
            '\r' => {
                // Retain the boundary until screening so a repaint cannot
                // separate a credential from its prefix.
                if chars.peek() != Some(&'\n') && chars.peek().is_some() {
                    out.push(c);
                }
                continue;
            }
            _ => {
                out.push(c);
                continue;
            }
        };
        match control {
            Some('[') => {
                // CSI ends with one final byte, including colour resets and erase commands.
                while let Some(c) = chars.next_if(|c| *c != '\n') {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                // OSC includes hyperlink destinations and titles. BEL and ST both terminate it.
                while let Some(c) = chars.next() {
                    if matches!(c, '\x07' | '\u{9c}') || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    Cow::Owned(out)
}
