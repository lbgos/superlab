use super::*;
use serde_json::json;

pub(super) fn view(query: &str) -> View {
    let status: Status = serde_json::from_value(json!({
            "generated_at": 1, "storage": [], "alerts": [],
            "hosts": [
                {"id":"a","kind":"proxmox","stale":false,"report":{}},
                {"id":"b","kind":"proxmox","stale":false,"report":{}},
                {"id":"old","kind":"proxmox","stale":true,"report":{}},
                {"id":"other","kind":"linux","stale":false,"report":{}}
            ],
            "guests": [
                {"host":"a","vmid":101,"kind":"container","name":"plex","status":"running","stale":false,"template":false},
                {"host":"b","vmid":101,"kind":"vm","name":"plex","status":"running","stale":false,"template":false},
                {"host":"b","vmid":102,"kind":"vm","name":"media","status":"stopped","stale":false,"template":false},
                {"host":"b","vmid":103,"kind":"vm","name":"media","status":"running","stale":true,"template":false},
                {"host":"old","vmid":101,"kind":"container","name":"plex","status":"running","stale":false,"template":false},
                {"host":"b","vmid":105,"kind":"vm","name":"media","status":"running","stale":false,"template":true}
            ]
        })).unwrap();
    let mut view = View::default();
    view.enter(Page::Workloads, query);
    let power = serde_json::from_value(json!({
        "busy":false, "targets":[
            {"id":"b","host":"b","kind":"machine","name":"b","command":"poweroff"},
            {"id":"a/101","host":"a","kind":"container","vmid":101,"name":"plex","command":"shutdown"},
            {"id":"b/101","host":"b","kind":"vm","vmid":101,"name":"plex","command":"shutdown"},
            {"id":"b/102","host":"b","kind":"vm","vmid":102,"name":"media","command":"shutdown"},
            {"id":"b/103","host":"b","kind":"vm","vmid":103,"name":"media","command":"shutdown"},
            {"id":"old/101","host":"old","kind":"container","vmid":101,"name":"plex","command":"shutdown"}
        ]
    }))
    .unwrap();
    view.data = Some(Ok(Fleet { status, history: None, power }));
    view
}

fn actions(v: &mut View, c: &mut Canvas) -> Vec<Target> {
    v.drawer(c);
    v.buttons
        .iter()
        .filter_map(|b| match v.hit((b.x + b.w / 2, b.y + b.h / 2))? {
            Action::Shutdown(t) => Some(t),
            _ => None,
        })
        .collect()
}

#[test]
fn repeated_vmids_stay_scoped_and_only_fresh_supported_rows_are_active() {
    let mut c = Canvas::new();
    c.start(390, 844, 1.);
    let mut v = view("group=media");
    let targets = actions(&mut v, &mut c);
    assert_eq!(targets.len(), 2);
    assert_eq!((&*targets[0].host, targets[0].identity()), ("a", "CT 101".into()));
    assert_eq!((&*targets[1].host, targets[1].identity()), ("b", "VM 101".into()));
    v.enter(Page::Hosts, "guest=b/101");
    assert_eq!(actions(&mut v, &mut c), targets[1..]);
    v.enter(Page::Hosts, "host=b");
    assert_eq!(actions(&mut v, &mut c).len(), 2);
    let Some(Ok(fleet)) = &mut v.data else { unreachable!() };
    fleet.power.busy = true;
    assert!(actions(&mut v, &mut c).is_empty());
    let Some(Ok(fleet)) = &mut v.data else { unreachable!() };
    fleet.power.busy = false;
    v.busy = true;
    assert!(actions(&mut v, &mut c).is_empty());
    assert!(v.act(Action::Shutdown(targets[1].clone())).is_none());
    for query in ["host=old", "host=other"] {
        v.enter(Page::Hosts, query);
        assert!(actions(&mut v, &mut c).is_empty());
    }
}

#[test]
fn changed_inventory_invalidates_the_last_painted_target() {
    let mut c = Canvas::new();
    c.start(1440, 900, 1.);
    let mut v = view("guest=b/101");
    let target = actions(&mut v, &mut c).pop().unwrap();
    assert!(matches!(v.act(Action::Shutdown(target.clone())), Some(Request::Shutdown(_))));
    let Some(Ok(fleet)) = &mut v.data else { unreachable!() };
    fleet.status.guests[1].kind = Some("container".into());
    assert!(v.act(Action::Shutdown(target)).is_none());
}

#[test]
fn start_and_restart_use_the_painted_guest_and_force_stop_needs_two_presses() {
    let mut c = Canvas::new();
    c.start(390, 844, 1.);
    let mut v = view("group=media");
    let click = |v: &mut View, c: &mut Canvas, vmid: u32, verb: Verb| {
        v.drawer(c);
        let button = v
            .buttons
            .iter()
            .find(|b| matches!(&b.action,Action::Guest(t,a) if t.host=="b" && t.vmid==Some(vmid) && *a==verb))
            .unwrap();
        let action = v.hit((button.x + button.w / 2, button.y + button.h / 2)).unwrap();
        v.act(action)
    };
    assert!(matches!(click(&mut v, &mut c, 102, Verb::Start), Some(Request::Shutdown((_, Verb::Start)))));
    v.enter(Page::Hosts, "guest=b/101");
    assert!(matches!(click(&mut v, &mut c, 101, Verb::Restart), Some(Request::Shutdown((_, Verb::Restart)))));
    v.enter(Page::Hosts, "guest=b/101");
    assert!(click(&mut v, &mut c, 101, Verb::ForceStop).is_none());
    v.power_row.armed.as_mut().unwrap().1 = std::time::Instant::now();
    assert!(click(&mut v, &mut c, 101, Verb::ForceStop).is_none());
    assert!(matches!(click(&mut v, &mut c, 101, Verb::ForceStop), Some(Request::Shutdown((_, Verb::ForceStop)))));
    assert!(v.power_row.armed.is_none());
}

#[test]
fn hover_and_press_stay_bound_to_guest_even_when_a_poll_reorders_inventory() {
    let mut c = Canvas::new();
    c.start(390, 844, 1.);
    let mut v = view("group=media");
    v.drawer(&mut c);
    let b = v.buttons.iter().find(|b| matches!(&b.action,Action::Guest(t,Verb::Restart) if t.id=="a/101")).unwrap();
    let point = (b.x + b.w / 2, b.y + b.h / 2);
    v.input(Input::Hover(point.0, point.1));
    let Some(Ok(f)) = &mut v.data else { unreachable!() };
    f.status.guests[1].cpu_pct = Some(99.);
    f.status.guests.reverse();
    f.status.hosts.reverse();
    v.drawer(&mut c);
    let pressed = v.hit(point).unwrap();
    assert!(matches!(&pressed,Action::Guest(t,Verb::Restart) if t.id=="a/101"));

    // Native dispatches on down. The captured action also remains bound if consumed
    // after a second inventory change before pointer-up.
    let Some(Ok(f)) = &mut v.data else { unreachable!() };
    f.status.guests.reverse();
    f.status.guests[0].cpu_pct = Some(100.);
    f.status.hosts.reverse();
    v.drawer(&mut c);
    assert!(matches!(v.act(pressed),Some(Request::Shutdown((t,Verb::Restart))) if t.id=="a/101"));
    assert!(v.power_row.pending.contains_key("a/101"));
    assert!(!v.power_row.pending.contains_key("b/101"));
}

#[test]
fn removing_a_hovered_guest_does_not_retarget_the_stationary_pointer() {
    let mut c = Canvas::new();
    c.start(390, 844, 1.);
    let mut v = view("group=media");
    v.drawer(&mut c);
    let b = v.buttons.iter().find(|b| matches!(&b.action,Action::Shutdown(t) if t.id=="a/101")).unwrap();
    let point = (b.x + b.w / 2, b.y + b.h / 2);
    v.input(Input::Hover(point.0, point.1));
    let Some(Ok(f)) = &mut v.data else { unreachable!() };
    f.status.guests.remove(0);
    v.drawer(&mut c);
    assert!(matches!(&v.button_at(point.0,point.1).unwrap().action,Action::Shutdown(t) if t.id=="b/101"));
    assert!(v.hit(point).is_none());
}

#[test]
fn independent_guests_keep_distinct_progress_and_resume_only_their_operation() {
    let mut c = Canvas::new();
    c.start(390, 844, 1.);
    let mut v = view("group=media");
    let targets = actions(&mut v, &mut c);
    for t in &targets {
        assert!(matches!(v.act(Action::Guest(t.clone(), Verb::Restart)), Some(Request::Shutdown(_))));
        assert_eq!(v.power_row.progress(t), Some("Waiting"));
        assert!(v.act(Action::Shutdown(t.clone())).is_none());
    }
    assert_eq!(v.power_row.pending.len(), 2);
    v.enter(Page::Workloads, "group=media");
    let Some(Ok(fleet)) = &mut v.data else { unreachable!() };
    fleet.power.active = serde_json::from_value(json!([
        {"id":12,"target":"a/101","action":"restart","kind":"container"},
        {"id":13,"target":"b/101","action":"shutdown","kind":"vm"}
    ]))
    .unwrap();
    v.power_row.restore_active(fleet);
    assert_eq!(v.power_row.progress(&targets[0]), Some("Restarting"));
    assert_eq!(v.power_row.progress(&targets[1]), Some("Stopping"));
    assert_eq!(v.power_row.pending["a/101"].operation, Some(12));
    assert_eq!(v.power_row.pending["b/101"].operation, Some(13));
}

#[test]
fn fleet_drawers_keep_guest_power_without_workloads_and_resume_each_operation_once() {
    use crate::shell::mods;
    let mut c = Canvas::new();
    c.start(1440, 900, 1.);
    let mut v = view("");
    for enabled in [false, true] {
        let jobs = ["jobs".into()];
        mods::activate(Some(if enabled { &jobs } else { &[] }));
        for (page, query) in [
            (Page::Hosts, "host=b"),
            (Page::Hosts, "guest=b/101"),
            (Page::Hosts, "pool=b/local"),
            (Page::Workloads, "group=media"),
            (Page::Workloads, "guest=b/101"),
        ] {
            if page == Page::Workloads && !enabled {
                assert!(!page.enabled());
                continue;
            }
            v.enter(page, query);
            v.data = view(query).data;
            let Some(Ok(f)) = &mut v.data else { unreachable!() };
            f.status.storage = serde_json::from_value(json!([
                {"host":"b","name":"local","stale":false,"status":"available"}
            ]))
            .unwrap();
            v.reconcile();
            let targets = actions(&mut v, &mut c);
            assert!(targets.iter().any(|t| t.id == "b/101"), "{page:?} {query}");
            assert!(v.buttons.iter().all(|b| !matches!(&b.action, Action::Guest(t,_) if t.vmid.is_none())));
            for (id, verb) in [("b/101", Verb::Restart), ("b/101", Verb::ForceStop), ("b/102", Verb::Start)] {
                assert!(
                    v.buttons.iter().any(|b| matches!(&b.action,Action::Guest(t,a) if t.id==id && *a==verb)),
                    "{page:?} {query} {verb:?}"
                );
            }
            let Some(Ok(f)) = &mut v.data else { unreachable!() };
            f.power.active = serde_json::from_value(json!([
                {"id":12,"target":"b/101","action":"restart","kind":"vm"}
            ]))
            .unwrap();
            v.reconcile();
            v.reconcile();
            assert_eq!(v.power_row.pending.len(), 1);
            assert_eq!(v.power_row.pending["b/101"].operation, Some(12));
        }
    }
    mods::activate(None);
}
