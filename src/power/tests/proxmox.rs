// Synthetic paired cluster and node snapshots after start,
// reboot, shutdown and start. The two sources disagree in snapshots 4 and 8.
use super::*;

fn snapshot(n: &str) -> Value {
    serde_json::from_str::<Value>(include_str!("ct100.json")).unwrap()[n].take()
}

async fn fixture(before: Value, after: Value) -> App {
    let probe = section("hostname", "hvx3", 0)
        + &section("pve_guests", &json!([before["cluster"]]).to_string(), 0)
        + &section("pve_active", "[]", 0)
        + &section("pve_lxc", &json!([before["local"]]).to_string(), 0);
    let mock = Mock::with(vec![Ok(probe)]);
    let rows = if after.is_null() { json!([]) } else { json!([after["local"]]) };
    *mock.readback.lock().unwrap() = Some(section("hostname", "hvx3", 0) + &section("pve_lxc", &rows.to_string(), 0));
    let mut cfg = config();
    cfg["targets"][2] = json!({"kind":"container","host":"hvx3","vmid":100,"name":"demo-web","timeout_secs":30});
    App::with_config(mock, cfg).await
}

async fn perform(app: &App, action: &str) -> Value {
    let c = app.login().await;
    let target = "hvx3/100";
    let (_, plan) = app.post(&c, "/api/power/preview", json!({"target":target,"action":action})).await;
    let (code, res) = app
        .post(
            &c,
            "/api/power/execute",
            json!({"target":target,"action":action,"confirm":target,"preview_id":plan["preview_id"]}),
        )
        .await;
    assert_eq!(code, 202, "{plan} {res}");
    app.settled(&c, res["operation"]["id"].as_i64().unwrap()).await
}

#[tokio::test]
async fn node_decides_all_four_actions_despite_cluster_lag() {
    for n in ["4", "8"] {
        let data = snapshot(n);
        let app = fixture(data.clone(), data.clone()).await;
        let c = app.login().await;
        for action in ["shutdown", "restart", "force_stop", "start"] {
            let (_, plan) = app.post(&c, "/api/power/preview", json!({"target":"hvx3/100","action":action})).await;
            assert_eq!(plan["identity"]["status"], data["local"]["status"], "{plan}");
            assert_eq!(plan["preview_id"].is_string(), (action == "start") == (n == "4"));
        }
        let op = perform(&app, if n == "4" { "start" } else { "shutdown" }).await;
        assert_eq!(op["state"], "failed", "unchanged readback");
    }
}

#[tokio::test]
async fn pct_255_refusals_and_node_readback() {
    for (action, line, after, status) in [
        ("shutdown", "CT 100 not running", snapshot("4"), "stopped"),
        ("restart", "VM 100 not running", snapshot("4"), "stopped"),
        ("force_stop", "CT 100 not running", snapshot("4"), "stopped"),
        ("force_stop", "stopping CT 100 failed: CT 100 not running", snapshot("4"), "stopped"),
        ("shutdown", "Configuration file 'nodes/hvx3/lxc/100.conf' does not exist", Value::Null, "missing"),
        ("start", "CT 100 already running", snapshot("8"), "running"),
    ] {
        let app = fixture(snapshot(if action == "start" { "4" } else { "1" }), after).await;
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo \"$1\" >&2; exit 255", "fixture", line]);
        *app.mock.result.lock().unwrap() = Some(send_result(fleet::run_power(cmd, Duration::from_secs(2))));
        let op = perform(&app, action).await;
        assert_eq!(op["state"], "failed", "{op}");
        assert_eq!(op["guest_status"], status, "{op}");
        assert!(!op["detail"].as_str().unwrap().contains('/'));
    }
}

#[tokio::test]
async fn restart_needs_a_new_process_or_reset_uptime() {
    for (after, expected) in [("1", "unknown"), ("3", "accepted")] {
        let op = perform(&fixture(snapshot("1"), snapshot(after)).await, "restart").await;
        assert_eq!(op["state"], expected, "{op}");
        assert_eq!(op["guest_status"], "running");
    }
}

#[tokio::test]
async fn named_guest_in_activity_and_blockers() {
    let app = fixture(snapshot("1"), snapshot("4")).await;
    perform(&app, "shutdown").await;
    let (_, page) = app.call("GET", "/api/activity", Some(&app.login().await), false, None).await;
    assert_eq!(page["entries"][0]["summary"], "shutdown demo-web");
    let mut data = snapshot("1");
    data["cluster"]["lock"] = json!("backup");
    let app = fixture(data, snapshot("4")).await;
    let p = app.power.preview("hvx3/100", b"session", now()).unwrap();
    assert_eq!(p.assessment.blockers[0].message, "Locked · backup");
}

#[test]
fn compact_outcomes() {
    for result in [Sent::Lost, Sent::TimedOut, Sent::Exited(1)] {
        let message = outcome(Kind::Container, Action::Shutdown, result, Duration::from_secs(150)).1;
        assert!(message.len() < 50, "{message}");
    }
}

#[tokio::test]
async fn changed_node_state_stops_execute_even_when_cluster_is_unchanged() {
    let app = fixture(snapshot("1"), snapshot("4")).await;
    let c = app.login().await;
    let id = app.preview(&c, "hvx3/100").await;
    let changed = fixture(snapshot("4"), snapshot("4")).await;
    app.mock.reply(changed.mock.probes.lock().unwrap().iter().cloned().collect());
    let (code, body) = app.execute(&c, &id, "hvx3/100", "hvx3/100").await;
    assert_eq!(code, 409, "{body}");
    assert!(body["error"].as_str().unwrap().contains("stopped"));
    assert!(app.mock.sends().is_empty());
}

#[tokio::test]
async fn reboot_uses_uptime_only_when_it_actually_resets() {
    for (uptime, expected) in [(1, "accepted"), (7, "unknown")] {
        let mut after = snapshot("3");
        after["local"]["pid"] = Value::Null;
        after["local"]["uptime"] = json!(uptime);
        let op = perform(&fixture(snapshot("1"), after).await, "restart").await;
        assert_eq!(op["state"], expected, "{op}");
    }
}
