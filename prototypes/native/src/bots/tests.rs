use super::*;
use serde_json::json;

fn request(effects: Vec<Effect>) -> String {
    effects.into_iter().find_map(|e| if let Effect::Get(path) = e { Some(path) } else { None }).unwrap()
}

fn cached_frame(b: &mut Bots) -> Vec<Effect> {
    assert!(b.poll().is_empty());
    let mut canvas = Canvas::new();
    canvas.start(1024, 768, 1.0);
    b.draw(&mut canvas, Area { x: 0, y: 0, w: 1024, h: 768 });
    b.poll()
}

fn window(bot: &str, items: Value) -> Value {
    let mut items = items;
    for (index, message) in items.as_array_mut().unwrap().iter_mut().enumerate() {
        message["kind"] = json!("text");
        message["id"] = json!(format!("m{index}"));
    }
    json!({"v":1,"bot":bot,"revision":42,"snapshot":true,"items":items,"running":false,"sequence":8,"earlier":false})
}

fn roster() -> Value {
    json!({"v":1,"bots":[
        {"id":"beta:2","name":"Beta","description":"Helper","notifiedAt":"2026-11-03T10:00:00Z"},
        {"id":"a","name":"Alpha","main":true,"model":"gpt-5"},
        {"id":"c","name":"Helper","model":"beta-small"}
    ]})
}

#[test]
fn only_listed_threads_are_requested_and_search_is_ranked() {
    let mut b = Bots::default();
    let path = request(b.enter("?thread=beta%3A2"));
    let chat = request(b.update(&path, 200, roster()));
    assert!(chat.starts_with("/api/bots/native/live?bot=beta%3A2&client="));
    assert_eq!(b.roster.matches("help"), [2, 1]);
    assert_eq!(b.roster.matches("beta"), [1, 2]);
    assert_eq!(b.roster.bots[0].id, "a");
    let path = request(b.enter("view=roster&bot=missing"));
    let effects = b.update(&path, 200, roster());
    assert!(effects.iter().all(|e| !matches!(e, Effect::Get(p) if !p.contains("prefetch=true"))));
    assert!(b.current().is_none());
    b.enter("");
    assert_eq!(b.current().unwrap().id, "beta:2");
    assert_eq!(requested("bot=a&thread=b").as_deref(), Some("a"));
    assert!(!valid_id("../a"));
    assert!(!valid_id("a&b"));
}

#[test]
fn switching_back_drops_delayed_results_and_auth_loss_clears_owner_data() {
    let mut b = Bots::default();
    let old = request(b.enter(""));
    let path = request(b.refresh());
    b.update(&old, 200, roster());
    assert!(b.loaded.is_none());
    let a = request(b.update(&path, 200, roster()));
    let c = request(b.act(Action::Pick("c".into())));
    let latest = request(b.act(Action::Pick("a".into())));
    let body = window("a", json!([{"from":"bot","text":"Welcome"}]));
    b.update(&a, 200, body.clone());
    b.update(&c, 200, window("c", json!([])));
    assert!(b.conversation().is_none());
    b.update(&latest, 200, body);
    b.act(Action::Pick("c".into()));
    let effects = b.act(Action::Pick("a".into()));
    assert!(!effects.iter().any(|e| matches!(e, Effect::Get(_))));
    let refresh = request(cached_frame(&mut b));
    assert_eq!(b.conversation().unwrap().chat.messages.len(), 1);
    b.update(&refresh, 200, window("c", json!([])));
    assert!(b.chat_error.is_some());
    assert_eq!(b.conversation().unwrap().chat.messages.len(), 1);
    b.act(Action::Compose);
    b.act(Action::Search);
    b.input(Input::Text("Alpha".into()));
    let path = request(b.refresh());
    assert!(b.update(&path, 401, Value::Null).iter().any(|e| matches!(e, Effect::Logout)));
    assert!(b.cache.is_empty() && b.roster.bots.is_empty() && b.last.is_none() && b.hits.is_empty());
    assert!(b.drafts.is_empty() && b.search.text.is_empty());
    assert!(b.update(&path, 200, roster()).is_empty());
}

#[test]
fn clocks_handle_day_boundaries_offsets_and_invalid_dates() {
    let parse = |s: &str| time(&Some(s.to_owned()));
    let t = parse("2024-02-29T23:59:01.001Z").unwrap();
    assert_eq!(parse("2024-03-01T01:59:01+02:00"), Some(t));
    assert_eq!(stamp(t), "Feb 29, 23:59");
    assert_eq!(relative(t, t + 60), "Yesterday");
    assert_eq!(relative(t, t + 86400 * 3), "Thu");
    assert_eq!(parse("2025-02-29"), None);
    assert_eq!(parse("1970-01-01T00:00:00Z"), Some(0));
}

#[test]
fn wraps_unicode_and_long_runs_without_losing_text() {
    let s = "A short word\n\n  λambda.very.long.identifier…";
    let c = Canvas::new();
    let lines = chat::wrap(&c, s, 45, 14);
    assert!(lines.iter().all(|r| c.measure(14, &s[r.clone()]) <= 45));
    assert!(lines.iter().any(|r| r.is_empty()));
    assert_eq!(lines.into_iter().map(|r| &s[r]).collect::<String>(), s.replace('\n', ""));
}

#[test]
fn keyboard_filter_and_failures_leave_cached_roster_usable() {
    let mut b = Bots::default();
    let p = request(b.enter(""));
    b.update(&p, 200, roster());
    let p = request(b.refresh());
    b.update(&p, 200, json!("malformed"));
    assert!(b.list_error.is_some());
    b.act(Action::Search);
    b.input(Input::Text("Hélp".into()));
    b.input(Input::Shortcut('a'));
    b.input(Input::Text("help".into()));
    b.input(Input::Down);
    b.input(Input::Down);
    assert!(request(b.input(Input::Enter)).contains("bot=beta%3A2&"));
    assert!(b.focus == Focus::None);
}

fn open(send: bool) -> Bots {
    let mut b = Bots::default();
    let mut snapshot = roster();
    if send {
        snapshot["capabilities"] = json!({"send":true,"stop":true});
    }
    let path = request(b.enter(""));
    let path = request(b.update(&path, 200, snapshot));
    b.update(&path, 200, window("a", json!([])));
    b
}

fn post(effects: Vec<Effect>) -> (String, Value) {
    let mut posts =
        effects.into_iter().filter_map(|e| if let Effect::Post(path, body) = e { Some((path, body)) } else { None });
    let post = posts.next().unwrap();
    assert!(posts.next().is_none());
    post
}

fn no_send(effects: Vec<Effect>) {
    assert!(!effects.iter().any(|e| matches!(e, Effect::Post(..))));
}

#[test]
fn absent_authority_stopped_and_revoked_replies_never_post_or_prompt_for_login() {
    let mut b = open(false);
    for event in [Input::Enter, Input::Text("blocked".into()), Input::Enter] {
        no_send(b.input(event));
    }
    assert!(b.drafts.is_empty());
    b.roster.send = true;
    b.roster.bots[0].stopped = true;
    assert!(!b.can_focus());
    b.roster.bots[0].stopped = false;
    b.input(Input::Enter);
    b.input(Input::Text("keep this".into()));
    let (p, _) = post(b.input(Input::Enter));
    assert!(!b.update(&p, 403, json!({"error":"disabled"})).iter().any(|e| matches!(e, Effect::Logout)));
    no_send(b.input(Input::Enter));
    assert_eq!(b.draft().unwrap().editor.text, "keep this");
    assert!(!b.roster.send);
}

#[test]
fn explicit_send_keeps_id_across_uncertain_delivery_and_never_retries_automatically() {
    let mut b = open(true);
    no_send(b.input(Input::Enter));
    no_send(b.input(Input::Text("\n  ".into())));
    no_send(b.input(Input::Enter));
    b.input(Input::Shortcut('a'));
    no_send(b.input(Input::Text("  Привіт\nsecond line  ".into())));
    let (path, body) = post(b.input(Input::Enter));
    let id = body["clientMessageId"].as_str().unwrap();
    assert!(path.starts_with("/api/bots/native/send?request="));
    assert_eq!(body, json!({"bot":"a","clientMessageId":id,"text":"  Привіт\nsecond line  "}));
    assert_eq!(id.len(), 36);
    assert!(id.as_bytes()[14] == b'4' && b"89ab".contains(&id.as_bytes()[19]));
    no_send(b.input(Input::Enter));
    no_send(b.update(&path, 502, json!({"outcome":"unknown"})));
    b.poll_at = Some(Instant::now());
    let poll = request(b.poll());
    assert!(b.deadline().is_none());
    no_send(b.update(&poll, 200, window("a", json!([]))));
    b.input(Input::Delete); // No-op at the end of the draft.
    let (again, retry) = post(b.input(Input::Enter));
    assert_ne!(path, again);
    assert_eq!(body, retry);
    assert!(b.update(&path, 200, json!({"v":1,"sequence":9,"status":"accepted","clientMessageId":id})).is_empty());
    let echo = request(b.update(&again, 200, json!({"v":1,"sequence":9,"status":"accepted","clientMessageId":id})));
    assert!(b.draft().unwrap().editor.text.is_empty());
    no_send(b.update(&echo, 200, window("a", json!([{"from":"owner","clientMessageId":id}]))));
    assert!(b.deadline().unwrap() <= Instant::now() + Duration::from_millis(300));
    b.poll_at = Some(Instant::now());
    let poll = request(b.poll());
    no_send(b.update(
        &poll,
        200,
        window("a", json!([{"from":"owner","clientMessageId":id},{"from":"bot","text":"ok"}])),
    ));
    assert!(b.deadline().unwrap() > Instant::now() + Duration::from_millis(900));
    no_send(b.input(Input::Enter));
}

#[test]
fn late_response_cannot_clear_other_draft_and_logout_clears_all_drafts() {
    let mut b = open(true);
    b.act(Action::Compose);
    b.input(Input::Text("first".into()));
    let (path, body) = post(b.input(Input::Enter));
    let p = request(b.act(Action::Pick("c".into())));
    b.update(&p, 200, window("c", json!([])));
    b.act(Action::Compose);
    b.input(Input::Text("second".into()));
    b.update(&path, 200, json!({"v":1,"sequence":9,"status":"accepted","clientMessageId":body["clientMessageId"]}));
    assert_eq!(b.draft().unwrap().editor.text, "second");
    assert!(b.drafts["a"].editor.text.is_empty());
    b.back().unwrap();
    let p = request(cached_frame(&mut b));
    assert_eq!(b.active.as_deref(), Some("a"));
    b.update(&p, 401, Value::Null);
    assert!(b.drafts.is_empty());
}

#[test]
fn history_merges_overlap_and_preserves_only_the_authoritative_live_window() {
    let mut b = open(true);
    let ids = |b: &Bots| b.conversation().unwrap().chat.messages.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
    let apply = |b: &mut Bots, body| {
        let path = request(b.chat().into_iter().collect());
        b.update(&path, 200, body);
    };
    let mut first = window("a", json!([]));
    first["items"] = json!([{"id":"b","kind":"text"},{"id":"c","kind":"future","from":42},{"id":"d","kind":"text"}]);
    first["earlier"] = json!(true);
    first["cursor"] = json!("cDE_-");
    apply(&mut b, first);
    let p = request(b.act(Action::Older));
    assert!(p.contains("before=cDE_-&"));
    b.update(&p, 200, json!({"bot":"a","messages":[{"id":"a"},{"id":"b"}],"earlier":false}));
    assert_eq!(ids(&b), ["a", "b", "c", "d"]);
    let mut delta = json!({"v":1,"bot":"a","revision":43,"snapshot":false,"since":41,"keep":2,
        "items":[{"id":"e","kind":"text"}],"running":true,"sequence":9,"earlier":true,"cursor":"updated",
        "roster":{"v":1,"bots":[{"id":"a","name":"Renamed"}],"capabilities":{"stop":true}}});
    apply(&mut b, delta.clone());
    assert_eq!(ids(&b), ["a", "b", "c", "d"]);
    assert_eq!(b.roster.bots.len(), 3);
    assert_eq!(b.conversation().unwrap().chat.revision, 42);
    delta["since"] = json!(42);
    delta["keep"] = json!(4);
    apply(&mut b, delta.clone());
    assert_eq!(ids(&b), ["a", "b", "c", "d"]);
    delta["keep"] = json!(2);
    apply(&mut b, delta.clone());
    assert_eq!(ids(&b), ["a", "b", "c", "e"]);
    assert_eq!(b.roster.bots.len(), 1);
    assert_eq!(b.current().unwrap().name, "Renamed");
    assert!(!b.roster.send && b.roster.stop);
    let chat = &b.conversation().unwrap().chat;
    assert!(chat.running && chat.earlier && chat.sequence == 9 && chat.revision == 43);
    assert_eq!(chat.cursor.as_deref(), Some("updated"));
    assert!(chat.messages[2].text.is_none());
    assert!(b.older().is_none());
    delta["since"] = json!(43);
    delta["revision"] = json!(5);
    delta["keep"] = json!(1);
    delta["items"] = json!([{"id":"d","kind":"text"},{"id":"e","kind":"text"}]);
    delta.as_object_mut().unwrap().remove("roster");
    apply(&mut b, delta);
    assert_eq!(ids(&b), ["a", "b", "d", "e"]);
    let mut reset = window("a", json!([]));
    reset["revision"] = json!(1);
    reset["items"] = json!([{"id":"b","kind":"text"},{"id":"d","kind":"text"}]);
    apply(&mut b, reset);
    assert_eq!(ids(&b), ["b", "d"]);
    let chat = &b.conversation().unwrap().chat;
    assert!(!chat.running && !chat.earlier && chat.cursor.is_none() && chat.sequence == 8 && chat.history == 0);
    assert_eq!(b.roster.bots.len(), 1);
}

#[test]
fn prefetch_reconciles_an_accepted_send_before_the_next_unchanged_poll() {
    let mut b = open(true);
    b.act(Action::Compose);
    b.input(Input::Text("question".into()));
    let (send, body) = post(b.input(Input::Enter));
    let id = &body["clientMessageId"];
    b.update(&send, 200, json!({"v":1,"sequence":9,"status":"accepted","clientMessageId":id}));
    assert_eq!(b.drafts["a"].queued.len(), 1);

    let list = request(b.enter("bot=c"));
    let effects = b.update(&list, 200, roster());
    let warm = effects
        .into_iter()
        .find_map(|e| match e {
            Effect::Get(path) if path.contains("&prefetch=true") => Some(path),
            _ => None,
        })
        .unwrap();
    let mut snapshot =
        window("a", json!([{"from":"owner","clientMessageId":id,"text":"question"},{"from":"bot","text":"answer"}]));
    snapshot["sequence"] = json!(10);
    snapshot["revision"] = json!(43);
    b.update(&warm, 200, snapshot);
    b.act(Action::Pick("a".into()));
    assert_eq!(b.conversation().unwrap().chat.messages.len(), 2);
    assert!(b.draft().unwrap().queued.is_empty());
    let poll = request(cached_frame(&mut b));
    assert!(poll.contains("&since=43&"));
    assert!(b.update(&poll, 204, Value::Null).is_empty());
    assert!(!b.draft().unwrap().waiting());
    assert!(b.deadline().unwrap() > Instant::now() + Duration::from_millis(900));
}

#[test]
fn prefetch_warms_without_viewing_and_unchanged_polls_do_not_redraw() {
    let mut b = Bots::default();
    let path = request(b.enter(""));
    let mut list = roster();
    list["bots"][2]["unread"] = json!(true);
    let effects = b.update(&path, 200, list);
    let mut gets = effects.into_iter().filter_map(|e| if let Effect::Get(p) = e { Some(p) } else { None });
    let main = gets.next().unwrap();
    let warm = gets.next().unwrap();
    assert!(warm.contains("bot=c&client=") && warm.contains("&prefetch=true") && !warm.contains("since="));
    b.update(&main, 200, window("a", json!([])));
    b.update(&warm, 200, window("c", json!([{"text":"cached"}])));
    let effects = b.act(Action::Pick("c".into()));
    assert!(!effects.iter().any(|e| matches!(e, Effect::Get(_) | Effect::Post(..))));
    assert_eq!(b.conversation().unwrap().chat.messages.len(), 1);
    let poll = cached_frame(&mut b);
    assert!(poll.iter().any(|e| matches!(e, Effect::Post(p,body) if p.ends_with("/left") && body["bot"]=="a" && body["client"]==b.resume.client)));
    let path = request(poll);
    assert!(path.contains("&since=42&"));
    assert!(b.update(&path, 204, Value::Null).is_empty());
    assert!(b.deadline().unwrap() > Instant::now() + Duration::from_millis(900));
    let list = request(b.refresh());
    b.update(&list, 404, Value::Null);
    assert!(b.unconfigured && b.deadline().is_none() && b.cache.is_empty());
}

#[test]
fn reenter_and_reload_after_a_roster_404_restore_the_last_bot() {
    let mut b = open(false);
    b.act(Action::Pick("c".into()));
    let client = b.resume.client.clone();
    for reload in [false, true] {
        let path = request(b.refresh());
        b.update(&path, 404, Value::Null);
        assert!(b.unconfigured && b.roster.bots.is_empty());
        let retry = request(if reload { b.refresh() } else { b.enter("") });
        assert!(!b.unconfigured && b.loaded.is_none());
        assert_eq!(b.resume.client, client);
        assert_eq!(b.roster.find("c").unwrap().name, "Helper");
        let chat = request(b.update(&retry, 200, roster()));
        assert!(chat.contains("bot=c&"));
        assert_eq!(b.current().unwrap().id, "c");
    }
}

#[test]
fn pointer_and_keyboard_preserve_draft_on_narrow_screens_and_disable_hidden_controls() {
    let mut b = open(true);
    let mut c = Canvas::new();
    c.start(340, 280, 1.0);
    let a = Area { x: 0, y: 0, w: 340, h: 280 };
    b.draw(&mut c, a);
    assert!(!b.clickable(18, 18));
    assert_eq!(b.visible_bot(), Some("a"));
    let back = b.hits.iter().find(|(_, a)| matches!(a, Action::Back)).unwrap().0;
    let mut hidden = b.click(back.x + back.w / 2, back.y + back.h / 2);
    hidden.extend(b.poll());
    assert!(hidden.iter().any(|e| matches!(e, Effect::Post(p,body) if p.ends_with("/left") && body["bot"]=="a")));
    assert!(b.visible_bot().is_none());
    b.poll_at = Some(Instant::now());
    let list = request(b.poll());
    assert_eq!(b.list_request.as_deref(), Some(list.as_str()));
    let mut updated = roster();
    updated["capabilities"] = json!({"send":true});
    b.update(&list, 200, updated);
    b.draw(&mut c, a);
    let first = b.hits.iter().find(|(_, a)| matches!(a,Action::Pick(id) if id=="a")).unwrap().0;
    b.click(first.x + 72, first.y + 8);
    b.draw(&mut c, a);
    assert!(!b.clickable(18, 18));
    let field = b.hits.iter().find(|(_, a)| matches!(a, Action::Compose)).unwrap().0;
    b.click(field.x + field.w / 2, field.y + field.h / 2);
    b.input(Input::Text("🦊 draft".into()));
    b.input(Input::Shortcut('a'));
    assert!(matches!(&b.input(Input::Shortcut('x'))[..],[Effect::Copy(s),Effect::Redraw] if s=="🦊 draft"));
    b.input(Input::Text("different".into()));
    b.input(Input::Shortcut('i'));
    b.draw(&mut c, a);
    assert!(b.details);
    no_send(b.input(Input::Enter));
    b.back();
    b.back();
    b.draw(&mut c, a);
    assert!(b.deadline().unwrap() > Instant::now() + Duration::from_secs(4) && b.picked.is_none());
    b.click(first.x + 76, first.y + 9);
    assert_eq!(b.draft().unwrap().editor.text, "different");
    let pending = request(b.enter(""));
    assert_eq!(b.visible_bot(), Some("a"));
    b.back();
    assert!(b.visible_bot().is_none());
    b.update(&pending, 200, roster());
    assert!(b.visible_bot().is_none());
}

#[test]
fn oversize_paste_is_never_truncated_into_a_send_and_edited_retries_get_a_new_id() {
    let mut b = open(true);
    b.act(Action::Compose);
    b.input(Input::Text("λ".repeat(16001)));
    no_send(b.input(Input::Enter));
    assert_eq!(b.draft().unwrap().editor.text.chars().count(), 16001);
    b.input(Input::Backspace);
    let (path, first) = post(b.input(Input::Enter));
    no_send(b.update(&path, 0, Value::Null));
    b.input(Input::Backspace);
    let (_, second) = post(b.input(Input::Enter));
    assert_ne!(first["clientMessageId"], second["clientMessageId"]);
}

#[test]
fn failed_retries_and_cancelled_requests_do_not_retire_an_unconfirmed_id() {
    let mut b = open(true);
    b.act(Action::Compose);
    b.input(Input::Text("keep this".into()));
    let (path, body) = post(b.input(Input::Enter));
    no_send(b.update(&path, 502, json!({"outcome":"unknown"})));
    let id = &body["clientMessageId"];
    for (status, response) in [
        (502, json!({"outcome":"not_dispatched"})),
        (502, json!({"outcome":"rejected"})),
        (502, json!({"outcome":"rejected","clientMessageId":id,"error":"event read failed"})),
        (502, json!({"outcome":"rejected","clientMessageId":"other"})),
        (0, Value::Null),
        (404, json!({"error":"missing bot"})),
        (409, json!({"error":"busy"})),
        (403, json!({"error":"disabled"})),
    ] {
        let (retry, repeated) = post(b.input(Input::Enter));
        assert_eq!(repeated, body);
        no_send(b.update(&retry, status, response));
        assert!(b.draft().unwrap().uncertain);
        assert_eq!(b.draft().unwrap().error.as_deref(), Some("Delivery unconfirmed. Retry safely."));
        no_send(b.input(Input::Escape));
        assert_eq!(b.draft().unwrap().editor.text, "keep this");
        if status == 403 {
            assert!(!b.roster.send);
            b.roster.send = true;
        }
        no_send(b.input(Input::Enter));
    }
    let (retry, repeated) = post(b.input(Input::Enter));
    assert_eq!(repeated, body);
    no_send(b.update(&retry, 200, json!({"v":1,"sequence":9,"status":"accepted","clientMessageId":id})));
    assert!(!b.draft().unwrap().uncertain);
    assert_eq!(b.draft().unwrap().queued.len(), 1);
    no_send(b.input(Input::Enter));
}

#[test]
fn legacy_rejection_reuses_the_id_and_queued_messages_wait_for_each_echo() {
    let mut b = open(true);
    b.act(Action::Compose);
    b.input(Input::Text("first".into()));
    let (path, original) = post(b.input(Input::Enter));
    no_send(b.update(
        &path,
        502,
        json!({"outcome":"rejected","clientMessageId":original["clientMessageId"],"error":"refused"}),
    ));
    let (path, first) = post(b.input(Input::Enter));
    assert_eq!(first, original);
    let accepted =
        |body: &Value| json!({"v":1,"sequence":9,"status":"accepted","clientMessageId":body["clientMessageId"]});
    let p = request(b.update(&path, 200, accepted(&first)));
    b.update(&p, 200, window("a", json!([])));
    assert_eq!(b.draft().unwrap().queued[0].text.as_deref(), Some("first"));
    b.input(Input::Text("second".into()));
    let (path, second) = post(b.input(Input::Enter));
    let p = request(b.update(&path, 200, accepted(&second)));
    assert_eq!(b.draft().unwrap().queued.len(), 2);
    let echo = |v: &Value| json!({"from":"owner","clientMessageId":v["clientMessageId"]});
    b.update(&p, 200, window("a", json!([echo(&first)])));
    assert_eq!(b.draft().unwrap().queued.len(), 1);
    assert_eq!(b.draft().unwrap().queued[0].text.as_deref(), Some("second"));
    let p = request(b.chat().into_iter().collect());
    b.update(&p, 200, window("a", json!([echo(&first), echo(&second)])));
    assert!(b.draft().unwrap().queued.is_empty());
    b.input(Input::Text("not\0valid".into()));
    no_send(b.input(Input::Enter));
}

#[test]
fn bot_switch_follows_the_name_when_copy_replaces_the_header() {
    let mut b = open(true);
    let path = request(b.chat().into_iter().collect());
    b.update(&path, 200, window("a", json!([{"from":"bot","text":"Hello"}])));
    let mut c = Canvas::new();
    c.start(1230, 704, 1.37);
    let view = Area { x: 56, y: 0, w: c.width() - 56, h: c.height() };
    for copying in [false, true] {
        if copying {
            b.act(Action::Message(0));
        }
        b.draw(&mut c, view);
        let mut switches = b.hits.iter().filter(|(_, action)| matches!(action, Action::Switch));
        let area = switches.next().unwrap().0;
        assert!(switches.next().is_none());
        assert_eq!(area.y > view.h / 2, copying);
        no_send(b.click(area.x + area.w / 2, area.y + area.h / 2));
        assert!(b.focus == Focus::Search);
        b.input(Input::Escape);
    }
    b.act(Action::Message(0));
    b.draw(&mut c, view);
    let reply = b.hits.iter().find(|(_, action)| matches!(action, Action::Reply(0))).unwrap().0;
    no_send(b.click(reply.x + 1, reply.y + 1));
    assert!(b.focus == Focus::Compose && b.draft().unwrap().has_reply());
    b.input(Input::Text("Draft".into()));
    no_send(b.input(Input::Escape));
    assert!(b.focus == Focus::Compose && !b.draft().unwrap().has_reply());
    assert_eq!(b.typed(), "Draft");
}

#[test]
fn first_show_enters_restored_bots_once_without_overriding_navigation() {
    let mut b = Bots::default();
    let path = request(b.visibility(true));
    assert!(path.starts_with("/api/bots/native/roster?"));
    assert!(b.visibility(true).is_empty());
    b.update(&path, 200, roster());
    assert_eq!(b.current().unwrap().id, "a");

    let mut b = Bots::default();
    let path = request(b.enter("bot=c"));
    assert!(b.visibility(true).is_empty());
    b.update(&path, 200, roster());
    assert_eq!(b.current().unwrap().id, "c");
}

#[test]
fn message_lookup_needs_two_characters_and_releases_presence_on_clear_hide_exit_and_refusal() {
    let mut b = open(false);
    b.poll_at = None;
    b.act(Action::Search);
    assert!(b.deadline().is_none());
    no_send(b.input(Input::Text("🍏".into())));
    assert!(b.deadline().is_none());
    no_send(b.input(Input::Text("x".into())));
    assert!(b.deadline().is_some());
    no_send(b.input(Input::Backspace));
    assert!(b.deadline().is_none());
    b.input(Input::Text("x".into()));
    b.lookup.due = Some(Instant::now());
    let (opening, open) = post(b.poll());
    assert!(open["open"] == true && open["client"] != b.resume.client);
    assert!(b.lookup.deadline().is_none());
    assert!(post(b.input(Input::Escape)).1["open"] == false);
    assert!(b.update(&opening, 200, json!({"v":1,"ok":true})).is_empty());
    for finish in ["clear", "hide", "exit", "refused"] {
        b.act(Action::Search);
        b.input(Input::Shortcut('a'));
        b.input(Input::Text("rain".into()));
        b.lookup.due = Some(Instant::now());
        let (opening, _) = post(b.poll());
        b.update(&opening, 200, json!({"v":1,"ok":true}));
        let (read, payload) = post(b.poll());
        assert!(payload["endpoint"] == "searchThreads" && payload["body"]["query"] == "rain");
        assert!(b.lookup.renew.is_some() && b.lookup.due.is_none());
        let effects = match finish {
            "clear" => b.act(Action::Clear),
            "hide" => b.visibility(false),
            "exit" => b.enter("bot=a"),
            _ => b.update(&read, 403, Value::Null),
        };
        assert!(effects.iter().any(|e| matches!(e,Effect::Post(_,v) if v["open"]==false)));
        assert!(b.lookup.deadline().is_none() && b.lookup.results.is_empty());
        assert!(b.update(&read, 200, json!({"v":1,"matches":[]})).is_empty());
        if finish == "hide" {
            b.visibility(true);
        }
    }
}

#[test]
fn message_hit_ignores_stale_results_and_positions_after_loading_older_history() {
    let mut b = open(false);
    b.act(Action::Search);
    b.input(Input::Text("rain".into()));
    b.lookup.due = Some(Instant::now());
    let (opening, _) = post(b.poll());
    b.update(&opening, 200, json!({"v":1,"ok":true}));
    let (old, _) = post(b.poll());
    b.input(Input::Text("y".into()));
    let matches = json!({"v":1,"matches":[
        {"threadId":"missing","snippet":"Rainy","source":"assistant"},
        {"threadId":"c","snippet":"Rainy","messageId":"earlier","messageCreatedAt":"2026-12-10T01:00:00Z","source":"assistant"}
    ]});
    b.update(&old, 200, matches.clone());
    assert!(b.lookup.results.is_empty());
    b.lookup.due = Some(Instant::now());
    let (path, _) = post(b.poll());
    b.update(&path, 200, matches);
    assert!(b.lookup.results.len() == 1);
    let chat = request(b.act(Action::Found(0)));
    let mut data = window("c", Value::Array((0..40).map(|i| json!({"text":i.to_string(),"from":"bot"})).collect()));
    data["earlier"] = json!(true);
    data["cursor"] = json!("page2");
    let older = request(b.update(&chat, 200, data));
    assert!(older.starts_with("/api/bots/conversation?bot=c&before=page2&"));
    b.update(
        &older,
        200,
        json!({"bot":"c","messages":[{"id":"old","text":"Rainy","at":"2026-12-10T01:00:00Z","from":"bot"}]}),
    );
    let mut c = Canvas::new();
    c.start(1024, 600, 1.);
    b.draw(&mut c, Area { x: 0, y: 0, w: 1024, h: 600 });
    assert!(b.transcript.target.is_none() && b.transcript.scroll.y < 100 && b.transcript.scroll.max > 500);
}

#[test]
fn message_lookup_ignores_late_replies_after_clear_or_hide_and_resumes_after_show() {
    let matches = json!({"v":1,"matches":[{"threadId":"a","snippet":"Rainy","source":"assistant"}]});
    let mut b = open(false);
    b.poll_at = None;
    b.act(Action::Search);
    b.input(Input::Text("rain".into()));
    b.lookup.due = Some(Instant::now());
    let (opening, _) = post(b.poll());
    b.update(&opening, 200, json!({"v":1,"ok":true}));
    let (read, _) = post(b.poll());
    let effects = b.act(Action::Clear);
    assert!(effects.iter().any(|e| matches!(e, Effect::Post(_, v) if v["open"] == false)));
    assert!(b.search.text.is_empty() && b.lookup.deadline().is_none() && b.lookup.results.is_empty());
    assert!(b.update(&read, 200, matches.clone()).is_empty());
    assert!(b.lookup.results.is_empty() && b.lookup.deadline().is_none());

    b.input(Input::Shortcut('f'));
    b.input(Input::Text("rain".into()));
    b.lookup.due = Some(Instant::now());
    let (opening, _) = post(b.poll());
    b.update(&opening, 200, json!({"v":1,"ok":true}));
    let (stale, _) = post(b.poll());
    b.update(&stale, 200, matches.clone());
    assert_eq!(b.lookup.results.len(), 1);
    b.input(Input::Text("y".into()));
    let (hidden, _) = post({
        b.lookup.due = Some(Instant::now());
        b.poll()
    });
    let effects = b.visibility(false);
    assert!(effects.iter().any(|e| matches!(e, Effect::Post(_, v) if v["open"] == false)));
    assert!(b.lookup.deadline().is_none() && b.lookup.results.is_empty());
    assert!(b.update(&hidden, 200, matches.clone()).is_empty());
    assert!(b.lookup.results.is_empty() && b.lookup.deadline().is_none());
    assert!(b.poll().is_empty());
    assert!(b.input(Input::Text("x".into())).is_empty());

    let effects = b.visibility(true);
    assert!(effects.iter().any(|e| matches!(e, Effect::Get(_))));
    assert!(b.lookup.due.is_some());
    b.lookup.due = Some(Instant::now());
    let (reopened, payload) = post(b.poll());
    assert!(payload["open"] == true && payload["client"] == format!("{}-search", b.resume.client));
    b.update(&reopened, 200, json!({"v":1,"ok":true}));
    let (retry, payload) = post(b.poll());
    assert!(payload["endpoint"] == "searchThreads" && payload["body"]["query"] == "rainy");
    assert!(b.lookup.results.is_empty());
    b.update(&retry, 200, matches);
    assert_eq!(b.lookup.results.len(), 1);
}
