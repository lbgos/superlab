use super::*;
pub(super) fn request(row: &Value) -> Option<Card> {
    let check = &row["check"];
    let label = if check.is_null() { "Sign in" } else { "Browser check" };
    let mut card = Card::new("loginRequests", row, format!("{label} · {}", row["site"].as_str()?))?;
    card.note(&row["reason"]);
    card.note(&check["label"]);
    if row["writes"] == true {
        card.details.push("Write access".into());
    }
    card.buttons.push((if check.is_null() { "Sign in" } else { "Open" }, Op::Browser));
    if check["browser"] == "computer" {
        card.buttons.push(("Done", Op::Checked));
    }
    card.buttons.push(("Not now", Op::Dismiss));
    Some(card)
}

pub(super) fn open(body: &Value, bot: &str) -> Option<Effect> {
    let base = crate::settings::config::origin(body["ui"].as_str()?)?;
    let mut url = url::Url::parse(&format!("{base}/bots")).ok()?;
    url.query_pairs_mut().append_pair("thread", bot);
    Some(Effect::External(url.into()))
}
