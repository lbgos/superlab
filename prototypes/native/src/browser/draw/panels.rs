use super::*;
use crate::engine::Extension;

impl Layout<'_> {
    fn toggle(&mut self, x: i32, y: i32, e: &Extension) {
        self.hit(Area { x, y, w: 36, h: ROW }, Control::Ext(Ext::Enable(e.id.clone(), !e.enabled)));
        self.c.rounded(x + 6, y + 7, 24, 14, 7, if e.enabled { MINT } else { EDGE });
        self.c.rounded(x + if e.enabled { 18 } else { 8 }, y + 9, 10, 10, 5, if e.enabled { PANEL } else { DIM });
    }

    fn extension_name(&mut self, x: i32, y: i32, w: i32, e: &Extension) {
        if let Some(icon) = &e.icon {
            let scale = 16.0 * self.c.scale / icon.width().max(icon.height()) as f32;
            let transform = Transform::from_scale(scale, scale).post_translate(
                (x + 14) as f32 * self.c.scale - icon.width() as f32 * scale / 2.,
                (y + 14) as f32 * self.c.scale - icon.height() as f32 * scale / 2.,
            );
            let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() };
            self.c.frame.draw_pixmap(0, 0, icon.as_ref(), &paint, transform, None);
        } else {
            site_mark(self.c, &e.name, &e.name, x + 14, y + 14, 18);
        }
        self.c.text(x + 30, y + 19, BODY, if e.enabled { WHITE } else { DIM }, &e.name, w - 35);
    }

    pub(super) fn popup(&mut self, b: &Browser) {
        let mut items = vec![];
        let mut saved = false;
        let space = b.space();
        let list = space.extensions.as_deref().unwrap_or_default();
        let extensions = b.chrome.panel == Panel::Extensions;
        if extensions {
            items.push(("Manage extensions", "", Control::Ext(Ext::Installed)));
            let store = if crate::engine::WEB_STORE_INSTALLS { "Add from Web Store" } else { "Web Store" };
            items.push((store, "", Control::Ext(Ext::Store)));
        } else {
            items.push(("New tab", "Ctrl T", Control::New));
            if let Some(t) = space.current() {
                items.push(("Close tab", "Ctrl W", Control::Close(t.id)));
            }
            if !space.closed.is_empty() {
                items.push(("Reopen closed tab", "Ctrl Shift T", Control::Reopen));
            }
            if let Some(t) = space.current().filter(|t| t.page.web()) {
                if b.visible_pair().is_some() {
                    items.push(("Unsplit tabs", "Ctrl \\", Control::Split));
                } else if b.split_candidate().is_some() {
                    items.push(("Split with recent tab", "Ctrl \\", Control::Split));
                }
                if let Some((_, on)) = b.site() {
                    items.push((
                        if on { "Pause blocking on this site" } else { "Resume blocking on this site" },
                        "",
                        Control::BlockSite,
                    ));
                }
                let pinned = b.store.pins.iter().any(|p| p.same(&t.page));
                items.push((if pinned { "Unpin page" } else { "Pin page" }, "", Control::Pin(t.page.clone())));
                if self.mobile() {
                    saved = space.bookmarks.iter().any(|p| p.same(&t.page));
                    let label = if saved { "Remove bookmark" } else { "Bookmark page" };
                    items.push((label, "Ctrl D", Control::Star(t.page.clone())));
                    if t.runtime.forward {
                        items.push(("Forward", "Alt →", Control::Forward));
                    }
                }
            }
            items.push(("Manage spaces", "", Control::Manage));
        }
        let w = self.area.w.min(252) - 16;
        let x = self.area.x + self.area.w - w - 8;
        let y = self.area.y + BAR + 4;
        let mut top = y + 6;
        let rows = if extensions { list.len() as i32 } else { 0 };
        let error = if !b.chrome.message.is_empty() { ROW } else { 0 };
        let footer = items.len() as i32 * ROW + 6;
        let visible = rows.min(((self.bottom() - top - footer - error - 8) / ROW).max(0));
        self.limit = (rows - visible) * ROW;
        let h = visible * ROW + footer + error + 6 + if rows > 0 { 8 } else { 0 };
        crate::popup::menu(self.c, Area { x, y, w, h });
        if error > 0 {
            self.c.text(x + 10, top + 19, 12, WARN, b.chrome.message, w - 20);
            top += ROW;
        }
        if rows > 0 {
            let start = self.scroll.min(self.limit) / ROW;
            for e in list.iter().skip(start as usize).take(visible as usize) {
                let target = Area { x: x + 4, y: top, w: w - 44, h: ROW };
                if e.enabled && e.action && space.current().is_some_and(|t| t.runtime.live) {
                    self.hit(target, Control::Ext(Ext::Run(e.id.clone())));
                } else if e.enabled && e.options {
                    self.hit(target, Control::Ext(Ext::Options(e.id.clone())));
                }
                self.extension_name(target.x, top, target.w, e);
                if !space.installing.contains_key(&e.id) {
                    self.toggle(x + w - 40, top, e);
                }
                top += ROW;
            }
            self.c.rect(x + 10, top + 3, w - 20, 1, EDGE);
            top += 8;
        }
        for (label, key, control) in items {
            let row = Area { x: x + 5, y: top, w: w - 10, h: ROW };
            let hover = self.hit(row, control.clone());
            let ink = if hover { WHITE } else { SUB };
            let left = if extensions { x + 34 } else { x + 12 };
            let end = self.c.text(left, top + 19, BODY, ink, label, x + w - left - 10);
            if extensions {
                self.icon(x + 18, top + 14, &control, ink, false);
            } else if matches!(control, Control::Star(_)) {
                self.icon(end + 14, top + 14, &control, if saved { MINT } else { ink }, saved);
            }
            if !key.is_empty() {
                self.c.text(x + w - self.c.measure(11, key) - 12, top + 18, 11, DIM, key, w / 2);
            }
            top += ROW;
        }
    }

    pub(super) fn manager(&mut self, b: &Browser, panel: &Panel) {
        let Area { x, y, w, .. } = self.body();
        let title = match panel {
            Panel::Add => "New space",
            Panel::Rename => "Rename space",
            Panel::Manage => "Spaces",
            Panel::Folder => "Load unpacked extension",
            Panel::Remove(_) => "Remove extension?",
            _ => "Extensions",
        };
        self.c.text(x, y + 20, 15, WHITE, title, w - 72);
        if !matches!(panel, Panel::Remove(_)) {
            let done =
                if *panel == Panel::Installed { Control::Close(b.active_tab().unwrap()) } else { Control::Manage };
            self.link(Area { x: x + w - 58, y, w: 58, h: ROW }, "Done", done);
        }
        let mut top = y + 36;
        if !b.chrome.message.is_empty() {
            self.c.text(x, top + 18, 12, WARN, b.chrome.message, w);
            top += ROW;
        }
        let space = b.space();
        match panel {
            Panel::Manage => {
                if b.store.spaces.len() < SPACES {
                    self.link(Area { x, y: top, w: 64, h: ROW }, "+ New", Control::Add);
                }
                self.link(Area { x: x + 68, y: top, w: 80, h: ROW }, "Rename", Control::Rename);
                top += ROW + 8;
                self.limit = (top + b.store.spaces.len() as i32 * ROW - self.bottom()).max(0);
                let mut y = top - self.scroll.min(self.limit);
                for s in &b.store.spaces {
                    if y >= top && y + ROW <= self.bottom() {
                        if s.id == space.id {
                            self.c.dot(x + 6, y + 14, MINT);
                        }
                        self.link(Area { x: x + 14, y, w: w - 14, h: ROW }, &s.name, Control::Select(s.id.clone()));
                    }
                    y += ROW;
                }
            }
            Panel::Add | Panel::Rename | Panel::Folder => {
                let folder = b.chrome.panel == Panel::Folder;
                let field = Area { x, y: top, w, h: 34 };
                self.c.rounded(x, top, w, 34, 7, MINT);
                self.c.rounded(x + 1, top + 1, w - 2, 32, 6, PANEL);
                self.hit(field, Control::Field);
                self.field(
                    Area { x: x + 10, w: w - 20, ..field },
                    b.chrome.editor.as_ref(),
                    "",
                    if folder { "Absolute folder path" } else { "Space name" },
                    BODY,
                );
                if folder {
                    self.c.text(x, top + 58, BODY, SUB, "Load only code you trust in this Space.", w);
                    self.link(Area { x, y: top + 70, w: 142, h: ROW }, "Load extension", Control::Ext(Ext::Confirm));
                } else {
                    self.link(Area { x, y: top + 44, w: 72, h: ROW }, "Save", Control::Save);
                }
            }
            Panel::Remove(id) => {
                let name = space.extension(id).map(|e| e.name.as_str()).unwrap_or_default();
                self.c.text(x, top + 18, BODY, WHITE, name, w);
                self.c.text(x, top + 40, 12, DIM, id, w);
                self.c.text(x, top + 64, BODY, SUB, "This removes it from this Space.", w);
                self.link(Area { x, y: top + 76, w: 130, h: ROW }, "Remove", Control::Ext(Ext::Confirm));
                self.link(Area { x: x + 136, y: top + 76, w: 76, h: ROW }, "Cancel", Control::Manage);
            }
            Panel::Installed => {
                self.link(Area { x, y: top, w: 106, h: ROW }, "Web Store", Control::Ext(Ext::Store));
                self.link(Area { x: x + 108, y: top, w: 132, h: ROW }, "Load unpacked", Control::Ext(Ext::Folder));
                top += ROW + 10;
                let Some(list) = &space.extensions else { return };
                self.c.text(
                    x + 6,
                    top + 18,
                    BODY,
                    if b.blocking { MINT } else { DIM },
                    if b.blocking { "uBlock Origin Lite · Built in" } else { "uBlock Origin Lite · Off in Settings" },
                    w - 12,
                );
                top += ROW + 8;
                let step = 84;
                let count = ((self.bottom() - top) / step).max(1);
                self.limit = (list.len() as i32 - count).max(0) * step;
                let mut y = top;
                for e in list.iter().skip((self.scroll.min(self.limit) / step) as usize).take(count as usize) {
                    if y >= top && y + step <= self.bottom() {
                        self.extension_name(x, y, w - 40, e);
                        let pending = space.installing.get(&e.id);
                        if pending.is_none() {
                            self.toggle(x + w - 36, y, e);
                        }
                        let source = if e.store { "Web Store · manual updates" } else { "Local" };
                        let mut meta = format!("{} · {}", e.version, source);
                        let mut remaining = w - 28 - self.c.measure(12, &meta);
                        for (i, permission) in e.permissions.iter().chain(&e.hosts).enumerate() {
                            let separator = if i == 0 { " · " } else { ", " };
                            let width = self.c.measure(12, separator) + self.c.measure(12, permission);
                            if width > remaining {
                                if i != 0 && remaining > 0 {
                                    meta.push('…');
                                }
                                break;
                            }
                            meta.push_str(separator);
                            meta.push_str(permission);
                            remaining -= width;
                        }
                        self.c.text(x + 7, y + 43, 12, DIM, &meta, w - 12);
                        if e.enabled && e.options {
                            self.link(
                                Area { x, y: y + 50, w: 86, h: ROW },
                                "Options",
                                Control::Ext(Ext::Options(e.id.clone())),
                            );
                        }
                        if let Some(phase) = pending {
                            self.c.text(x + w - 97, y + 69, BODY, MINT, phase.label(), 95);
                        } else {
                            if e.store && crate::engine::WEB_STORE_INSTALLS {
                                let button = Area { x: x + w - 158, y: y + 50, w: 78, h: ROW };
                                if space.updated.as_deref() == Some(&e.id) {
                                    self.c.text(button.x + 7, y + 69, BODY, MINT, "Updated", button.w - 8);
                                } else {
                                    self.link(button, "Update", Control::Ext(Ext::Update(e.id.clone())));
                                }
                            }
                            self.link(
                                Area { x: x + w - 78, y: y + 50, w: 78, h: ROW },
                                "Remove",
                                Control::Ext(Ext::Remove(e.id.clone())),
                            );
                        }
                        self.c.rect(x, y + step - 1, w, 1, EDGE);
                    }
                    y += step;
                }
            }
            _ => {}
        }
    }
}
