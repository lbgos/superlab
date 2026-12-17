use super::{Area, Canvas, Editor, Input};
use crate::{
    engine::{Command, Question, dialog_text},
    paint::{BG, BODY, EDGE, MINT, SUB, TextStyle, WHITE, baseline},
};

pub(crate) struct Prompt {
    pub guest: u64,
    challenge: Question,
    fields: [Editor; 2],
    active: usize,
    silence: bool,
    close: Option<Area>,
    controls: [Area; 3],
}

impl Prompt {
    pub fn new(guest: u64, mut challenge: Question) -> Self {
        let mut fields = [Editor::default(), Editor::default()];
        if let Question::Script { default: Some(text), .. } = &mut challenge {
            fields[0] = Editor { cursor: text.len(), text: std::mem::take(text), all: true, ..Default::default() };
        }
        Self {
            guest,
            challenge,
            fields,
            active: 0,
            silence: false,
            close: None,
            controls: [Area { x: 0, y: 0, w: 0, h: 0 }; 3],
        }
    }

    pub fn text_prompt(&self) -> bool {
        matches!(self.challenge, Question::Script { default: Some(_), .. })
    }

    pub fn drawn(&self) -> bool {
        self.controls[2].w > 0
    }

    pub fn matches(&self, id: u64) -> bool {
        matches!(self.challenge, Question::Script { token, .. } if token == id)
    }

    pub fn leave(self) -> Command {
        match self.challenge {
            Question::Script { token, .. } => Command::LeaveQuestion(token),
            Question::Basic(challenge) => Command::Basic(challenge, None),
        }
    }

    pub fn reply(self, submit: bool) -> Command {
        match self.challenge {
            Question::Basic(challenge) => Command::Basic(challenge, submit.then(|| self.fields.map(|f| f.text))),
            Question::Script { token, .. } => {
                let [answer, _] = self.fields;
                Command::Answer { token, text: submit.then_some(answer.text), silence: self.silence }
            }
        }
    }

    pub fn input(&mut self, event: Input) -> Option<bool> {
        match event {
            Input::Escape | Input::Blur => return Some(false),
            Input::Enter => return Some(true),
            Input::Shortcut('m') if matches!(self.challenge, Question::Script { repeated: true, .. }) => {
                self.silence = true;
                return Some(false);
            }
            Input::Tab if matches!(self.challenge, Question::Basic(_)) => self.active ^= 1,
            other if !matches!(self.challenge, Question::Script { default: None, .. }) => {
                self.fields[self.active].edit_text(other, matches!(self.challenge, Question::Script { .. }))
            }
            _ => {}
        }
        None
    }

    pub fn click(&mut self, x: i32, y: i32) -> Option<bool> {
        if !self.drawn() {
            return None;
        }
        if self.close.is_some_and(|a| a.contains(x, y)) {
            return Some(false);
        }
        match self.controls.iter().position(|a| a.contains(x, y)) {
            Some(2) => return Some(true),
            Some(i) if matches!(self.challenge, Question::Script { .. }) => {
                self.silence = i == 0;
                return Some(false);
            }
            Some(i) => self.active = i,
            None if matches!(self.challenge, Question::Script { .. }) => return None,
            None => return Some(false),
        }
        None
    }

    pub fn draw(&mut self, c: &mut Canvas, area: Area) {
        let w = (area.w - 24).clamp(180, 640);
        // Never clip the end of the host name on a narrow screen.
        let mut origin = match &self.challenge {
            Question::Basic(basic) => basic.origin.as_str(),
            Question::Script { origin, .. } => origin.as_str(),
        };
        let mut rows = Vec::new();
        while !origin.is_empty() {
            let n = c.fit_text((BODY, TextStyle::Normal), origin, w - 28).0;
            let (row, rest) = origin.split_at(n.max(origin.chars().next().unwrap().len_utf8()));
            rows.push(row);
            origin = rest;
        }
        if let Question::Script { message, default, alert, repeated, .. } = &self.challenge {
            let mut rest = message.as_str();
            let mut lines = Vec::new();
            let stack = *repeated && w < 312;
            let fixed = if stack { 40 } else { 0 } + if default.is_some() { 46 } else { 0 };
            let room = c.height() - 16 - crate::popup::HEAD - 80 - fixed;
            let max_lines = (room / 18 - rows.len() as i32).clamp(1, 4) as usize;
            while !rest.is_empty() && lines.len() < max_lines {
                let n = c.fit_text((BODY, TextStyle::Normal), rest, w - 52).0;
                let (line, tail) = rest.split_at(n);
                lines.push(line);
                rest = tail;
            }
            let h = 80 + fixed + 18 * (rows.len() + lines.len()) as i32;
            let popup = crate::popup::Popup::browser(c, area, w, h - 8);
            let x = popup.frame.x;
            popup.draw(
                c,
                "Browser",
                if *alert {
                    "Alert"
                } else if default.is_some() {
                    "Prompt"
                } else {
                    "Confirm"
                },
                0,
                0,
            );
            self.close = Some(popup.close);
            let mut y = popup.body.y;
            for row in rows {
                c.text(x + 14, y + 24, BODY, MINT, row, w - 28);
                y += 18;
            }
            y += 18;
            c.rect(x + 14, y, 2, 18 * lines.len() as i32, EDGE);
            for (i, line) in lines.iter().enumerate() {
                c.text(x + 24, y + 14, BODY, SUB, line, w - 52);
                if i + 1 == lines.len() && !rest.is_empty() {
                    c.text(x + w - 28, y + 14, BODY, SUB, "…", 18);
                }
                y += 18;
            }
            if default.is_some() {
                y += 12;
                let edit = &self.fields[0];
                c.rounded(x + 14, y, w - 28, 34, 5, MINT);
                c.rounded(x + 15, y + 1, w - 30, 32, 4, crate::popup::control());
                let caret = c.measure(BODY, &dialog_text(&edit.text[..edit.cursor])).min(w - 50);
                c.text(x + 24, y + 22, BODY, WHITE, &dialog_text(&edit.text), w - 48);
                if edit.all {
                    c.rect(x + 24, y + 25, caret, 1, MINT);
                } else {
                    c.rect(x + 24 + caret, y + 8, 1, 17, MINT);
                }
                y += 34;
            }
            y += 14;
            for (i, label) in ["Silence   Ctrl+M", "Cancel", "OK"].into_iter().enumerate() {
                if (i == 0 && !repeated) || (i == 1 && *alert) {
                    continue;
                }
                let a = Area {
                    x: match i {
                        0 => x + 14,
                        1 => x + w - 164,
                        _ => x + w - 86,
                    },
                    y: y + if stack && i != 0 { 40 } else { 0 },
                    w: if i == 0 { 126 } else { 72 },
                    h: 34,
                };
                self.controls[i] = a;
                crate::popup::button(c, a, label, i == 2);
            }
            return;
        }
        let h = 78 + 18 * rows.len() as i32;
        let popup = crate::popup::Popup::browser(c, area, w, h - 8);
        let x = popup.frame.x;
        popup.draw(c, "Browser", "Sign in", 0, 0);
        self.close = Some(popup.close);
        let mut y = popup.body.y;
        for row in rows {
            c.text(x + 14, y + 24, BODY, WHITE, row, w - 28);
            y += 18;
        }
        let field = (w - 124) / 2;
        for (i, label) in ["Username", "Password", "Sign in"].iter().enumerate() {
            let a = Area { x: x + 14 + i as i32 * (field + 8), y: y + 24, w: if i == 2 { 80 } else { field }, h: 38 };
            self.controls[i] = a;
            c.control(a, 6);
            c.rounded(a.x, a.y, a.w, a.h, 6, if i == self.active || i == 2 { MINT } else { EDGE });
            let base = baseline(a.y, a.h, BODY);
            if i == 2 {
                c.text(a.x + 14, base, BODY, BG, label, a.w - 16);
                continue;
            }
            c.rounded(a.x + 1, a.y + 1, a.w - 2, a.h - 2, 5, crate::popup::control());
            let editor = &self.fields[i];
            let mask = |s: &str| if i == 1 { "•".repeat(s.chars().count()) } else { s.to_owned() };
            let text = mask(&editor.text);
            if text.is_empty() {
                c.text(a.x + 10, base, BODY, SUB, label, a.w - 16);
            } else {
                c.text(a.x + 10, base, BODY, WHITE, &text, a.w - 16);
            }
            if i == self.active {
                let caret = c.measure(BODY, &mask(&editor.text[..editor.cursor])).min(a.w - 18);
                if editor.all {
                    c.rect(a.x + 9, base + 3, caret, 1, MINT);
                } else {
                    c.rect(a.x + 9 + caret, base - 14, 1, 17, MINT);
                }
            }
        }
    }
}

#[test]
fn prompt_controls_stay_clear_of_browser_navigation() {
    let mut c = Canvas::new();
    for (width, height, rail) in [(340, 280, 0), (620, 420, 220), (1290, 1080, 220)] {
        c.start(width as u32, height as u32, 1.);
        let mut prompt = Prompt::new(
            1,
            Question::Script {
                token: 1,
                origin: "https://example.org".into(),
                message: "An extended message ".repeat(30),
                default: Some("Hello".into()),
                alert: false,
                repeated: true,
            },
        );
        prompt.draw(&mut c, Area { x: rail, y: 0, w: width - rail, h: height });
        for hit in prompt.controls {
            assert!(hit.x >= rail && hit.x + hit.w <= width && hit.y + hit.h <= height);
        }
        let close = prompt.close.unwrap();
        assert_eq!(prompt.click(close.x + 12, close.y + 12), Some(false));
    }
}
