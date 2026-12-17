use super::*;

/// A missing origin is resolved before the token field becomes available.
pub struct SignIn {
    login: Login,
    origin: String,
    editing: bool,
    invalid: bool,
    select_all: bool,
    field: Area,
    action: Area,
}

impl SignIn {
    pub fn new(origin: String) -> Self {
        let editing = origin.is_empty();
        Self {
            login: Login::new(origin.clone()),
            origin,
            editing,
            invalid: false,
            select_all: false,
            field: Area { x: 0, y: 0, w: 0, h: 0 },
            action: Area { x: 0, y: 0, w: 0, h: 0 },
        }
    }
}

impl Screen for SignIn {
    fn enter(&mut self, query: &str) -> Vec<Effect> {
        if self.editing { vec![Effect::Focus(true)] } else { self.login.enter(query) }
    }

    fn update(&mut self, path: &str, status: u16, body: Value) -> Vec<Effect> {
        self.login.update(path, status, body)
    }

    fn input(&mut self, event: Input) -> Vec<Effect> {
        if !self.editing {
            return self.login.input(event);
        }
        match event {
            Input::Text(text) => {
                let text = text.trim();
                if text.len() > 280
                    || !text.is_ascii()
                    || text.contains(['@', '#', '?'])
                    || text.chars().any(char::is_control)
                {
                    self.invalid = true;
                    return vec![Effect::Redraw];
                }
                if self.select_all {
                    self.origin.clear();
                }
                if text.len() + self.origin.len() <= 280 {
                    self.origin.push_str(text);
                }
            }
            Input::Shortcut('a') => {
                self.select_all = true;
                return vec![Effect::Redraw];
            }
            Input::Shortcut('c') if self.select_all => return vec![Effect::Copy(self.origin.clone())],
            Input::Shortcut('x') if self.select_all => {
                self.select_all = false;
                self.invalid = false;
                return vec![Effect::Copy(std::mem::take(&mut self.origin)), Effect::Redraw];
            }
            Input::Delete | Input::Backspace if self.select_all => self.origin.clear(),
            Input::Backspace => {
                self.origin.pop();
            }
            Input::Enter => {
                if let Some(origin) = hub::origin(&self.origin) {
                    *self = Self::new(origin);
                    return self.enter("");
                }
                self.invalid = true;
                return vec![Effect::Redraw];
            }
            _ => return vec![],
        }
        self.invalid = false;
        self.select_all = false;
        vec![Effect::Redraw]
    }

    fn clickable(&self, x: i32, y: i32) -> bool {
        if self.editing {
            self.action.contains(x, y) || self.field.contains(x, y)
        } else {
            self.login.clickable(x, y) || self.login.change_hub().is_some_and(|a| a.contains(x, y))
        }
    }

    fn click(&mut self, x: i32, y: i32) -> Vec<Effect> {
        if !self.editing {
            if self.login.change_hub().is_some_and(|a| a.contains(x, y)) {
                self.login = Login::new(String::new());
                self.editing = true;
                self.select_all = true;
                return vec![Effect::Focus(true), Effect::Redraw];
            }
            return self.login.click(x, y);
        }
        if self.action.contains(x, y) {
            return self.input(Input::Enter);
        }
        vec![Effect::Focus(true)]
    }

    fn draw(&mut self, c: &mut Canvas, area: Area) {
        if !self.editing {
            self.login.draw(c, area);
            if let Some(a) = self.login.change_hub() {
                c.control(a, 4);
                c.text(a.x + 7, baseline(a.y, a.h, BODY), BODY, MINT, "Change hub", a.w - 7);
            }
            return;
        }
        (self.field, self.action) = crate::auth::form(c, area, "", "Hub origin", "Continue", true, true);
        let Area { x, y, w, h } = self.field;
        let mut value = self.origin.as_str();
        while !value.is_empty() && c.measure(BODY, value) > w - 26 {
            value = &value[1..];
        }
        if self.select_all {
            c.rect(x + 12, y + 6, c.measure(BODY, value), 20, mix(PANEL, MINT, 0.25));
        }
        if value.is_empty() {
            c.text(x + 13, baseline(y, h, BODY), BODY, DIM, "https://hub.example.com", w - 26);
        }
        let end = c.text(x + 12, baseline(y, h, BODY), BODY, WHITE, value, w - 24);
        if !self.select_all {
            c.rect(end, y + 7, 1, 18, MINT);
        }
        if self.invalid {
            c.text(x, self.action.y + h + 22, BODY, WARN, "Use HTTPS or HTTP on a loopback IP.", w);
        }
    }
}
