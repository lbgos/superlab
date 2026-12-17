use super::{actions::Choice, draw::label, *};
use crate::{paint::*, popup::readout::CopyMenu};

pub(super) struct Menu {
    bot: String,
    at: (i32, i32),
    panel: Panel,
}

enum Panel {
    Roster(Vec<Choice>),
    Message { id: String, copy: Option<CopyMenu>, cursor: Option<usize> },
    Group(String),
    Groups(Scroll),
    Rename(Editor, Choice),
    Confirm(Choice),
    Notice(&'static str),
}

const REACTIONS: [&str; 8] = ["👍", "❤️", "😂", "‼️", "❓", "✅", "👀", "⏰"];

impl Choice {
    fn label(&self) -> &str {
        use Choice::*;
        match self {
            Mute(true) => "Mute",
            Mute(false) => "Unmute",
            Read(_) => "Mark read",
            Unread => "Mark unread",
            Pin(true) => "Pin",
            Pin(false) => "Unpin",
            MoveGroup => "Move to group…",
            NewGroup => "New group…",
            Assign(name) => name,
            RemoveGroup => "Remove from group",
            RenameGroup(_) => "Rename group",
            DeleteGroup(_) => "Delete group",
            Rename => "Rename",
            Stop => "Stop",
            ForceStop(_) => "Force stop",
            Clear => "Clear chat",
            Delete => "Delete bot",
            Copy => "Copy",
            Reply => "Reply",
            Select => "Select text",
            Thinking(true) => "Hide thinking",
            Thinking(false) => "Show thinking",
            Cancel => "Cancel",
            Save => "Save",
            React(_) => "React",
        }
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.encode_utf16().count() <= 60 && !name.contains(char::is_control)
}

impl Bots {
    pub(super) fn open_menu(&mut self, x: i32, y: i32) -> Vec<Effect> {
        if self.menu.is_some() {
            return self.dismiss_menu();
        }
        let Some(index) = self.hit_index((x, y)) else { return vec![] };
        let (hit, target) = &self.hits[index];
        let menu = match target {
            Action::More(id) | Action::Pick(id) => {
                let Some(bot) = self.roster.find(id) else { return vec![] };
                let choices = self.choices(bot);
                if choices.is_empty() {
                    return vec![];
                }
                Menu { bot: id.clone(), at: (x, hit.y + hit.h), panel: Panel::Roster(choices) }
            }
            Action::GroupMore(name) | Action::Group(name) if !name.is_empty() => {
                Menu { bot: String::new(), at: (x, hit.y + hit.h), panel: Panel::Group(name.clone()) }
            }
            Action::Message(i) => {
                let Some(chat) = self.conversation() else { return vec![] };
                let Some(message) = chat.chat.messages.get(*i) else { return vec![] };
                Menu {
                    bot: chat.chat.bot.clone(),
                    at: (x, y),
                    panel: Panel::Message {
                        id: message.id.clone(),
                        copy: self
                            .transcript
                            .selected_text()
                            .or_else(|| self.transcript.message_text(*i).map(str::to_owned))
                            .map(|text| CopyMenu::new(x, y, text)),
                        cursor: None,
                    },
                }
            }
            _ => return vec![],
        };
        self.new_message = false;
        self.selected = None;
        self.fact = None;
        self.menu = Some(menu);
        self.hits.clear();
        let mut effects = self.focus(Focus::None);
        effects.push(Effect::Redraw);
        effects
    }

    pub(super) fn action_notice(&mut self, text: &'static str) -> Vec<Effect> {
        let at = self.hover.unwrap_or_default();
        self.menu = Some(Menu { bot: String::new(), at, panel: Panel::Notice(text) });
        self.hits.clear();
        let mut effects = self.focus(Focus::None);
        effects.push(Effect::Redraw);
        effects
    }

    pub(super) fn dismiss_menu(&mut self) -> Vec<Effect> {
        self.menu = None;
        self.hits.clear();
        let mut effects = self.focus(Focus::None);
        effects.push(Effect::Redraw);
        effects
    }

    pub(super) fn name_editor(&mut self) -> Option<&mut Editor> {
        if let Panel::Rename(editor, _) = &mut self.menu.as_mut()?.panel { Some(editor) } else { None }
    }

    pub(super) fn menu_caret(&self) -> Option<char> {
        if let Panel::Rename(editor, _) = &self.menu.as_ref()?.panel { editor.before_caret() } else { None }
    }

    pub(super) fn menu_input(&mut self, event: Input) -> Vec<Effect> {
        if let Some(Menu { panel: Panel::Message { cursor, .. }, .. }) = &mut self.menu {
            match event {
                Input::Shortcut('c' | 'C') => return self.choose(Choice::Copy),
                Input::Enter => {
                    if let Some((_, Action::Menu(choice))) = cursor.and_then(|i| self.hits.get(i)) {
                        return self.choose(choice.clone());
                    }
                }
                Input::Tab | Input::BackTab | Input::Up | Input::Down | Input::Left | Input::Right
                    if !self.hits.is_empty() =>
                {
                    let n = self.hits.len();
                    let back = matches!(event, Input::BackTab | Input::Up | Input::Left);
                    *cursor =
                        Some(if back { (cursor.unwrap_or(0) + n - 1) % n } else { cursor.map_or(0, |i| (i + 1) % n) });
                    return vec![Effect::Redraw];
                }
                _ => (),
            }
        }
        match event {
            Input::Escape | Input::Blur => self.dismiss_menu(),
            Input::Enter if self.name_editor().is_some() => self.choose(Choice::Save),
            Input::Scroll(delta) => {
                if let Some(Menu { panel: Panel::Groups(scroll), .. }) = &mut self.menu {
                    scroll.shift(delta);
                    return vec![Effect::Redraw];
                }
                vec![]
            }
            Input::Hover(x, y) => {
                self.hover = Some((x, y));
                vec![]
            }
            _ => self.name_editor().map_or_else(Vec::new, |e| e.input(event, false, true).1),
        }
    }

    fn message_index(&self, bot: &str, id: &str) -> Option<usize> {
        let chat = &self.conversation()?.chat;
        if chat.bot != bot {
            return None;
        }
        chat.messages.iter().position(|m| m.id == id)
    }

    fn valid_menu_name(&self, action: &Choice, name: &str) -> bool {
        valid_name(name)
            && match action {
                Choice::NewGroup => self.resume.group_available(name, None),
                Choice::RenameGroup(old) => self.resume.group_available(name, Some(old)),
                _ => true,
            }
    }

    pub(super) fn choose(&mut self, choice: Choice) -> Vec<Effect> {
        use Choice::*;
        let Some(mut menu) = self.menu.take() else { return vec![] };
        self.hits.clear();
        let mut effects = vec![Effect::Redraw];
        match choice {
            Cancel => effects.extend(self.focus(Focus::None)),
            MoveGroup => {
                menu.panel = Panel::Groups(Scroll::default());
                self.menu = Some(menu);
            }
            Assign(name) => self.resume.move_bot(&menu.bot, Some(&name)),
            RemoveGroup => self.resume.move_bot(&menu.bot, None),
            Rename | NewGroup | RenameGroup(_) => {
                let mut editor = match &choice {
                    RenameGroup(name) => Editor::new(name.clone()),
                    NewGroup => Editor::default(),
                    _ => {
                        let Some(bot) = self.roster.find(&menu.bot) else { return effects };
                        Editor::new(bot.name.clone())
                    }
                };
                editor.input(Input::Shortcut('a'), false, true);
                menu.panel = Panel::Rename(editor, choice);
                self.menu = Some(menu);
                effects.extend(self.focus(Focus::Rename));
            }
            Delete | Clear | ForceStop(_) | DeleteGroup(_) => {
                menu.panel = Panel::Confirm(choice);
                self.menu = Some(menu);
            }
            Save => match menu.panel {
                Panel::Rename(ref editor, ref action) => {
                    let name = editor.text.trim();
                    if !self.valid_menu_name(action, name) {
                        self.menu = Some(menu);
                        return effects;
                    }
                    effects.extend(self.focus(Focus::None));
                    match action {
                        NewGroup => self.resume.move_bot(&menu.bot, Some(name)),
                        RenameGroup(old) => self.resume.rename_group(old, name),
                        _ => effects.extend(self.dispatch(menu.bot, Rename, Some(name), None)),
                    }
                }
                Panel::Confirm(DeleteGroup(name)) => self.resume.delete_group(&name),
                Panel::Confirm(action) => effects.extend(self.dispatch(menu.bot, action, None, None)),
                _ => (),
            },
            Copy | Reply | Select | React(_) | Thinking(_) => {
                let Panel::Message { id, copy, .. } = menu.panel else { return effects };
                let Some(i) = self.message_index(&menu.bot, &id) else { return effects };
                let msg = &self.conversation().unwrap().chat.messages[i];
                match choice {
                    Copy => {
                        if let Some(copy) = copy {
                            return copy.accept();
                        }
                    }
                    Thinking(_) => {
                        if let Some((slot, _)) = self.transcript.thinking(&self.conversation().unwrap().chat, i) {
                            effects.extend(self.timeline_input(chat::Input::Toggle(slot)));
                        }
                    }
                    Reply => effects.extend(self.act(Action::Reply(i))),
                    Select => {
                        effects.extend(self.act(Action::Message(i)));
                        self.transcript.select_message(i);
                    }
                    React(_) => {
                        let message = msg.message_id.clone();
                        effects.extend(self.dispatch(menu.bot, choice, None, message.as_deref()));
                    }
                    _ => unreachable!(),
                }
            }
            _ => effects.extend(self.dispatch(menu.bot, choice, None, None)),
        }
        effects
    }

    pub(super) fn paint_menu(&mut self, c: &mut Canvas, area: Area) {
        let Some(mut menu) = self.menu.take() else { return };
        if area.w < 220 || area.h < 200 {
            self.menu = Some(menu);
            return;
        }
        self.hits.clear();
        let bot = self.roster.find(&menu.bot);
        let name = bot.map(|b| b.name.clone()).unwrap_or_default();
        if bot.is_none() && !menu.bot.is_empty() {
            menu.panel = Panel::Notice("Bot unavailable");
        }
        let mut rows = Vec::new();
        let mut reacts = None;
        let title = match &menu.panel {
            Panel::Roster(choices) => {
                rows.extend_from_slice(choices);
                name
            }
            Panel::Message { id, .. } => {
                let Some(i) = self.message_index(&menu.bot, id) else { return };
                let m = &self.conversation().unwrap().chat.messages[i];
                if m.text.is_some() {
                    if self.can_focus() && self.roster.send && self.draft().is_none_or(|d| d.pending.is_none()) {
                        rows.push(Choice::Reply);
                    }
                    rows.push(Choice::Copy);
                    rows.push(Choice::Select);
                }
                if let Some((_, open)) = self.transcript.thinking(&self.conversation().unwrap().chat, i) {
                    rows.push(Choice::Thinking(open));
                }
                if m.message_id.is_some() && self.roster.send && self.chat_error.is_none() && self.list_error.is_none()
                {
                    reacts = Some(m.reaction.clone());
                }
                time(&m.at).map(stamp).unwrap_or_default()
            }
            Panel::Group(group) => {
                rows.push(Choice::RenameGroup(group.clone()));
                rows.push(Choice::DeleteGroup(group.clone()));
                group.clone()
            }
            Panel::Groups(_) => {
                rows.push(Choice::NewGroup);
                let current = self.resume.groups.get(&menu.bot);
                if current.is_some() {
                    rows.push(Choice::RemoveGroup);
                }
                rows.extend(
                    self.resume.named_groups.iter().filter(|g| Some(*g) != current).cloned().map(Choice::Assign),
                );
                current.map_or_else(|| "Move to group".into(), |g| format!("Group · {g}"))
            }
            Panel::Rename(_, Choice::NewGroup) => "New group".into(),
            Panel::Rename(_, Choice::RenameGroup(_)) => "Rename group".into(),
            Panel::Rename(..) => "Rename bot".into(),
            Panel::Confirm(Choice::DeleteGroup(group)) => format!("Delete group {group}?"),
            Panel::Confirm(Choice::Delete) => format!("Delete {name}?"),
            Panel::Confirm(Choice::Clear) => format!("Clear chat with {name}?"),
            Panel::Confirm(action) => format!("{} {name}?", action.label()),
            Panel::Notice(msg) => (*msg).into(),
        };
        let extra = match menu.panel {
            Panel::Rename(..) => 2,
            Panel::Confirm(_) => 1,
            _ => 0,
        };
        if let Panel::Groups(scroll) = &mut menu.panel {
            let visible = (area.h - 8) / ROW - 1;
            scroll.fit(rows.len() as i32 * ROW, visible * ROW);
            rows = rows.into_iter().skip((scroll.y / ROW) as usize).take(visible as usize).collect();
        }
        let count = 1 + rows.len() as i32 + extra;
        let reaction_h = if reacts.is_some() { 44 } else { 0 };
        let row = ROW.min((area.h - 8 - reaction_h) / count);
        let h = row * count + 8 + reaction_h;
        let w = match menu.panel {
            Panel::Roster(_) => 184,
            Panel::Message { .. } if reacts.is_some() => 314,
            _ => 260,
        }
        .min(area.w - 8);
        let (left, top) = if matches!(menu.panel, Panel::Message { .. }) {
            let axis = |pos, size, end| if pos + size + 4 <= end { pos } else { pos - size };
            (axis(menu.at.0, w, area.x + area.w), axis(menu.at.1, h, area.y + area.h))
        } else {
            (menu.at.0 - w, menu.at.1)
        };
        let x = left.clamp(area.x + 4, area.x + area.w - w - 4);
        let mut y = top.clamp(area.y + 4, (area.y + area.h - h - 4).max(area.y + 4));
        let frame = Area { x, y, w, h };
        match menu.panel {
            Panel::Rename(..) | Panel::Confirm(_) | Panel::Notice(_) => crate::popup::surround(c, frame),
            _ => crate::popup::menu(c, frame),
        }
        y += 4;
        if let Some(current) = reacts {
            let step = (w - 10) / 8;
            let size = step.min(36);
            for (i, emoji) in REACTIONS.iter().enumerate() {
                let picked = current.as_deref() == Some(*emoji);
                let cx = x + w / 2 + (i as i32 - 4) * step + step / 2;
                let cy = y + 19;
                let a = Area { x: cx - size / 2, y: cy - size / 2, w: size, h: size };
                if picked {
                    c.circle(cx, cy, size as f32 / 2., mix(PANEL, MINT, 0.25));
                }
                c.control(a, size / 2);
                emoji::draw(c, emoji.chars().next().unwrap(), cx, cy, 21);
                self.hits.push((a, Action::Menu(Choice::React((!picked).then_some(*emoji)))));
            }
            y += reaction_h;
            c.rect(x + 8, y - 2, w - 16, 1, EDGE);
        }
        label(c, x + 12, baseline(y, row, BODY), BODY, SUB, &title, w - 24);
        y += row;
        c.rect(x + 8, y - 1, w - 16, 1, EDGE);
        let valid = match &menu.panel {
            Panel::Rename(editor, action) => self.valid_menu_name(action, editor.text.trim()),
            _ => false,
        };
        let mut button = |c: &mut Canvas, x, y, w, text: &str, color, choice| {
            let a = Area { x, y, w, h: row };
            c.control(a, 4);
            if matches!(choice, Choice::Copy) {
                c.text(x + w - 56, baseline(y, row, 12), 12, SUB, "Ctrl+C", 52);
            }
            self.hits.push((a, Action::Menu(choice)));
            label(c, x + 8, baseline(y, row, BODY), BODY, color, text, w - 16);
        };
        if let Panel::Groups(scroll) = &menu.panel {
            draw::bar(c, Area { x, y, w, h: rows.len() as i32 * row }, scroll);
        }
        for choice in rows {
            let ink =
                if matches!(choice, Choice::Delete | Choice::DeleteGroup(_) | Choice::ForceStop(_) | Choice::Clear) {
                    WARN
                } else {
                    WHITE
                };
            button(c, x + 4, y, w - 8, choice.label(), ink, choice.clone());
            y += row;
        }
        match &mut menu.panel {
            Panel::Rename(editor, _) => {
                let field = Area { x: x + 12, y, w: w - 24, h: row };
                editor.field(c, field, BODY, true, "Name");
                c.rect(field.x, y + row - 1, field.w, 1, if valid { MINT } else { WARN });
                y += row;
                button(c, x + 4, y, w / 2 - 4, "Cancel", SUB, Choice::Cancel);
                button(c, x + w / 2, y, w / 2 - 4, "Save", if valid { MINT } else { DIM }, Choice::Save);
                self.hits.push((field, Action::Name));
            }
            Panel::Confirm(action) => {
                button(c, x + 4, y, w / 2 - 4, "Cancel", SUB, Choice::Cancel);
                button(c, x + w / 2, y, w / 2 - 4, action.label(), WARN, Choice::Save);
            }
            _ => (),
        }
        if let Panel::Message { cursor: Some(i), .. } = menu.panel
            && let Some((hit, _)) = self.hits.get(i)
        {
            c.outline(*hit, 6, MINT);
        }
        self.menu = Some(menu);
    }
}
