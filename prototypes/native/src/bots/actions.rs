use super::*;
use serde_json::json;

#[derive(Clone)]
pub(super) enum Choice {
    Mute(bool),
    Read(Option<String>),
    Unread,
    Pin(bool),
    MoveGroup,
    NewGroup,
    Assign(String),
    RemoveGroup,
    RenameGroup(String),
    DeleteGroup(String),
    Rename,
    Stop,
    ForceStop(String),
    Clear,
    Delete,
    Copy,
    Reply,
    Select,
    Thinking(bool),
    React(Option<&'static str>),
    Cancel,
    Save,
}

pub(super) struct Pending {
    pub path: String,
    bot: String,
    action: Choice,
    stop_id: Option<String>,
}

impl Bots {
    pub(super) fn choices(&self, bot: &Bot) -> Vec<Choice> {
        use Choice::*;
        let mut rows = vec![];
        let online = self.loaded.is_some() && self.list_error.is_none();
        if online && self.roster.send {
            rows.push(Mute(!bot.muted));
            rows.push(if bot.unread { Read(bot.notified_at.clone()) } else { Unread });
            rows.push(Rename);
        }
        if !bot.main {
            rows.push(Pin(!self.resume.pinned.contains(&bot.id)));
            rows.push(MoveGroup);
        }
        if online && self.roster.stop && self.roster_activity(bot).running.is_some() {
            if let Some(id) = self.stuck_run(&bot.id) {
                rows.push(ForceStop(id.into()));
            } else {
                rows.push(Stop);
            }
        }
        if online && self.roster.send {
            rows.push(Clear);
            if !bot.id.starts_with("builtin:") {
                rows.push(Delete);
            }
        }
        rows
    }

    fn stuck_run(&self, bot: &str) -> Option<&str> {
        let chat = &self.conversation()?.chat;
        (chat.bot == bot && chat.running && chat.force_stop_available && self.chat_error.is_none())
            .then_some(chat.run_id.as_deref()?)
    }

    pub(super) fn dispatch(
        &mut self,
        bot: String,
        action: Choice,
        name: Option<&str>,
        message: Option<&str>,
    ) -> Vec<Effect> {
        use Choice::*;
        let Some(row) = self.roster.find(&bot) else { return vec![] };
        if let Pin(on) = action {
            if on {
                self.resume.pinned.insert(bot);
            } else {
                self.resume.pinned.remove(&bot);
            }
            self.resume.save();
            return vec![Effect::Redraw];
        }
        let stopping = matches!(action, Stop | ForceStop(_));
        if self.pending_action.is_some()
            || self.list_error.is_some()
            || !(if stopping { self.roster.stop } else { self.roster.send })
        {
            return self.action_notice("Action unavailable");
        }
        let mut body = json!({"threadId":bot});
        let endpoint = match &action {
            Mute(muted) => {
                body["muted"] = json!(muted);
                "mute"
            }
            Read(at) => {
                body["notifiedAt"] = json!(at);
                "read"
            }
            Unread => "unread",
            Rename => {
                let Some(name) = name else { return vec![] };
                body["name"] = json!(name);
                "rename"
            }
            Clear => "clear",
            Delete if !bot.starts_with("builtin:") => "delete",
            React(emoji) => {
                let Some(message) = message else { return vec![] };
                body["messageId"] = json!(message);
                body["emoji"] = json!(emoji);
                "react"
            }
            ForceStop(run) if self.stuck_run(&bot) == Some(run) => {
                body["runId"] = json!(run);
                "forceStop"
            }
            Stop if self.roster_activity(row).running.is_some() => {
                if self.visible_bot() == Some(&bot) {
                    return self.stop().into_iter().collect();
                }
                let Some(id) = compose::uuid() else { return self.action_notice("Stop unavailable") };
                let path = Self::tagged("/api/bots/native/stop");
                let payload = json!({"bot":bot,"clientMessageId":id});
                self.pending_action = Some(Pending { path: path.clone(), bot, action, stop_id: Some(id) });
                return vec![Effect::Post(path, payload)];
            }
            _ => return self.action_notice("Action unavailable"),
        };
        let path = Self::tagged("/api/bots/native/call");
        self.pending_action = Some(Pending { path: path.clone(), bot, action, stop_id: None });
        vec![Effect::Post(path, json!({"endpoint":endpoint,"body":body}))]
    }

    pub(super) fn action_result(&mut self, status: u16, body: Value) -> Vec<Effect> {
        let Some(Pending { bot, action, stop_id, .. }) = self.pending_action.take() else { return vec![] };
        if status == 401 {
            *self = Self::default();
            return vec![Effect::Focus(false), Effect::Logout, Effect::Redraw];
        }
        let accepted = status == 200
            && body["v"] == 1
            && match stop_id {
                Some(id) => body["status"] == "accepted" && body["clientMessageId"] == id && body["sequence"].is_u64(),
                None => body["ok"] == true,
            };
        if !accepted {
            return self.action_notice(if status == 403 { "Action refused" } else { "Action unconfirmed" });
        }
        let mut effects = vec![Effect::Redraw];
        if matches!(action, Choice::ForceStop(_)) && body["outcome"] == "shared" {
            effects.extend(self.action_notice("Shared run still active"));
        }
        if matches!(action, Choice::Clear | Choice::Delete) {
            self.cache.retain(|c| c.chat.bot != bot);
            self.warm.retain(|id| id != &bot);
            if self.prefetch_request.as_ref().is_some_and(|(_, id)| id == &bot) {
                self.prefetch_request = None;
            }
            if self.active.as_ref() == Some(&bot) {
                self.pending_stop = None;
                self.chat_request = None;
                self.transcript = Transcript::default();
                self.selected = None;
                effects.extend(self.focus(Focus::None));
            }
        }
        if matches!(action, Choice::Delete) {
            self.drafts.remove(&bot);
            self.previous.retain(|id| id != &bot);
            self.resume.pinned.remove(&bot);
            self.resume.groups.remove(&bot);
            self.roster.bots.retain(|row| row.id != bot);
            if self.picked.as_ref() == Some(&bot) {
                self.picked = None;
            }
            self.filter();
            effects.push(self.list());
            effects.extend(self.resolve(false));
        } else if matches!(action, Choice::React(_) | Choice::ForceStop(_)) {
            effects.extend(self.poll_chat(matches!(action, Choice::React(_)) && self.visible_bot() == Some(&bot)));
        } else {
            effects.push(self.list());
        }
        self.hits.clear();
        effects
    }
}

// Shell history re-enters routes. Only the current palette command may interrupt a run.
thread_local! {
    static STOP: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn take_stop(query: &str) -> bool {
    STOP.with_borrow_mut(|pending| {
        pending.take().as_deref().and_then(|route| route.strip_prefix("#/bots?")) == Some(query)
    })
}

impl Bots {
    pub(crate) fn stop_route() -> String {
        STOP.with_borrow_mut(|pending| pending.get_or_insert_with(|| Self::tagged("#/bots?action=stop")).clone())
    }

    pub(super) fn focus_new_message(&mut self) -> Vec<Effect> {
        if self.new_message && self.can_focus() {
            self.new_message = false;
            return self.focus(Focus::Compose);
        }
        vec![]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Choice::*;

    fn bots() -> Value {
        json!({"v":1,"capabilities":{"send":true,"stop":true},"bots":[
          {"id":"a","name":"Alpha","main":true,"model":"test"},
          {"id":"b","name":"Beta","state":"working","unread":true,"notifiedAt":"2026-01-02"},
          {"id":"c","name":"Gamma","state":"working","notifiedAt":"2026-01-01"}
        ]})
    }

    fn window() -> Value {
        json!({"v":1,"bot":"a","snapshot":true,"revision":1,"running":true,"sequence":1,
               "earlier":false,"runId":"r1","forceStopAvailable":true,"items":[
               {"id":"view","kind":"text","messageId":"wire","from":"bot","text":"Reply","reaction":"👍"}]})
    }

    fn get(effects: Vec<Effect>) -> String {
        effects.into_iter().find_map(|e| if let Effect::Get(p) = e { Some(p) } else { None }).unwrap()
    }

    fn post(effects: Vec<Effect>) -> (String, Value) {
        let mut posts =
            effects.into_iter().filter_map(|e| if let Effect::Post(p, v) = e { Some((p, v)) } else { None });
        let value = posts.next().unwrap();
        assert!(posts.next().is_none());
        value
    }

    fn open() -> Bots {
        let mut b = Bots::default();
        let path = get(b.enter(""));
        let chat = get(b.update(&path, 200, bots()));
        b.update(&chat, 200, window());
        b
    }

    fn draw(b: &mut Bots) {
        let mut canvas = Canvas::new();
        canvas.start(1100, 720, 1.);
        b.draw(&mut canvas, Area { x: 0, y: 0, w: 1100, h: 720 });
    }

    fn hit(b: &Bots, condition: impl Fn(&Action) -> bool) -> (i32, i32) {
        let a = b.hits.iter().find(|(_, a)| condition(a)).unwrap().0;
        (a.x + a.w / 2, a.y + a.h / 2)
    }

    #[test]
    fn pick_restores_the_roster_and_reveals_a_collapsed_match() {
        for keyboard in [true, false] {
            let mut b = open();
            b.roster.bots[1].state.clear();
            b.roster.bots[1].unread = false;
            b.resume.groups.insert("b".into(), "Work".into());
            b.input(Input::Shortcut('f'));
            b.input(Input::Text("bet".into()));
            draw(&mut b);
            if keyboard {
                b.input(Input::Enter);
            } else {
                let (x, y) = hit(&b, |a| matches!(a, Action::Pick(id) if id == "b"));
                b.click(x, y);
            }
            assert_eq!(b.active.as_deref(), Some("b"));
            assert!(b.search.text.is_empty() && b.focus == Focus::None);
            assert_eq!(b.rows.len(), 3);
            draw(&mut b);
            for id in ["a", "b", "c"] {
                hit(&b, |a| matches!(a, Action::Pick(row) if row == id));
            }
        }
    }

    #[test]
    fn group_menu_stays_local_and_even_an_attention_only_group_can_be_managed() {
        let mut b = open();
        let click = |b: &mut Bots, find: fn(&Action) -> bool| {
            draw(b);
            let (x, y) = hit(b, find);
            assert!(!b.click(x, y).iter().any(|e| matches!(e, Effect::Post(..))));
        };
        click(&mut b, |a| matches!(a, Action::More(id) if id == "b"));
        click(&mut b, |a| matches!(a, Action::Menu(MoveGroup)));
        click(&mut b, |a| matches!(a, Action::Menu(NewGroup)));
        b.input(Input::Text("Work".into()));
        b.input(Input::Enter);
        assert_eq!(b.resume.groups["b"], "Work");
        click(&mut b, |a| matches!(a, Action::More(id) if id == "c"));
        click(&mut b, |a| matches!(a, Action::Menu(MoveGroup)));
        click(&mut b, |a| matches!(a, Action::Menu(Assign(name)) if name == "Work"));
        click(&mut b, |a| matches!(a, Action::GroupMore(name) if name == "Work"));
        click(&mut b, |a| matches!(a, Action::Menu(RenameGroup(_))));
        b.input(Input::Text("Team".into()));
        b.input(Input::Enter);
        assert_eq!(b.resume.groups["b"], "Team");
        assert_eq!(b.resume.groups["c"], "Team");
        click(&mut b, |a| matches!(a, Action::More(id) if id == "b"));
        click(&mut b, |a| matches!(a, Action::Menu(MoveGroup)));
        click(&mut b, |a| matches!(a, Action::Menu(RemoveGroup)));
        assert!(!b.resume.groups.contains_key("b"));
        click(&mut b, |a| matches!(a, Action::GroupMore(name) if name == "Team"));
        click(&mut b, |a| matches!(a, Action::Menu(DeleteGroup(_))));
        assert!(b.resume.named_groups.contains("Team"));
        click(&mut b, |a| matches!(a, Action::Menu(Save)));
        assert!(b.resume.groups.is_empty() && b.resume.named_groups.is_empty());
        assert_eq!(b.roster.bots.len(), 3);
    }

    #[test]
    fn secondary_press_keeps_original_bot_and_read_watermark_across_reorder() {
        let mut b = open();
        draw(&mut b);
        let (x, y) = hit(&b, |a| matches!(a,Action::Pick(id) if id=="b"));
        b.secondary_click(x, y);
        let list = get(b.refresh());
        let mut reordered = bots();
        reordered["bots"][1]["notifiedAt"] = json!("2025-12-14");
        b.update(&list, 200, reordered);
        assert_eq!(b.roster.bots[1].id, "c");
        draw(&mut b);
        let (x, y) = hit(&b, |a| matches!(a, Action::Menu(Read(_))));
        let (path, body) = post(b.click(x, y));
        assert!(path.starts_with("/api/bots/native/call?"));
        assert!(body == json!({"endpoint":"read","body":{"threadId":"b","notifiedAt":"2026-01-02"}}));
        assert_eq!(b.active.as_deref(), Some("a"));
        assert!(b.update(&path, 403, json!({"error":"refused"})).iter().all(|e| !matches!(e, Effect::Logout)));
    }

    #[test]
    fn delete_and_clear_require_confirmation_and_purge_the_right_cache() {
        for choice in [Delete, Clear] {
            let mut b = open();
            draw(&mut b);
            let (x, y) = hit(&b, |a| matches!(a,Action::More(id) if id=="a"));
            b.click(x, y);
            assert!(!b.choose(choice.clone()).iter().any(|e| matches!(e, Effect::Post(..))));
            b.input(Input::Escape);
            assert!(b.choose(Save).is_empty());
            draw(&mut b);
            b.click(x, y);
            b.choose(choice.clone());
            let (path, body) = post(b.choose(Save));
            let delete = matches!(choice, Delete);
            assert!(body["endpoint"] == if delete { "delete" } else { "clear" });
            assert!(b.conversation().is_some());
            b.update(&path, 200, json!({"v":1,"ok":true}));
            assert!(b.cache.is_empty());
            assert_eq!(b.roster.find("a").is_none(), delete);
        }
    }

    #[test]
    fn drag_and_word_selection_copy_displayed_text_across_messages() {
        let mut b = Bots::default();
        let path = get(b.enter(""));
        let chat = get(b.update(&path, 200, bots()));
        let mut snapshot = window();
        snapshot["items"] = json!([
            {"id":"first","kind":"text","from":"owner","text":"Ask about"},
            {"id":"last","kind":"text","from":"bot","text":"**Café** now 🚀"}
        ]);
        b.update(&chat, 200, snapshot);
        draw(&mut b);
        let area = |index| b.hits.iter().find(|(_, a)| matches!(a, Action::Message(i) if *i == index)).unwrap().0;
        let first = area(0);
        let last = area(1);
        let start = first.x + 21 + Canvas::new().measure(16, "Ask ");
        let end = last.x + 21 + Canvas::new().fit_text((15, crate::paint::TextStyle::Strong), "Café", i32::MAX).1;
        let copied = |effects: Vec<Effect>, expected: &str| {
            assert!(effects.iter().any(|e| matches!(e, Effect::Copy(s) if s == expected)));
        };
        b.input(Input::Hover(start, first.y + 18));
        b.click(start, first.y + 18);
        b.input(Input::Hover(end, last.y + 24));
        b.release(end, last.y + 24);
        b.input(Input::Hover(last.x + 200, last.y + 24));
        copied(b.input(Input::Shortcut('c')), "about\nCafé");
        b.secondary_click(last.x + 4, last.y + 8);
        copied(b.choose(Copy), "about\nCafé");
        draw(&mut b);
        for _ in 0..2 {
            b.click(last.x + 29, last.y + 24);
            b.release(last.x + 29, last.y + 24);
        }
        copied(b.input(Input::Shortcut('c')), "Café");
        b.input(Input::Escape);
        assert!(b.copy().is_none());
        b.click(end, last.y + 24);
        b.input(Input::Hover(start, first.y + 18));
        b.release(start, first.y + 18);
        copied(b.input(Input::Shortcut('c')), "about\nCafé");
        b.click(900, 350);
        assert!(b.copy().is_none());
        draw(&mut b);
        b.secondary_click(last.x + 4, last.y + 8);
        b.choose(Select);
        copied(b.input(Input::Shortcut('c')), "Café now 🚀");
        draw(&mut b);
        b.input(Input::Enter);
        copied(b.input(Input::Shortcut('c')), "Café now 🚀");
        b.input(Input::Escape);
        assert!(b.copy().is_none());
    }

    #[test]
    fn message_targets_follow_ids_and_reaction_toggle_uses_message_id() {
        let mut b = open();
        draw(&mut b);
        let (x, y) = hit(&b, |a| matches!(a, Action::Message(0)));
        let y = y - 20;
        b.click(x, y);
        let mut changed = window();
        changed["items"].as_array_mut().unwrap().insert(0, json!({"id":"other","kind":"text","text":"Other"}));
        let chat = b.chat_request.clone().unwrap_or_else(|| get(b.chat().into_iter().collect()));
        b.update(&chat, 200, changed);
        draw(&mut b);
        let (x, y) = hit(&b, |a| matches!(a, Action::Menu(React(None))));
        let (path, body) = post(b.click(x, y));
        assert!(body == json!({"endpoint":"react","body":{"threadId":"a","messageId":"wire","emoji":null}}));
        let live = get(b.update(&path, 200, json!({"v":1,"ok":true})));
        assert!(live.contains("&since=1&reactions=true"));
        let mut delta = window();
        delta["snapshot"] = json!(false);
        delta["since"] = json!(1);
        delta["revision"] = json!(2);
        delta["keep"] = json!(1);
        delta["items"][0]["reaction"] = Value::Null;
        b.update(&live, 200, delta);
        assert!(b.conversation().unwrap().chat.messages[1].reaction.is_none());
        draw(&mut b);
        let (x, y) = hit(&b, |a| matches!(a, Action::Message(1)));
        let y = y - 20;
        b.secondary_click(x, y);
        assert!(b.choose(Copy).iter().any(|e| matches!(e,Effect::Copy(text) if text=="Reply")));
        draw(&mut b);
        b.click(x, y);
        b.choose(Reply);
        assert!(b.focus == Focus::Compose && b.draft().unwrap().has_reply());
    }

    #[test]
    fn stop_targets_a_background_bot_and_force_stop_rechecks_the_run() {
        let mut b = open();
        let (path, body) = post(b.dispatch("b".into(), Stop, None, None));
        assert!(path.starts_with("/api/bots/native/stop?") && body["bot"] == "b");
        assert_eq!(b.current().unwrap().id, "a");
        b.update(&path, 200, json!({"v":1,"status":"accepted","clientMessageId":body["clientMessageId"],"sequence":3}));
        let first = b.choices(b.current().unwrap()).into_iter().find(|a| matches!(a, ForceStop(_))).unwrap();
        let mut changed = window();
        changed["runId"] = json!("r2");
        let path = b.chat_request.clone().unwrap_or_else(|| get(b.chat().into_iter().collect()));
        b.update(&path, 200, changed);
        assert!(!b.dispatch("a".into(), first, None, None).iter().any(|e| matches!(e, Effect::Post(..))));
        let (_, body) = post(b.dispatch("a".into(), ForceStop("r2".into()), None, None));
        assert!(body["body"]["runId"] == "r2");
    }

    #[test]
    fn palette_waits_for_composer_and_does_not_replay_stop_from_history() {
        let mut b = Bots { phone: true, ..Bots::default() };
        let list = get(b.enter("action=new-message"));
        let live = get(b.update(&list, 200, bots()));
        assert!(b.focus == Focus::None);
        let effects = b.update(&live, 200, window());
        assert!(b.focus == Focus::Compose && effects.iter().any(|e| matches!(e, Effect::Focus(true))));
        let route = Bots::stop_route();
        let query = route.split_once('?').unwrap().1;
        let (p, body) = post(b.enter(query));
        assert!(p.starts_with("/api/bots/native/stop?") && body["bot"] == "a");
        b.update(&p, 200, json!({"v":1,"status":"accepted","clientMessageId":body["clientMessageId"],"sequence":3}));
        assert!(!b.enter(query).iter().any(|e| matches!(e,Effect::Post(path,_) if path.contains("/stop"))));
    }

    #[test]
    fn stop_waits_for_a_cold_or_stale_chat_and_consumes_the_first_live_result_once() {
        for cold in [true, false] {
            let mut b = if cold { Bots { phone: true, ..Bots::default() } } else { open() };
            if !cold {
                b.cache.front_mut().unwrap().chat.running = false;
            }
            let route = Bots::stop_route();
            let query = route.split_once('?').unwrap().1;
            let list = get(b.enter(query));
            let live = get(b.update(&list, 200, bots()));
            assert!(live.contains("bot=a") && !live.contains("prefetch"));
            let (p, body) = post(b.update(&live, 200, window()));
            assert!(p.starts_with("/api/bots/native/stop?") && body["bot"] == "a");
            b.update(
                &p,
                200,
                json!({"v":1,"status":"accepted","clientMessageId":body["clientMessageId"],"sequence":3}),
            );
            let next = get(b.enter(query));
            let live = get(b.update(&next, 200, bots()));
            assert!(!b.update(&live, 200, window()).iter().any(|e| matches!(e, Effect::Post(..))));
        }
    }

    #[test]
    fn deleting_the_palette_stop_target_does_not_interrupt_the_replacement_chat() {
        let mut b = open();
        b.cache.front_mut().unwrap().chat.running = false;
        let route = Bots::stop_route();
        let list = get(b.enter(route.split_once('?').unwrap().1));
        let stale = get(b.update(&list, 200, bots()));
        assert!(stale.contains("bot=a"));
        let (delete, _) = post(b.dispatch("a".into(), Delete, None, None));
        let next = get(b.update(&delete, 200, json!({"v":1,"ok":true})));
        let mut remaining = bots();
        remaining["bots"].as_array_mut().unwrap().remove(0);
        let live = get(b.update(&next, 200, remaining));
        assert_eq!(b.active.as_deref(), Some("b"));
        assert!(live.contains("bot=b"));
        assert!(b.update(&stale, 200, window()).is_empty());
        let mut running = window();
        running["bot"] = json!("b");
        assert!(
            !b.update(&live, 200, running).iter().any(|e| matches!(e,Effect::Post(path,_) if path.contains("/stop")))
        );
    }

    #[test]
    fn stop_on_an_idle_chat_cannot_interrupt_a_later_run() {
        let mut b = Bots::default();
        let route = Bots::stop_route();
        let list = get(b.enter(route.split_once('?').unwrap().1));
        let live = get(b.update(&list, 200, bots()));
        let mut idle = window();
        idle["running"] = json!(false);
        idle["runId"] = Value::Null;
        assert!(!b.update(&live, 200, idle).iter().any(|e| matches!(e, Effect::Post(..))));
        let next = get(b.chat().into_iter().collect());
        assert!(!b.update(&next, 200, window()).iter().any(|e| matches!(e, Effect::Post(..))));
    }

    #[test]
    fn rename_uses_the_field_and_enforces_the_hub_utf16_limit() {
        let mut b = open();
        draw(&mut b);
        let (x, y) = hit(&b, |a| matches!(a,Action::More(id) if id=="b"));
        b.click(x, y);
        b.choose(Rename);
        b.input(Input::Text("🌎".repeat(31)));
        assert!(!b.input(Input::Enter).iter().any(|e| matches!(e, Effect::Post(..))));
        b.input(Input::Shortcut('a'));
        b.input(Input::Text("  Extra  ".into()));
        let (_, body) = post(b.input(Input::Enter));
        assert!(body == json!({"endpoint":"rename","body":{"threadId":"b","name":"Extra"}}));
    }
}
