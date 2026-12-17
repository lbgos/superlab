use super::*;
use serde_json::json;

fn preview() -> (Shutdown, Value) {
    let target = json!({"id":"atlas/110","kind":"vm","host":"atlas","vmid":110,"name":"vector","command":"shutdown"});
    let review = Shutdown::new(serde_json::from_value(target.clone()).unwrap());
    let body = json!({
        "target":target, "identity":{"hostname":"atlas","kind":"vm","vmid":110,"name":"vector","status":"running"},
        "guests":[{"id":"atlas/110","kind":"vm","vmid":110,"name":"vector","status":"running"}],
        "active_jobs":[], "warnings":[], "blockers":[],
        "preview_id":"e".repeat(64), "confirm_text":"atlas/110","expires_at":now()+60
    });
    (review, body)
}

#[test]
fn only_an_exact_id_and_deliberate_click_send_once_even_after_proof() {
    let (mut review, body) = preview();
    review.reply(api::PREVIEW, 200, body);
    review.input(Input::Text("birch/110".into()));
    assert!(review.confirm().is_none());
    review.input(Input::Delete);
    review.input(Input::Text("atlas/110".into()));
    assert!(review.input(Input::Enter).is_none());
    let Some(Job::Request("POST", path, data)) = review.confirm() else { panic!() };
    assert_eq!(path, api::EXECUTE);
    assert_eq!(data, json!({"preview_id":"e".repeat(64),"target":"atlas/110","confirm":"atlas/110"}));
    assert!(review.confirm().is_none());
    assert!(matches!(
        review.reply(api::EXECUTE, 403, json!({"error":"re-authentication required"})),
        FollowUp::Reauthenticate
    ));
    assert!(review.verified());
    assert!(review.confirm().is_none());
    review.input(Input::Text("atlas/110".into()));
    assert!(review.confirm().is_some());
    assert!(matches!(review.reply(api::EXECUTE, 0, Value::Null), FollowUp::ReadHistory));
    assert!(matches!(review.phase, Phase::Unconfirmed(History::Loading)));
    assert!(review.confirm().is_none());
    assert!(review.wake.is_none());
}

#[test]
fn lost_execute_reads_history_once_and_never_adopts_a_matching_operation() {
    let (mut review, body) = preview();
    review.reply(api::PREVIEW, 200, body);
    review.input(Input::Text("atlas/110".into()));
    assert!(review.confirm().is_some());
    assert!(matches!(review.reply(api::EXECUTE, 502, Value::Null), FollowUp::ReadHistory));
    assert!(matches!(review.reply(api::EXECUTE, 0, Value::Null), FollowUp::None));
    let body = json!([
        {"id":9,"target":"birch/110","kind":"vm","state":"accepted","started_at":90},
        {"id":8,"target":"atlas/110","kind":"container","state":"accepted","started_at":80},
        {"id":7,"target":"atlas/110","kind":"vm","state":"running","started_at":70},
        {"id":6,"target":"atlas/110","kind":"vm","state":"accepted","started_at":60}
    ]);
    assert!(matches!(review.reply(api::HISTORY, 200, body), FollowUp::None));
    review.reply(api::HISTORY, 200, json!([]));
    let Phase::Unconfirmed(History::Recent(rows)) = &review.phase else { panic!() };
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].id, rows[0].state.as_str(), rows[0].started_at), (7, "running", Some(70)));
    assert_eq!((rows[1].id, rows[1].state.as_str(), rows[1].started_at), (6, "accepted", Some(60)));
    assert!(review.wake.is_none());
    assert!(review.confirm().is_none());
}

#[test]
fn unavailable_history_is_distinct_from_no_recent_matches() {
    let (review, _) = preview();
    for (status, body) in [
        (503, json!([])),
        (200, json!({"operations":[]})),
        (200, json!([{"target":"atlas/110","kind":"vm","id":0,"state":"accepted"}])),
    ] {
        assert!(matches!(History::parse(status, body, &review.target), History::Unavailable));
    }
    let other = json!([{"target":"atlas/111","kind":"vm","id":1,"state":"accepted"}]);
    assert!(matches!(History::parse(200, other, &review.target), History::Recent(rows) if rows.is_empty()));
}

#[test]
fn mismatched_stale_or_blocked_previews_are_never_executable() {
    for (path, value) in [
        ("/target/host", json!("birch")),
        ("/identity/kind", json!("container")),
        ("/guests/0/id", json!("birch/110")),
        ("/identity/name", json!("other")),
        ("/confirm_text", json!("atlas/111")),
        ("/preview_id", Value::Null),
        ("/expires_at", json!(now())),
        ("/blockers", json!([{"message":"Active job"}])),
    ] {
        let (mut review, mut body) = preview();
        *body.pointer_mut(path).unwrap() = value;
        review.reply(api::PREVIEW, 200, body);
        assert!(!review.ready(), "{path}");
        review.typed = "atlas/110".into();
        assert!(review.confirm().is_none(), "{path}");
    }
}

#[test]
fn a_host_needs_all_guests_stopped_and_incomplete_inventory_can_show_blockers() {
    let (mut review, mut body) = preview();
    let host = json!({"id":"atlas","host":"atlas","kind":"machine","name":"node","command":"poweroff"});
    review.target = serde_json::from_value(host.clone()).unwrap();
    body["target"] = host;
    body["identity"] = json!({"hostname":"node","kind":"machine","name":"node","status":"running"});
    body["confirm_text"] = json!("atlas");
    assert!(Preview::parse(body.clone(), &review.target).is_none());
    body["guests"][0]["status"] = json!("stopped");
    assert!(Preview::parse(body.clone(), &review.target).is_some());
    body["identity"] = json!({"hostname":null,"name":null,"kind":null,"status":null});
    body["preview_id"] = Value::Null;
    body["blockers"] = json!([{"message":"No fresh inventory"}]);
    review.reply(api::PREVIEW, 200, body);
    assert!(matches!(review.phase, Phase::Review(_)));
    assert!(!review.ready());
}

#[test]
fn a_used_preview_can_only_follow_its_own_operation() {
    let (mut review, body) = preview();
    review.reply(api::PREVIEW, 200, body);
    review.input(Input::Text("atlas/110".into()));
    assert!(review.confirm().is_some());
    let mut op = json!({"id":2,"target":"atlas/110","kind":"vm","state":"running","detail":"Checking"});
    assert!(matches!(review.reply(api::EXECUTE, 409, json!({"operation":op})), FollowUp::None));
    assert!(matches!(review.phase, Phase::Running(2)));
    assert!(review.confirm().is_none());
    assert!(review.wake.is_some());
    op["id"] = json!(3);
    op["state"] = json!("accepted");
    assert!(matches!(review.reply(&api::operation(2), 200, op), FollowUp::None));
    assert!(matches!(review.phase, Phase::Finished("Outcome unknown", ..)));
}
