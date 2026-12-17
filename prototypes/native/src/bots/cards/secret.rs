use super::*;

pub(super) fn parse(body: &Value, bot: &str) -> Vec<Card> {
    let mut rows: Vec<_> = owned(&body["secrets"], bot).filter(|s| s["savedAt"].is_null()).collect();
    rows.sort_by_key(|s| s["kind"] == "password");
    let mut groups = std::collections::HashSet::new();
    rows.iter()
        .copied()
        .filter_map(|s| {
            let group = s["request"].as_str().filter(|s| !s.is_empty());
            // One live input at a time. Saving the username reveals the password on the next read.
            if let Some(group) = group
                && !groups.insert(group)
            {
                return None;
            }
            let field = match s["kind"].as_str() {
                Some("username") => "Sign-in name",
                Some("code") => "One-time code",
                Some("password") => "Password",
                _ => "Secret",
            };
            let site = s["site"].as_str().unwrap_or("Shell");
            let mut card = Card::new("secrets", s, format!("{} · {site}", s["label"].as_str()?))?;
            card.note(&s["reason"]);
            card.field = Some(field);
            card.buttons.push(("Save", Op::Save));
            if let Some(group) = group {
                card.grouped = rows
                    .iter()
                    .filter(|v| v["request"] == group && v["id"] != card.id)
                    .filter_map(|v| v["id"].as_str().map(str::to_owned))
                    .collect();
                card.buttons.push(("Sign in", Op::Page));
            }
            card.buttons.push(("Dismiss", Op::Remove));
            Some(card)
        })
        .collect()
}

// Never hand clear text to the notes editor, its selection/clipboard, or the font cache.
#[derive(Default)]
pub(super) struct Masked {
    value: String,
    selected: bool,
}
impl Masked {
    pub fn input(&mut self, event: Input) {
        match event {
            Input::Text(text) if !text.chars().any(char::is_control) => {
                if self.selected {
                    self.value.clear();
                }
                self.selected = false;
                if self.value.chars().count() + text.chars().count() <= 4096 {
                    self.value.push_str(&text);
                } else {
                    self.value.clear();
                }
            }
            Input::Shortcut('a' | 'A') => self.selected = true,
            Input::Backspace | Input::Delete if self.selected => {
                self.value.clear();
                self.selected = false;
            }
            Input::Backspace => {
                self.value.pop();
            }
            _ => (),
        }
    }
    pub fn ready(&self) -> bool {
        (3..=4096).contains(&self.value.chars().count())
    }
    pub fn take(&mut self) -> Value {
        self.selected = false;
        Value::String(std::mem::take(&mut self.value))
    }
    pub fn draw(&self, c: &mut Canvas, a: Area, hint: &str, focused: bool) {
        c.rounded(a.x, a.y, a.w, a.h, 5, PANEL);
        c.outline(a, 5, if focused { MINT } else { EDGE });
        let x = a.x + 10;
        if !focused || self.value.is_empty() {
            c.text(x, a.y + 20, 13, DIM, hint, a.w - 18);
        } else {
            let width = c.measure(12, hint);
            if a.w > width + 106 {
                c.text(a.x + a.w - width - 10, a.y + 19, 12, DIM, hint, width + 1);
            }
            // Constant width also hides the length from screenshots.
            for i in 0..8 {
                c.circle(x + 3 + i * 9, a.y + 15, 2.5, if self.selected { MINT } else { WHITE });
            }
        }
    }
}
