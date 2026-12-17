use super::*;

fn setup() -> Forge {
    let mut f = Forge::default();
    f.enter("view=queue");
    f.update(
        OPTIONS,
        200,
        json!({
            "repos":[{"name":"app","recipes":["test","lint","build"]}],
            "batch_recipes":["test","lint","unlisted","test","build"],
            "workers":[
                {"id":"a","online":true,"recipes":[
                    {"repo":"app","recipe":"test","eligible":true},
                    {"repo":"app","recipe":"lint","eligible":false,"reason":"Low memory"}]},
                {"id":"b","online":true,"recipes":[{"repo":"app","recipe":"lint","eligible":true}]}
            ]
        }),
    );
    f.update(LIST, 206, json!([]));
    f
}

fn post(f: &mut Forge, path: &str) -> Value {
    let actions = f.activate(Action::Queue);
    let [Effect::Post(url, body)] = actions.as_slice() else { panic!("expected a single request") };
    assert_eq!(url, path);
    body.clone()
}

#[test]
fn placement_is_checked_per_part_and_refresh_never_reposts() {
    let mut f = setup();
    assert!(f.partial);
    f.activate(Action::Pin("a".into()));
    let single = post(&mut f, JOBS);
    assert_eq!(single, json!({"repo":"app","recipe":"test","idempotency_key":single["idempotency_key"],"worker":"a"}));
    assert!(f.submit().is_empty());
    f.update(JOBS, 0, Value::Null);
    f.activate(Action::Multiple);
    assert!(f.issue().unwrap().contains("Low memory"));
    assert!(f.submit().is_empty());
    f.activate(Action::Pin(String::new()));
    let batch = post(&mut f, BATCHES);
    assert_eq!(batch, json!({"repo":"app","recipes":["test","lint"],"idempotency_key":batch["idempotency_key"]}));
    assert_ne!(single["idempotency_key"], batch["idempotency_key"]);
    let mut reply = json!({"id":20,"repo":"app","state":"queued","parts":[
        {"id":20,"repo":"app","recipe":"test","state":"queued","worker":"a"},
        {"id":21,"repo":"app","recipe":"lint","state":"queued","worker":"b","dispatch_error":"pending"}
    ]});
    f.update(BATCHES, 201, reply.clone());
    assert_eq!(f.batch.as_ref().unwrap().status(), State::Unknown);
    let poll = f.refresh();
    assert!(poll.iter().all(|a| matches!(a, Effect::Get(_))));
    assert!(poll.iter().any(|a| matches!(a,Effect::Get(p) if p=="/api/jobs/batches/20")));
    f.activate(Action::Close);
    assert_eq!(post(&mut f, BATCHES), batch);
    reply["parts"][1]["dispatch_error"] = Value::Null;
    reply["parts"][1]["state"] = json!("failed");
    reply["parts"][0]["state"] = json!("succeeded");
    reply["state"] = json!("partial");
    reply["duplicate"] = json!(true);
    f.update(BATCHES, 200, reply);
    assert!(f.feedback.as_ref().unwrap().0.ends_with("Partial failure"));
    f.activate(Action::Close);
    assert_ne!(post(&mut f, BATCHES), batch);
}

#[test]
fn single_retry_survives_navigation_and_ambiguous_replies() {
    let mut f = setup();
    let first = post(&mut f, JOBS);
    assert!(first.get("worker").is_none());
    let mut result = json!({"job":{"id":31,"state":"unknown","repo":"app","recipe":"test"}});
    for (status, body) in [(503, Value::Null), (201, json!({"job":{}})), (200, result.clone())] {
        f.update(JOBS, status, body);
        f.enter("repo=%61pp");
        assert_eq!(post(&mut f, JOBS), first);
    }
    result["job"]["state"] = json!("failed");
    f.update(JOBS, 200, result);
    assert!(f.feedback.as_ref().unwrap().0.ends_with("Failed"));
    assert_ne!(post(&mut f, JOBS), first);
}

#[test]
fn stop_requires_a_live_job_and_distinguishes_a_pending_stop() {
    let mut f = setup();
    let path = "/api/jobs/1000000000123";
    let id = 1000000000123i64;
    let mut j = json!({"id":id,"repo":"app","recipe":"test","state":"running"});
    assert!(f.enter("job=1000000000123").iter().any(|a| matches!(a,Effect::Get(url) if url==path)));
    f.update(path, 200, j.clone());
    f.input(Input::Escape);
    assert!(!f.activate(Action::Stop(id)).iter().any(|a| matches!(a, Effect::Post(..))));
    f.update(LIST, 200, json!([j]));
    let cancel = format!("{path}/cancel");
    assert!(matches!(&f.activate(Action::Stop(id))[..],[Effect::Post(url,body)] if url==&cancel && body==&json!({})));
    j["cancel_requested"] = json!(true);
    f.update(&cancel, 200, j);
    assert!(f.notice.unwrap().0.starts_with("Asked the worker"));
    assert!(!f.jobs[0].cancellable());
}

#[test]
fn batch_limits_and_unavailable_workers_hold_across_polls() {
    let mut f = setup();
    let names: Vec<_> = (1..=9).map(|i| format!("build-{i}")).collect();
    let capabilities: Vec<_> = names.iter().map(|n| json!({"repo":"app","recipe":n,"eligible":true})).collect();
    let mut opts = json!({"repos":[{"name":"app","recipes":names}],"batch_recipes":names,
        "workers":[{"id":"a","online":true,"recipes":capabilities}]});
    f.update(OPTIONS, 200, opts.clone());
    f.activate(Action::Multiple);
    f.activate(Action::Toggle(names[0].clone()));
    assert!(f.submit().is_empty());
    for name in names.iter().skip(2).chain(names.first()) {
        f.activate(Action::Toggle(name.clone()));
    }
    assert_eq!(f.run.recipes, &names[1..]);
    f.activate(Action::Pin("a".into()));
    f.update(LIST, 503, Value::Null);
    assert!(f.submit().is_empty());
    f.update(LIST, 200, json!([]));
    opts["workers"][0]["online"] = json!(false);
    f.update(OPTIONS, 200, opts.clone());
    assert!(f.submit().is_empty());
    opts["workers"][0]["online"] = json!(true);
    f.update(OPTIONS, 200, opts);
    let body = post(&mut f, BATCHES);
    assert_eq!(body["recipes"], json!(&names[1..]));
    assert_eq!(body["worker"], "a");
}

#[test]
fn short_viewport_scrolls_to_form_and_dialog_takes_over_pointer_targets() {
    let mut f = setup();
    let mut c = Canvas::new();
    let a = Area { x: 0, y: 0, w: 340, h: 280 };
    let draw = |f: &mut Forge, c: &mut Canvas| {
        c.start(340, 280, 1.);
        f.draw(c, a);
    };
    draw(&mut f, &mut c);
    assert!(!f.clickable(18, 18));
    assert!(f.clickable(318, 18));
    f.input(Input::End);
    draw(&mut f, &mut c);
    assert!(f.input(Input::Down).is_empty());
    let strip = crate::shell::chrome::head(280);
    assert!(f.targets.iter().all(|(r, a)| match a {
        Action::Workers(_) | Action::Refresh => r.y >= 0 && r.y + r.h <= strip,
        _ => r.y >= strip,
    }));
    let field = f.targets.iter().find(|(_, a)| matches!(a, Action::Open(Dialog::Recipes))).unwrap().0;
    assert!(f.clickable(field.x + 4, field.y + 4));
    f.click(field.x + 4, field.y + 4);
    draw(&mut f, &mut c);
    assert!(f.targets.iter().any(|(_, a)| matches!(a, Action::Multiple)));
    assert!(f.targets.iter().all(|(_, a)| matches!(a, Action::Multiple | Action::Pick(..) | Action::Close)));
    f.input(Input::Escape);
    draw(&mut f, &mut c);
    assert!(f.targets.iter().any(|(_, a)| matches!(a, Action::Queue)));
    f.update(LIST, 503, Value::Null);
    draw(&mut f, &mut c);
    assert!(!f.targets.iter().any(|(_, a)| matches!(a, Action::Queue)));
}

#[test]
fn single_repo_workers_and_job_details_are_reachable_from_their_rows() {
    let mut f = setup();
    let id = 1_000_000_000_123i64;
    f.update(LIST, 200, json!([{"id":id,"repo":"app","recipe":"test","state":"running","batch_id":72,"worker":"a"}]));
    let mut c = Canvas::new();
    let draw = |f: &mut Forge, c: &mut Canvas| {
        c.start(1230, 704, 1.37);
        let area = Area { x: 200, y: 0, w: c.width() - 200, h: c.height() };
        f.draw(c, area);
    };
    let click = |f: &mut Forge, predicate: fn(&Action) -> bool| {
        let r = f.targets.iter().find(|(_, act)| predicate(act)).unwrap().0;
        f.click(r.x + r.w / 2, r.y + r.h / 2)
    };
    draw(&mut f, &mut c);
    assert!(!f.targets.iter().any(|(_, a)| matches!(a, Action::Inspect(_) | Action::Open(Dialog::Repos))));
    assert!(f.targets.iter().any(|(_, a)| matches!(a, Action::Stop(_))));
    let effects = click(&mut f, |a| matches!(a, Action::Open(Dialog::Job(_))));
    assert!(effects.iter().any(|e| matches!(e,Effect::Get(path) if path=="/api/jobs/1000000000123")));
    draw(&mut f, &mut c);
    assert!(f.targets.iter().any(|(_, a)| matches!(a, Action::Open(Dialog::Batch(72)))));
    f.input(Input::Escape);
    draw(&mut f, &mut c);
    click(&mut f, |a| matches!(a, Action::Workers(true)));
    draw(&mut f, &mut c);
    click(&mut f, |a| matches!(a,Action::Inspect(id) if id=="a"));
    draw(&mut f, &mut c);
    click(&mut f, |a| matches!(a, Action::Pin(_)));
    assert_eq!(f.run.worker, "a");
    assert!(!f.workers);
    assert!(f.dialog.is_none());
}

fn cached_job() -> Forge {
    let mut source = setup();
    source.update(LIST, 200, json!([{"id":17,"repo":"app","recipe":"test","state":"running"}]));
    source.activate(Action::Open(Dialog::Job(17)));
    let mut f = Forge::default();
    f.restore(source.save());
    f
}

#[test]
fn cached_job_cannot_cancel_or_queue_until_both_feeds_arrive() {
    let mut f = cached_job();
    assert!(matches!(f.activate(Action::Open(Dialog::Job(17))).as_slice(), [Effect::Get(_)]));
    assert!(f.activate(Action::Stop(17)).is_empty());
    assert!(f.activate(Action::Queue).is_empty());
    f.update(LIST, 200, json!([{"id":17,"repo":"app","recipe":"test","state":"running"}]));
    assert!(f.cached.is_some());
    assert!(f.activate(Action::Queue).is_empty());
    f.update(OPTIONS, 200, json!({"repos":[{"name":"app","recipes":["test"]}]}));
    assert!(f.cached.is_none());
    assert!(matches!(f.activate(Action::Stop(17)).as_slice(), [Effect::Post(..)]));
}

#[test]
fn cached_detail_does_not_outlive_its_job() {
    let mut f = cached_job();
    assert!(f.detail.is_some());
    f.update(LIST, 200, json!([]));
    assert!(f.dialog.is_none() && f.detail.is_none());
    let mut f = cached_job();
    f.update("/api/jobs/17", 404, Value::Null);
    assert!(f.dialog.is_none() && f.detail.is_none());
}

#[test]
fn retry_is_pinned_to_the_failed_snapshot_and_fresh_permissions() {
    let mut f = setup();
    let job = json!({"id":42,"repo":"app","recipe":"test","state":"failed","snapshot":"b".repeat(64),"agent":"OpenCode","diagnostic":"FAIL parse_frame"});
    f.update(LIST, 200, json!([job]));
    let retry = |f: &mut Forge| {
        let effects = f.activate(Action::Retry(42));
        let [Effect::Post(path, body)] = effects.as_slice() else { panic!("missing retry") };
        assert_eq!(path, JOBS);
        assert_eq!(body["expected_snapshot"], "b".repeat(64));
        assert_eq!(body["recipe"], "test");
        body.clone()
    };
    let body = retry(&mut f);
    assert!(f.activate(Action::Retry(42)).is_empty());
    f.update(JOBS, 503, Value::Null);
    assert_eq!(retry(&mut f), body);
    f.update(JOBS, 409, json!({"error":"Checkout changed."}));
    f.update(OPTIONS, 503, Value::Null);
    assert!(f.activate(Action::Retry(42)).is_empty());
}

#[test]
fn refreshed_history_preserves_open_log_without_persisting_it() {
    let mut f = setup();
    let mut j = json!({"id":2,"repo":"app","recipe":"test","state":"failed","snapshot":"a".repeat(64)});
    f.update(LIST, 200, json!([j]));
    f.activate(Action::Open(Dialog::Job(2)));
    j["log"] = json!("sample log");
    f.update("/api/jobs/2", 200, j.clone());
    j["log"] = Value::Null;
    f.update(LIST, 200, json!([j]));
    assert_eq!(f.job(2).unwrap().log.as_deref(), Some("sample log"));
    assert!(!serde_json::to_string(&f.save()).unwrap().contains("sample log"));
}

#[test]
fn disabled_forge_removes_cached_rows_dialog_and_actions() {
    let mut f = cached_job();
    f.update(OPTIONS, 404, Value::Null);
    f.update(LIST, 404, Value::Null);
    assert!(f.disabled() && f.dialog.is_none() && f.jobs.is_empty() && f.opts.repos.is_empty());
    let mut c = Canvas::new();
    c.start(1600, 1000, 1.);
    f.draw(&mut c, Area { x: 220, y: 0, w: 1380, h: 1000 });
    assert!(f.targets.iter().all(|(_, a)| matches!(a, Action::Refresh)));
    assert!(f.activate(Action::Queue).is_empty());
}

#[test]
fn visible_poll_wakes_from_idle_and_retire_old_receipts_on_authoritative_updates() {
    let mut f = setup();
    f.update(LIST, 200, json!([]));
    let [Effect::Get(probe)] = &f.poll()[..] else { panic!("expected one conditional request") };
    assert!(probe.ends_with("&idle_after=0"));
    assert!(f.update(probe, 204, Value::Null).is_empty());
    let job = json!({"id":17,"repo":"app","recipe":"test","state":"running","lease_until_ms":1});
    let next = f.update(probe, 200, json!([job]));
    assert!(next.iter().any(|e| matches!(e, Effect::Get(p) if p == OPTIONS)));
    assert_eq!(f.jobs[0].status(), State::Running);
    assert!(matches!(f.poll().as_slice(), [Effect::Get(p)] if p == LIST));
    let after = f.update(LIST, 200, json!([job]));
    assert!(after.iter().any(|e| matches!(e, Effect::Get(p) if p == OPTIONS)));
    f.feedback = Some(("test · Queued".into(), SUB));
    f.notice = Some(("Asked the worker to stop test.".into(), SUB));
    f.activate(Action::Open(Dialog::Job(17)));
    f.update(LIST, 200, json!([{"id":17,"repo":"app","recipe":"test","state":"cancelled","cancel_requested":true}]));
    assert_eq!(f.job(17).unwrap().label(), "Cancelled");
    assert!(f.feedback.is_none() && f.notice.is_none());
    f.update(OPTIONS, 404, Value::Null);
    assert!(f.deadline().is_none());
}

#[test]
fn press_on_stop_remains_bound_to_that_job_through_a_reordered_frame() {
    let mut f = setup();
    let a = json!({"id":17,"repo":"app","recipe":"test","state":"running"});
    let b = json!({"id":18,"repo":"app","recipe":"lint","state":"running"});
    let mut c = Canvas::new();
    let draw = |f: &mut Forge, c: &mut Canvas| {
        c.start(3440, 1440, 1.3333);
        let area = Area { x: 220, y: 0, w: c.width() - 220, h: c.height() };
        f.draw(c, area);
    };
    f.update(LIST, 200, json!([a, b]));
    draw(&mut f, &mut c);
    let stop = f.targets.iter().find(|(_, action)| matches!(action, Action::Stop(17))).unwrap().0;
    let (x, y) = (stop.x + stop.w / 2, stop.y + stop.h / 2);
    assert_eq!(f.targets.iter().filter(|(r, _)| r.contains(x, y)).count(), 1);
    // Desktop delivers click on press. Release only clears the pressed paint.
    let effects = f.click(x, y);
    f.update(LIST, 200, json!([b, a]));
    draw(&mut f, &mut c);
    assert!(f.dialog.is_none());
    assert_eq!(f.cancelling, Some(17));
    assert!(f.activate(Action::Stop(17)).is_empty());
    assert!(matches!(effects.first(), Some(Effect::Post(path,_)) if path == "/api/jobs/17/cancel"));
}

#[test]
fn job_finishing_before_press_cannot_redirect_a_stop() {
    let mut f = setup();
    f.update(LIST, 200, json!([{"id":17,"repo":"app","recipe":"test","state":"running"}]));
    f.update(
        LIST,
        200,
        json!([
            {"id":18,"repo":"app","recipe":"test","state":"running"},
            {"id":17,"repo":"app","recipe":"test","state":"succeeded"}
        ]),
    );
    assert!(!f.activate(Action::Stop(17)).iter().any(|e| matches!(e, Effect::Post(..))));
    assert!(f.cancelling.is_none());
}

#[test]
fn shared_recipe_has_one_selectable_node_and_workers_show_inventory() {
    let mut f = setup();
    f.update(
        OPTIONS,
        200,
        json!({"repos":[{"name":"app","recipes":["quiet","quiet"]},
        {"name":"internal","recipes":["quiet"]}],"workers":[{"id":"a","online":true}]}),
    );
    f.activate(Action::SelectRepo("internal".into()));
    let mut c = Canvas::new();
    let area = Area { x: 220, y: 0, w: 1380, h: 1000 };
    c.start(1600, 1000, 1.);
    f.draw(&mut c, area);
    let mut picks = f.targets.iter().filter_map(|(_, a)| match a {
        Action::Pick(repo, recipe) if recipe == "quiet" => Some(repo.as_str()),
        _ => None,
    });
    assert_eq!(picks.next(), Some("internal"));
    assert_eq!(picks.next(), None);
    f.activate(Action::Workers(true));
    c.start(1600, 1000, 1.);
    f.draw(&mut c, area);
    assert!(f.targets.iter().any(|(_, a)| matches!(a, Action::Inspect(_))));
    assert!(!f.targets.iter().any(|(_, a)| matches!(a, Action::Pick(..))));
}

#[test]
fn late_worker_receipt_can_change_the_list_without_a_new_id() {
    let mut f = setup();
    let mut row = json!({"id":17,"repo":"app","recipe":"test","state":"unknown","dispatch_error":"deadline elapsed"});
    f.update(LIST, 200, json!([row]));
    f.activate(Action::Open(Dialog::Job(17)));
    let poll = f.poll();
    assert!(poll.iter().any(|e| matches!(e, Effect::Get(p) if p == LIST)));
    row["state"] = json!("succeeded");
    row["dispatch_error"] = Value::Null;
    f.update(LIST, 200, json!([row]));
    assert_eq!(f.job(17).unwrap().status(), State::Succeeded);
    assert!(matches!(f.poll().as_slice(),[Effect::Get(p)] if p.ends_with("&idle_after=17")));
}

#[test]
fn worker_intervals_survive_skew_and_an_old_worker_does_not_imply_zero() {
    let mut row = json!({"id":17,"repo":"app","recipe":"test","state":"running",
        "started_ms":9_000_000,"created_ms":1,"updated_ms":9_005_000,
        "timing":{"queued_ms":3200,"elapsed_ms":5000,"updated_ago_ms":0}});
    let parse = |j: &Value| serde_json::from_value::<Job>(j.clone()).unwrap();
    assert_eq!(parse(&row).elapsed(), Some(5000));
    row["state"] = json!("queued");
    assert_eq!(parse(&row).elapsed(), Some(3200));
    row["state"] = json!("running");
    row["timing"] = Value::Null;
    assert_eq!(parse(&row).elapsed(), None);
    row["state"] = json!("succeeded");
    assert_eq!(parse(&row).elapsed(), Some(5000));
}

#[test]
fn visible_idle_and_running_checks_fit_the_two_second_budget() {
    let mut f = setup();
    for rows in [json!([]), json!([{"id":17,"repo":"app","recipe":"test","state":"running"}])] {
        f.update(LIST, 200, rows);
        assert!(f.deadline().unwrap() < Instant::now() + Duration::from_millis(1500));
    }
}

#[test]
fn wide_queue_uses_available_width_and_stop_posts_on_press() {
    let mut f = setup();
    f.update(LIST, 200, json!([{"id":17,"repo":"app","recipe":"test","state":"running"}]));
    let mut c = Canvas::new();
    c.start(3440, 1440, 1.3333);
    let area = Area { x: 220, y: 0, w: c.width() - 220, h: c.height() };
    f.draw(&mut c, area);
    let hit = f.targets.iter().find(|(r, _)| r.w == 58 && r.y > 200).unwrap().0;
    assert!(hit.x + hit.w >= area.x + area.w - 45);
    assert!(matches!(f.click(hit.x+9,hit.y+9).first(), Some(Effect::Post(p,_)) if p=="/api/jobs/17/cancel"));
}

#[test]
fn press_alone_posts_stop() {
    let mut f = setup();
    f.update(LIST, 200, json!([{"id":17,"repo":"app","recipe":"test","state":"running"}]));
    let mut c = Canvas::new();
    c.start(1200, 800, 1.);
    f.draw(&mut c, Area { x: 220, y: 0, w: 980, h: 800 });
    let hit = f.targets.iter().find(|(r, _)| r.w == 58 && r.y > 200).unwrap().0;
    assert!(matches!(f.click(hit.x+9,hit.y+9).first(), Some(Effect::Post(p,_)) if p=="/api/jobs/17/cancel"));
}

#[test]
fn job_details_link_back_to_the_reported_model() {
    let mut f = setup();
    f.enter("job=20");
    f.update(STATUS, 200, json!({"local_models":true}));
    f.update(
        "/api/jobs/20",
        200,
        json!({"id":20,"state":"running","recipe":"review","repo":"app","worker":"b",
        "model_usage":[{"model":"oak-v2-1","input_tokens":140,"output_tokens":20}]}),
    );
    let mut c = Canvas::new();
    c.start(1440, 900, 1.);
    f.draw(&mut c, Area { x: 220, y: 0, w: 1220, h: 900 });
    let a = f
        .targets
        .iter()
        .find(|(_, a)| matches!(a,Action::Navigate(url) if url=="#/local-models?model=oak-v2-1"))
        .unwrap()
        .0;
    assert!(matches!(&f.click(a.x+4,a.y+4)[..],[Effect::Navigate(url)] if url=="#/local-models?model=oak-v2-1"));
}
