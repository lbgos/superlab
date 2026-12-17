//! Owner replies. One explicit send becomes one `message.dispatch` RPC on the bots server, which
//! needs `orchestration:operate`. The hub mints a short-lived RPC ticket with a separate owner
//! credential that only curl reads, then uses that ticket for one WebSocket exchange. No other
//! command, method or field can be sent this way. The command
//! and message ids derive from the client's `clientMessageId`, so a retry with the same id is
//! answered from the bots server's command receipt instead of sending a second message. The hub
//! never retries by itself.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const MAX_TEXT_CHARS: usize = 16_000;
/// How long a finished send is remembered for replies to a repeated id.
const LEDGER_TTL: Duration = Duration::from_secs(30 * 60);
/// Longer than any dispatch can run (two 30 s timeouts and curl's grace), so an entry still in
/// flight after this belongs to a send that died without finishing.
const IN_FLIGHT_TTL: Duration = Duration::from_secs(120);
const LEDGER_MAX: usize = 512;
const MAX_IN_FLIGHT: usize = 4;
/// Ids the hub sends upstream start with this, which is how its own messages are recognized.
pub const ID_PREFIX: &str = "superlab-";
/// The RPC request id; each socket carries exactly one request.
const REQUEST_ID: &str = "1";
const DISPATCH: &str = "orchestration.dispatchCommand";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SendRequest {
    pub bot: String,
    pub text: String,
    pub client_message_id: String,
}

/// Why a send was refused before anything left the hub.
#[derive(Debug, PartialEq)]
pub enum Refusal {
    Invalid(&'static str),
    Off,
    UnknownBot,
    Stopped,
    InProgress,
    Conflict,
    Busy,
}

/// What happened upstream.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Accepted {
        sequence: u64,
    },
    /// This attempt stopped before dispatch. A previous attempt may still have arrived.
    NotDispatched(String),
    /// The send may or may not have reached the bots server.
    Unknown(String),
}

/// Checks the request's shape; the bot's existence is checked against the current list.
pub fn validate(req: &SendRequest) -> Result<(), Refusal> {
    if !uuid(&req.client_message_id) {
        return Err(Refusal::Invalid("clientMessageId must be a lowercase UUID"));
    }
    if !super::plain_id(&req.bot) {
        return Err(Refusal::Invalid("invalid bot id"));
    }
    if req.text.trim().is_empty() {
        return Err(Refusal::Invalid("text is empty"));
    }
    if req.text.chars().count() > MAX_TEXT_CHARS {
        return Err(Refusal::Invalid("text is too long"));
    }
    if req.text.contains('\0') {
        return Err(Refusal::Invalid("text contains a NUL character"));
    }
    Ok(())
}

/// `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` in lowercase hex.
pub(super) fn uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

/// The `clientMessageId` of a message this hub sent, from its upstream message id.
pub fn client_message_id(message_id: &str) -> Option<String> {
    message_id.strip_prefix(ID_PREFIX).filter(|id| uuid(id)).map(str::to_owned)
}

/// The RPC request frame for one owner message, attributed like the bots app's own web client and
/// queued after any run in progress, never steering or restarting it.
pub fn dispatch_frame(req: &SendRequest) -> String {
    let id = format!("{ID_PREFIX}{}", req.client_message_id);
    json!({
        "_tag": "Request",
        "id": REQUEST_ID,
        "tag": DISPATCH,
        "payload": {
            "type": "message.dispatch",
            "commandId": id,
            "messageId": id,
            "threadId": req.bot,
            "createdBy": "user",
            "creationSource": "web",
            "text": req.text,
            "attachments": [],
            "dispatchMode": { "type": "queue_after_active" }
        },
        "headers": []
    })
    .to_string()
}

pub(super) fn stop_frame(bot: &str, run: &str, id: &str) -> String {
    json!({
        "_tag": "Request", "id": REQUEST_ID, "tag": DISPATCH, "headers": [],
        "payload": {
            "type": "run.interrupt", "commandId": format!("superlab-stop-{id}"),
            "threadId": bot, "runId": run
        }
    })
    .to_string()
}

/// The outcome a server message settles, or `None` when it is not about this request.
pub fn settle(message: &Value) -> Option<Outcome> {
    match message["_tag"].as_str()? {
        "Exit" if message["requestId"] == REQUEST_ID => {}
        "Defect" => return Some(Outcome::Unknown("the bots server failed while sending".into())),
        "ClientProtocolError" => return Some(Outcome::Unknown("the bots server could not read the request".into())),
        _ => return None,
    }
    let exit = &message["exit"];
    Some(match exit["_tag"].as_str() {
        Some("Success") => match exit["value"]["sequence"].as_u64() {
            Some(sequence) => Outcome::Accepted { sequence },
            None => Outcome::Unknown("the bots server sent an unreadable receipt".into()),
        },
        // Dispatch can commit before reading its events fails. Even a typed
        // command error cannot prove that the message was not accepted.
        Some("Failure") => Outcome::Unknown("Delivery unconfirmed.".into()),
        _ => Outcome::Unknown("the bots server sent an unreadable reply".into()),
    })
}

/// Recent sends by `clientMessageId`, so a repeated id is never sent twice at once and an
/// accepted one is answered without going upstream again.
#[derive(Default)]
pub struct Ledger {
    entries: HashMap<String, Entry>,
}

struct Entry {
    bot: String,
    digest: [u8; 32],
    state: State,
    at: Instant,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    InFlight,
    Accepted(u64),
    /// No receipt yet. A manual retry must reuse the same ID.
    Settled,
}

pub enum Begin {
    Dispatch,
    Accepted(u64),
}

impl Ledger {
    pub fn begin(&mut self, req: &SendRequest, now: Instant) -> Result<Begin, Refusal> {
        self.entries.retain(|_, e| {
            now.duration_since(e.at) < if e.state == State::InFlight { IN_FLIGHT_TTL } else { LEDGER_TTL }
        });
        let digest: [u8; 32] = Sha256::digest(req.text.as_bytes()).into();
        if let Some(e) = self.entries.get_mut(&req.client_message_id) {
            if e.bot != req.bot || e.digest != digest {
                return Err(Refusal::Conflict);
            }
            return match e.state {
                State::InFlight => Err(Refusal::InProgress),
                State::Accepted(sequence) => Ok(Begin::Accepted(sequence)),
                State::Settled => {
                    (e.state, e.at) = (State::InFlight, now);
                    Ok(Begin::Dispatch)
                }
            };
        }
        if self.entries.values().filter(|e| e.state == State::InFlight).count() >= MAX_IN_FLIGHT {
            return Err(Refusal::Busy);
        }
        if self.entries.len() >= LEDGER_MAX {
            let oldest = self
                .entries
                .iter()
                .filter(|(_, e)| e.state != State::InFlight)
                .min_by_key(|(_, e)| e.at)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => drop(self.entries.remove(&k)),
                None => return Err(Refusal::Busy),
            }
        }
        let entry = Entry { bot: req.bot.clone(), digest, state: State::InFlight, at: now };
        self.entries.insert(req.client_message_id.clone(), entry);
        Ok(Begin::Dispatch)
    }

    pub fn finish(&mut self, id: &str, outcome: &Outcome, now: Instant) {
        if let Some(e) = self.entries.get_mut(id) {
            e.state = match outcome {
                Outcome::Accepted { sequence } => State::Accepted(*sequence),
                Outcome::NotDispatched(_) | Outcome::Unknown(_) => State::Settled,
            };
            e.at = now;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";

    fn req(text: &str) -> SendRequest {
        SendRequest { bot: "thread-main_1".into(), text: text.into(), client_message_id: ID.into() }
    }

    #[test]
    fn requests_are_checked_before_anything_is_sent() {
        assert_eq!(validate(&req("hi")), Ok(()));
        let bad = |r: SendRequest| validate(&r).unwrap_err();
        assert!(matches!(bad(req("  \n ")), Refusal::Invalid(_)));
        assert!(matches!(bad(req(&"x".repeat(MAX_TEXT_CHARS + 1))), Refusal::Invalid(_)));
        assert!(matches!(bad(req("a\0b")), Refusal::Invalid(_)));
        for id in ["", "0F8FAD5B-D9CB-469F-A165-70867728950E", "0f8fad5bd9cb469fa16570867728950e", "../x"] {
            assert!(matches!(bad(SendRequest { client_message_id: id.into(), ..req("hi") }), Refusal::Invalid(_)));
        }
        assert!(matches!(bad(SendRequest { bot: "a/b".into(), ..req("hi") }), Refusal::Invalid(_)));
        assert_eq!(validate(&req(&"é".repeat(MAX_TEXT_CHARS))), Ok(()));
        let unknown = serde_json::from_str::<SendRequest>(r#"{"bot":"b","text":"t","clientMessageId":"x","extra":1}"#);
        assert!(unknown.is_err(), "unknown fields are refused");
    }

    #[test]
    fn dispatch_is_one_owner_message_with_ids_from_the_client() {
        let frame: Value = serde_json::from_str(&dispatch_frame(&req("Hello\n  there"))).unwrap();
        assert_eq!(frame["_tag"], "Request");
        assert_eq!(frame["tag"], DISPATCH);
        let p = &frame["payload"];
        let id = format!("superlab-{ID}");
        assert_eq!((p["commandId"].as_str(), p["messageId"].as_str()), (Some(id.as_str()), Some(id.as_str())));
        assert_eq!((p["type"].as_str(), p["threadId"].as_str()), (Some("message.dispatch"), Some("thread-main_1")));
        assert_eq!((p["createdBy"].as_str(), p["creationSource"].as_str()), (Some("user"), Some("web")));
        assert_eq!(p["text"], "Hello\n  there");
        assert_eq!(p["attachments"], json!([]));
        assert_eq!(p["dispatchMode"], json!({ "type": "queue_after_active" }));
        let keys: Vec<&str> = p.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys.len(), 9, "no other dispatch fields: {keys:?}");
        assert_eq!(client_message_id(&id).as_deref(), Some(ID));
        assert_eq!(client_message_id("m1"), None);
        assert_eq!(client_message_id("superlab-nope"), None);
    }

    #[test]
    fn only_a_success_exit_counts_as_accepted() {
        let exit = |exit: Value| json!({ "_tag": "Exit", "requestId": "1", "exit": exit });
        assert_eq!(
            settle(&exit(json!({ "_tag": "Success", "value": { "sequence": 42 } }))),
            Some(Outcome::Accepted { sequence: 42 })
        );
        let failure = settle(&exit(json!({ "_tag": "Failure", "cause": [{ "_tag": "Fail", "error": {
            "_tag": "OrchestrationV2DispatchCommandError", "message": "Internal event read failed" } }] })));
        assert_eq!(failure, Some(Outcome::Unknown("Delivery unconfirmed.".into())));
        for unknown in [
            exit(json!({ "_tag": "Success", "value": {} })),
            exit(json!({ "_tag": "Failure", "cause": [{ "_tag": "Die", "defect": "x" }] })),
            exit(json!({ "_tag": "Failure", "cause": [] })),
            exit(json!({ "_tag": "Failure", "cause": [{ "_tag": "Interrupt" }] })),
            exit(json!({ "_tag": "Failure", "cause": [{ "_tag": "Fail", "error": {"_tag": "Cancelled"} }] })),
            json!({ "_tag": "Defect", "defect": "boom" }),
            json!({ "_tag": "ClientProtocolError" }),
        ] {
            assert!(matches!(settle(&unknown), Some(Outcome::Unknown(_))), "{unknown}");
        }
        assert_eq!(settle(&json!({ "_tag": "Pong" })), None);
        assert_eq!(settle(&json!({ "_tag": "Exit", "requestId": "2", "exit": { "_tag": "Success" } })), None);
    }

    #[test]
    fn ledger_never_runs_one_id_twice_at_once_and_replays_acceptance() {
        let mut l = Ledger::default();
        let t = Instant::now();
        assert!(matches!(l.begin(&req("hi"), t), Ok(Begin::Dispatch)));
        assert_eq!(l.begin(&req("hi"), t).err(), Some(Refusal::InProgress));
        assert_eq!(l.begin(&req("other text"), t).err(), Some(Refusal::Conflict));
        l.finish(ID, &Outcome::Unknown("x".into()), t);
        assert!(matches!(l.begin(&req("hi"), t), Ok(Begin::Dispatch)), "an unknown send may be retried");
        l.finish(ID, &Outcome::Accepted { sequence: 7 }, t);
        assert!(matches!(l.begin(&req("hi"), t), Ok(Begin::Accepted(7))));
        let later = t + LEDGER_TTL;
        assert!(matches!(l.begin(&req("hi"), later), Ok(Begin::Dispatch)), "expired entries are forgotten");
        assert_eq!(l.begin(&req("hi"), later + IN_FLIGHT_TTL / 2).err(), Some(Refusal::InProgress));
        let abandoned = later + IN_FLIGHT_TTL;
        assert!(
            matches!(l.begin(&req("hi"), abandoned), Ok(Begin::Dispatch)),
            "a send that never finished frees its id"
        );
    }

    #[test]
    fn ledger_caps_concurrent_sends() {
        let mut l = Ledger::default();
        let t = Instant::now();
        let ids = ["00000000-0000-4000-8000-00000000000", "10000000-0000-4000-8000-00000000000"];
        for i in 0..MAX_IN_FLIGHT {
            let r = SendRequest { client_message_id: format!("{}{i}", ids[0]), ..req("hi") };
            assert!(matches!(l.begin(&r, t), Ok(Begin::Dispatch)));
        }
        let extra = SendRequest { client_message_id: format!("{}0", ids[1]), ..req("hi") };
        assert_eq!(l.begin(&extra, t).err(), Some(Refusal::Busy));
    }
}
