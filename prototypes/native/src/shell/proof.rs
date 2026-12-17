use super::*;

pub struct Proof {
    pub path: String,
    pub payload: Value,
    pub error: Value,
    pub prompt: Login,
    pub scope: Scope,
    pub cancel: Area,
}

impl Proof {
    pub fn new(base: &str, path: String, payload: Value, error: Value) -> Self {
        let mut prompt = Login::new(base.to_owned());
        prompt.enter("reauth");
        Self { path, payload, error, prompt, scope: Scope::default(), cancel: Area { x: 0, y: 0, w: 0, h: 0 } }
    }
    pub fn draw(&mut self, c: &mut Canvas) {
        let popup = crate::popup::Popup::new(c, (c.width() - 18).min(420), 274);
        popup.draw(c, "Superlab", "Confirm access", 0, 0);
        self.prompt.draw(c, popup.body);
        self.cancel = popup.close;
    }
}
