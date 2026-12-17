use super::{Action, Area, Bot, Bots, Canvas, Effect, Focus, Input, Screen, Value};
use crate::paint::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Destination {
    Details,
    NewBot,
    EditBot,
    Memory,
    Schedule,
    Skills,
    Bridge,
    You,
    Automations,
}

use Destination::*;

impl Destination {
    pub(super) fn requested(query: &str) -> Option<Self> {
        Some(match query {
            "panel=new" => NewBot,
            "panel=edit" => EditBot,
            "panel=memory" => Memory,
            "panel=schedule" => Schedule,
            "panel=skills" => Skills,
            "panel=bridge" => Bridge,
            "panel=you" => You,
            "panel=automations" => Automations,
            _ => return None,
        })
    }

    fn editor(self) -> bool {
        matches!(self, NewBot | EditBot | Skills)
    }

    pub(super) fn per_bot(self) -> bool {
        !matches!(self, NewBot | You | Automations)
    }
}

// Feature modules supply the body. Details already owns its header and scroll state.
fn content(dest: Destination, bot: Option<&Bot>) -> Option<Box<dyn Screen>> {
    match dest {
        NewBot | EditBot | Skills => Some(super::editor::panel(dest, bot)),
        Schedule | Bridge => Some(super::schedule::panel(dest, bot)),
        Memory | You => Some(super::memory::panel(dest, bot)),
        Details | Automations => None,
    }
}

pub(super) struct Frame {
    dest: Destination,
    screen: Option<Box<dyn Screen>>,
    requests: Vec<String>,
    return_focus: Focus,
    refreshed: super::Instant,
}

impl Frame {
    pub(super) fn editable(&self) -> bool {
        self.dest.editor() || matches!(self.dest, Memory | You | Schedule | Bridge)
    }
}

impl Bots {
    pub(super) fn destination(&self) -> Option<Destination> {
        self.panels.last().map(|f| f.dest)
    }

    pub(super) fn guard_editor(&mut self) -> Option<Vec<Effect>> {
        if !self.destination().is_some_and(Destination::editor) {
            return None;
        }
        let effects = self.panel_event(|s| s.input(Input::Escape));
        (!effects.is_empty()).then_some(effects)
    }

    pub(super) fn hide_editor(&mut self) -> Vec<Effect> {
        if let Some(screen) = self.panels.last_mut().and_then(|f| f.screen.as_mut()) {
            return screen.visibility(false);
        }
        vec![]
    }

    pub(super) fn reveal_editor(&mut self) -> Vec<Effect> {
        if self.destination().is_some_and(Destination::editor) {
            return self.panel_event(|s| s.visibility(true));
        }
        vec![]
    }

    pub(super) fn poll_panel(&mut self) -> Vec<Effect> {
        let Some(frame) = self.panels.last_mut() else { return vec![] };
        match frame.dest {
            Schedule | Bridge if frame.refreshed.elapsed() >= super::Duration::from_secs(5) => {
                frame.refreshed = super::Instant::now();
                self.panel_event(|s| s.refresh())
            }
            Memory | You => self.panel_event(|s| s.enter("poll")),
            _ => vec![],
        }
    }

    pub(super) fn open_panel(&mut self, dest: Destination) -> Vec<Effect> {
        let bot = if dest.per_bot() {
            let Some(bot) = self.current() else { return vec![] };
            Some(bot)
        } else {
            None
        };
        if let Some(i) = self.panels.iter().position(|f| f.dest == dest) {
            return self.pop_panels(i + 1);
        }
        self.push_panel(dest, content(dest, bot))
    }

    fn push_panel(&mut self, dest: Destination, mut screen: Option<Box<dyn Screen>>) -> Vec<Effect> {
        if let Some(effects) = self.guard_editor() {
            return effects;
        }
        let mut effects = self.hide_editor();
        let enter = screen.as_mut().map_or_else(Vec::new, |s| s.enter(&self.resume.client));
        let i = self.panels.len();
        self.panels.push(Frame {
            dest,
            screen,
            requests: vec![],
            return_focus: self.focus,
            refreshed: super::Instant::now(),
        });
        self.details = true;
        self.new_message = false;
        self.selected = None;
        self.fact = None;
        self.hits.clear();
        if dest == Details {
            self.detail_scroll.y = 0;
        }
        effects.extend(self.focus(Focus::None));
        effects.extend(self.panel_effects(i, enter));
        effects.extend(self.leave());
        self.schedule();
        effects.push(Effect::Redraw);
        effects
    }

    pub(super) fn pop_panels(&mut self, keep: usize) -> Vec<Effect> {
        let Some(frame) = self.panels.get(keep) else { return vec![] };
        let target = frame.return_focus;
        if let Some(effects) = self.guard_editor() {
            return effects;
        }
        let mut effects = self.hide_editor();
        self.panels.truncate(keep);
        self.details = keep > 0;
        self.hits.clear();
        self.fact = None;
        let target = match target {
            Focus::Compose if !self.can_focus() => Focus::None,
            Focus::Search if self.phone && self.picked.is_some() => Focus::None,
            _ => target,
        };
        effects.extend(if target == Focus::Panel && self.focus == Focus::Panel {
            vec![Effect::Focus(true)]
        } else {
            self.focus(target)
        });
        effects.extend(self.leave());
        if self.viewing.is_none() {
            effects.extend(self.chat());
        }
        effects.extend(self.reveal_editor());
        self.schedule();
        effects.push(Effect::Redraw);
        effects
    }

    fn panel_effects(&mut self, i: usize, mut effects: Vec<Effect>) -> Vec<Effect> {
        let can_focus = i + 1 == self.panels.len()
            && self.menu.is_none()
            && !self.transcript.cards.focused()
            && matches!(self.focus, Focus::None | Focus::Panel);
        effects.retain(|effect| {
            match effect {
                Effect::Post(path, _) | Effect::Put(path, _) | Effect::Get(path) => {
                    self.panels[i].requests.push(path.clone());
                }
                Effect::Focus(on) => {
                    if !can_focus {
                        return false;
                    }
                    self.focus = if *on { Focus::Panel } else { Focus::None };
                }
                _ => (),
            }
            true
        });
        effects
    }

    pub(super) fn panel_update(&mut self, path: &str, status: u16, body: &mut Value) -> Option<Vec<Effect>> {
        let (i, frame) = self.panels.iter_mut().enumerate().find(|(_, f)| f.requests.iter().any(|p| p == path))?;
        if status == 401 {
            *self = Self::default();
            return Some(vec![Effect::Focus(false), Effect::Logout, Effect::Redraw]);
        }
        frame.requests.retain(|p| p != path);
        let effects = frame.screen.as_mut()?.update(path, status, body.take());
        Some(self.panel_effects(i, effects))
    }

    pub(super) fn panel_screen(&self) -> Option<&dyn Screen> {
        self.panels.last()?.screen.as_deref()
    }

    pub(super) fn panel_event(&mut self, event: impl FnOnce(&mut dyn Screen) -> Vec<Effect>) -> Vec<Effect> {
        let Some(screen) = self.panels.last_mut().and_then(|f| f.screen.as_deref_mut()) else {
            return vec![];
        };
        let effects = event(screen);
        self.panel_effects(self.panels.len() - 1, effects)
    }

    pub(super) fn in_panel(&self, x: i32, y: i32) -> bool {
        self.details && self.panel_area.is_some_and(|d| d.contains(x, y))
    }

    pub(super) fn panel_input(&mut self, event: &Input) -> Option<Vec<Effect>> {
        if !self.details {
            return None;
        }
        match event {
            Input::Escape | Input::Shortcut('i' | 'I') => return Some(self.pop_panels(0)),
            Input::Blur => {
                self.hover = None;
                let mut effects = self.panel_event(|s| s.input(Input::Blur));
                if self.transcript.cards.focused() {
                    effects.extend(self.card_input(Input::Blur));
                }
                effects.extend(self.focus(Focus::None));
                effects.push(Effect::Redraw);
                return Some(effects);
            }
            Input::Hover(x, y) => {
                self.hover = Some((*x, *y));
                if !self.in_panel(*x, *y) {
                    return None;
                }
            }
            Input::Drop(_) => return None,
            Input::Scroll(_) => {
                if !self.modal() && !self.hover.is_some_and(|(x, y)| self.in_panel(x, y)) {
                    return None;
                }
            }
            _ if !self.modal()
                && (matches!(self.focus, Focus::Compose | Focus::Search) || self.transcript.cards.focused()) =>
            {
                return None;
            }
            _ => (),
        }
        if self.destination() == Some(Details) {
            return match event {
                Input::Enter => Some(vec![]),
                _ => None,
            };
        }
        Some(self.panel_event(|s| s.input(event.clone())))
    }

    pub(super) fn panel_tabs(&mut self, c: &mut Canvas, a: Area) {
        let tabs = [
            (Details, "Overview"),
            (EditBot, "Bot"),
            (Memory, "Memory"),
            (Schedule, "Schedule"),
            (Skills, "Skills"),
            (Bridge, "Bridge"),
        ];
        let pad = if a.w < 450 { 6 } else { 19 };
        let size = if a.w < 330 {
            10
        } else if a.w < 450 {
            12
        } else {
            BODY
        };
        let width: i32 = tabs.iter().map(|(_, name)| c.measure(size, name)).sum();
        let space = (a.w - 2 * pad - 8 - width) / tabs.len() as i32;
        let mut x = a.x + (a.w - width - space * tabs.len() as i32) / 2;
        c.rounded(a.x + pad, a.y, a.w - 2 * pad, 42, 21, BG);
        for (dest, name) in tabs {
            let text = c.measure(size, name);
            let w = text + space;
            let active = self.destination() == Some(dest);
            let hit = Area { x, y: a.y + 4, w, h: 34 };
            if active {
                c.rounded(x, hit.y, w, hit.h, 17, mix(PANEL, MINT, 0.18));
            } else {
                self.hits.push((hit, Action::Panel(dest)));
                c.control(hit, 17);
            }
            c.text(x + space / 2, a.y + 26, size, if active { WHITE } else { SUB }, name, text + 1);
            x += w;
        }
    }

    pub(super) fn paint_panel(&mut self, c: &mut Canvas) {
        let Some(dest) = self.destination() else { return };
        if dest == Details {
            return self.paint_details(c);
        }
        let popup = if dest.per_bot() {
            crate::popup::Popup::compact(c, c.height())
        } else {
            crate::popup::Popup::new(c, crate::popup::Columns::new(c, 720).frame, c.height())
        };
        self.panel_area = Some(popup.frame);
        let back = self.panels.len() > 1;
        let action = if back { 44 } else { 0 };
        let title = match dest {
            NewBot => "New bot",
            You => "You",
            Automations => "Automations",
            _ => self.current().map_or("", |b| b.name.as_str()),
        };
        if dest.per_bot()
            && let Some(bot) = self.current()
        {
            popup.draw_compact(c, title, action, |c, x, mid| bot.face(c, x, mid, 40));
        } else {
            popup.draw(c, "Bots", title, 0, action);
        }
        self.hits.extend(popup.dismiss().map(|a| (a, Action::Details)));
        if back {
            let area = Area { x: popup.close.x - action + 2, y: popup.close.y, w: 32, h: 32 };
            self.button(c, area, Action::Back);
            c.icon(Icon::Left, area.x + 16, area.y + 16, 16, SUB);
        }
        let head = if dest.per_bot() {
            self.panel_tabs(c, popup.body);
            50
        } else {
            0
        };
        let area = Area { y: popup.body.y + head, h: popup.body.h - head, ..popup.body };
        if let Some(screen) = self.panels.last_mut().and_then(|f| f.screen.as_mut()) {
            screen.draw(c, area);
        }
        c.set_clip(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn roster() -> Value {
        json!({"v":1,"bots":[{"id":"a","name":"Alpha","main":true},{"id":"b","name":"Beta"}]})
    }

    fn loaded(query: &str, data: Value) -> Bots {
        let mut b = Bots::default();
        b.enter(query);
        let path = b.list_request.clone().unwrap();
        b.update(&path, 200, data);
        b
    }

    fn draw(b: &mut Bots, width: i32) {
        let mut c = Canvas::new();
        c.start(width as u32, 520, 1.0);
        b.draw(&mut c, Area { x: 0, y: 0, w: width, h: 520 });
    }

    #[test]
    fn routes_wait_for_the_roster_and_keep_the_selected_bot() {
        for (route, dest) in
            [("edit", EditBot), ("schedule", Schedule), ("skills", Skills), ("memory", Memory), ("bridge", Bridge)]
        {
            let query = format!("?panel={route}");
            let mut b = loaded(&query, roster());
            assert_eq!(b.destination(), Some(dest));
            assert_eq!(b.current().unwrap().id, "a");
            b.act(Action::Pick("b".into()));
            assert!(!b.details);
            b.enter(&query);
            assert_eq!(b.destination(), Some(dest));
            assert_eq!(b.current().unwrap().id, "b");
            b.update(&b.list_request.clone().unwrap(), 200, json!({"v":1,"bots":[]}));
            assert!(!b.details);
        }
        let mut b = Bots::default();
        b.enter("panel=edit");
        b.input(Input::Escape);
        b.update(&b.list_request.clone().unwrap(), 200, roster());
        assert!(!b.details);
    }

    #[test]
    fn account_destinations_work_without_a_bot_and_close_to_the_empty_roster() {
        let empty = json!({"v":1,"bots":[]});
        assert!(!loaded("panel=edit", empty.clone()).details);
        for (route, dest) in [("new", NewBot), ("you", You), ("automations", Automations)] {
            let mut b = loaded(&format!("panel={route}"), empty.clone());
            assert_eq!(b.destination(), Some(dest));
            draw(&mut b, 420);
            assert!(b.roster_area.is_none());
            assert!(b.clickable(398, 24));
            b.click(398, 24);
            draw(&mut b, 420);
            assert!(b.roster_area.is_some() && !b.details);
        }
    }

    #[test]
    fn tabs_back_and_escape_do_not_consume_chat_history() {
        let mut b = loaded("bot=a", roster());
        b.act(Action::Pick("b".into()));
        b.input(Input::Shortcut('i'));
        for (w, frame) in [(1440, 612), (1000, 612), (999, 612), (800, 612), (420, 396)] {
            draw(&mut b, w);
            assert!(b.popup_open());
            assert_eq!(b.panel_area.unwrap().w, frame);
            assert_eq!(b.visible_bot().is_some(), w != 420);
            assert_eq!(b.live_bot(), Some("b"));
            assert!(!b.hits.iter().any(|(_, a)| matches!(a, Action::Pick(_) | Action::Compose)));
            let tab = b.hits.iter().find(|(_, a)| matches!(a, Action::Panel(Memory))).unwrap().0;
            b.click(tab.x + tab.w / 2, tab.y + tab.h / 2);
            assert_eq!(b.destination(), Some(Memory));
            b.open_panel(Schedule);
            b.open_panel(Memory);
            assert_eq!(b.panels.len(), 2);
            b.back().unwrap();
            assert_eq!(b.destination(), Some(Details));
        }
        b.open_panel(Skills);
        b.input(Input::Escape);
        assert!(b.panels.is_empty() && !b.details);
        assert_eq!(b.previous, ["a"]);
        assert_eq!(b.current().unwrap().id, "b");
    }

    #[test]
    fn cold_phone_panels_queue_live_before_reads_and_ignore_hidden_open_receipts() {
        let mut b = Bots { phone: true, ..Default::default() };
        b.enter("panel=schedule");
        let effects = b.update(&b.list_request.clone().unwrap(), 200, roster());
        let live = effects.iter().position(|e| matches!(e, Effect::Get(p) if p.contains("/live?bot=a"))).unwrap();
        let tasks =
            effects.iter().position(|e| matches!(e, Effect::Post(_, v) if v["endpoint"]=="scheduledTasks")).unwrap();
        assert!(live < tasks);
        let effects = b.open_panel(EditBot);
        let open = effects
            .iter()
            .find_map(|e| match e {
                Effect::Post(p, v) if v["open"] == true && v["client"] == b.resume.client => Some(p),
                _ => None,
            })
            .unwrap();
        assert!(b.visibility(false).iter().any(|e| matches!(e, Effect::Post(_,v) if v["open"] == false)));
        assert!(b.update(open, 200, json!({"v":1,"ok":true})).is_empty());
        assert!(b.visibility(true).iter().any(|e| matches!(e, Effect::Post(_,v) if v["open"] == true)));
        assert!(b.visibility(true).is_empty());
    }

    #[test]
    fn phone_nightly_picker_opens_and_closes_editor_presence_without_a_chat() {
        let mut b = Bots::default();
        b.enter("panel=you");
        draw(&mut b, 420);
        let effects = b.update(&b.list_request.clone().unwrap(), 200, roster());
        assert!(b.live_bot().is_none());
        let post = |effects: Vec<Effect>, endpoint: &str| {
            effects
                .into_iter()
                .find_map(|e| match e {
                    Effect::Post(path, v) if v["endpoint"] == endpoint => Some(path),
                    _ => None,
                })
                .unwrap()
        };
        let dreams = post(effects, "dreams");
        b.update(&dreams, 200, json!({"v":1,"enabled":false,"running":false,"changes":[]}));
        draw(&mut b, 420);
        b.click(100, 90);
        draw(&mut b, 420);
        let effects = b.click(100, 147);
        assert!(!effects.iter().any(|e| matches!(e, Effect::Post(_,v) if v["endpoint"]=="serverConfig")));
        let open = effects
            .iter()
            .find_map(|e| match e {
                Effect::Post(p, v) if v["open"] == true && v["client"] == b.resume.client => Some(p),
                _ => None,
            })
            .unwrap();
        let read = post(b.update(open, 200, json!({"v":1,"ok":true})), "serverConfig");
        b.update(
            &read,
            200,
            json!({"v":1,"providers":[{"enabled":true,"instanceId":"local","models":[{"slug":"demo"}]}]}),
        );
        draw(&mut b, 420);
        let effects = b.click(100, 204);
        assert!(effects.iter().any(|e| matches!(e, Effect::Post(_,v) if v["body"]["modelSelection"]["model"]=="demo")));
        assert!(effects.iter().any(|e| matches!(e, Effect::Post(_,v) if v["open"]==false)));
    }

    #[test]
    fn dirty_editor_keeps_its_frame_on_switch_back_close_and_palette_navigation() {
        let mut b = loaded("panel=new", roster());
        draw(&mut b, 420);
        b.click(203, 100);
        b.input(Input::Text("Plan".into()));
        for action in [Action::Panel(Skills), Action::Back, Action::Details, Action::Pick("b".into())] {
            let effects = b.act(action);
            assert!(effects.iter().any(|e| matches!(e, Effect::Redraw)));
            assert_eq!(b.destination(), Some(NewBot));
            assert_eq!(b.panels.len(), 1);
        }
        b.enter("panel=edit");
        assert_eq!(b.destination(), Some(NewBot));
    }

    #[derive(Default)]
    struct Field(String);

    impl Screen for Field {
        fn draw(&mut self, _: &mut Canvas, _: Area) {}
        fn enter(&mut self, _: &str) -> Vec<Effect> {
            vec![Effect::Focus(true), Effect::Post(Bots::tagged("/api/bots/native/call"), Value::Null)]
        }
        fn input(&mut self, event: Input) -> Vec<Effect> {
            if let Input::Text(s) = event {
                self.0.push_str(&s);
            }
            vec![]
        }
        fn before_caret(&self) -> Option<char> {
            self.0.chars().last()
        }
        fn update(&mut self, _: &str, _: u16, _: Value) -> Vec<Effect> {
            self.0.push('!');
            vec![Effect::Focus(true)]
        }
    }

    #[test]
    fn a_hidden_field_keeps_its_reply_but_cannot_take_focus_or_type_into_chat() {
        let mut b = loaded("bot=a", roster());
        b.draft_mut().unwrap().editor.text = "draft".into();
        b.act(Action::Compose);
        assert!(b.focus == Focus::Compose);
        let effects = b.push_panel(EditBot, Some(Box::<Field>::default()));
        let path = effects.iter().find_map(|e| if let Effect::Post(p, _) = e { Some(p) } else { None }).unwrap();
        b.input(Input::Text("x".into()));
        assert_eq!(b.before_caret(), Some('x'));
        b.open_panel(Schedule);
        assert!(b.update(path, 200, Value::Null).is_empty());
        assert!(b.focus == Focus::None);
        b.input(Input::Enter);
        assert!(b.focus == Focus::None);
        assert!(b.back().unwrap().iter().any(|e| matches!(e, Effect::Focus(true))));
        assert_eq!(b.before_caret(), Some('!'));
        assert!(b.input(Input::Escape).iter().any(|e| matches!(e, Effect::Focus(true))));
        assert!(b.focus == Focus::Compose);
        assert_eq!(b.typed(), "draft");
        b.input(Input::Shortcut('i'));
        b.input(Input::Enter);
        assert!(b.focus == Focus::None);
        b.back().unwrap();
        assert!(b.focus == Focus::Compose);
    }

    #[test]
    fn a_modal_panel_keeps_the_composer_from_taking_focus() {
        let mut b = loaded("bot=a", roster());
        b.draft_mut().unwrap().editor.text = "draft".into();
        let effects = b.push_panel(EditBot, Some(Box::<Field>::default()));
        let path = effects.iter().find_map(|e| if let Effect::Post(p, _) = e { Some(p) } else { None }).unwrap();
        draw(&mut b, 1440);
        b.act(Action::Compose);
        assert!(b.focus != Focus::Compose);
        let reply = b.update(path, 200, Value::Null);
        assert!(b.focus != Focus::Compose);
        assert!(reply.iter().any(|e| matches!(e, Effect::Focus(_))));
    }
}
