use super::*;
pub(super) fn parse(body: &Value, bot: &str, connect: bool) -> Vec<Card> {
    let mut cards = vec![];
    if connect {
        for row in owned(&body["accounts"], bot) {
            if let Some(address) = row["address"].as_str()
                && let Some(mut card) = Card::new("mailState", row, format!("Mail · {address}"))
            {
                card.state = if row["error"].is_null() { "Connected" } else { "Reconnect" };
                card.buttons.push(("Disconnect", Op::Disconnect));
                cards.push(card);
            }
        }
        if cards.is_empty() {
            let mut card = Card::plain("mailState", "", "Connect mail".into());
            card.buttons.push(("Open chat", Op::Browser));
            cards.push(card);
        }
    }
    cards.extend(owned(&body["sends"], bot).filter_map(send));
    cards
}
pub(super) fn send(row: &Value) -> Option<Card> {
    let subject = row["subject"].as_str()?;
    let mut card =
        Card::new("mailState", row, format!("Mail · {}", if subject.is_empty() { "(no subject)" } else { subject }))?;
    for (key, label) in [("to", "To"), ("cc", "Cc"), ("bcc", "Bcc"), ("address", "From")] {
        if row[key].is_null() && matches!(key, "cc" | "bcc") {
            continue;
        }
        let address = row[key].as_str()?;
        if !address.is_empty() {
            card.details.push(format!("{label}  {address}"));
        }
    }
    card.state = match row["status"].as_str()? {
        "pending" => {
            card.buttons = vec![("Send", Op::Mail(true)), ("Don’t send", Op::Mail(false))];
            "Pending"
        }
        "sent" => "Sent",
        "denied" => "Denied",
        "failed" => "Failed",
        _ => "Expired",
    };
    Some(card)
}
