use super::*;

fn browser() -> Browser {
    Browser {
        single: false,
        blocking: true,
        store: Store::default(),
        directory: None,
        chrome: Chrome::default(),
        commands: vec![],
    }
}

#[test]
fn actions_stay_local_until_selection() {
    for (input, expected) in [
        ("grafana:3000", "http://grafana:3000/"),
        ("[::1]:8080", "http://[::1]:8080/"),
        ("192.168.1.5:8006", "http://192.168.1.5:8006/"),
        ("nas.lan/admin", "https://nas.lan/admin"),
        ("box.demo.ts.net", "https://box.demo.ts.net/"),
        ("example.com/cb?access_token=sample", "https://example.com/cb?access_token=sample"),
    ] {
        let rows = address::choices(input, None).unwrap();
        assert!(matches!(rows.as_slice(), [Choice::Open(url)] if url.as_str()==expected));
    }
    for query in ["rust traits", "café crème 日本語", "data: the new oil", "8006", "what is localhost"] {
        let rows = address::choices(query, None).unwrap();
        assert!(
            matches!(rows.as_slice(),[Choice::Search(url,_)] if url.host_str()==Some("html.duckduckgo.com") && url.query_pairs().next().unwrap().1==query)
        );
    }
    assert!(matches!(address::choices("node.js", None).unwrap().as_slice(), [Choice::Search(..), Choice::Open(_)]));
    assert!(matches!(address::choices("münchen.de", None).unwrap().as_slice(), [Choice::Open(_), Choice::Search(..)]));
}

#[test]
fn private_addresses_credentials_and_schemes_are_never_searches() {
    for text in [
        "javascript: alert(1)",
        "file:///tmp/x",
        "data:text/html,hi",
        "ftp://example.com",
        "user@example.com",
        "https://name:sample@example.com",
        "my password = sample",
        "see example.com//p%61ir//#t=sample now",
        "error at 192.168.1.5:8006/api",
        "nas.lan is down",
        "100.101.102.103 tailscale",
        "box.demo.ts.net:443 is down",
        "grafana:3000 blank",
        "Bearer abcdefghijklmnopqrstuvwxyz",
        "ghp_01234567890123456789",
        "AKIA0123456789012345",
        "Q2FuYXJ5MTIzNDU2Nzg5MEFCQ0RFRkdISUpL",
    ] {
        assert!(address::choices(text, None).is_err(), "{text}");
    }
}

#[test]
fn credential_urls_open_only_by_address_and_do_not_survive_in_history() {
    for address in [
        "example.com/?authToken=sample",
        "example.com/?wsTicket=sample",
        "example.com/?oneTimeToken=sample",
        "example.com/?sessionToken=sample",
        "example.com/?Ws%5fTICket=sample",
        "example.com/#one-TIME-t%6fken=sample",
        "example.com/callback/au%74hToken%3Dsample",
        "example.com/callback/wsTicket/sample",
    ] {
        let choices = address::choices(address, None).unwrap();
        let [Choice::Open(url)] = choices.as_slice() else { panic!("credential URL offered as a search") };
        assert!(!address::safe(url).as_str().contains("sample"));
        let mut b = browser();
        b.open_url(url.to_string());
        b.input(Input::Shortcut('d'));
        assert!(!serde_json::to_string(&b.store).unwrap().contains("sample"));
    }
    let url = Url::parse("https://example.com/path?keep=yes&wsTicket=sample").unwrap();
    assert_eq!(address::safe(&url).as_str(), "https://example.com/path?keep=yes");
}

#[test]
fn degoog_restricts_the_placeholder_and_encodes_query() {
    for bad in [
        "http://search.example",
        "https://%s.example/",
        "https://search.example/#q=%s",
        "https://user@search.example",
        "https://search.example/?q=%s&token=sample",
        "https://search.example/?q=%s%s",
    ] {
        assert!(address::template(bad).is_none());
    }
    let template = address::template("search.example/degoog/").unwrap();
    let result = address::choices("a & b/c?", Some(&template)).unwrap();
    assert!(
        matches!(result.as_slice(),[Choice::Search(url,_)] if url.as_str()=="https://search.example/degoog/search?q=a%20%26%20b%2Fc%3F")
    );
}

#[test]
fn only_explicit_input_can_pair_and_only_safe_urls_survive() {
    let mut b = browser();
    let pair = "https://example.com//pa%69r//#t=sample";
    b.popup(u64::MAX, pair.into());
    b.open_url(pair.into());
    assert!(b.take_commands().is_empty());
    assert!(matches!(address::choices(pair,None).unwrap().as_slice(),[Choice::Open(url)] if address::pairing(url)));
    let raw = "https://example.com/?keep=yes&%74oken=sample#signature=sample";
    b.open_url(raw.into());
    let id = b.active_tab().unwrap();
    b.state(id, raw.into(), raw.into(), false, false, false);
    b.input(Input::Shortcut('d'));
    assert_eq!(b.bookmarks()[0].0, "https://example.com/?keep=yes");
    b.open_url("https://example.com/?to=https%3A%2F%2Fother.example%2Fpair%3Ft%3Dsample".into());
    assert!(!serde_json::to_string(&b.store).unwrap().contains("sample"));
}

#[test]
fn space_tabs_restore_lazily_and_popups_follow_the_opener() {
    let mut b = browser();
    let url = "https://site.example/";
    b.open_url(url.into());
    let first = b.active_tab().unwrap();
    b.store.add_space("Studio".into());
    let studio = b.active_space().to_owned();
    b.open_url(url.into());
    let second = b.active_tab().unwrap();
    assert_ne!(first, second);
    assert!(
        matches!(b.take_commands().as_slice(),[Action::Open{space:a,..},Action::Open{space:b,..}] if a=="default" && b==&studio)
    );
    b.store = serde_json::from_slice(&serde_json::to_vec(&b.store).unwrap()).unwrap();
    b.enter("");
    assert!(matches!(b.take_commands().as_slice(),[Action::Open{id,space,..}] if *id==second && space==&studio));
    b.popup(u64::MAX, "https://third.example/".into());
    assert_eq!(b.active_space(), "default");
    b.popup(second, "https://other.example/".into());
    assert_eq!(b.active_space(), studio);
    b.input(Input::Shortcut('w'));
    assert_eq!(b.active_tab(), Some(second));
}

#[test]
fn saved_spaces_keep_order_titles_pins_and_selection_without_waking_background_tabs() {
    let root = std::env::temp_dir().join(format!("superlab-open-tabs-{}", std::process::id()));
    let mut b = browser();
    b.directory = Some(root.clone());
    b.open_url("https://home.example/".into());
    b.store.add_space("Studio".into());
    let studio = b.active_space().to_owned();
    let url = "https://example.com/work";
    b.open_url(url.into());
    b.state(2, url.into(), "Work".into(), false, false, false);
    b.activate(Control::Pin(b.space().current().unwrap().page.clone()));
    b.open_url("https://other.example/".into());
    b.move_tab(3, Some(2));
    b.switch_tab(2);

    let mut b = browser();
    b.store = Store::load(&root).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(b.active_space(), studio);
    assert_eq!(b.active_tab(), Some(2));
    assert_eq!(b.tabs(), [(3, "other.example".into()), (2, "Work".into())]);
    assert_eq!(b.pins(), [(url.into(), "Work".into())]);
    b.enter("");
    assert!(
        matches!(b.take_commands().as_slice(), [Action::Open { id: 2, space, url: u }] if space == &studio && u == url)
    );
    b.state(2, url.into(), String::new(), true, false, false);
    assert_eq!(b.tabs()[1].1, "Work");
    b.enter("");
    assert!(b.take_commands().is_empty());
    b.switch_space("default");
    assert!(matches!(b.take_commands().as_slice(), [Action::Open { id: 1, .. }, Action::Focus(true)]));
}

#[test]
fn legacy_per_space_pins_migrate_to_global_order_without_duplicates() {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let root = std::env::temp_dir().join(format!("superlab-pin-migration-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&root).unwrap();
    let legacy = serde_json::json!({
        "current": 1,
        "next": 1,
        "spaces": [
            {
                "id": "default",
                "name": "Home",
                "pins": [
                    { "url": "https://one.example/path", "title": "One" },
                    { "url": "https://two.example/", "title": "Two" },
                ],
            },
            {
                "id": "studio",
                "name": "Studio",
                "pins": [
                    { "url": "https://two.example", "title": "Duplicate two" },
                    { "url": "https://one.example/path/", "title": "Duplicate one" },
                    { "url": "https://three.example/", "title": "Three" },
                ],
            },
        ],
    });
    let mut file =
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(root.join("browser.json")).unwrap();
    file.write_all(legacy.to_string().as_bytes()).unwrap();
    drop(file);

    let mut b = browser();
    b.store = Store::load(&root).unwrap();
    assert_eq!(b.active_space(), "studio");
    assert_eq!(b.pin_count(), 3);
    assert_eq!(
        b.pins(),
        [
            ("https://one.example/path".into(), "One".into()),
            ("https://two.example/".into(), "Two".into()),
            ("https://three.example/".into(), "Three".into()),
        ]
    );

    b.store.save(&root).unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(root.join("browser.json")).unwrap()).unwrap();
    let pins = saved["pins"].as_array().unwrap();
    assert_eq!(
        pins.iter().map(|p| p["url"].as_str().unwrap()).collect::<Vec<_>>(),
        ["https://one.example/path", "https://two.example/", "https://three.example/"]
    );
    for space in saved["spaces"].as_array().unwrap() {
        assert!(space.get("pins").is_none() && space.get("legacy_pins").is_none());
    }
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn global_pins_keep_their_order_when_saved_and_restored() {
    let root = std::env::temp_dir().join(format!("superlab-pin-order-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let mut b = browser();
    b.directory = Some(root.clone());
    for (url, title) in [
        ("https://third.example/", "Third"),
        ("https://first.example/", "First"),
        ("https://second.example/", "Second"),
    ] {
        b.open_url(url.into());
        let id = b.active_tab().unwrap();
        b.state(id, url.into(), title.into(), false, false, false);
        b.pin_tab(id);
    }
    let mut restored = browser();
    restored.store = Store::load(&root).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(
        restored.pins(),
        [
            ("https://third.example/".into(), "Third".into()),
            ("https://first.example/".into(), "First".into()),
            ("https://second.example/".into(), "Second".into()),
        ]
    );
    let (pins, _) = restored.sidebar_rows();
    assert_eq!(
        pins.iter().map(|p| p.url).collect::<Vec<_>>(),
        ["https://third.example/", "https://first.example/", "https://second.example/"]
    );
}

#[test]
fn global_pin_is_visible_from_another_space_and_reuses_its_tab() {
    use super::sidebar::Row;
    let mut b = browser();
    b.open_url("https://home.example/".into());
    let home = b.active_tab().unwrap();
    b.state(home, "https://home.example/".into(), "Home".into(), false, false, false);
    b.pin_tab(home);
    let pinned = b.store.pins[0].clone();
    b.store.add_space("Studio".into());
    let studio = b.active_space().to_owned();
    b.open_url("https://studio.example/".into());
    let studio_tab = b.active_tab().unwrap();
    let next = b.store.next;

    let (pins, rows) = b.sidebar_rows();
    assert_eq!(pins.len(), 1);
    assert_eq!((pins[0].url, pins[0].title, pins[0].id), ("https://home.example/", "Home", Some(home)));
    assert_eq!(rows.iter().map(Row::id).collect::<Vec<_>>(), [studio_tab]);

    b.switch_tab(home);
    assert_eq!(b.active_space(), "default");
    assert_eq!(b.active_tab(), Some(home));
    assert_eq!(b.store.next, next);
    assert_eq!(b.tabs(), [(home, "Home".into())]);
    assert_eq!(b.store.spaces[1].tabs.iter().map(|t| t.id).collect::<Vec<_>>(), [studio_tab]);
    assert_eq!(b.store.spaces[1].active, Some(studio_tab));

    b.switch_space(&studio);
    assert_eq!(b.active_tab(), Some(studio_tab));
    assert_eq!(b.tabs(), [(studio_tab, "studio.example".into())]);
    b.activate(Control::VisitPin(pinned));
    assert_eq!(b.active_space(), "default");
    assert_eq!(b.active_tab(), Some(home));
    assert_eq!(b.store.next, next);
}

#[test]
fn remote_pin_close_only_targets_the_preferred_pinned_tab() {
    // Middle-clicking a pin tile closes its tab through close_tab(id).
    let mut b = browser();
    b.open_url("https://home.example/".into());
    let pinned = b.active_tab().unwrap();
    b.pin_tab(pinned);
    b.open_url("https://loose.example/".into());
    let loose = b.active_tab().unwrap();
    b.store.add_space("Studio".into());
    let studio = b.active_space().to_owned();
    b.open_url("https://studio.example/".into());
    let studio_tab = b.active_tab().unwrap();

    assert!(b.close_tab(loose).is_empty());
    assert_eq!(b.store.spaces[0].tabs.iter().map(|t| t.id).collect::<Vec<_>>(), [pinned, loose]);
    assert!(!b.close_tab(pinned).is_empty());
    assert_eq!(b.active_space(), studio);
    assert_eq!(b.active_tab(), Some(studio_tab));
    assert_eq!(b.store.spaces[0].tabs.iter().map(|t| t.id).collect::<Vec<_>>(), [loose]);
    assert_eq!(b.store.spaces[0].active, Some(loose));
    assert_eq!(b.store.spaces[0].closed.len(), 1);
    assert!(b.store.spaces[1].closed.is_empty());
    assert_eq!(b.sidebar_rows().0[0].id, None);

    let mut b = browser();
    b.open_url("https://shared.example/".into());
    let remote = b.active_tab().unwrap();
    b.pin_tab(remote);
    b.store.add_space("Studio".into());
    let studio = b.active_space().to_owned();
    b.open_url("https://shared.example/".into());
    let local = b.active_tab().unwrap();
    assert_ne!(local, remote);
    assert_eq!(b.sidebar_rows().0[0].id, Some(local));
    assert!(b.close_tab(remote).is_empty());
    assert_eq!(b.store.spaces[0].tabs.iter().map(|t| t.id).collect::<Vec<_>>(), [remote]);
    assert_eq!(b.active_space(), studio);
    assert_eq!(b.active_tab(), Some(local));
}

#[test]
fn extension_controls_are_native_and_store_installs_recheck_origin() {
    use crate::engine::ExtensionRequest;
    let mut b = browser();
    let mut c = Canvas::new();
    let id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    for url in [
        format!("https://chromewebstore.google.com.example/detail/extension/{id}"),
        format!("http://chromewebstore.google.com/detail/extension/{id}"),
        format!("https://chromewebstore.google.com/detail/extension/{id}/more"),
    ] {
        assert!(extensions::store_id(&url).is_none());
    }
    let url = format!("https://chromewebstore.google.com/detail/extension/{id}?hl=en");
    b.open_url(url.clone());
    b.state(1, url, "Extension".into(), false, false, false);
    b.extension_event("default", crate::engine::ExtensionEvent::List(vec![]));
    b.take_commands();
    let area = Area { x: 0, y: 0, w: 340, h: 280 };
    c.start(340, 280, 1.);
    b.draw(&mut c, area);
    let install = b.chrome.hits.iter().find(|(_, ctl)| matches!(ctl, Control::Ext(Ext::Install(..))));
    assert_eq!(install.is_some(), crate::engine::WEB_STORE_INSTALLS);
    let hit = install.map(|(a, _)| *a);
    // The previously drawn store control must fail closed if the page changed.
    b.state(1, "https://elsewhere.example/".into(), "".into(), false, false, false);
    if let Some(a) = hit {
        assert!(!b.click(a.x + 5, a.y + 5).iter().any(|e| matches!(e, Effect::Copy(_))));
    } else {
        b.activate(Control::Ext(Ext::Install(id.into())));
    }
    assert!(b.take_commands().is_empty());
    b.draw(&mut c, area);
    let (a, _) = b.chrome.hits.iter().find(|(_, ctl)| matches!(ctl, Control::Extensions)).unwrap();
    b.click(a.x + 1, a.y + 1);
    assert!(
        matches!(b.take_commands().as_slice(),[Action::Extensions{space,request:ExtensionRequest::Refresh}] if space=="default")
    );
    b.draw(&mut c, area);
    b.draw_overlay(&mut c);
    assert!(b.overlay());
    b.click(60, 180);
    assert!(!b.overlay());
}

#[test]
fn only_trusted_engine_events_can_open_extension_options_in_the_right_space() {
    let mut b = browser();
    let raw = "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/options.html?secret=sample";
    b.open_url(raw.to_owned());
    b.popup(u64::MAX, raw.to_owned());
    b.extension_event("other", crate::engine::ExtensionEvent::Open(raw.into()));
    assert!(b.take_commands().is_empty());
    b.extension_event("default", crate::engine::ExtensionEvent::Open(raw.into()));
    assert!(matches!(b.take_commands().as_slice(),[Action::Open{url,space,..}] if url==raw && space=="default"));
    let saved = serde_json::to_string(&b.store).unwrap();
    assert!(!saved.contains("sample") && !saved.contains("chrome-extension:"));
    b.input(Input::Shortcut('d'));
    b.input(Input::Shortcut('w'));
    assert!(b.bookmarks().is_empty() && b.space().closed.is_empty() && b.space().history.is_empty());
}

#[test]
fn new_tabs_are_addressable_and_can_be_reordered_without_switching() {
    let mut b = browser();
    b.open_url("https://one.example/".into());
    b.input(Input::Shortcut('t'));
    assert_eq!(b.active_tab(), Some(2));
    assert_eq!(b.tabs()[1].1, "New tab");
    b.move_tab(2, Some(1));
    assert_eq!(b.tabs()[0].0, 2);
    assert_eq!(b.active_tab(), Some(2));
    b.take_commands();
    b.input(Input::Text("https://two.example/".to_owned()));
    b.input(Input::Enter);
    assert!(matches!(b.take_commands().as_slice(), [Action::Open { id: 2, .. }]));
    assert!(b.move_tab(2, Some(99)).is_empty());
    b.move_tab(2, None);
    assert_eq!(b.tabs()[1].0, 2);
    b.input(Input::Shortcut('t'));
    b.input(Input::Shortcut('w'));
    assert_eq!(b.active_tab(), Some(2));
}

#[test]
fn background_close_keeps_focus_and_reopen_restores_position_with_a_fresh_id() {
    let mut b = browser();
    for n in 1..=3 {
        b.open_url(format!("https://site.example/{n}"));
    }
    b.switch_tab(1);
    b.input(Input::Shortcut('l'));
    b.input(Input::Text("still editing".into()));
    b.take_commands();
    b.close_tab(2);
    assert_eq!(b.active_tab(), Some(1));
    assert_eq!(b.chrome.editor.as_ref().unwrap().text, "still editing");
    assert!(matches!(b.take_commands().as_slice(), [Action::Close(2)]));
    assert!(b.close_tab(2).is_empty());
    b.input(Input::Shortcut('T'));
    assert_eq!(b.tabs().iter().map(|t| t.0).collect::<Vec<_>>(), [1, 4, 3]);
    assert_eq!(b.active_tab(), Some(4));
    assert!(
        matches!(b.take_commands().as_slice(), [Action::Open {id:4, url, ..},Action::Focus(true)] if url.ends_with("/2"))
    );
    b.input(Input::Shortcut('w'));
    assert_eq!(b.active_tab(), Some(3));
    b.input(Input::Shortcut('w'));
    assert_eq!(b.active_tab(), Some(1));
    b.input(Input::Shortcut('w'));
    assert_eq!(b.active_tab(), None);
    assert!(b.tabs().is_empty());
    b.input(Input::Shortcut('w'));
    assert_eq!(b.space().closed.len(), 3);
}

#[test]
fn closed_tabs_are_private_to_a_space_and_survive_restart_without_credentials() {
    let root = std::env::temp_dir().join(format!("superlab-tab-test-{}", std::process::id()));
    let mut b = browser();
    b.directory = Some(root.clone());
    b.open_url("https://one.example/?token=sample".into());
    b.activate(Control::Pin(b.space().current().unwrap().page.clone()));
    b.input(Input::Shortcut('w'));
    b.store.add_space("Studio".into());
    b.open_url("https://two.example".into());
    b.input(Input::Shortcut('w'));
    assert!(!std::fs::read_to_string(root.join("browser.json")).unwrap().contains("sample"));
    let mut b = browser();
    b.store = Store::load(&root).unwrap();
    std::fs::remove_dir_all(root).unwrap();
    b.input(Input::Shortcut('T'));
    assert_eq!(b.space().current().unwrap().page.url, "https://two.example/");
    let studio_id = b.active_tab().unwrap();
    b.switch_space("default");
    assert!(b.close_tab(studio_id).is_empty());
    assert!(b.tabs().is_empty());
    assert_eq!(b.pins().len(), 1);
    b.input(Input::Shortcut('T'));
    assert_eq!(b.space().current().unwrap().page.url, "https://one.example/");
    b.input(Input::Shortcut('w'));
    b.activate(Control::Clear);
    assert!(b.reopen_tab().is_empty());
}

#[test]
fn overflow_and_lazy_guests_keep_tab_order_and_undo_available() {
    let mut b = browser();
    for n in 0..TABS {
        b.open_url(format!("https://site.example/{n}"));
    }
    b.take_commands();
    b.store = serde_json::from_slice(&serde_json::to_vec(&b.store).unwrap()).unwrap();
    b.close_tab(1);
    assert!(b.take_commands().is_empty());
    b.open_url("https://full.example".into());
    b.input(Input::Shortcut('T'));
    assert_eq!(b.space().closed.len(), 1);
    assert_eq!(b.tabs().len(), TABS);
    b.input(Input::Shortcut('1'));
    assert_eq!(b.active_tab(), Some(2));
    b.input(Input::Shortcut('t'));
    assert!(b.chrome.message.contains("60 tabs"));
    assert_eq!(b.active_tab(), Some(2));
    b.input(Input::Shortcut('9'));
    assert_eq!(b.active_tab(), Some(TABS as u64 + 1));
    b.input(Input::Shortcut('\t'));
    assert_eq!(b.active_tab(), Some(2));
}

#[test]
fn toolbar_close_is_disjoint_clickable_and_above_the_guest() {
    let mut c = Canvas::new();
    for (w, h, x) in [(340, 280, 0), (390, 844, 0), (1230, 704, 44), (1440, 900, 44)] {
        let mut b = browser();
        c.start(w, h, 1.);
        let area = Area { x, y: 0, w: w as i32 - x, h: h as i32 };
        b.open_url("https://site.example".into());
        b.draw(&mut c, area);
        let (a, _) = b.chrome.hits.iter().find(|(_, ctl)| matches!(ctl, Control::Close(1))).unwrap();
        let a = *a;
        assert!(a.w >= 28 && a.h >= 28);
        assert!(a.x >= x && a.x + a.w <= w as i32 && a.y + a.h <= b.viewport().unwrap().1.y);
        for x in a.x..a.x + a.w {
            for y in a.y..a.y + a.h {
                assert!(b.clickable(x, y));
                assert_eq!(b.chrome.hits.iter().filter(|(r, _)| r.contains(x, y)).count(), 1);
            }
        }
        assert!(b.middle_click(a.x - 1, a.y).is_empty());
        b.middle_click(a.x, a.y);
        assert!(b.tabs().is_empty());
        b.input(Input::Shortcut('T'));
        b.draw(&mut c, area);
        b.click(a.x + a.w - 1, a.y + a.h - 1);
        assert!(b.tabs().is_empty());
    }
}

#[test]
fn narrow_toolbar_groups_close_with_count_and_moves_bookmarks_to_menu() {
    let mut c = Canvas::new();
    for (w, x) in [(340, 0), (390, 0), (619, 0), (620, 44)] {
        let mut b = browser();
        b.open_url("https://site.example/".into());
        c.start(w as u32, 280, 1.);
        let area = Area { x, y: 0, w: w - x, h: 280 };
        b.draw(&mut c, area);
        let star =
            |b: &Browser| b.chrome.hits.iter().find_map(|(a, ctl)| matches!(ctl, Control::Star(_)).then_some(*a));
        if w >= 620 {
            assert!(star(&b).is_some());
            continue;
        }
        assert!(star(&b).is_none());
        assert!(matches!(b.hit(w - 50, 18), Some(Control::Close(1))));
        assert!(matches!(b.hit(w - 106, 18), Some(Control::Extensions)));
        assert!(matches!(b.hit(w - 125, 18), Some(Control::Field)));
        assert!(b.hit(w - 18, 18).is_none());
        for expected in [1, 0] {
            b.click(w - 78, 18);
            b.draw(&mut c, area);
            b.draw_overlay(&mut c);
            assert!(b.overlay() && b.hit(w - 50, 18).is_none());
            let row = star(&b).unwrap();
            b.click(row.x + 8, row.y + 14);
            assert_eq!(b.bookmarks().len(), expected);
            assert!(!b.overlay());
            b.draw(&mut c, area);
        }
    }
}

#[test]
fn extensions_address_is_native_and_closes_without_disturbing_the_guest() {
    let mut b = browser();
    b.open_url("https://site.example/".into());
    b.take_commands();
    b.popup(1, "chrome://extensions/".into());
    assert_eq!(b.tabs().len(), 1);
    b.input(Input::Shortcut('t'));
    b.input(Input::Text("chrome://extensions".into()));
    b.input(Input::Enter);
    assert!(b.space().current().unwrap().page.manager());
    assert_eq!(b.tabs().len(), 2);
    assert!(matches!(
        b.take_commands().as_slice(),
        [Action::Focus(false), Action::Extensions { request: crate::engine::ExtensionRequest::Refresh, .. }]
    ));
    b.extension(Ext::Installed);
    assert_eq!(b.tabs().len(), 2);
    b.take_commands();
    b.input(Input::Shortcut('w'));
    assert_eq!(b.active_tab(), Some(1));
    assert!(matches!(b.take_commands().as_slice(), [Action::Focus(true)]));
    b.input(Input::Shortcut('T'));
    assert!(b.space().current().unwrap().page.manager());
    assert!(matches!(
        b.take_commands().as_slice(),
        [Action::Extensions { request: crate::engine::ExtensionRequest::Refresh, .. }]
    ));
    assert_eq!(b.space().history.len(), 1);
}

#[test]
fn navigation_and_manager_dismissal_return_keyboard_focus_to_the_guest() {
    let mut b = browser();
    b.open_url("https://site.example/".into());
    b.input(Input::Shortcut('l'));
    b.take_commands();
    b.input(Input::Shortcut('r'));
    assert!(matches!(b.take_commands().as_slice(), [Action::Reload(1), Action::Focus(true)]));
    b.activate(Control::Manage);
    b.activate(Control::Manage);
    assert!(matches!(b.take_commands().as_slice(), [Action::Focus(true)]));
}

#[test]
fn closing_a_saved_active_tab_from_another_screen_delays_open_until_browser_entry() {
    let mut b = browser();
    b.open_url("https://one.example/".into());
    b.open_url("https://two.example/".into());
    b.take_commands();
    b.store = serde_json::from_slice(&serde_json::to_vec(&b.store).unwrap()).unwrap();
    b.close_tab(2);
    assert_eq!(b.active_tab(), Some(1));
    assert!(b.take_commands().is_empty());
    b.enter("");
    assert!(matches!(b.take_commands().as_slice(), [Action::Open { id: 1, .. }]));
}

#[test]
fn store_request_requires_a_confirmed_item_and_a_capable_engine() {
    let mut b = browser();
    let id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let url = format!("https://chromewebstore.google.com/detail/demo/{id}");
    b.open_url(url.clone());
    b.state(1, url, "Demo".into(), false, false, false);
    b.extension_event("default", crate::engine::ExtensionEvent::List(vec![]));
    b.take_commands();
    b.activate(Control::Ext(Ext::Install(id.into())));
    let sent = b.take_commands();
    if crate::engine::WEB_STORE_INSTALLS {
        assert!(matches!(sent.as_slice(), [Action::Extensions {
            space, request: crate::engine::ExtensionRequest::InstallStore(item)
        }] if space == "default" && item == id));
        b.activate(Control::Ext(Ext::Confirm));
        b.input(Input::Enter);
        assert!(b.take_commands().is_empty());
    } else {
        assert!(sent.is_empty());
    }
}

#[test]
fn store_updates_need_confirmation_and_track_their_space_until_completion() {
    use crate::engine::{Extension, ExtensionEvent, ExtensionRequest};
    let mut b = browser();
    b.extension(Ext::Installed);
    b.take_commands();
    let id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let mut extension = Extension {
        id: id.to_string(),
        name: "Sample".into(),
        version: "1.0".into(),
        enabled: true,
        action: false,
        options: true,
        store: true,
        icon: None,
        permissions: vec![],
        hosts: vec![],
    };
    b.extension_event("default", ExtensionEvent::List(vec![extension.clone()]));
    let mut c = Canvas::new();
    c.start(340, 280, 1.);
    let area = Area { x: 0, y: 0, w: 340, h: 280 };
    b.draw(&mut c, area);
    let update = b.chrome.hits.iter().find(|(_, ctl)| matches!(ctl, Control::Ext(Ext::Update(..))));
    assert_eq!(update.is_some(), crate::engine::WEB_STORE_INSTALLS);
    if let Some((a, _)) = update {
        b.click(a.x + 1, a.y + 1);
        assert!(
            matches!(b.take_commands().as_slice(),[Action::Extensions{request:ExtensionRequest::InstallStore(item),..}] if item==id)
        );
        b.extension_event("default", ExtensionEvent::Review { token: 42, extension: extension.clone() });
        assert!(matches!(b.take_commands().as_slice(), [Action::Focus(false)]));
        b.draw(&mut c, area);
        let (a, _) = b.chrome.hits.iter().find(|(_, ctl)| matches!(ctl, Control::Ext(Ext::Review(42, true)))).unwrap();
        b.click(a.x + 1, a.y + 1);
        assert!(matches!(
            b.take_commands().as_slice(),
            [Action::Extensions { request: ExtensionRequest::Review { token: 42, allow: true }, .. }]
        ));
        b.extension_event("default", ExtensionEvent::List(vec![extension.clone()]));
        assert_eq!(b.space().installing[id], extensions::InstallPhase::Updating);
        b.draw(&mut c, area);
        assert!(
            !b.chrome
                .hits
                .iter()
                .any(|(_, ctl)| matches!(ctl, Control::Ext(Ext::Update(..) | Ext::Remove(..) | Ext::Enable(..))))
        );
        b.store.add_space("Studio".into());
        b.extension_event("default", ExtensionEvent::StoreResult { id: id.into(), result: Ok(()) });
        assert!(b.space().updated.is_none());
        b.switch_space("default");
        assert!(b.space().installing.is_empty());
        assert_eq!(b.space().updated.as_deref(), Some(id));
        b.take_commands();
        b.extension(Ext::Update(id.into()));
        b.extension(Ext::Confirm);
        b.extension(Ext::Update(id.into()));
        b.extension(Ext::Confirm);
        assert_eq!(b.take_commands().len(), 1);
        b.extension_event(
            "default",
            ExtensionEvent::StoreResult { id: id.into(), result: Err("Verification failed.") },
        );
        assert!(b.space().installing.is_empty());
        assert_eq!(b.chrome.message, "Verification failed.");
        assert!(b.space().updated.is_none());
    }
    for (store, enabled) in [(false, true), (true, false)] {
        extension.store = store;
        extension.enabled = enabled;
        b.extension_event("default", ExtensionEvent::List(vec![extension.clone()]));
        b.draw(&mut c, area);
        assert_eq!(
            b.chrome.hits.iter().any(|(_, ctl)| matches!(ctl, Control::Ext(Ext::Update(..)))),
            store && crate::engine::WEB_STORE_INSTALLS
        );
    }
}

#[test]
fn review_is_bound_to_the_visible_candidate_and_never_approved_by_enter() {
    use crate::engine::{Extension, ExtensionEvent, ExtensionRequest};
    let mut b = browser();
    let mut c = Canvas::new();
    c.start(340, 280, 1.);
    let area = Area { x: 0, y: 0, w: 340, h: 280 };
    b.extension(Ext::Installed);
    let candidate = Extension {
        id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        name: "Test candidate".into(),
        version: "1.0".into(),
        enabled: false,
        action: false,
        options: false,
        store: false,
        icon: None,
        permissions: vec!["tabs".into(), "storage".into(), "scripting".into()],
        hosts: vec!["<all_urls>".into(), format!("https://example.org/{}/*", "path".repeat(40))],
    };
    b.extension_event("default", ExtensionEvent::Review { token: 7, extension: candidate.clone() });
    b.extension_event("default", ExtensionEvent::Review { token: 8, extension: candidate });
    b.take_commands();
    b.draw(&mut c, area);
    assert!(b.viewport().is_none() && b.chrome.limit > 0);
    b.input(Input::End);
    b.draw(&mut c, area);
    assert_eq!(b.chrome.scroll, b.chrome.limit);
    b.input(Input::Enter);
    b.extension(Ext::Review(8, true));
    assert!(b.take_commands().is_empty());
    b.input(Input::Escape);
    assert!(matches!(
        b.take_commands().as_slice(),
        [Action::Extensions { request: ExtensionRequest::Review { token: 7, allow: false }, .. }]
    ));
    b.extension(Ext::Review(7, true));
    assert!(b.take_commands().is_empty());
    b.draw(&mut c, area);
    let (a, _) = b.chrome.hits.iter().find(|(_, ctl)| matches!(ctl, Control::Ext(Ext::Review(8, false)))).unwrap();
    b.click(a.x + 1, a.y + 1);
    assert!(matches!(
        b.take_commands().as_slice(),
        [Action::Extensions { request: ExtensionRequest::Review { token: 8, allow: false }, .. }]
    ));
    assert!(b.review().is_none());
}

#[test]
fn store_review_waits_for_the_matching_listing_and_refocuses_it_after_consent() {
    use crate::engine::{Extension, ExtensionEvent, ExtensionRequest};
    use extensions::InstallPhase;
    if !crate::engine::WEB_STORE_INSTALLS {
        return;
    }
    let mut b = browser();
    let id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let url = format!("https://chromewebstore.google.com/detail/demo/{id}");
    b.open_url(url.clone());
    b.state(1, url, "Demo".into(), false, false, false);
    b.extension_event("default", ExtensionEvent::List(vec![]));
    b.extension(Ext::Install(id.into()));
    assert_eq!(b.space().installing[id], InstallPhase::Preparing);
    b.open_url("https://other.example/".into());
    b.take_commands();
    let extension = Extension {
        id: id.into(),
        name: "Demo".into(),
        version: "1".into(),
        enabled: true,
        action: false,
        options: false,
        store: true,
        icon: None,
        permissions: vec![],
        hosts: vec![],
    };
    b.extension_event("default", ExtensionEvent::Review { token: 42, extension: extension.clone() });
    assert!(b.review().is_none());
    b.extension(Ext::Review(42, true));
    assert!(b.take_commands().is_empty());
    b.switch_tab(1);
    assert!(b.review().is_some());
    assert!(!b.take_commands().iter().any(|action| matches!(action, Action::Focus(true))));
    b.extension(Ext::Review(42, true));
    assert!(matches!(
        b.take_commands().as_slice(),
        [Action::Extensions { request: ExtensionRequest::Review { token: 42, allow: true }, .. }, Action::Focus(true)]
    ));
    assert_eq!(b.space().installing[id], InstallPhase::Installing);
    b.extension_event("default", ExtensionEvent::List(vec![extension]));
    b.extension_event("default", ExtensionEvent::StoreResult { id: id.into(), result: Ok(()) });
    assert!(b.space().updated.is_none() && b.space().installing.is_empty());
}

#[test]
fn closing_a_live_window_restores_its_opener_without_reopening_the_callback() {
    let mut b = browser();
    b.open_url("https://first.example/".into());
    b.open_url("https://second.example/".into());
    b.switch_tab(1);
    b.take_commands();
    let child = b.attach_window(1).unwrap();
    assert_eq!(b.active_tab(), Some(child));
    assert!(matches!(b.take_commands().as_slice(), [Action::Focus(true)]));
    b.state(child, "https://second.example/".into(), String::new(), false, false, false);
    b.window_closed(child);
    assert_eq!(b.active_tab(), Some(1));
    assert_eq!(b.tabs().len(), 2);
    assert!(b.space().closed.is_empty());
    assert!(matches!(b.take_commands().as_slice(), [Action::Focus(true)]));
}

#[test]
fn bangs_are_local_encoded_and_keep_search_guards() {
    for (bang, expected) in [
        ("!YT", "https://www.youtube.com/results?search_query="),
        ("!gh", "https://github.com/search?q="),
        ("!w", "https://en.wikipedia.org/wiki/Special:Search?search="),
    ] {
        let choices = address::choices(&format!("{bang} café & tea?"), Some("https://search.example/?q=%s")).unwrap();
        assert!(
            matches!(choices.as_slice(),[Choice::Search(url,query)] if url.as_str()==format!("{expected}caf%C3%A9%20%26%20tea%3F") && query=="café & tea?")
        );
    }
    let choices = address::choices("!unknown search", Some("https://search.example/?q=%s")).unwrap();
    assert!(
        matches!(choices.as_slice(),[Choice::Search(url,_)] if url.as_str()=="https://search.example/?q=%21unknown%20search")
    );
    assert!(
        matches!(address::choices("!gh",None).unwrap().as_slice(),[Choice::Open(url)] if url.as_str()=="https://github.com/")
    );
    for raw in ["!gh token=sample", "!yt 192.168.1.4/test", "!w example.com/pair?token=sample"] {
        assert!(address::choices(raw, None).is_err());
    }
    let mut b = browser();
    b.input(Input::Shortcut('l'));
    b.input(Input::Text("!gh superlab".into()));
    let mut c = Canvas::new();
    c.start(800, 500, 1.);
    b.draw(&mut c, Area { x: 0, y: 0, w: 800, h: 500 });
    assert!(b.chrome.hits.iter().any(|(_, control)| matches!(control, Control::Pick(0))));
    assert!(b.take_commands().iter().all(|a| matches!(a, Action::Focus(false))));
    b.input(Input::Enter);
    assert_eq!(b.tab_url(1), "https://github.com/search?q=superlab");
}

#[test]
fn ctrl_tab_freezes_order_until_release_and_skips_closed_tabs() {
    let mut b = browser();
    for name in ["a", "b", "c", "d"] {
        b.open_url(format!("https://{name}.example"));
    }
    b.switch_tab(2);
    assert_eq!(b.space().mru, [2, 4, 3, 1]);
    for id in [4, 3, 1, 2] {
        b.input(Input::Shortcut('\t'));
        assert_eq!(b.active_tab(), Some(id));
    }
    b.input(Input::BackTab);
    assert_eq!(b.active_tab(), Some(1));
    assert!(b.end_cycle());
    b.input(Input::Shortcut('\t'));
    assert_eq!(b.active_tab(), Some(2));
    assert!(b.end_cycle());
    b.close_tab(1);
    b.input(Input::Shortcut('\t'));
    assert_eq!(b.active_tab(), Some(4));
    assert_eq!(b.tabs().into_iter().map(|t| t.0).collect::<Vec<_>>(), [2, 3, 4]);
}

#[test]
fn split_restores_both_guests_and_keeps_positions_when_focus_moves() {
    let mut b = browser();
    for name in ["a", "b", "c"] {
        b.open_url(format!("https://{name}.example"));
    }
    b.switch_tab(1);
    b.input(Input::Shortcut('\\'));
    assert_eq!(b.split_pair(), Some([1, 3]));
    let mut canvas = Canvas::new();
    canvas.start(1200, 800, 1.);
    let area = Area { x: 200, y: 0, w: 1000, h: 800 };
    b.draw(&mut canvas, area);
    let bar = b.chrome.divider.unwrap();
    assert!(b.resize_split(bar.x + 4, 120, Some(true)));
    assert!(b.resize_split(bar.x + 120, 130, Some(false)));
    b.draw(&mut canvas, area);
    let left = b.viewport().unwrap();
    let right = b.companion().unwrap();
    assert!(left.1.w > right.1.w);
    assert_eq!(left.1.x + left.1.w + 8, right.1.x);
    assert_eq!(right.1.x + right.1.w, 1200);
    b.switch_tab(3);
    b.draw(&mut canvas, area);
    assert_eq!(b.viewport(), Some(right));
    assert_eq!(b.companion(), Some(left));
    let root = std::env::temp_dir().join(format!("superlab-split-{}", std::process::id()));
    b.store.save(&root).unwrap();
    let mut restored = browser();
    restored.store = Store::load(&root).unwrap();
    std::fs::remove_dir_all(root).unwrap();
    restored.enter("");
    assert!(matches!(restored.take_commands().as_slice(), [Action::Open { id: 1, .. }, Action::Open { id: 3, .. }]));
    restored.draw(&mut canvas, area);
    assert_eq!(restored.viewport(), Some(right));
    assert_eq!(restored.companion(), Some(left));
    restored.close_tab(3);
    assert_eq!(restored.active_tab(), Some(1));
    assert_eq!(restored.split_pair(), None);
    b.activate(Control::Split);
    assert!(b.split_pair().is_none());
    assert_eq!(b.tabs().len(), 3);
}

#[test]
fn site_exceptions_are_scoped_to_dns_labels_and_spaces() {
    let mut b = browser();
    b.open_url("https://example.com/path".into());
    b.activate(Control::BlockSite);
    assert_eq!(b.site(), Some(("example.com".into(), false)));
    b.open_url("https://notexample.com".into());
    assert_eq!(b.site(), Some(("notexample.com".into(), true)));
    b.open_url("https://sub.example.com".into());
    assert_eq!(b.site(), Some(("example.com".into(), false)));
    b.store.add_space("Work".into());
    b.open_url("https://example.com".into());
    assert_eq!(b.site(), Some(("example.com".into(), true)));
    b.switch_space("default");
    b.activate(Control::BlockSite);
    assert!(b.space().unblocked.is_empty());
}
