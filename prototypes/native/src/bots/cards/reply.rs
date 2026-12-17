use super::*;
pub(super) fn parse(row: &Value) -> Option<Card> {
    let mut card = Card::new("replies", row, format!("Telegram · {}", row["chatTitle"].as_str()?))?;
    card.note(&row["excerpt"]);
    card.note(&row["why"]);
    card.draft = Some(row["sentText"].as_str().or_else(|| row["draft"].as_str())?.to_owned());
    card.state = match row["status"].as_str()? {
        "pending" => {
            card.version = row["version"].as_str()?.to_owned();
            if card.version.is_empty() {
                return None;
            }
            if let Some(held) = row["held"].as_str() {
                card.details.push(format!("Held · {}", held.replace('_', " ")));
            }
            card.retry_at = data::time(&row["retryAt"].as_str().map(str::to_owned));
            if let Some(at) = card.retry_at.filter(|at| *at > data::now()) {
                card.details.push(format!("Retry {} UTC", data::stamp(at)));
            }
            card.buttons = vec![("Send", Op::Reply(true)), ("Edit", Op::Edit), ("Skip", Op::Reply(false))];
            "Pending"
        }
        "sending" => "Sending",
        "sent" if row["auto"] == true => "Auto-sent",
        "sent" => "Sent",
        "skipped" => "Skipped",
        "superseded" => "Replaced",
        "failed" => "Failed",
        _ => "Expired",
    };
    Some(card)
}
