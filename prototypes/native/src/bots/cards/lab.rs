use super::*;
use crate::bots::mask::credentials;
pub(super) fn request(row: &Value) -> Option<Card> {
    let mut card = Card::new("labState", row, format!("Lab · root on {}", row["host"].as_str()?))?;
    card.folded = true;
    if let Some(why) = row["why"].as_str().filter(|s| !s.is_empty()) {
        card.details.push(credentials(why).into_owned());
    }
    let script = row["script"].as_str()?;
    if script.trim().is_empty() {
        return None;
    }
    card.script = Some(credentials(script).into_owned());
    card.state = match row["status"].as_str()? {
        "pending" => {
            card.buttons = vec![("Run", Op::Lab(true)), ("Don’t run", Op::Lab(false))];
            "Pending"
        }
        "running" => "Running",
        "done" => "Done",
        "denied" => "Denied",
        "failed" => "Failed",
        _ => "Expired",
    };
    if let Some(code) = row["exitCode"].as_i64() {
        card.result = Some(format!("Exit {code}"));
    }
    if let Some(error) = row["error"].as_str().filter(|s| !s.is_empty()) {
        let error = credentials(error);
        card.result = Some(match card.result {
            Some(code) => format!("{code} · {error}"),
            None => error.into_owned(),
        });
    }
    Some(card)
}

#[cfg(test)]
#[test]
fn command_and_result_are_masked_before_preview_and_expansion() {
    let card = request(&json!({"id":"a","host":"example","status":"done","script":"MY_API_KEY='private value' sky","error":"token=private","why":"apikey=private"})).unwrap();
    assert!(card.folded);
    assert!(card.script.unwrap() == "MY_API_KEY=•••• sky");
    assert!(!card.result.unwrap().contains("private"));
    assert!(card.details.iter().all(|s| !s.contains("private")));
}
