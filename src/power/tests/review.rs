use super::*;

#[test]
fn hostname_only_needs_fresh_positive_placement() {
    let mut cfg = config();
    cfg["protected"] = json!({"hosts":[],"guests":[]});
    let mut power = build(cfg, &Mock::default().into()).unwrap();
    power.local = local::Local::from_hints(std::iter::empty(), "", "mirror");
    let monitor = Monitor::new(settings(), Cache::default());
    let denied = |id| power.check_placement(&monitor, id).is_err();
    assert!(denied("hvx3/108"), "no placement, guest exposed");
    assert!(denied("hvx3"), "no placement, node exposed");
    *monitor.cache.write().unwrap() = hub_cache();
    assert!(!denied("hvx3/108"));
    assert!(!denied("hvx3"));
    monitor.cache.write().unwrap().hosts.get_mut("hvx2").unwrap().error = Some("offline".into());
    assert!(denied("hvx3/108"), "stale placement");
    *monitor.cache.write().unwrap() = hub_cache();
    monitor.cache.write().unwrap().hosts.get_mut("hvx2").unwrap().data.as_mut().unwrap().guests[0].name =
        Some("ct-mirror".into());
    assert!(denied("hvx3/108"), "mismatched name");
    assert!(denied("hvx3"));
}

#[test]
fn restart_orders_the_interruption_inside_the_second() {
    let conn = Connection::open_in_memory().unwrap();
    init_schema(&conn).unwrap();
    let p = build(config(), &Mock::with(vec![])).unwrap();
    let op = insert_op(
        &conn,
        "crash",
        &p.target("hvx3/108").unwrap().view,
        Action::Shutdown,
        now(),
        Duration::from_secs(90),
    )
    .unwrap();
    let before = fleet::unix_micros();
    settle_interrupted(&conn, fleet::unix_micros()).unwrap();
    let end = get_op(&conn, op.id).unwrap().unwrap();
    assert!(end.finished_us.is_some_and(|us| us >= before), "settlement lost microseconds");
    let us = end.finished_us.unwrap();
    assert!(!end.superseded_by(Some(us - 1)));
    assert!(end.superseded_by(Some(us + 1)));
}

#[tokio::test]
async fn failed_completion_write_is_terminal_for_poll_reload_and_activity() {
    let app = App::new(Mock::with(vec![hvx1("media", json!([]))])).await;
    let c = app.login().await;
    app.db
        .call(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER refuse_end BEFORE UPDATE ON power_operations BEGIN SELECT RAISE(FAIL,'fixture'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let id = app.preview(&c, "hvx1/107").await;
    let (code, body) = app.execute(&c, &id, "hvx1/107", "hvx1/107").await;
    assert_eq!(code, 202);
    let op = body["operation"]["id"].as_i64().unwrap();
    for _ in 0..100 {
        if !app.power.is_busy() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let (_, row) = app.call("GET", &format!("/api/power/operations/{op}"), Some(&c), false, None).await;
    assert_eq!(row["state"], "unknown", "{row}");
    assert!(row["finished_us"].is_u64());
    assert!(row["detail"].as_str().unwrap().contains("record"));
    let (_, targets) = app.call("GET", "/api/power/targets", Some(&c), false, None).await;
    assert_eq!(targets["active"], json!([]));
    let (_, activity) = app.call("GET", "/api/activity", Some(&c), false, None).await;
    assert_eq!(activity["entries"][0]["result"], "unknown");
}

#[tokio::test]
async fn restart_excludes_interrupted_guest_and_its_host() {
    let running = pve("hvx3", json!([guest("lxc", 108, "cache", "running", "hvx3")]), json!([]));
    let app = App::new(Mock::with(vec![Ok(running)])).await;
    let c = app.login().await;
    let old_preview = app.preview(&c, "hvx3/108").await;
    let view = app.power.target("hvx3/108").unwrap().view.clone();
    app.db
        .call(move |conn| {
            insert_op(conn, "crash", &view, Action::Shutdown, now(), Duration::from_secs(90))?;
            settle_interrupted(conn, fleet::unix_micros())?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(app.execute(&c, &old_preview, "hvx3/108", "hvx3/108").await.0, 409);
    for action in ["restart", "force_stop", "start"] {
        let (code, body) = app.post(&c, "/api/power/preview", json!({"target":"hvx3/108","action":action})).await;
        assert_eq!(code, 409, "{body}");
        assert_eq!(body["error"], "Interrupted · waiting");
    }
    assert_eq!(app.post(&c, "/api/power/preview", json!({"target":"hvx3"})).await.0, 409);
    let (_, targets) = app.call("GET", "/api/power/targets", Some(&c), false, None).await;
    assert_eq!(targets["interrupted"][0]["target"], "hvx3/108");
    assert!(app.mock.sends().is_empty());
    app.db
        .call(|conn| {
            assert_eq!(settle_interrupted(conn, fleet::unix_micros())?, 0);
            assert_eq!(interrupted(conn)?.len(), 1);
            conn.execute("UPDATE power_operations SET deadline_us=1", [])?;
            Ok(())
        })
        .await
        .unwrap();
    app.preview(&c, "hvx3/108").await;
    let machine = app.power.target("hvx3").unwrap().view.clone();
    app.db
        .call(move |conn| {
            insert_op(conn, "machine", &machine, Action::Shutdown, now(), Duration::from_secs(30))?;
            settle_interrupted(conn, fleet::unix_micros())?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(app.post(&c, "/api/power/preview", json!({"target":"hvx3/108"})).await.0, 409);
    app.mock.reply(vec![hvx1("media", json!([]))]);
    app.preview(&c, "hvx1/107").await;
}

#[tokio::test]
async fn simultaneous_execute_returns_the_same_operation() {
    let app = App::new(Mock::with(vec![hvx1("media", json!([]))])).await;
    let c = app.login().await;
    let id = app.preview(&c, "hvx1/107").await;
    *app.mock.probe_delay.lock().unwrap() = Some(Duration::from_millis(100));
    let call = || app.execute(&c, &id, "hvx1/107", "hvx1/107");
    let (a, b) = tokio::join!(biased;call(),call());
    assert_eq!((a.0, b.0), (202, 409), "{a:?} {b:?}");
    assert_eq!(a.1["operation"]["id"], b.1["operation"]["id"]);
    app.settled(&c, a.1["operation"]["id"].as_i64().unwrap()).await;
    assert_eq!(app.mock.sends().len(), 1);
}

#[tokio::test]
async fn accepted_operation_advertises_a_finite_deadline() {
    let app = App::new(Mock::with(vec![hvx1("media", json!([]))])).await;
    let c = app.login().await;
    let id = app.preview(&c, "hvx1/107").await;
    let (_, body) = app.execute(&c, &id, "hvx1/107", "hvx1/107").await;
    let op = &body["operation"];
    let deadline = op["deadline_us"].as_u64().expect("missing visible deadline");
    assert!(deadline > fleet::unix_micros());
    assert!(deadline <= (op["started_at"].as_u64().unwrap() + 180) * 1_000_000);
}

#[test]
fn deadline_ends_an_abandoned_write_even_without_the_completion_task() {
    let conn = Connection::open_in_memory().unwrap();
    init_schema(&conn).unwrap();
    let power = build(config(), &Mock::with(vec![])).unwrap();
    let view = &power.target("hvx3/108").unwrap().view;
    let op = insert_op(&conn, "lost", view, Action::Shutdown, now(), Duration::from_secs(90)).unwrap();
    conn.execute("UPDATE power_operations SET deadline_us=1000000", []).unwrap();
    let row = get_op(&conn, op.id).unwrap().unwrap();
    assert_eq!(row.state, OpState::Unknown);
    assert_eq!(row.finished_us, Some(1_000_000));
    assert!(interrupted(&conn).unwrap().is_empty());
}
