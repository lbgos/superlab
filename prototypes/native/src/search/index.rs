use super::{Kind::*, Row, fold, query};
use crate::{
    notes::age,
    paint::{DIM, WARN},
    shell::{identity, mods, route::Route},
    storage::shared::title_case as name,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

pub(super) const CRIT: u32 = 0xff827d;
pub(super) fn s(v: &Value, key: &str) -> String {
    match &v[key] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}
pub(super) fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn join(parts: &[&str]) -> String {
    parts.iter().copied().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")
}

fn ago(v: &Value, key: &str) -> String {
    v[key].as_u64().map(age).unwrap_or_default()
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "guest" } else { "guests" }
}

pub(super) fn views() -> Vec<Row> {
    let mut out = vec![];
    for e in mods::PAGES.iter().filter(|e| !matches!(e.place, mods::Place::Integration | mods::Place::Utility)) {
        let (id, detail, target) = (e.id, e.detail, e.route.to_owned());
        let Some(route) = Route::parse(&target) else { continue };
        let mut r = Row::new(View, route.page.label(), detail, target);
        r.suggest = 1;
        r.terms.push(id.into());
        if id == "forge" {
            r.terms.push("queue".into())
        }
        out.push(r);
    }
    for (id, label) in
        [("appearance", "Appearance"), ("browser", "Browser settings"), ("spaces", "Spaces"), ("sign-out", "Sign out")]
    {
        if !mods::settings_allowed(id) {
            continue;
        }
        let mut r = Row::new(Setting, label, "Settings", format!("#/settings?tab={id}"));
        r.terms.push(id.into());
        r.setting(id);
        out.push(r);
    }
    let mut mods = Row::new(Setting, "Mods", "Settings", "#/settings?tab=mods".into());
    mods.setting("mods");
    out.push(mods);
    mods::package::with(|p| {
        out.push(Row::new(Setting, &p.manifest.setting, &p.manifest.name, "#/settings?row=local".into()))
    });
    for (id, label, _, aliases) in crate::settings::catalog::rows() {
        let mut row = Row::new(Setting, label, "Settings", format!("#/settings?row={id}"));
        row.terms.extend(aliases.split('|').map(fold));
        row.setting(id);
        out.push(row);
    }
    out
}

pub(super) fn jobs(v: &Value) -> Vec<Row> {
    let mut out = vec![];
    for job in list(v) {
        let id = s(job, "id");
        if id.is_empty() {
            continue;
        }
        let repo = s(job, "repo");
        let recipe = s(job, "recipe");
        let raw = s(job, "state");
        let state = if !s(job, "dispatch_error").is_empty()
            || !matches!(raw.as_str(), "queued" | "running" | "failed" | "succeeded" | "cancelled")
        {
            "unconfirmed"
        } else if job["cancel_requested"] == true && matches!(raw.as_str(), "queued" | "running") {
            "cancelling"
        } else {
            &raw
        };
        let mut detail = state.to_owned();
        if state == "failed" {
            let error = s(job, "error");
            if !error.is_empty() {
                detail = join(&[state, &error])
            } else if let Some(exit) = job["exit_code"].as_i64() {
                detail = format!("failed · exit {exit}")
            }
        }
        let updated = job["updated_ms"].as_u64().map(|ms| crate::forge::clock(ms / 1000)).unwrap_or_default();
        detail = join(&[&detail, &name(&s(job, "worker")), &updated]);
        let mut r =
            Row::new(Job, &format!("{repo} / {recipe}"), &detail, query("#/jobs", &[("view", "queue"), ("job", &id)]));
        r.tag = format!("#{id}");
        r.terms = vec![id, fold(&repo), fold(&recipe), s(job, "snapshot").chars().take(12).collect()];
        r.words = fold(&format!("{state} {}", s(job, "origin")));
        r.suggest = i32::from(matches!(raw.as_str(), "running" | "queued"));
        r.tone = match state {
            "failed" => CRIT,
            "unconfirmed" => WARN,
            _ => DIM,
        };
        out.push(r);
    }
    out
}

pub(super) fn repos(v: &Value) -> Vec<Row> {
    list(&v["repos"])
        .iter()
        .filter_map(|repo| {
            let id = s(repo, "name");
            let recipes: Vec<_> = list(&repo["recipes"]).iter().filter_map(Value::as_str).collect();
            if id.is_empty() || recipes.is_empty() {
                return None;
            }
            let mut r = Row::new(Repo, &id, &recipes.join(" · "), query("#/jobs", &[("repo", &id)]));
            r.terms = recipes.into_iter().map(fold).collect();
            r.terms.push(fold(&id));
            Some(r)
        })
        .collect()
}

pub(super) fn bots(v: &Value, text: &str) -> Vec<Row> {
    let text = fold(text);
    let command = text.strip_prefix("open ").unwrap_or(&text).trim_start();
    let name = match command {
        "bot" | "bots" => "",
        _ => command.strip_prefix("bot ").unwrap_or(command).trim_start(),
    };
    let mut matches = vec![];
    for bot in list(&v["bots"]) {
        let id = s(bot, "id");
        let label = s(bot, "name");
        if id.is_empty() || label.is_empty() {
            continue;
        }
        let desc = s(bot, "description");
        let model = s(bot, "model");
        let lower = fold(&label);
        let rank = if lower.starts_with(name) {
            0
        } else if lower.contains(name) {
            1
        } else if fold(&desc).contains(&text) || fold(&model).contains(&text) {
            2
        } else {
            continue;
        };
        let mut r =
            Row::new(Bot, &label, if desc.is_empty() { &model } else { &desc }, query("#/bots", &[("bot", &id)]));
        r.terms.push(fold(&id));
        matches.push((rank, r))
    }
    matches.sort_by(|(a, l), (b, r)| a.cmp(b).then(l.label_fold.cmp(&r.label_fold)));
    let group = matches!(text.as_str(), "bot" | "bots");
    if !list(&v["bots"]).is_empty() {
        if group || matches!(text.as_str(), "new message" | "bot new message") {
            matches.insert(0, (0, Row::new(Bot, "New message", "Selected bot", "#/bots?action=new-message".into())));
        }
        if group || matches!(text.as_str(), "stop" | "bot stop") {
            let at = usize::from(group);
            matches.insert(at, (0, Row::new(Bot, "Stop", "Selected bot", crate::bots::Bots::stop_route())));
        }
    }
    let mut at = 0;
    for (label, detail, panel, selected) in [
        ("New bot", "", "new", false),
        ("Schedule and memory", "Selected bot", "schedule", true),
        ("Edit bot", "Selected bot", "edit", true),
        ("You", "Notes", "you", false),
    ] {
        if selected && list(&v["bots"]).is_empty() {
            continue;
        }
        let command = text.strip_prefix("bot ").unwrap_or(&text);
        if group || command == fold(label) || (panel == "you" && command == "you notes") {
            matches.insert(at, (0, Row::new(Bot, label, detail, format!("#/bots?panel={panel}"))));
            at += 1;
        }
    }
    matches
        .into_iter()
        .enumerate()
        .map(|(i, (_, mut r))| {
            r.base = (46. - 2. * i as f32).max(1.);
            r
        })
        .collect()
}

#[test]
fn bots_open_by_name() {
    use super::{BOTS, Search};
    use crate::ui::{Effect, Input, Screen};
    use serde_json::json;

    let mut roster = (0..9).map(|i| json!({"id":format!("b{i}"),"name":format!("Guide {i}")})).collect::<Vec<_>>();
    roster.push(json!({"id":"sky:2","name":"Café"}));
    let mut search = Search::default();
    search.enter("bots");
    search.update(BOTS, 200, json!({"bots":roster}));
    assert_eq!(search.ranked.counts.get(&Bot), Some(&16));
    assert_eq!(search.current().unwrap().target, "#/bots");
    for (text, prefix) in [
        ("new message", "#/bots?action=new-message"),
        ("stop", "#/bots?action=stop&request="),
        ("new bot", "#/bots?panel=new"),
        ("schedule and memory", "#/bots?panel=schedule"),
        ("edit bot", "#/bots?panel=edit"),
        ("you", "#/bots?panel=you"),
    ] {
        search.enter(text);
        search.update(BOTS, 200, json!({"bots":roster}));
        assert!(matches!(search.input(Input::Enter).as_slice(),
            [Effect::Focus(false), Effect::Navigate(route)] if route.starts_with(prefix)));
    }
    let empty = bots(&json!({"bots":[]}), "bots");
    assert_eq!(empty.iter().map(|r| r.target.as_str()).collect::<Vec<_>>(), ["#/bots?panel=new", "#/bots?panel=you"]);
    for query in ["Café", "open cafe", "bot café", "open bot café", "bot:café"] {
        search.enter(query);
        search.update(BOTS, 200, json!({"bots":roster}));
        assert!(
            matches!(search.input(Input::Enter).as_slice(),
                [Effect::Focus(false), Effect::Navigate(route)] if route == "#/bots?bot=sky%3A2"),
            "{query}"
        );
    }
}

fn guest_kind(g: &Value) -> &str {
    match g["kind"].as_str() {
        Some("container") => "ct",
        Some(k) => k,
        None => "guest",
    }
}

fn host_state(h: &Value) -> &str {
    if !s(h, "error").is_empty() {
        "Unreachable"
    } else if !h["report"].is_object() {
        "No data yet"
    } else if h["stale"] == true {
        "Stale"
    } else {
        ""
    }
}

fn edit_machine(key: &str, label: &str, original: &str) -> Row {
    let mut r =
        Row::new(Setting, &format!("Edit {label}"), "Name and icon", format!("#/settings?{}", identity::route(key)));
    r.terms = vec!["rename".into(), "icon".into(), "change".into(), fold(original)];
    r
}

pub(super) fn fleet(status: &Value) -> Vec<Row> {
    let mut out = vec![];
    let models = mods::Page::LocalModels.entry();
    if models.page.enabled() && status["local_models"] == true {
        let mut row = Row::new(View, models.label, models.detail, models.route.into());
        row.terms = vec!["llm".into(), "gpu".into(), "llama".into()];
        row.suggest = 1;
        out.push(row);
    }
    let guests = list(&status["guests"]);
    let hosts: HashMap<_, _> = list(&status["hosts"]).iter().map(|h| (s(h, "id"), h)).collect();
    let live: Vec<_> = guests
        .iter()
        .filter(|g| g["template"] != true && hosts.get(&s(g, "host")).is_some_and(|h| h["kind"] == "proxmox"))
        .collect();
    let mut aliases = HashMap::new();
    for (id, h) in &hosts {
        if h["kind"] != "proxmox" {
            let lower = id.to_ascii_lowercase();
            let mut found: Vec<_> = live
                .iter()
                .filter(|g| {
                    let vmid = s(g, "vmid");
                    let kind = guest_kind(g);
                    !vmid.is_empty()
                        && [kind, if kind == "ct" { "lxc" } else { kind }].iter().any(|prefix| {
                            lower.strip_prefix(prefix).is_some_and(|rest| rest.trim_start_matches('-') == vmid)
                        })
                })
                .collect();
            if found.is_empty() {
                found = live.iter().filter(|g| s(g, "name").eq_ignore_ascii_case(id)).collect()
            }
            if let [g] = found.as_slice() {
                aliases.insert(s(g, "id"), id);
                continue;
            }
        }
        let state = host_state(h);
        let role = s(h, "kind");
        let mut detail = if state.is_empty() {
            if role == "macos" { "macOS".into() } else { name(&role) }
        } else {
            join(&[state, &ago(h, "ok_at")])
        };
        let mine: Vec<_> = guests.iter().filter(|g| g["host"] == *id && g["template"] != true).collect();
        if !mine.is_empty() {
            let running = mine.iter().filter(|g| g["status"] == "running" && g["stale"] != true).count();
            let stale = mine.iter().filter(|g| g["stale"] == true || !state.is_empty()).count();
            let n = mine.len();
            if stale == n {
                detail += &format!(" · {n} {}", plural(n))
            } else {
                detail += &format!(" · {running}/{n} {} running", plural(n));
                if stale > 0 {
                    detail += &format!(" · {stale} stale")
                }
            }
        }
        if state.is_empty()
            && let Some(cpu) = h["report"]["cpu"]["busy_pct"].as_f64()
        {
            detail += &format!(" · CPU {cpu:.0}%")
        }
        let shown = identity::display(id);
        out.push(edit_machine(id, &shown, id));
        let mut r = Row::new(Host, &shown, &detail, query("#/fleet", &[("host", id)]));
        r.machine = Some(id.clone());
        r.terms = vec![fold(id), fold(&s(h, "transport"))];
        r.words = format!(
            "{role} {}",
            match state {
                "" => "online",
                "Unreachable" => "offline down",
                _ => "stale",
            }
        );
        r.tone = match state {
            "" => DIM,
            "Unreachable" => CRIT,
            _ => WARN,
        };
        out.push(r)
    }
    let mut groups = BTreeMap::new();
    for g in guests {
        let id = s(g, "id");
        let host = s(g, "host");
        let vmid = s(g, "vmid");
        let kind = guest_kind(g);
        let alias = aliases.get(&id).map_or("", |s| s.as_str());
        let mut label = s(g, "name");
        if label.is_empty() {
            label = if vmid.is_empty() { name(kind) } else { format!("{} {vmid}", kind.to_uppercase()) }
        }
        let state = if g["stale"] == true || hosts.get(&host).is_none_or(|h| !host_state(h).is_empty()) {
            "stale".into()
        } else {
            s(g, "status")
        };
        let template = g["template"] == true;
        let home = identity::display(&host);
        let detail = join(&[&home, &state, if template { "template" } else { "" }]);
        let key = identity::guest_key(&host, vmid.parse().ok(), &label);
        let shown = identity::lookup(&key, &label).0;
        if !template {
            out.push(edit_machine(&key, &shown, &label));
        }
        let mut r = Row::new(Guest, &shown, &detail, query("#/fleet", &[("host", &host), ("guest", &id)]));
        r.machine = Some(key);
        r.terms = vec![fold(&id), fold(alias), fold(&label)];
        if !vmid.is_empty() {
            r.tag = format!("{} {vmid}", kind.to_uppercase());
            r.terms.extend([vmid.clone(), format!("{kind}{vmid}")]);
            if kind == "ct" {
                r.terms.push(format!("lxc{vmid}"))
            }
        }
        r.words = fold(&format!("{kind} {host}"));
        r.boost = if template { -8 } else { i32::from(g["status"] == "running") };
        out.push(r);
        if !template {
            let entry = groups.entry(crate::view::workload(&label)).or_insert((0, vec![], vec![]));
            entry.0 += 1;
            if entry.1.len() < 2 {
                entry.1.push(shown)
            }
            if !entry.2.contains(&home) {
                entry.2.push(home)
            }
        }
    }
    for ((id, label), (n, samples, on)) in groups {
        let mut r = Row::new(
            Workload,
            label,
            &format!("{n} {} · {} · on {}", plural(n), samples.join(", "), on.join(", ")),
            query("#/jobs", &[("group", id)]),
        );
        r.terms.push(id.into());
        out.push(r);
    }
    pools(&mut out, &status["storage"]);
    reports(&mut out, status);
    let mut seen = HashSet::new();
    for a in list(&status["alerts"]) {
        let kind = s(a, "kind");
        let subject = s(a, "subject");
        let msg = s(a, "message");
        if !seen.insert((kind.clone(), subject.clone(), msg.clone())) {
            continue;
        }
        let (host, pool) = subject.split_once(':').unwrap_or((&subject, ""));
        let home = identity::display(host);
        let label = match kind.as_str() {
            "host" if msg.starts_with("unreachable") => format!("{home} unreachable"),
            "host" | "stale" if pool.is_empty() => format!("{home} stale"),
            "storage" => format!("{home} {pool} unavailable"),
            "disk" => format!(
                "{home} {}",
                if pool.is_empty() || pool == "/" { "disk" } else { pool.rsplit('/').next().unwrap_or(pool) }
            ),
            _ => home,
        };
        let lower = msg.to_lowercase();
        let route = match kind.as_str() {
            "storage" if !pool.is_empty() => query("#/storage", &[("pool", &format!("{host}/{pool}"))]),
            "disk" | "storage" => "#/storage".into(),
            "backup" => query(
                "#/backups",
                &[(
                    if lower.contains("vzdump") || lower.contains("outside native") { "host" } else { "reporter" },
                    &subject,
                )],
            ),
            _ if hosts.contains_key(host) => query("#/fleet", &[("host", host)]),
            _ => "#/fleet".into(),
        };
        let detail = if kind == "backup" { crate::backups::uncovered(&msg) } else { None };
        let mut r = Row::new(Alert, &label, detail.as_deref().unwrap_or(&msg), route);
        r.words = format!("{kind} {}", s(a, "severity"));
        r.terms = vec![fold(&subject), fold(host)];
        if a["severity"] == "critical" {
            r.tone = CRIT;
            r.boost = 4;
            r.suggest = 3
        } else {
            r.tone = WARN;
            r.suggest = 2
        }
        out.push(r);
    }
    out
}

fn pools(out: &mut Vec<Row>, pools: &Value) {
    let mut groups = BTreeMap::new();
    for p in list(pools) {
        let key = (p["shared"] == true, if p["shared"] == true { s(p, "kind") } else { s(p, "host") }, s(p, "name"));
        groups.entry(key).or_insert_with(Vec::new).push(p);
    }
    for ((shared, _, label), ps) in groups {
        let p = ps.iter().find(|p| p["stale"] != true && p["status"] == "available").copied().unwrap_or(ps[0]);
        let host = s(p, "host");
        let key = format!("{host}/{label}");
        let where_ = if shared {
            format!("shared on {}", ps.iter().map(|p| identity::display(&s(p, "host"))).collect::<Vec<_>>().join(", "))
        } else {
            identity::display(&host)
        };
        let mut tone = DIM;
        let usage = if p["status"] == "unavailable" {
            tone = CRIT;
            "unavailable".into()
        } else if p["stale"] == true {
            "stale".into()
        } else if let (Some(u), Some(a)) = (p["used_bytes"].as_f64(), p["available_bytes"].as_f64())
            && u + a > 0.
        {
            let pct = u / (u + a) * 100.;
            if pct >= 90. {
                tone = WARN
            }
            format!("{pct:.0}% used")
        } else {
            String::new()
        };
        let mut r =
            Row::new(Storage, &label, &join(&[&where_, &usage, &s(p, "kind")]), query("#/storage", &[("pool", &key)]));
        r.tone = tone;
        r.words = fold(&s(p, "kind"));
        r.terms = vec![fold(&label), fold(&key)];
        out.push(r);
    }
}

fn reports(out: &mut Vec<Row>, status: &Value) {
    let mut processes = BTreeMap::new();
    for p in list(&status["agents"]["data"]) {
        let label = s(p, "name");
        if !label.is_empty() {
            processes.entry(label).or_insert_with(Vec::new).push(p)
        }
    }
    for (label, ps) in processes {
        let detail = if ps.len() > 1 { format!("{} processes", ps.len()) } else { s(ps[0], "state") };
        let mut r = Row::new(Agent, &label, &detail, query("#/agents", &[("proc", &label)]));
        r.terms = ps.iter().map(|p| s(p, "pid")).filter(|p| !p.is_empty()).collect();
        if r.terms.len() == 1 {
            r.tag = format!("pid {}", r.terms[0])
        }
        out.push(r);
    }
    for h in list(&status["heartbeats"]) {
        let id = s(h, "id");
        if id.is_empty() {
            continue;
        }
        let kind = s(h, "kind");
        let model = s(h, "model");
        let mut r = Row::new(
            Session,
            &name(&id.replace(['_', '-'], " ")),
            &join(&[&kind, &s(h, "state"), &model, &ago(h, "at")]),
            query("#/agents", &[("session", &format!("{kind}/{id}"))]),
        );
        r.terms = vec![fold(&id), fold(&model)];
        out.push(r);
    }
    for b in list(&status["backups"]["hosts"]) {
        let host = s(b, "host");
        if host.is_empty() {
            continue;
        }
        let success = b["last_success_at"].as_u64();
        let fail = b["last_failure"].is_object() && (success.is_none() || b["last_failure"]["at"].as_u64() > success);
        let outside = list(&b["not_in_native_job_vmids"]).len();
        let mut detail = if fail {
            "failing"
        } else if success.is_some() {
            "last ok"
        } else {
            "no success seen"
        }
        .to_owned();
        if !fail && let Some(t) = success {
            detail += &format!(" {}", age(t))
        }
        if outside > 0 {
            detail += &format!(" · {outside} {} outside jobs", plural(outside))
        }
        if b["stale"] == true {
            detail += " · stale"
        }
        let mut r = Row::new(
            Backup,
            &format!("{} backups", identity::display(&host)),
            &detail,
            query("#/backups", &[("host", &host)]),
        );
        r.tone = if fail {
            CRIT
        } else if outside > 0 {
            WARN
        } else {
            DIM
        };
        r.terms.push(fold(&host));
        r.words = "vzdump backup".into();
        out.push(r);
    }
    for b in list(&status["backups"]["heartbeats"]) {
        let id = s(b, "id");
        if id.is_empty() {
            continue;
        }
        let mut r = Row::new(
            Backup,
            &name(&id.replace(['_', '-'], " ")),
            &join(&["backup report", &s(b, "state"), &ago(b, "at")]),
            query("#/backups", &[("reporter", &id)]),
        );
        r.terms.push(fold(&id));
        r.words = fold(&format!("backup {}", s(b, "kind")));
        out.push(r);
    }
}
