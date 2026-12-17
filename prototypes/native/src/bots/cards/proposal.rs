use super::*;

pub(super) fn offer(messages: &[Message]) -> Option<(String, u64)> {
    let m = messages
        .iter()
        .rev()
        .take_while(|m| m.from != "owner")
        .find(|m| m.kind == "card" && m.card.as_deref() == Some("propose_bots"))?;
    Some((m.reference.clone().filter(|s| !s.is_empty())?, m.expires_at?))
}

pub(super) fn parse(body: &Value, offer: &(String, u64)) -> Card {
    let mut card = Card::plain("proposal", &offer.0, "Create bots".into());
    let p = &body["proposal"];
    if p["id"] == offer.0
        && let Some(nonce) = p["nonce"].as_str().filter(|s| !s.is_empty())
        && offer.1 > millis()
    {
        card.nonce = Some(nonce.into());
        card.buttons = vec![("Create", Op::Create(true)), ("Not now", Op::Create(false))];
        card.expires = Some(offer.1);
    } else {
        card.state = "Expired";
    }
    card
}

enum Step {
    Approve,
    Send,
    Release,
}

// A bot switch can drop the transcript between approval and the /send receipt.
pub(in crate::bots) struct Flight {
    pub path: String,
    pub bot: String,
    pub id: String,
    client: String,
    create: bool,
    pub expires: u64,
    step: Step,
}

impl Flight {
    pub(super) fn start(bot: &str, card: &Card, create: bool) -> Option<(Self, Effect)> {
        let client = compose::uuid()?;
        let mut flight = Self {
            path: String::new(),
            bot: bot.into(),
            id: card.id.clone(),
            client,
            create,
            expires: card.expires?,
            step: Step::Approve,
        };
        let effect = if create {
            let (path, effect) = post(
                "approveProposal",
                json!({"proposalId":card.id,"nonce":card.nonce.as_ref()?,"clientMessageId":flight.client}),
            );
            flight.path = path;
            effect
        } else {
            flight.send()
        };
        Some((flight, effect))
    }
    fn send(&mut self) -> Effect {
        self.step = Step::Send;
        self.path = Bots::tagged("/api/bots/native/send");
        Effect::Post(
            self.path.clone(),
            json!({"bot":self.bot,"text":if self.create{"Create"}else{"Not now"},"clientMessageId":self.client}),
        )
    }
    pub(super) fn receive(&mut self, ok: bool, body: &Value, valid: bool) -> Result<&'static str, Box<Effect>> {
        match self.step {
            Step::Approve if !ok || body["ok"] != true => return Ok("Unconfirmed"),
            Step::Approve if valid => return Err(Box::new(self.send())),
            Step::Send
                if ok
                    && body["status"] == "accepted"
                    && body["clientMessageId"] == self.client
                    && body["sequence"].is_u64() =>
            {
                return Ok(if self.create { "Approved" } else { "Declined" });
            }
            Step::Release => return Ok("Unconfirmed"),
            Step::Send if !self.create => {
                return Ok("Unconfirmed");
            }
            _ => (),
        }
        self.step = Step::Release;
        let (path, effect) = post("releaseProposal", json!({"proposalId":self.id}));
        self.path = path;
        Err(Box::new(effect))
    }
}
