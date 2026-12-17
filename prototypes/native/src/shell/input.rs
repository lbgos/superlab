use super::*;
use winit::{
    event::KeyEvent,
    keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey},
};

// Honor the active layout (including remapped Latin letters). On layouts
// such as Ukrainian the same physical keys still operate desktop shortcuts.
pub(crate) fn character(logical: &Key, physical: PhysicalKey) -> Option<char> {
    if let Key::Character(s) = logical
        && let Some(ch) = s.chars().next().filter(char::is_ascii_graphic)
    {
        return Some(ch.to_ascii_lowercase());
    }
    if matches!(logical, Key::Named(NamedKey::Tab)) {
        return Some('\t');
    }
    let PhysicalKey::Code(code) = physical else { return None };
    use KeyCode::*;
    Some(match code {
        KeyA => 'a',
        KeyB => 'b',
        KeyC => 'c',
        KeyD => 'd',
        KeyF => 'f',
        KeyI => 'i',
        KeyJ => 'j',
        KeyK => 'k',
        KeyL => 'l',
        KeyN => 'n',
        KeyP => 'p',
        KeyR => 'r',
        KeyS => 's',
        KeyT => 't',
        KeyV => 'v',
        KeyW => 'w',
        KeyX => 'x',
        Comma => ',',
        Backslash => '\\',
        BracketLeft => '[',
        BracketRight => ']',
        Digit1 => '1',
        Digit2 => '2',
        Digit3 => '3',
        Digit4 => '4',
        Digit5 => '5',
        Digit6 => '6',
        Digit7 => '7',
        Digit8 => '8',
        Digit9 => '9',
        Digit0 => '0',
        _ => return None,
    })
}

impl Shell {
    pub(super) fn palette(&mut self) {
        self.palette_with("");
    }

    pub(super) fn palette_with(&mut self, query: &str) {
        if self.login.is_some() || self.proof.is_some() || self.shutdown.is_some() || self.chrome.confirm.is_some() {
            return;
        }
        if self.search.is_some() {
            self.close_overlay();
            return;
        }
        self.close_overlay();
        self.host.suspend();
        if !self.fleet() {
            self.screen().input(Input::Blur);
        }
        let (palette, effects) = self.indexed_palette(query);
        self.search = Some(palette);
        self.focus(true);
        self.effects(effects, true);
    }

    pub(super) fn indexed_palette(&self, query: &str) -> (Search, Vec<Effect>) {
        let mut palette = Search::default();
        let effects = palette.enter(query);
        let browser = &self.host.browser;
        let mut rows = Vec::new();
        let mut add = |kind: &str, id: String, label: String, detail: &str, url: String| {
            rows.push((kind.to_owned(), id, label, detail.to_owned(), url));
        };
        // Like the rail, only offer Home when this hub has Home Assistant.
        if self.chrome.home && Page::Home.enabled() {
            add("view", "home".into(), Page::Home.label().into(), "", "#/home".into());
        }
        if Page::Browser.enabled() {
            // Search keeps the first entry for a target, including open pins.
            for pin in browser.sidebar_rows().0 {
                let target = pin.id.map_or_else(|| pin.url.to_owned(), |id| format!("#/browser?tab={id}"));
                add("pin", pin.url.into(), pin.title.into(), "Browser", target);
            }
            for (id, title) in browser.tabs() {
                add("tab", id.to_string(), title, "Browser", format!("#/browser?tab={id}"));
            }
            for (url, title) in browser.bookmarks() {
                add("bookmark", url.clone(), title, "Browser", url);
            }
            for (id, name) in browser.spaces() {
                let query = url::form_urlencoded::Serializer::new(String::new()).append_pair("space", &id).finish();
                add("space", id, name, "Browser", format!("#/browser?{query}"));
            }
            for (kind, id, label, detail, route) in [
                ("tab", "new", "New tab", "Browser", "#/browser?new=1"),
                ("space", "new", "New space", "Browser", "#/browser?new=space"),
            ] {
                add(kind, id.into(), label.into(), detail, route.into());
            }
        }
        if Page::Code.enabled() {
            add("code", "t3-settings".into(), "T3 Code settings".into(), "Code", "#/settings?tab=code".into());
        }
        if self.split() {
            for (_, id, label, shortcut) in panes::COMMANDS {
                add(
                    "view",
                    "pane".into(),
                    label.into(),
                    shortcut,
                    format!("#/{}?pane={id}", self.route.page.entry().id),
                );
            }
        }
        if self.route.page != Page::Settings {
            for entry in mods::PAGES
                .iter()
                .filter(|e| e.page != Page::Settings && e.page != self.route.page && self.available(e.page))
            {
                add(
                    "view",
                    format!("split-{}", entry.id),
                    format!("Open in split · {}", entry.label),
                    "",
                    format!("#/{}?split=1", entry.id),
                );
            }
            if Page::Browser.enabled() {
                for (id, title) in browser.tabs() {
                    if self.route.page != Page::Browser || browser.active_tab() != Some(id) {
                        add(
                            "tab",
                            format!("split-{id}"),
                            format!("Open in split · {title}"),
                            "Browser",
                            format!("#/browser?tab={id}&split=1"),
                        );
                    }
                }
            }
        }
        palette.set_extras(rows);
        if self.restart.available.is_some() && self.route.page != Page::Settings {
            palette.offer_restart(true);
        }
        (palette, effects)
    }

    fn expand_section(&mut self, page: Page, open: bool) {
        self.notice = self.settings.edit_sidebar(|sidebar| {
            if open {
                sidebar.expanded.insert(page.entry().id.into());
            } else {
                sidebar.expanded.remove(page.entry().id);
            }
        });
        self.chrome.reveal = open.then_some(page);
    }

    pub(super) fn action(&mut self, action: Action) {
        self.redraw = true;
        match action {
            Action::Pages => self.chrome.hide_pages = !self.chrome.hide_pages,
            Action::ScrollPages(down) => self.chrome.divider.page(down),
            Action::Group(id) => self.host.browser.toggle_group(id),
            Action::GroupTab(id) => {
                self.close_overlay();
                self.host.browser.group_tab(id);
            }
            Action::PinTab(id) => {
                self.close_overlay();
                self.host.browser.pin_tab(id);
            }
            Action::Split(item) => self.open_beside(item),
            Action::ClosePane(right) => {
                self.close_overlay();
                self.close_pane(right);
            }
            Action::HiddenPages => self.chrome.toggle_hidden(),
            Action::SidebarSettings => {
                self.navigate(Route { page: Page::Settings, query: "tab=sidebar".into() }, true, true)
            }
            Action::Hide(item) => {
                let menu = self.chrome.menu;
                self.close_overlay();
                self.chrome.menu = menu;
                self.notice = self.settings.hide_item(item);
            }
            Action::Restore(item) => {
                let menu = self.chrome.menu;
                self.close_overlay();
                self.chrome.menu = menu;
                self.chrome.hide_pages = false;
                self.notice = self.settings.restore_item(item);
            }
            Action::Expand(page) => {
                if let Some(open) = self.chrome.disclosure(page) {
                    self.expand_section(page, !open);
                }
            }
            Action::Go(page) => {
                if let Some(open) = self.chrome.disclosure(page) {
                    if self.route.page.section() == page || page == Page::Agents && self.route.page == Page::LocalModels
                    {
                        self.expand_section(page, !open);
                        return;
                    }
                    self.expand_section(page, true);
                }
                self.navigate(page.into(), true, true);
            }
            Action::Child(child) => {
                let Some(route) = child.route() else { return };
                // Keep a filtered job list and an in-flight refresh when switching views in place.
                match child {
                    chrome::Child::Storage(list) if self.route.page == Page::Storage => {
                        self.close_overlay();
                        self.screens.storage.select_list(list);
                        self.route = route;
                    }
                    chrome::Child::Forge(workers) if self.route.page == Page::Forge => {
                        self.close_overlay();
                        self.screens.forge.select_workers(workers);
                        self.route = route;
                    }
                    _ => self.navigate(route, true, true),
                }
            }
            Action::Toggle => self.chrome.toggle(&mut self.settings),
            Action::Spaces => self.chrome.spaces = !self.chrome.spaces,
            Action::Space(id) => {
                self.close_overlay();
                self.host.browser.switch_space(&id);
                self.host.drain_browser_commands();
            }
            Action::NewSpace => self.navigate(Route { page: Page::Browser, query: "new=space".into() }, true, false),
            Action::Tab(id) => self.chrome.drag = Some((id, self.cursor.1)),
            Action::Close(id) => {
                if self.chrome.context.is_some() {
                    self.close_overlay();
                }
                self.close_tab(id);
            }
            Action::Pin(_, Some(id)) => {
                self.navigate(Route { page: Page::Browser, query: format!("tab={id}") }, true, false)
            }
            Action::Pin(url, None) => self.open(url),
            Action::Unpin(url) => {
                self.close_overlay();
                self.host.browser.unpin(&url);
            }
            Action::NewTab => self.navigate(Route { page: Page::Browser, query: "new=1".into() }, true, false),
            Action::Search => self.palette(),
            Action::Restart => self.request_restart(),
            Action::Cancel => self.close_overlay(),
            Action::Accept => match self.chrome.confirm {
                Some(Confirm::Quit) => self.quit = true,
                Some(Confirm::Logout | Confirm::Discard) => self.sign_out(false),
                None => {}
            },
        }
        if self.chrome.overlay() {
            self.host.suspend();
            if !self.fleet() && self.focused {
                self.screen().input(Input::Blur);
            }
            self.focus(false);
        }
    }

    pub fn click(&mut self) {
        let (x, y) = self.cursor;
        self.redraw = true;
        self.notice = None;
        self.dictation.heard = None;
        self.focus_id = self.focus_id.wrapping_add(1);
        if let Some(proof) = &mut self.proof {
            if proof.cancel.contains(x, y) {
                self.cancel_proof();
            } else {
                let effects = proof.prompt.click(x, y);
                self.effects(effects, false);
            }
        } else if let Some(review) = &self.shutdown {
            if let Some(action) = review.hit(self.cursor) {
                self.shutdown_action(action);
            }
        } else if let Some(search) = &mut self.search {
            let effects = search.click(x, y);
            self.effects(effects, true);
        } else if self.login.is_none()
            && !self.covered()
            && let Some(action) = self.chrome.hit(self.cursor)
        {
            self.action(action.clone());
        } else if !self.chrome.overlay() {
            if self.fleet() {
                let view = &mut self.screens.fleet;
                match view.press(self.cursor) {
                    Some(crate::view::Request::Navigate(page)) => self.navigate(page.into(), true, false),
                    Some(crate::view::Request::Refresh) => self.refresh(),
                    Some(crate::view::Request::Shutdown(target)) => self.start_shutdown(target),
                    None => {}
                }
            } else {
                let effects = self.screen().click(x, y);
                self.effects(effects, false);
            }
        }
    }

    pub fn input(&mut self, event: Input) {
        if !matches!(event, Input::Hover(..)) {
            self.notice = None;
            self.dictation.heard = None;
        }
        if let Some(proof) = &mut self.proof {
            if matches!(event, Input::Escape) {
                self.cancel_proof();
            } else {
                let effects = proof.prompt.input(event);
                self.effects(effects, false);
            }
            return;
        }
        if let Some(review) = &mut self.shutdown {
            self.redraw |= !matches!(event, Input::Hover(..));
            if let Some(action) = review.input(event) {
                self.shutdown_action(action);
            }
            return;
        }
        if let Some(search) = self.search.as_mut() {
            if matches!(event, Input::Escape) {
                self.close_overlay();
            } else {
                self.redraw |= !matches!(event, Input::Hover(..));
                let effects = search.input(event);
                self.effects(effects, true);
            }
            return;
        }
        if self.login.is_none()
            && !self.covered()
            && let Input::Scroll(dy) = event
            && self.chrome.scroll(self.cursor, dy)
        {
            self.redraw = true;
            return;
        }
        if self.chrome.overlay() {
            if matches!(event, Input::Escape) {
                if self.chrome.hidden_open() {
                    self.chrome.toggle_hidden();
                    self.redraw = true;
                } else if self.chrome.spaces {
                    self.chrome.spaces = false;
                    self.redraw = true;
                } else {
                    self.close_overlay();
                }
            }
            return;
        }
        if self.over_other() && !self.covered() && matches!(event, Input::Hover(..) | Input::Scroll(_)) {
            self.with_other(|s| s.page_input(event));
            return;
        }
        self.page_input(event);
    }

    fn page_input(&mut self, event: Input) {
        if self.fleet() {
            self.redraw |= self.screens.fleet.input(event);
        } else {
            self.redraw |= !matches!(event, Input::Hover(..));
            let effects = self.screen().input(event);
            self.effects(effects, false);
        }
    }

    pub fn set_zoom_percent(&mut self, pct: u16, max: u16) {
        self.chrome.zoom(pct);
        self.settings.set_zoom_percent(pct, max);
    }

    pub fn take_zoom(&mut self) -> Option<char> {
        self.settings.take_zoom()
    }

    pub fn window_blur(&mut self) {
        // Switching applications to copy text must preserve the active field
        // and selection, but a paste already in flight must not follow focus.
        self.focus_id = self.focus_id.wrapping_add(1);
        self.pending_g = None;
        self.dictation_blur();
        if self.route.page == Page::Home {
            self.screens.home.dismiss_menu();
        }
    }

    /// Alt with a digit opens that rail page, Alt+R opens Activity. Nothing over the page may be open.
    fn page_chord(&mut self, character: Option<char>, mods: ModifiersState, repeat: bool) -> bool {
        if mods != ModifiersState::ALT || self.login.is_some() || self.overlay() {
            return false;
        }
        let page = match character {
            Some(ch) if !ch.is_ascii_digit() => mods::PAGES.iter().find(|e| e.alt == Some(ch)).map(|e| e.page),
            Some(n @ '0'..='9') => route::RAIL.get((n as usize - '0' as usize + 9) % 10).copied(),
            _ => None,
        };
        let Some(page) = page.filter(|page| page.enabled()) else { return false };
        if !repeat {
            self.navigate(page.into(), true, true);
        }
        true
    }

    pub(super) fn tab_menu(&mut self, action: Action, y: i32) {
        let side = self.sidebar_side(&action);
        self.chrome.context = Some((action, y, side));
        self.host.suspend();
        if !self.fleet() && self.focused {
            self.screen().input(Input::Blur);
        }
        self.chrome.focus = None;
        self.focus(false);
        self.redraw = true;
    }

    fn sidebar_key(&mut self, key: &KeyEvent, mods: ModifiersState) -> bool {
        use NamedKey::*;
        if self.chrome.focus.is_none() && key.logical_key != Key::Named(F6) {
            return false;
        }
        if self.login.is_some()
            || self.search.is_some()
            || self.proof.is_some()
            || self.shutdown.is_some()
            || self.chrome.confirm.is_some()
            || self.route.page == Page::Settings
            || self.guest() && self.host.has_overlay()
            || self.covered()
        {
            return false;
        }
        if mods.alt_key() || mods.control_key() || mods.super_key() {
            if !matches!(key.logical_key, Key::Named(Alt | Control | Super | Meta | Shift))
                && self.chrome.focus.take().is_some()
            {
                self.redraw = true;
            }
            return false;
        }
        if key.logical_key == Key::Named(F6) {
            if !key.repeat {
                if self.chrome.focus.is_some() {
                    self.chrome.focus = None;
                } else {
                    if self.chrome.area.is_some_and(|a| a.x == 0) && !self.chrome.menu {
                        self.action(Action::Toggle);
                    }
                    self.focus_id = self.focus_id.wrapping_add(1);
                    self.pending_g = None;
                    self.chrome.focus_current();
                }
                self.redraw = true;
            }
            return true;
        }
        let Some(action) = self.chrome.focus.clone() else { return false };
        self.redraw = true;
        match key.logical_key {
            Key::Named(Escape | ArrowLeft) if self.chrome.hidden_open() => self.chrome.toggle_hidden(),
            Key::Named(ArrowRight) if action == Action::HiddenPages => self.chrome.toggle_hidden(),
            Key::Named(Escape) => {
                self.chrome.focus = None;
                if self.chrome.overlay() {
                    self.close_overlay();
                }
            }
            Key::Named(dir @ (ArrowLeft | ArrowRight)) => match action {
                Action::Go(page) if self.chrome.disclosure(page).is_some() => {
                    self.expand_section(page, dir == ArrowRight);
                }
                Action::Child(child) if dir == ArrowLeft => self.chrome.focus = Some(Action::Go(child.parent())),
                _ => self.chrome.step(dir, false),
            },
            Key::Named(k @ (Tab | ArrowUp | ArrowDown | Home | End)) => self.chrome.step(k, mods.shift_key()),
            Key::Named(ContextMenu | F10)
                if !key.repeat && (key.logical_key == Key::Named(ContextMenu) || mods.shift_key()) =>
            {
                if self.chrome.has_menu(&action)
                    && let Some(y) = self.chrome.focused_y()
                {
                    self.tab_menu(action, y);
                }
            }
            Key::Named(Delete) if !key.repeat => {
                if let Action::Tab(id) | Action::Pin(_, Some(id)) = action {
                    self.chrome.step(ArrowDown, false);
                    self.close_tab(id);
                }
            }
            Key::Named(Enter | Space) if !key.repeat => match action {
                Action::Tab(id) => {
                    self.navigate(Route { page: Page::Browser, query: format!("tab={id}") }, true, false)
                }
                Action::Spaces => {
                    self.action(action);
                    self.chrome.focus = Some(Action::Space(self.host.browser.active_space().to_owned()));
                }
                _ => self.action(action),
            },
            _ => {}
        }
        true
    }

    pub fn shortcut(&mut self, key: &KeyEvent, mods: ModifiersState) -> bool {
        if !key.state.is_pressed() {
            return false;
        }
        if key.logical_key == Key::Named(NamedKey::Escape) && self.chrome.resizing() {
            self.chrome.cancel_width();
            self.redraw = true;
            return true;
        }
        if key.logical_key == Key::Named(NamedKey::Escape) && self.cancel_pane_input() {
            return true;
        }
        if self.split() && !self.overlay() && !self.covered() && !(self.guest_visible() && self.host.has_overlay()) {
            let command = if key.logical_key == Key::Named(NamedKey::F8) {
                Some(panes::Command::Focus)
            } else if (mods.control_key() || mods.super_key()) && !mods.alt_key() {
                match character(&key.logical_key, key.physical_key) {
                    Some('\\') => Some(panes::Command::Full),
                    Some('w') if mods.shift_key() => Some(panes::Command::Close),
                    _ => None,
                }
            } else {
                None
            };
            if let Some(command) = command {
                if !key.repeat {
                    self.pane_command(command);
                }
                return true;
            }
        }
        if self.sidebar_key(key, mods) {
            return true;
        }
        let ctrl = mods.control_key() || mods.super_key();
        let character = character(&key.logical_key, key.physical_key);
        let insert = matches!(key.logical_key, Key::Named(NamedKey::Insert));
        if !mods.alt_key() && ((ctrl && character == Some('v')) || (!ctrl && mods.shift_key() && insert)) {
            let job = if self.focused {
                Job::Paste(self.focus_id)
            } else if self.guest()
                && let Some(target) = self.host.paste_target()
            {
                Job::GuestPaste(target)
            } else {
                return false;
            };
            if !key.repeat {
                let scope = if self.search.is_some() { &self.search_scope } else { &self.scope };
                self.worker.send(scope, job);
            }
            return true;
        }
        if self.focused && !mods.alt_key() {
            if ctrl && insert {
                self.input(Input::Shortcut('c'));
                return true;
            }
            if !ctrl && mods.shift_key() && key.logical_key == Key::Named(NamedKey::Delete) {
                self.input(Input::Shortcut('x'));
                return true;
            }
        }
        if self.page_chord(character, mods, key.repeat) {
            return true;
        }
        // Bots shortcuts. Global bindings and overlays take precedence.
        if self.route.page == Page::Bots && !self.occluded && self.login.is_none() && !self.overlay() && !mods.alt_key()
        {
            if mods == ModifiersState::SHIFT && character == Some('\t') {
                self.input(Input::BackTab);
                return true;
            }
            if ctrl && let Some(ch @ ('f' | 'c' | 'i')) = character {
                self.input(Input::Shortcut(ch));
                return true;
            }
        }
        // End Bots shortcuts.
        if ctrl
            && !mods.alt_key()
            && let Some(ch) = character
        {
            if ch == 'k' {
                if !key.repeat {
                    self.palette();
                }
                return true;
            }
            if ch == 'b' && self.login.is_none() && (!self.overlay() || self.chrome.menu && !self.chrome.spaces) {
                if !key.repeat {
                    self.action(Action::Toggle);
                }
                return true;
            }
            if self.login.is_none() && !self.overlay() {
                if ch == ',' {
                    self.navigate(Page::Settings.into(), true, false);
                    return true;
                }
                if self.route.page == Page::Notes && matches!(ch, 'n' | 's' | 'f')
                    || self.route.page == Page::Home && matches!(ch, 'f' | 'c')
                {
                    self.input(Input::Shortcut(ch));
                    return true;
                }
                if self.route.page == Page::Browser && "[]\\\t123456789dltwr".contains(ch) {
                    if !(key.repeat && matches!(ch, 'w' | 't')) {
                        self.input(match (ch, mods.shift_key()) {
                            ('t', true) => Input::Shortcut('T'),
                            ('\t', true) => Input::BackTab,
                            _ => Input::Shortcut(ch),
                        });
                    }
                    return true;
                }
                if !self.guest() && ch == 'r' {
                    self.refresh();
                    return true;
                }
            }
            if self.focused {
                self.input(Input::Shortcut(ch));
                return true;
            }
        }
        if mods.alt_key()
            && let Key::Named(dir @ (NamedKey::ArrowLeft | NamedKey::ArrowRight)) = key.logical_key
        {
            if self.guest() && self.route.page == Page::Browser {
                self.input(Input::Shortcut(if dir == NamedKey::ArrowLeft { '[' } else { ']' }));
            } else if dir == NamedKey::ArrowLeft {
                self.back();
            }
            return true;
        }
        false
    }

    pub fn key(&mut self, key: &KeyEvent, mods: ModifiersState) {
        if !key.state.is_pressed() || mods.control_key() || mods.super_key() || mods.alt_key() {
            return;
        }
        let event = match key.logical_key.as_ref() {
            Key::Named(NamedKey::Enter) if self.route.page == Page::Bots && self.login.is_none() && !self.overlay() => {
                if key.repeat {
                    return;
                }
                if mods.shift_key() && self.focused { Input::Text("\n".into()) } else { Input::Enter }
            }
            Key::Named(NamedKey::Enter) => Input::Enter,
            Key::Named(NamedKey::Tab) => Input::Tab,
            Key::Named(NamedKey::Escape) => Input::Escape,
            Key::Named(NamedKey::Backspace) => Input::Backspace,
            Key::Named(NamedKey::Delete) => Input::Delete,
            Key::Named(NamedKey::Home) => Input::Home,
            Key::Named(NamedKey::End) => Input::End,
            Key::Named(NamedKey::ArrowDown) => Input::Down,
            Key::Named(NamedKey::ArrowUp) => Input::Up,
            Key::Named(NamedKey::ArrowLeft) => Input::Left,
            Key::Named(NamedKey::ArrowRight) => Input::Right,
            Key::Named(NamedKey::PageDown) => Input::Scroll(360),
            Key::Named(NamedKey::PageUp) => Input::Scroll(-360),
            Key::Named(NamedKey::F5) => return self.refresh(),
            _ => {
                let Some(text) = key.text.as_ref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control)) else {
                    return;
                };
                if !self.focused {
                    if self.login.is_none() && !self.overlay() && !self.covered() {
                        if self.pending_g.take().is_some_and(|g| g.elapsed() < Duration::from_secs(1))
                            && let Some(page) = text.chars().next().and_then(Page::shortcut)
                        {
                            self.navigate(page.into(), true, true);
                        } else {
                            match text.as_str() {
                                "/" => self.palette(),
                                "g" => self.pending_g = Some(Instant::now()),
                                "r" => self.refresh(),
                                _ => {}
                            }
                        }
                    }
                    return;
                }
                Input::Text(text.to_string())
            }
        };
        self.input(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_chord_works_from_activity() {
        let root = std::env::temp_dir().join(format!("superlab-shell-{}", std::process::id()));
        let config = Config { root, hub: String::new(), code: None, bots: None, stdin: false };
        let mut shell = Shell::new(config, std::sync::Arc::new(|_| true));
        shell.login = None;
        shell.chrome.area = Some(Area { x: 220, y: 0, w: 1220, h: 900 });
        let alt = ModifiersState::ALT;
        // Code and Browser start a web engine. Their chords take the same path.
        for (i, page) in route::RAIL.iter().enumerate().filter(|(_, page)| !page.guest()) {
            let digit = char::from_digit((i as u32 + 1) % 10, 10);
            assert!(shell.page_chord(Some('r'), alt, false));
            assert_eq!(shell.route.page, Page::Activity);
            assert!(!shell.focused && !shell.overlay());
            assert!(shell.page_chord(digit, alt, false));
            assert_eq!(shell.route.page, *page);
        }
    }

    #[test]
    fn shortcuts_follow_latin_layout_and_fall_back_for_cyrillic() {
        assert_eq!(character(&Key::Character("м".into()), KeyCode::KeyV.into()), Some('v'));
        assert_eq!(character(&Key::Character("Ц".into()), KeyCode::KeyW.into()), Some('w'));
        assert_eq!(character(&Key::Character("A".into()), KeyCode::KeyQ.into()), Some('a'));
        assert_eq!(character(&Key::Named(NamedKey::Tab), KeyCode::Tab.into()), Some('\t'));
    }
}
