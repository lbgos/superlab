use crate::{
    hub,
    paint::{BG, BODY, Canvas, DIM, EDGE, MINT, PANEL, SUB, TextStyle, WARN, WHITE, baseline, mix},
    ui::{Area, Effect, Input, Screen},
};
use serde_json::{Value, json};

const LOGIN: &str = "/api/auth/login";
const REAUTH: &str = "/api/auth/reauth";
const ORIGIN_ERROR: &str = "Use an HTTPS hub or HTTP loopback IP.";
const EXPIRED: &str = "Session expired. Sign in again.";

pub struct Login {
    origin: Option<String>,
    token: String,
    cursor: usize,
    selected: bool,
    focused: bool,
    pending: bool,
    reauth: bool,
    error: &'static str,
    input: Area,
    button: Area,
}

impl Default for Login {
    fn default() -> Self {
        Self::new(String::new())
    }
}

impl Login {
    pub fn new(base: String) -> Self {
        let origin = hub::origin(&base);
        let empty = Area { x: 0, y: 0, w: 0, h: 0 };
        Self {
            error: if origin.is_none() { ORIGIN_ERROR } else { "" },
            focused: origin.is_some(),
            origin,
            token: String::new(),
            cursor: 0,
            selected: false,
            reauth: false,
            pending: false,
            input: empty,
            button: empty,
        }
    }

    pub fn change_hub(&self) -> Option<Area> {
        let field = self.input;
        (!self.pending && !self.reauth && field.w > 0).then_some(Area {
            x: field.x + field.w - 90,
            y: field.y - 31,
            w: 90,
            h: 28,
        })
    }

    fn focus(&mut self, focused: bool) -> Vec<Effect> {
        self.focused = focused && !self.pending && self.origin.is_some();
        self.selected = false;
        vec![Effect::Focus(self.focused), Effect::Redraw]
    }

    fn reset(&mut self) {
        self.token.clear();
        self.cursor = 0;
        self.selected = false;
    }

    fn submit(&mut self) -> Vec<Effect> {
        let Some(origin) = &self.origin else { return vec![] };
        if self.pending {
            return vec![];
        }
        if self.token.is_empty() {
            self.error = "Enter the admin token.";
            return self.focus(true);
        }
        let token = std::mem::take(&mut self.token);
        let post = if self.reauth {
            Effect::Post(REAUTH.into(), json!({ "token": token }))
        } else {
            Effect::Post(LOGIN.into(), json!({ "token": token, "origin": origin }))
        };
        self.cursor = 0;
        self.pending = true;
        self.error = "";
        let mut effects = self.focus(false);
        effects.push(post);
        effects
    }
}

pub(crate) fn form(
    c: &mut Canvas,
    area: Area,
    origin: &str,
    label: &str,
    action: &str,
    focused: bool,
    enabled: bool,
) -> (Area, Area) {
    c.modal();
    if area.w == c.width() && area.h == c.height() {
        c.rect(area.x, area.y, area.w, area.h, BG);
    }
    let w = (area.w - 48).clamp(32, 352);
    let x = area.x + (area.w - w) / 2;
    let y = area.y + (area.h - 218) / 2;
    // Same three slanted bars as the rail mark, sized for the display face.
    for (row, offset) in [6, 4, 0].into_iter().enumerate() {
        for j in 0..6 {
            c.rect(x + 5 + offset - j, y + row as i32 * 11 + j, 24, 1, MINT);
        }
    }
    crate::shell::header::display(c, x + 46, y + 25, 32, WHITE, "Superlab");
    c.text(x, y + 55, 14, DIM, origin, w);
    let field = Area { x, y: y + 105, w, h: if origin.is_empty() { 32 } else { 40 } };
    c.text(x, field.y - 10, 14, SUB, label, w);
    let button = Area { y: field.y + field.h + 12, ..field };
    c.rounded(x, field.y, w, field.h, 6, if focused { MINT } else { EDGE });
    c.rounded(x + 1, field.y + 1, w - 2, field.h - 2, 5, PANEL);
    c.rounded(x, button.y, w, button.h, 6, if enabled { MINT } else { EDGE });
    if enabled {
        c.control(field, 6);
        c.control(button, 6);
    }
    let font = (14, TextStyle::Strong);
    let left = x + (w - c.fit_text(font, action, w).1) / 2;
    c.styled_text(left, baseline(button.y, button.h, 14), font, if enabled { BG } else { SUB }, action, w);
    (field, button)
}

impl Screen for Login {
    fn enter(&mut self, query: &str) -> Vec<Effect> {
        if !self.pending && self.origin.is_some() {
            self.reauth = query == "reauth";
            self.error = if query == "expired" { EXPIRED } else { "" };
        }
        self.focus(true)
    }

    fn update(&mut self, path: &str, status: u16, body: Value) -> Vec<Effect> {
        if self.origin.is_none() {
            return vec![];
        }
        if status == 401 && path != LOGIN {
            self.reauth = false;
            self.error = EXPIRED;
        } else if status == 403 && body["error"] == "re-authentication required" {
            self.reauth = true;
            self.error = "";
        } else if matches!(path, LOGIN | REAUTH) {
            self.error = match status {
                200..=299 => "",
                0 => "Could not reach the hub. Try again.",
                401 => "Token rejected.",
                403 if path == REAUTH => "Token rejected.",
                403 => "The hub rejected this origin.",
                _ => "Could not sign in. Try again.",
            };
        } else {
            return vec![];
        }
        self.pending = false;
        self.reset();
        self.focus(!(200..=299).contains(&status))
    }

    fn input(&mut self, event: Input) -> Vec<Effect> {
        if self.pending || self.origin.is_none() {
            return vec![];
        }
        match event {
            Input::Tab => return self.focus(!self.focused),
            Input::Blur | Input::Escape => return self.focus(false),
            Input::Enter => return self.submit(),
            _ if !self.focused => return vec![],
            Input::Shortcut('a' | 'A') => self.selected = !self.token.is_empty(),
            Input::Home => self.cursor = 0,
            Input::End => self.cursor = self.token.len(),
            Input::Left => self.cursor = self.cursor.saturating_sub(1),
            Input::Right => self.cursor = (self.cursor + 1).min(self.token.len()),
            Input::Backspace | Input::Delete if self.selected => self.reset(),
            Input::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                self.token.remove(self.cursor);
            }
            Input::Delete if self.cursor < self.token.len() => {
                self.token.remove(self.cursor);
            }
            // The shell delivers paste and committed IME text via Text. Hub
            // tokens are ASCII. Accept a trailing newline from a copied file.
            Input::Text(ref text) => {
                let text = text.trim();
                if self.selected {
                    self.reset();
                }
                if text.is_empty()
                    || !text.bytes().all(|b| b.is_ascii_graphic())
                    || self.token.len() + text.len() > 4096
                {
                    self.error = "Enter a single admin token.";
                    return vec![Effect::Redraw];
                }
                self.token.insert_str(self.cursor, text);
                self.cursor += text.len();
            }
            _ => return vec![],
        }
        if !matches!(event, Input::Shortcut(_)) {
            self.selected = false;
        }
        self.error = "";
        vec![Effect::Redraw]
    }

    fn clickable(&self, x: i32, y: i32) -> bool {
        !self.pending && self.origin.is_some() && (self.input.contains(x, y) || self.button.contains(x, y))
    }

    fn click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        if self.button.contains(x, y) {
            return self.submit();
        }
        if self.input.contains(x, y) {
            let first = self.cursor.saturating_sub(((self.input.w - 26) / 8) as usize);
            let column = ((x - self.input.x - 8).max(0) / 8) as usize;
            self.cursor = (first + column).min(self.token.len());
            return self.focus(true);
        }
        self.focus(false)
    }

    fn draw(&mut self, c: &mut Canvas, area: Area) {
        let action = match (self.pending, self.reauth) {
            (true, _) => "Checking…",
            (_, true) => "Confirm",
            _ => "Sign in",
        };
        let label = if self.reauth { "Confirm admin token" } else { "Admin token" };
        (self.input, self.button) = form(
            c,
            area,
            self.origin.as_deref().unwrap_or_default(),
            label,
            action,
            self.focused && self.error.is_empty(),
            !self.pending && self.origin.is_some(),
        );
        let Area { x, y, w, h } = self.input;
        let mid = y + h / 2;
        if !self.error.is_empty() {
            c.outline(self.input, 6, WARN);
            c.text(x, self.button.y + self.button.h + 23, BODY, WARN, self.error, w);
        }
        let visible = ((w - 26) / 8) as usize;
        let start = self.cursor.saturating_sub(visible);
        let n = (self.token.len() - start).min(visible);
        if self.selected {
            c.rect(x + 12, mid - 10, n as i32 * 8, 20, mix(PANEL, MINT, 0.25));
        }
        for i in 0..n as i32 {
            c.rounded(x + 14 + i * 8, mid - 2, 4, 4, 2, WHITE);
        }
        if self.focused && !self.selected {
            c.rect(x + 12 + (self.cursor - start) as i32 * 8, mid - 9, 1, 18, MINT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_entry_focus_respects_dismissal_and_never_copies_tokens() {
        let mut login = Login::new("https://example.org".into());
        assert!(matches!(login.enter("").first(), Some(Effect::Focus(true))));
        login.input(Input::Text("demo".into()));
        login.input(Input::Shortcut('a'));
        for key in ['c', 'x'] {
            assert!(login.input(Input::Shortcut(key)).is_empty());
        }
        login.input(Input::Escape);
        login.input(Input::Text("ignored".into()));
        assert_eq!(login.token, "demo");
    }

    #[test]
    fn paste_and_submit_once_then_recover_from_rejection() {
        let mut login = Login::new("https://example.org/".into());
        login.input(Input::Text("example\n".into()));
        let effects = login.input(Input::Enter);
        assert!(effects.iter().any(|e| matches!(e, Effect::Post(path, data)
            if path == LOGIN && data["token"] == "example" && data["origin"] == "https://example.org")));
        assert!(login.token.is_empty());
        assert!(login.input(Input::Enter).is_empty());
        login.update(LOGIN, 401, Value::Null);
        assert!(login.focused);
        assert_eq!(login.error, "Token rejected.");
        login.input(Input::Text("retry".into()));
        assert!(login.input(Input::Enter).iter().any(|e| matches!(e, Effect::Post(..))));
    }

    #[test]
    fn a_challenge_uses_the_current_session_until_it_expires() {
        let mut login = Login::new("https://example.org".into());
        login.update("/api/maintenance/apply", 403, json!({"error":"re-authentication required"}));
        login.input(Input::Text("proof".into()));
        assert!(login.input(Input::Enter).iter().any(|e| matches!(e, Effect::Post(path, data)
            if path == REAUTH && data.get("origin").is_none())));
        login.update(REAUTH, 403, Value::Null);
        assert!(login.reauth && login.focused);
        login.update(REAUTH, 401, Value::Null);
        assert!(!login.reauth && login.focused);
        assert_eq!(login.error, EXPIRED);
    }

    #[test]
    fn invalid_configuration_cannot_receive_secrets() {
        let mut login = Login::new("https://user@example.org".into());
        login.input(Input::Text("example".into()));
        assert!(login.token.is_empty());
        assert!(login.input(Input::Enter).is_empty());
        assert_eq!(login.error, ORIGIN_ERROR);
    }
}
