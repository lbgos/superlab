//! Deterministic on-disk mutation corpus. Every write uses the real header,
//! generation and checksum. Exercise the UI too for all accepted payloads.
use super::*;
use crate::{
    ai::Ai,
    backups::Backups,
    forge::Forge,
    maintenance::Maintenance,
    notes::Notes,
    paint::Canvas,
    settings::Settings,
    shell::restore::Last,
    storage::Storage,
    ui::{Area, Screen},
    view::View,
};
use serde_json::{Value, json};

fn draw(c: &mut Canvas, last: Last) {
    c.start(390, 480, 1.);
    let area = Area { x: 0, y: 0, w: 390, h: 480 };
    macro_rules! screen {
        ($page:ty, $saved:expr) => {{
            let mut page = <$page>::default();
            page.restore($saved);
            page.draw(c, area);
        }};
    }
    match last {
        Last::Fleet(saved) => {
            let mut view = View::default();
            view.restore(*saved);
            view.render(c, 0, 480);
            view.drawer(c);
        }
        Last::Ai(saved) => screen!(Ai, *saved),
        Last::Storage(saved) => screen!(Storage, saved),
        Last::Backups(saved) => screen!(Backups, saved),
        Last::Notes(saved) => screen!(Notes, saved),
        Last::Settings(saved) => screen!(Settings, saved),
        Last::Maintenance(saved) => screen!(Maintenance, saved),
        Last::Forge(saved) => screen!(Forge, saved),
        Last::Page(_) | Last::Code | Last::Browser | Last::Bots | Last::Home | Last::Activity => {}
    }
}

fn seeds() -> Vec<(Value, Vec<&'static str>)> {
    let mut ai = Ai::default();
    ai.update(
        "/api/cliproxy",
        200,
        json!({"data":{"periods":[{
            "key":"7d","from":60,"step_secs":60,"buckets":2,"ok":1,"models":1,"providers":1,
            "latency":{},"statuses":[],"top_models":[],"top_providers":[],
            "requests":1,"failures":0,"no_response":0,
            "tokens":{"input":1,"output":1,"cache_read":0,"cache_write":0,"reasoning":0},
            "series":[{"model":"a","requests":[1,2],"failures":[],"input":[1],"output":[],
             "cache_read":[],"cache_write":[],"reasoning":[]}]
        }]}}),
    );
    let encode = |v| serde_json::to_value(v).unwrap();
    let mut fleet = encode(Last::Fleet(Box::new(View::default().save())));
    fleet["Fleet"]["data"] = json!({"status":{"generated_at":1,"alerts":[],"guests":[],"storage":[],
        "hosts":[{"id":"a","kind":"linux","stale":false,"report":{}}]},
        "history":{"from":60,"to":180,"interval_secs":60,
         "hosts":[{"host":"a","samples":[{"t":60,"cpu_busy_pct":30.0}]}]}});
    fleet["Fleet"]["detail"] = json!({"Group":[0,"All"]});
    vec![
        (
            fleet,
            vec![
                "/Fleet/data/history/from",
                "/Fleet/data/history/to",
                "/Fleet/data/history/interval_secs",
                "/Fleet/detail/Group/0",
                "/Fleet/scroll",
                "/Fleet/minutes",
            ],
        ),
        (
            encode(Last::Ai(Box::new(ai.save()))),
            vec![
                "/Ai/usage/metric",
                "/Ai/usage/board",
                "/Ai/usage/period",
                "/Ai/scroll",
                "/Ai/usage/feed/data/data/periods/0/buckets",
                "/Ai/usage/feed/data/data/periods/0/step_secs",
                "/Ai/usage/feed/data/data/periods/0/from",
            ],
        ),
        (encode(Last::Storage(Storage::default().save())), vec!["/Storage/detail", "/Storage/scroll"]),
        (encode(Last::Backups(Backups::default().save())), vec!["/Backups/scroll"]),
        (encode(Last::Forge(Forge::default().save())), vec!["/Forge/scroll", "/Forge/dialog_scroll"]),
        (encode(Last::Maintenance(Maintenance::default().save())), vec!["/Maintenance/offset"]),
        (
            encode(Last::Notes(Notes::default().snapshot())),
            vec!["/Notes/list_scroll", "/Notes/preview_scroll", "/Notes/editor_scroll"],
        ),
        (encode(Last::Settings(Settings::default().snapshot())), vec!["/Settings/1"]),
    ]
}

#[test]
fn mutated_snapshots() {
    let dir = std::env::temp_dir().join(format!("mutations-{}", std::process::id()));
    let store = Store::at(&dir).unwrap();
    let base = "https://example.invalid";
    store.save(base, &format!("superlab_session={}", "c".repeat(64))).unwrap();
    let generation = store.binding().unwrap();
    let mut canvas = Canvas::new();
    let cases = seeds();
    for (seed, _) in &cases {
        draw(&mut canvas, serde_json::from_value(seed.clone()).unwrap());
    }
    let mut state = 0xc091ad0bu64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state as usize
    };
    let mut accepted = 0;
    for i in 0..10000 {
        let (seed, fields) = &cases[next() % cases.len()];
        let mut v = seed.clone();
        let mut bytes;
        if i % 3 == 0 {
            bytes = serde_json::to_vec(&v).unwrap();
            let at = next() % bytes.len();
            bytes[at] ^= 1 << (next() % 8);
        } else {
            let field = fields[next() % fields.len()];
            let slot = v.pointer_mut(field).unwrap();
            let values = [json!(-1), json!(0), json!(1), json!(2), json!(i32::MAX), json!(u64::MAX), json!(next())];
            let value = &values[next() % values.len()];
            *slot = if value == slot { json!(3) } else { value.clone() };
            bytes = serde_json::to_vec(&v).unwrap();
        }
        generation.write(&store, base, &bytes).unwrap();
        if let Some((_, valid)) = store.read_snapshot::<Last>(base) {
            draw(&mut canvas, valid);
            accepted += 1;
        }
    }
    assert!(accepted > 0 && accepted < 10000);
    println!("mutated 10000 cache files, rendered {accepted}, rejected {}", 10000 - accepted);
    #[cfg(target_os = "linux")]
    println!("{}", fs::read_to_string("/proc/self/status").unwrap().lines().find(|l| l.starts_with("VmHWM")).unwrap());
    drop(store);
    fs::remove_dir_all(dir).unwrap();
}
