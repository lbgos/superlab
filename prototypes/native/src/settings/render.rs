use super::*;
use crate::popup::tone;
use paint::{BG, DIM, EDGE, Icon, MINT, PANEL, SUB, WARN, WHITE, baseline, light, mix};

const BODY: i32 = 14;
const ROW: i32 = 40;
const CONTROL: i32 = 32;

struct Page<'a> {
    c: &'a mut Canvas,
    area: Area,
    x: i32,
    y: i32,
    w: i32,
    targets: Vec<(Area, Action)>,
    progress: Option<(Action, f32)>,
    card: Option<i32>,
    description: &'static str,
}

pub(super) fn draw(s: &mut Settings, c: &mut Canvas, area: Area) -> i32 {
    let w = (area.w
        - if area.w < 480 {
            40
        } else if c.width() <= 1462 {
            88
        } else {
            100
        })
    .clamp(1, 832);
    let progress = s.held.map(|(action, start)| (action, (start.elapsed().as_secs_f32() / HOLD.as_secs_f32()).min(1.)));
    s.hold_frame = progress.filter(|(_, v)| *v < 1.).map(|_| Instant::now() + Duration::from_millis(16));
    let top = area.y + 16 - s.scroll;
    let mut page = Page {
        c,
        area,
        x: area.x + (area.w - w) / 2,
        y: top,
        w,
        targets: std::mem::take(&mut s.targets),
        progress,
        card: None,
        description: "",
    };
    s.row_y = None;
    match s.tab {
        Tab::General => page.general(s),
        Tab::Appearance => page.appearance_group(s),
        Tab::Sidebar => page.sidebar(s),
        Tab::Browser => page.browser(s),
        Tab::Code => page.code(s),
        Tab::Voice => page.voice(s),
        Tab::Home | Tab::Machines | Tab::LocalModels => page.extras(s),
        Tab::Updates => page.updates(s),
        Tab::Mods => {
            page.heading("Mods", None);
            for e in mods::optional() {
                let purpose = match e.page {
                    Destination::Forge => "Run build jobs",
                    Destination::Agents => "Agents and usage",
                    Destination::Notes => "Write and search",
                    Destination::Maintenance => "Updates and cleanup",
                    Destination::Home => "Home Assistant controls",
                    Destination::Code => "Coding with agents",
                    Destination::Bots => "Chat with bots",
                    Destination::Browser => "Browse the web",
                    Destination::Workloads => "Guests by role",
                    Destination::Activity => "Events and approvals",
                    _ => e.detail,
                };
                page.description = purpose;
                page.toggle(e.label, Action::ToggleMod(e.page), e.page.enabled());
            }
            if s.has_package {
                let (x, y) = page.row("Local package", 90);
                page.button(x, y, 90, "Reload", Some(Action::Reload), false);
            }
            if let Some(p) = &s.config.local {
                page.toggle(
                    &format!("{} · {} v{}", p.manifest.name, p.manifest.publisher, p.manifest.version),
                    Action::Package,
                    p.enabled,
                );
            }
            mods::package::with(|p| {
                page.mark(s, "local");
                page.toggle(&p.manifest.setting, Action::PackageRow, p.shortcut);
            });
        }
    }
    page.finish();
    let limit = (page.y + s.scroll - area.y - area.h).max(0);
    if limit > 0 {
        let h = page.area.h;
        let thumb = (h * h / (h + limit)).max(24);
        let top = page.area.y + (h - thumb) * s.scroll.min(limit) / limit;
        page.c.rect(area.x + area.w - 5, top, 3, thumb, mix(BG, WHITE, 0.32));
    }
    s.targets = page.targets;
    limit
}

impl Page<'_> {
    fn finish(&mut self) {
        if let Some(top) = self.card.take()
            && self.y > top
        {
            let pad = if self.area.w < 480 { 8 } else { 16 };
            self.c.outline(
                Area { x: self.x - pad, y: top, w: self.w + pad * 2, h: self.y - top },
                12,
                tone(0x3b4c5b, mix(PANEL, WHITE, 0.17)),
            );
            self.y += 18;
        }
    }
    fn heading(&mut self, title: &str, group: Option<(Group, bool)>) {
        self.finish();
        self.description = "";
        self.c.styled_text(self.x, self.y + 22, (16, paint::TextStyle::Strong), WHITE, title, self.w - 26);
        if let Some((group, closed)) = group {
            self.target(Area { x: self.x, y: self.y, w: self.w, h: ROW }, Action::Collapse(group));
            self.c.icon(if closed { Icon::Right } else { Icon::Down }, self.x + self.w - 10, self.y + 20, 14, SUB);
        }
        self.y += 40;
        self.card = Some(self.y);
    }

    fn target(&mut self, area: Area, action: Action) {
        let top = area.y.max(self.area.y);
        let bottom = (area.y + area.h).min(self.area.y + self.area.h);
        if bottom > top {
            let hit = Area { y: top, h: bottom - top, ..area };
            self.targets.push((hit, action));
            self.c.control(hit, 4);
            if let Some((held, amount)) = self.progress
                && held == action
            {
                let width = (area.w as f32 * amount).round() as i32;
                self.c.rect(area.x, area.y, width, area.h, mix(PANEL, WARN, 0.4));
            }
        }
    }

    fn group(&mut self, s: &Settings, group: Group, title: &str) -> bool {
        let closed = s.collapsed[group as usize];
        self.heading(title, Some((group, closed)));
        !closed
    }

    fn mark(&mut self, s: &mut Settings, id: &str) {
        self.description = match id {
            "startup" => "Choose which page opens when Superlab starts.",
            "refresh" => "How often to update the Fleet overview.",
            "cache" => "Show the last saved snapshot while reconnecting.",
            "clear" => "Hold to remove the saved snapshot from this device.",
            "logout" => "Hold to sign out of this hub.",
            "mode" => "Follow the system or choose a fixed appearance.",
            "accent" => "Use the theme accent or pick a color for active controls.",
            "background" => "Set the tint of the app canvas.",
            "font" => "Choose the typeface for the interface.",
            "zoom" => "Scale text and controls together.",
            "sidebar" => "Show labels, use icons or adapt to the window width.",
            "corners" => "Applies to this window when Direct drawing starts. Restart to change it.",
            "motion" => "Reduce animation when moving between views.",
            "blocking" => "uBlock Origin Lite in all Spaces. Use the shield to pause it on a site.",
            "tabs" => "Show open browser tabs in the sidebar.",
            "engine" => "Used for searches from the address bar.",
            "dictation" => "Hold Right Ctrl to dictate into a text field.",
            "commands" => "Use voice commands when no field is focused.",
            "warm" => "Keep T3 Code ready to open. Uses about 540 MiB.",
            "updates" => "Check for Superlab updates when the app starts.",
            _ => "",
        };
        if s.landing == Some(id) {
            s.row_y = Some(self.y + ROW / 2);
            self.c.rect(self.x - 9, self.y + 8, 3, 24, MINT);
        }
    }

    fn toggle(&mut self, title: &str, action: Action, on: bool) {
        let (x, y) = self.row(title, 36);
        self.switch(x, y, on);
        self.target(Area { x: x - 4, y: y - 16, w: 44, h: 32 }, action);
    }

    fn switch(&mut self, x: i32, y: i32, on: bool) {
        self.c.rounded(x, y - 10, 36, 20, 10, if on { MINT } else { DIM });
        self.c.circle(x + if on { 26 } else { 10 }, y, 7., BG);
    }

    fn sidebar(&mut self, s: &mut Settings) {
        self.heading("Layout", None);
        self.mark(s, "sidebar");
        self.buttons(
            "Sidebar",
            Action::Fold(s.config.prefs.fold),
            &[("Auto", Action::Fold(None)), ("Open", Action::Fold(Some(false))), ("Icons", Action::Fold(Some(true)))],
            false,
        );
        self.description = "Enable missing pages in Mods.";
        let (x, y) = self.row("Disabled pages", 88);
        self.button(x, y, 88, "Mods", Some(Action::Section(Tab::Mods)), false);
        self.heading("Visible pages", None);
        let hidden = &s.prefs().sidebar.hidden;
        for item in SidebarItem::available(s.home_available, s.local_models_available) {
            let nested = matches!(item, SidebarItem::Child(_));
            let enabled = !hidden.contains(item.id()) && !hidden.contains(item.parent().entry().id);
            if !nested {
                self.separator();
            }
            let row = Area { x: self.x, y: self.y, w: self.w, h: if nested { 32 } else { 40 } };
            let mid = row.y + row.h / 2;
            let indent = if nested { 22 } else { 0 };
            if nested {
                self.c.rect(row.x + 3, mid, 10, 1, EDGE);
            }
            self.c.text(
                row.x + indent,
                mid + 5,
                BODY,
                if nested { SUB } else { WHITE },
                item.label(),
                row.w - indent - 45,
            );
            self.switch(row.x + row.w - 36, mid, enabled);
            self.target(row, Action::Visibility(item));
            self.y += row.h;
        }
    }

    fn general(&mut self, s: &mut Settings) {
        if self.group(s, Group::General, "Startup and data") {
            self.mark(s, "startup");
            self.buttons(
                "Start on",
                Action::Startup(s.prefs().resume && s.prefs().instant_open),
                &[("Fleet", Action::Startup(false)), ("Last page", Action::Startup(true))],
                !s.prefs().instant_open,
            );
            self.mark(s, "refresh");
            self.buttons(
                "Fleet refresh",
                Action::Refresh(s.prefs().refresh),
                &[
                    ("Manual", Action::Refresh(Refresh::Manual)),
                    ("10 s", Action::Refresh(Refresh::Fast)),
                    ("30 s", Action::Refresh(Refresh::Normal)),
                ],
                false,
            );
            self.mark(s, "cache");
            self.toggle("Instant open", Action::Cache, s.prefs().instant_open);
            self.mark(s, "clear");
            let (x, y) = self.row("Local cache", 114);
            self.button(x, y, 114, "Clear", Some(Action::Clear), false);
            self.heading("Connection", None);
            self.mark(s, "hub");
            self.field("Hub address", Field::Hub, s);
            self.mark(s, "logout");
            let (x, y) = self.row("Hub account", 132);
            self.button(x, y, 132, "Sign out", Some(Action::Logout), false);
        }
    }

    fn voice(&mut self, s: &mut Settings) {
        if self.group(s, Group::Voice, if Destination::Agents.enabled() { "Voice and Ask" } else { "Voice" }) {
            self.mark(s, "dictation");
            self.toggle("Dictation", Action::Dictation, !s.dictation().is_empty());
            self.mark(s, "speech");
            self.field("Speech address", Field::Speech, s);
            self.mark(s, "commands");
            self.toggle("Voice commands", Action::Commands, s.prefs().voice_commands);
            if Destination::Agents.enabled() {
                self.mark(s, "ask");
                if s.ask_available || s.prefs().ask {
                    self.toggle(
                        if s.ask_available { "Model inside · Ask with Ctrl I" } else { "Ask · hub unavailable" },
                        Action::Ask,
                        s.prefs().ask,
                    );
                } else {
                    self.value("Model inside", "Off at hub");
                }
            }
        }
    }

    fn code(&mut self, s: &mut Settings) {
        if Destination::Code.enabled() && self.group(s, Group::Code, "T3 Code") {
            self.mark(s, "address");
            self.field("Code address", Field::Code, s);
            self.mark(s, "warm");
            self.toggle("Keep Code warm", Action::Warm, s.prefs().warm_code);
            self.drawing(s.prefs().direct_drawing, Action::Drawing);
            self.mark(s, "open-code");
            if s.config.code.is_empty() {
                return;
            }
            self.link(self.x, self.y + 4, "Open T3 Code", Action::OpenCode, MINT);
            self.y += ROW;
            self.app(s, &connected::CODE);
        }
    }

    fn app(&mut self, s: &mut Settings, app: &connected::App) {
        if self.group(s, Group::Remote, app.title) {
            if s.remote.offline {
                if let Some(id) = s.landing
                    && app.rows.iter().any(|row| row.id == id)
                {
                    self.mark(s, id);
                }
                self.c.text(self.x, self.y + 25, 14, SUB, "T3 Code unavailable", self.w);
                self.y += ROW;
            } else if s.remote.values.is_some() {
                self.app_group(s, app, Group::Remote);
                for &(group, title) in app.groups {
                    if self.group(s, group, title) {
                        self.app_group(s, app, group);
                    }
                }
            } else {
                self.c.text(self.x, self.y + 25, 14, SUB, "Connecting…", self.w);
                self.y += ROW;
            }
        }
    }

    fn app_group(&mut self, s: &mut Settings, app: &connected::App, group: Group) {
        use connected::Kind;
        for (i, row) in app.rows.iter().enumerate().filter(|(_, r)| r.group == group) {
            self.mark(s, row.id);
            let Some(data) = &s.remote.values else {
                return;
            };
            if !data.available(i) {
                self.value(row.label, "Unavailable");
            } else if row.kind == Kind::Text && s.remote.menu == Some(i) && s.focus == Some(Field::Remote) {
                self.field(row.label, Field::Remote, s);
            } else if row.kind == Kind::Toggle && data.values[i].is_boolean() {
                self.toggle(row.label, Action::Remote(i, None), data.values[i] == true);
            } else if matches!(row.kind, Kind::Secret | Kind::Status | Kind::Toggle) {
                self.value(row.label, &data.label(i));
            } else {
                let expanded = row.kind != Kind::Text && s.remote.menu == Some(i);
                let title = format!("{}  {}", data.label(i), if expanded { "−" } else { "+" });
                let width = self.c.measure(BODY, &title).min(self.w * 3 / 5);
                let (x, y) = self.row(row.label, width);
                self.c.text(x, y + 5, BODY, MINT, &title, width + 1);
                self.target(Area { x: self.x, y: y - 20, w: self.w, h: ROW }, Action::Remote(i, None));
                if !expanded {
                    continue;
                }
                if row.kind == Kind::Providers {
                    for (label, enabled, installed) in &data.providers {
                        self.value(
                            label,
                            if !enabled {
                                "Disabled"
                            } else if *installed {
                                "Installed"
                            } else {
                                "Not installed"
                            },
                        );
                    }
                    continue;
                }
                let choices = data.options(i);
                if choices.is_empty() {
                    self.value("Models", "None available");
                }
                for (j, (label, active)) in choices.into_iter().enumerate() {
                    let y = self.y;
                    self.y += ROW;
                    if y + ROW <= self.area.y || y >= self.area.y + self.area.h {
                        continue;
                    }
                    self.target(Area { x: self.x, y, w: self.w, h: ROW }, Action::Remote(i, Some(j)));
                    self.c.text(self.x + 18, y + 25, BODY, if active { MINT } else { SUB }, &label, self.w - 44);
                    if active {
                        self.c.text(self.x + self.w - 20, y + 25, BODY, MINT, "✓", 20);
                    }
                }
            }
        }
    }

    fn value(&mut self, label: &str, value: &str) {
        let w = self.c.measure(BODY, value);
        let (x, y) = self.row(label, w);
        self.c.text(x, y + 5, BODY, SUB, value, w + 1);
    }

    fn appearance_group(&mut self, s: &mut Settings) {
        if self.group(s, Group::Appearance, "Theme") {
            self.appearance(s);
        }
    }

    fn drawing(&mut self, direct: bool, action: fn(bool) -> Action) {
        self.buttons("Drawing", action(direct), &[("Direct", action(true)), ("Compatible", action(false))], false);
    }

    fn browser(&mut self, s: &mut Settings) {
        if Destination::Browser.enabled() && self.group(s, Group::Browser, "Browser") {
            self.drawing(s.prefs().browser_direct, Action::BrowserDrawing);
            self.mark(s, "blocking");
            self.toggle("Block ads, trackers and cookie notices", Action::Blocking, s.prefs().blocking);
            self.mark(s, "tabs");
            self.toggle("Browser tabs", Action::ShowTabs, s.prefs().show_tabs);
            self.mark(s, "engine");
            self.buttons(
                "Search engine",
                Action::Engine(s.config.search.engine),
                &[("DuckDuckGo", Action::Engine(Engine::DuckDuckGo)), ("DeGoog", Action::Engine(Engine::Degoog))],
                s.config.search.degoog.is_empty(),
            );
            self.mark(s, "degoog");
            self.field("DeGoog address", Field::DeGoog, s);
        }
    }

    fn extras(&mut self, s: &mut Settings) {
        self.mark(s, "highlights");
        if s.tab == Tab::Home && s.home_available && self.group(s, Group::Home, "Home highlights") {
            if s.readings.is_empty() {
                self.value("Home Assistant", "No readings");
            }
            for (i, (name, id)) in s.readings.iter().enumerate() {
                let pin = s.config.home_highlights.iter().position(|p| p.entity_id == *id);
                let (x, y) = self.row(name, 160);
                if let Some(j) = pin {
                    self.button(x, y, 90, s.config.home_highlights[j].label(), Some(Action::Role(j)), false);
                }
                self.button(x + 96, y, 64, if pin.is_some() { "Unpin" } else { "Pin" }, Some(Action::Pin(i)), false);
            }
        }
        if s.tab == Tab::LocalModels
            && Destination::LocalModels.enabled()
            && self.group(s, Group::LocalModels, "Local models")
        {
            self.mark(s, "model-server");
            self.field("Server runs on", Field::GuestFilter, s);
            let query = s.drafts[Field::GuestFilter as usize].trim().to_lowercase();
            let selected = s.model_server();
            let mut option = |index, label: &str, detail: &str, active| {
                let area = Area { x: self.x, y: self.y, w: self.w, h: ROW };
                if self.y + ROW > self.area.y && self.y < self.area.y + self.area.h {
                    self.target(area, Action::ModelServer(index));
                    let tone = if active { MINT } else { WHITE };
                    let width = self.c.measure(13, detail).min(self.w / 2);
                    self.c.text(self.x, self.y + 25, BODY, tone, label, self.w - width - 36);
                    self.c.text(self.x + self.w - width - 24, self.y + 25, 13, SUB, detail, width + 1);
                    if active {
                        self.c.icon(Icon::Check, self.x + self.w - 10, self.y + 20, 16, MINT);
                    }
                }
                self.y += ROW;
            };
            option(None, "None", "", selected.is_none());
            for (i, m) in s.picker.list.iter().enumerate() {
                let Some(guest) = &m.guest else { continue };
                let name = crate::shell::identity::lookup(&m.key, &m.label).0;
                if query.is_empty()
                    || [&name, &m.label, &m.detail, &guest.host].iter().any(|text| text.to_lowercase().contains(&query))
                {
                    option(Some(i), &name, &m.detail, Some(guest) == selected);
                }
            }
        }
        self.mark(s, "machines");
        if s.tab == Tab::Machines && self.group(s, Group::Machines, "Machine names and icons") {
            self.machines(s);
        }
    }

    fn updates(&mut self, s: &mut Settings) {
        let configured = crate::update::configured();
        if self.group(s, Group::Updates, "Superlab updates") {
            if configured {
                self.mark(s, "updates");
                self.toggle("Update on launch", Action::AutoUpdate, s.prefs().auto_update);
            }
            self.mark(s, "version");
            let mut label = format!("Version {}", crate::update::version());
            if let Some(next) = &s.update_status.pending {
                label.push_str(&format!(" → {next}"));
            }
            if s.update_status.undone() {
                label.push_str(" · Update undone");
            }
            if s.update_status.failed {
                label.push_str(" · Failed");
            }
            let action = s.update_status.label();
            if !configured && action.is_none() {
                self.c.text(self.x, self.y + 25, 13, SUB, &label, self.w);
                self.y += ROW;
                return;
            }
            let (x, y) = self.row(&label, if action.is_some() { 104 } else { 0 });
            if let Some(text) = action {
                self.button(x, y, 104, text, Some(Action::Exchange), false);
            }
        }
    }

    fn machines(&mut self, s: &mut Settings) {
        use crate::shell::identity;
        if s.picker.list.is_empty() {
            self.value("Fleet", "No machines");
        }
        for i in 0..s.picker.list.len() {
            let m = &s.picker.list[i];
            let active = m.key == s.picker.selected;
            let (name, face) = identity::lookup(&m.key, &m.label);
            if self.y + ROW > self.area.y && self.y < self.area.y + self.area.h {
                self.target(Area { x: self.x, y: self.y, w: self.w, h: ROW }, Action::Machine(i));
                if self.y >= self.area.y {
                    face.draw(self.c, self.x, self.y + 20, 30);
                }
                let detail = self.c.measure(13, &m.detail).min(self.w / 2);
                self.c.text(
                    self.x + 42,
                    self.y + 25,
                    14,
                    if active { MINT } else { WHITE },
                    &name,
                    self.w - detail - 74,
                );
                self.c.text(self.x + self.w - detail - 26, self.y + 25, 13, DIM, &m.detail, detail + 1);
                self.c.text(self.x + self.w - 17, self.y + 25, 14, SUB, if active { "−" } else { "+" }, 16);
            }
            self.y += ROW;
            if !active {
                continue;
            }
            self.field("Shown name", Field::Name, s);
            let cols = (self.w / 34).max(1) as usize;
            for (j, &icon) in machines::ICONS.iter().enumerate() {
                let x = self.x + (j % cols) as i32 * 34;
                let y = self.y + (j / cols) as i32 * 36;
                self.target(Area { x, y, w: 34, h: 36 }, Action::Icon(Some(j)));
                self.c.icon(icon, x + 17, y + 18, 25, face.hue);
            }
            self.y += machines::ICONS.len().div_ceil(cols) as i32 * 36;
            mods::package::with(|p| {
                for (j, (_, image)) in p.icons.iter().enumerate() {
                    let x = self.x + (j % cols) as i32 * 34;
                    let y = self.y + (j / cols) as i32 * 36;
                    self.target(Area { x, y, w: 34, h: 36 }, Action::PackageIcon(j));
                    if y >= self.area.y && y + 36 <= self.area.y + self.area.h {
                        identity::draw_image(self.c, image, x + 4, y + 18, 26);
                    }
                }
                self.y += p.icons.len().div_ceil(cols) as i32 * 36;
            });
            self.link(
                self.x,
                self.y + 4,
                if s.picker.files.is_empty() { "Choose PNG" } else { "Cancel" },
                Action::Choose(None),
                MINT,
            );
            self.link(self.x + 124, self.y + 4, "Default icon", Action::Icon(None), SUB);
            self.y += ROW;
            for (j, (name, _, folder)) in s.picker.files.iter().enumerate() {
                if self.y + ROW > self.area.y && self.y < self.area.y + self.area.h {
                    self.target(Area { x: self.x, y: self.y, w: self.w, h: ROW }, Action::Choose(Some(j)));
                    self.c.icon(if *folder { Icon::Folder } else { Icon::Document }, self.x + 16, self.y + 20, 18, SUB);
                    self.c.text(self.x + 36, self.y + 25, 14, WHITE, name, self.w - 36);
                }
                self.y += ROW;
            }
        }
    }

    fn link(&mut self, x: i32, y: i32, label: &str, action: Action, ink: u32) {
        let w = self.c.measure(BODY, label);
        self.target(Area { x: x - 6, y, w: w + 12, h: CONTROL }, action);
        self.c.text(x, baseline(y, CONTROL, BODY), BODY, ink, label, w + 1);
    }

    fn row(&mut self, label: &str, width: i32) -> (i32, i32) {
        let room = self.w - width - 12;
        let note = std::mem::take(&mut self.description);
        let detailed = !note.is_empty() && self.c.measure(12, note) <= room;
        let h = if detailed {
            68
        } else if self.w < 400 {
            ROW
        } else {
            50
        };
        self.separator();
        self.c.text(self.x, self.y + if detailed { 26 } else { h / 2 + 5 }, BODY, WHITE, label, room);
        if detailed {
            self.c.text(self.x, self.y + 47, 12, SUB, note, room);
        }
        self.y += h;
        (self.x + self.w - width, self.y - h / 2)
    }

    fn separator(&mut self) {
        if self.card.is_some_and(|top| self.y > top) {
            let pad = if self.area.w < 480 { 8 } else { 16 };
            self.c.rect(self.x - pad, self.y, self.w + 2 * pad, 1, tone(0x354552, mix(PANEL, WHITE, 0.13)));
        }
    }

    fn appearance(&mut self, s: &mut Settings) {
        let a = s.config.appearance;
        self.card = None;
        self.mark(s, "theme");
        let themes = [
            (Theme::Obsidian, "Obsidian"),
            (Theme::Dusk, "Dusk"),
            (Theme::Marine, "Marine"),
            (Theme::Pine, "Pine"),
            (Theme::Rose, "Rose"),
            (Theme::Ember, "Ember"),
        ];
        let pad = if self.w < 440 { 8 } else { 16 };
        let columns = if self.w >= 620 {
            6
        } else if self.w >= 280 {
            3
        } else {
            2
        };
        let step = (self.w + 2 * pad + 10) / columns;
        for (i, (theme, label)) in themes.into_iter().enumerate() {
            let x = self.x - pad + i as i32 % columns * step;
            let y = self.y + i as i32 / columns * 116;
            let w = step - 10;
            let area = Area { x, y, w, h: 106 };
            let [base, nav, fg, tint, series, ..] = theme.swatch(light());
            let selected = theme == a.theme;
            let ink = if selected { MINT } else { WHITE };
            let rail = w * 29 / 100;
            let border = if selected { MINT } else { tone(0x52677a, EDGE) };
            self.c.rounded(
                x,
                y,
                w,
                106,
                9,
                if selected { mix(crate::popup::surface(), MINT, 0.14) } else { crate::popup::control() },
            );
            self.c.rounded(x, y, w, 72, 9, base);
            self.c.rect(x, y + 60, w, 12, base);
            self.c.rounded(x, y, rail, 72, 9, nav);
            self.c.rect(x + rail - 9, y, 9, 72, nav);
            self.c.rect(x, y + 60, rail, 12, nav);
            self.c.rounded(x + 5, y + 13, (rail - 10) / 2, 4, 2, tint);
            for (dy, h, amount) in [(27, 8, 0.6), (42, 4, 0.25), (53, 4, 0.25)] {
                self.c.rounded(x + 5, y + dy, rail - 10, h, 2, paint::interpolate(nav, tint, amount));
            }
            let line = w - rail - 24;
            for (dy, length, color) in
                [(13, 50, fg), (30, 95, tint), (42, 60, series), (54, 76, paint::interpolate(base, tint, 0.5))]
            {
                self.c.rounded(x + rail + 12, y + dy, line * length / 100, 5, 2, color);
            }
            self.c.outline(area, 9, border);
            let check = selected && w > 96;
            let left = x + (w - self.c.measure(12, label) - if check { 18 } else { 0 }) / 2;
            let end = self.c.text(left, y + 93, 12, ink, label, w - 6);
            if check {
                self.c.icon(Icon::Check, end + 12, y + 89, 14, MINT);
            }
            self.target(area, Action::Theme(theme));
        }
        self.y += 6 / columns * 116 + 10;
        self.heading("Colors", None);
        self.mark(s, "mode");
        self.buttons(
            "Mode",
            Action::Mode(a.mode),
            &[
                ("System", Action::Mode(Mode::System)),
                ("Dark", Action::Mode(Mode::Dark)),
                ("Light", Action::Mode(Mode::Light)),
            ],
            false,
        );
        self.mark(s, "accent");
        let accents =
            [Accent::Theme, Accent::Mint, Accent::Blue, Accent::Violet, Accent::Pink, Accent::Orange, Accent::Gold];
        let step = 30;
        let (x, y) = self.row("Accent color", step * accents.len() as i32);
        for (i, accent) in accents.into_iter().enumerate() {
            let x = x + i as i32 * step;
            let chip = accent.color(light(), a.theme.swatch(light())[3]);
            self.target(Area { x, y: y - 13, w: step, h: 26 }, Action::Accent(accent));
            let center = x + step / 2;
            if a.accent == accent {
                self.c.circle(center, y, 12., chip);
                self.c.circle(center, y, 10., BG);
            }
            self.c.circle(center, y, 8., chip);
            if accent == Accent::Theme {
                self.c.line(center, y, &[(-3, -3), (3, -3), (0, -3), (0, 4)], BG);
            }
        }
        self.mark(s, "background");
        self.buttons(
            "Background",
            Action::Background(a.canvas),
            &[
                ("Tinted", Action::Background(Background::Tinted)),
                ("Neutral", Action::Background(Background::Neutral)),
                ("Pure", Action::Background(Background::Pure)),
            ],
            false,
        );
        self.heading("Text and layout", None);
        self.mark(s, "font");
        self.buttons(
            "Font",
            Action::Font(a.font),
            &[("Inter", Action::Font(Face::Inter)), ("System", Action::Font(Face::System))],
            false,
        );
        self.mark(s, "zoom");
        let (x, y) = self.row("Zoom", 184);
        self.c.rounded(x, y - 16, 120, CONTROL, 8, crate::popup::control());
        for (dx, label, key, enabled) in [
            (0, "−", '-', s.zoom_percent > 67),
            (88, "+", '+', s.zoom_percent < s.zoom_max),
            (128, "Reset", '0', s.zoom_percent != 100),
        ] {
            let width = if key == '0' { 56 } else { CONTROL };
            let hit = Area { x: x + dx, y: y - 16, w: width, h: CONTROL };
            if enabled {
                self.target(hit, Action::Zoom(key));
            }
            self.c.text(
                hit.x + (width - self.c.measure(13, label)) / 2,
                y + 5,
                13,
                if enabled { SUB } else { DIM },
                label,
                width,
            );
        }
        let pct = format!("{}%", s.zoom_percent);
        self.c.text(x + 60 - self.c.measure(13, &pct) / 2, y + 5, 13, WHITE, &pct, 56);
        let (x, y) = self.row("Sidebar", 92);
        self.button(x, y, 92, "Customize", Some(Action::Section(Tab::Sidebar)), false);
        if crate::guest_surface::hyprland::available() {
            self.mark(s, "corners");
            self.toggle("Square window corners on Hyprland", Action::SquareCorners, s.prefs().square_hyprland_corners);
        }
        if config::MOTION_AVAILABLE {
            self.mark(s, "motion");
            self.buttons(
                "Motion",
                Action::Motion(a.reduce_motion),
                &[("Full", Action::Motion(false)), ("None", Action::Motion(true))],
                false,
            );
        }
    }

    fn buttons(&mut self, title: &str, current: Action, choices: &[(&str, Action)], disable_last: bool) {
        let available = self.w - self.c.measure(BODY, title) - 10;
        let total = |size| choices.iter().map(|(name, _)| self.c.measure(size, name)).sum::<i32>();
        let n = choices.len() as i32;
        let size = 13;
        let padding = ((available - total(size)) / n).clamp(4, 24);
        let width = total(size) + padding * n;
        let (mut x, y) = self.row(title, width);
        self.c.rounded(x, y - 16, width, CONTROL, 8, tone(0x2f3d4b, mix(PANEL, WHITE, 0.06)));
        for (i, &(label, action)) in choices.iter().enumerate() {
            let w = self.c.measure(size, label) + padding;
            let enabled = !disable_last || i + 1 < choices.len();
            let active = action == current;
            if active {
                self.c.rounded(x + 2, y - 14, w - 4, 28, 6, tone(0x4c6479, mix(PANEL, WHITE, 0.2)));
            }
            if enabled {
                self.target(Area { x, y: y - 16, w, h: CONTROL }, action);
            }
            self.c.text(
                x + padding / 2,
                baseline(y - 16, CONTROL, size),
                size,
                if active {
                    WHITE
                } else if enabled {
                    SUB
                } else {
                    DIM
                },
                label,
                w,
            );
            x += w;
        }
    }

    fn button(&mut self, x: i32, y: i32, w: i32, label: &str, action: Option<Action>, primary: bool) {
        self.c.rounded(x, y - 16, w, CONTROL, 8, if primary { MINT } else { tone(0x607588, EDGE) });
        if !primary {
            self.c.rounded(x + 1, y - 15, w - 2, CONTROL - 2, 7, tone(0x2f3d4b, PANEL));
        }
        if let Some(action) = action {
            self.target(Area { x, y: y - 16, w, h: CONTROL }, action);
        }
        let color = if primary {
            BG
        } else if action.is_some() {
            WHITE
        } else {
            DIM
        };
        self.c.text(x + (w - self.c.measure(BODY, label)) / 2, y + 5, BODY, color, label, w);
    }

    fn field(&mut self, label: &str, field: Field, s: &mut Settings) {
        self.separator();
        self.description = "";
        let active = s.focus == Some(field);
        let remove = field == Field::DeGoog && !s.config.search.degoog.is_empty();
        let text = &s.drafts[field as usize];
        let label_width = if self.w < 480 { 0 } else { (self.w / 3).max(140) };
        let switch = field == Field::Hub;
        let filter = field == Field::GuestFilter;
        if label_width > 0 {
            self.y += 10;
        }
        self.c.text(self.x, baseline(self.y, ROW, BODY), BODY, WHITE, label, self.w);
        if label_width == 0 {
            self.y += 32;
        }
        let x = self.x + label_width;
        let y = self.y + ROW / 2;
        let stacked = self.w < 400 && remove;
        let w = self.w
            - label_width
            - if stacked || filter {
                0
            } else if remove {
                184
            } else if switch {
                116
            } else {
                64
            };
        self.c.rounded(
            x,
            y - 16,
            w,
            CONTROL,
            8,
            if s.overflow == Some(field) || field == Field::Code && !active && s.config.invalid_code() {
                WARN
            } else if active {
                MINT
            } else {
                tone(0x607588, EDGE)
            },
        );
        self.c.rounded(x + 1, y - 15, w - 2, CONTROL - 2, 7, tone(0x2f3d4b, PANEL));
        self.target(Area { x, y: y - 16, w, h: CONTROL }, Action::Edit(field));
        let max = (w - 18).max(1);
        let mut start = 0;
        if active {
            start = s.cursor;
            for (i, _) in text[..s.cursor].char_indices().rev() {
                if self.c.measure(BODY, &text[i..s.cursor]) > max {
                    break;
                }
                start = i;
            }
            if s.selected {
                self.c.rect(x + 8, y - 9, self.c.measure(BODY, text).min(max), 18, mix(BG, MINT, 0.25));
            } else {
                self.c.rect(x + 8 + self.c.measure(BODY, &text[start..s.cursor]), y - 9, 1, 18, MINT);
            }
        }
        s.positions[field as usize].clear();
        s.positions[field as usize].push((x + 8, start));
        for (i, ch) in text[start..].char_indices() {
            let end = start + i + ch.len_utf8();
            let width = self.c.measure(BODY, &text[start..end]);
            if width > max {
                break;
            }
            s.positions[field as usize].push((x + 8 + width, end));
        }
        if text.is_empty() {
            self.c.text(
                x + 9,
                y + 5,
                BODY,
                if field == Field::Code && !active && s.config.invalid_code() { WARN } else { DIM },
                if field == Field::Code && !active && s.config.invalid_code() {
                    "Invalid address"
                } else if filter {
                    "Search by guest or host"
                } else if field == Field::Remote {
                    "Default"
                } else if field == Field::Name {
                    "Original name"
                } else if field == Field::DeGoog {
                    "https://search.example"
                } else {
                    "https://…"
                },
                max,
            );
        } else {
            self.c.text(x + 8, y + 5, BODY, WHITE, &text[start..], max);
        }
        if filter {
            self.y += ROW;
            return;
        }
        let (left, y) = if stacked {
            self.y += 40;
            (x + w - 176, y + 40)
        } else {
            (x + w + 8, y)
        };
        if switch {
            self.button(left, y, 108, "Switch", Some(Action::Save(field)), false);
        } else {
            self.button(left, y, 56, "Save", Some(Action::Save(field)), false);
        }
        if remove {
            self.button(left + 64, y, 112, "Remove", Some(Action::RemoveSearch), false);
        }
        self.y += ROW + if label_width > 0 { 10 } else { 0 };
    }
}
