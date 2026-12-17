use super::*;
use crate::paint::*;
use crate::shell::{chrome::head, header};

pub(crate) fn magnifier(c: &mut Canvas, x: i32, y: i32) {
    c.icon(Icon::Search, x + 7, y + 7, 16, DIM);
}

fn button(c: &mut Canvas, hits: &mut Vec<(Area, Action)>, a: Area, label: &str, ink: u32, action: Action) {
    let bg = if ink == BG { MINT } else { EDGE };
    c.rounded(a.x, a.y, a.w, a.h, 5, bg);
    c.control(a, 5);
    c.text(a.x + (a.w - c.measure(13, label)) / 2, a.y + a.h / 2 + 5, 13, ink, label, a.w);
    hits.push((a, action));
}

fn pane(c: &mut Canvas, a: Area, title: &str, position: Option<(usize, usize)>) -> Area {
    let Area { x, y, w, h } = a;
    let source = position.is_some();
    let compact = c.width() <= 1725;
    let bar = if h < 220 { 26 } else { 38 };
    let pad = if compact { 18 } else { 24 };
    if source {
        c.rect(x, y, w, h, 0x101215);
    }
    c.icon(if source { Icon::Code } else { Icon::Eye }, x + pad + 8, y + bar / 2, 16, SUB);
    c.text(x + pad + 24, baseline(y, bar, 12), 12, SUB, title, w - pad - 24);
    if let Some((line, col)) = position {
        let status = format!("Ln {line}, Col {col}");
        let sw = c.measure(12, &status);
        if w > 2 * pad + 130 + sw {
            c.text(x + w - pad - sw, baseline(y, bar, 12), 12, DIM, &status, sw);
        }
    }
    c.rect(x, y + bar - 1, w, 1, mix(BG, WHITE, 0.08));
    let top = bar
        + if h < 260 {
            8
        } else if compact {
            20
        } else {
            27
        };
    let (left, right) = match (source, compact) {
        (true, true) => (46, 15),
        (true, false) => ((w * 7 / 100).max(62), w * 3 / 100),
        (false, true) => (23, 23),
        (false, false) => (w * 6 / 100, w * 6 / 100),
    };
    let space = w - left - right;
    Area { x: x + left + (space - 804).max(0) / 2, y: y + top, w: space.min(804), h: h - top - 8 }
}

pub(crate) fn age(t: u64) -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs().saturating_sub(t);
    match secs {
        0..60 => "now".into(),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

impl Notes {
    fn draw_list(&mut self, c: &mut Canvas, a: Area) {
        self.list_area = Some(a);
        let Area { x, y, w, h } = a;
        let bar = head(c.height());
        c.rect(x, y, w - 1, h, mix(BG, PANEL, 0.52));
        c.rect(x, y + bar - 1, w, 1, EDGE);
        let left = x + if x == 0 { 40 } else { 16 };
        let end = c.styled_text(left, baseline(y, bar, 19), (19, TextStyle::Display), WHITE, "Notes", 80);
        let new = Area { x: x + w - 87, y: y + bar / 2 - 14, w: 70, h: 28 };
        let count = if self.cached { header::age(self.received) } else { self.entries.len().to_string() };
        c.text(end + 10, baseline(y, bar, 12), 12, if self.cached { WARN } else { DIM }, &count, new.x - end - 14);
        c.rounded(new.x, new.y, new.w, new.h, 6, mix(BG, WHITE, 0.08));
        c.outline(new, 6, mix(BG, WHITE, 0.14));
        c.control(new, 6);
        c.icon(Icon::Plus, new.x + 18, new.y + 14, 14, SUB);
        c.text(new.x + 31, baseline(new.y, new.h, 12), 12, WHITE, "New", 34);
        self.hits.push((new, Action::New));
        let pad = if w < 280 { 11 } else { 14 };
        let field = Area { x: x + pad, y: y + bar + 12, w: w - 2 * pad, h: 32 };
        c.rounded(field.x, field.y, field.w, field.h, 7, mix(BG, WHITE, 0.085));
        if self.focus == Focus::Search {
            c.outline(field, 7, MINT);
        }
        c.control(field, 7);
        magnifier(c, field.x + 10, field.y + 9);
        self.search.field(
            c,
            Area { x: field.x + 35, w: field.w - 42, ..field },
            BODY,
            self.focus == Focus::Search,
            "Search notes",
        );
        self.hits.push((field, Action::Search));
        self.draw_rows(c, Area { x, y: y + bar + 56, w, h: h - bar - 56 });
        c.rect(x + w - 1, y, 1, h, EDGE);
    }

    fn toolbar(&mut self, c: &mut Canvas, a: Area, phone: bool) {
        let Area { x, y, w, .. } = a;
        let bar = header::strip(c, a);
        let mid = y + bar / 2;
        let left = x + if x == 0 {
            40
        } else if c.width() <= 1500 {
            18
        } else {
            24
        };
        if phone {
            let hit = Area { x: left - 4, y: mid - 17, w: 60, h: 34 };
            if self.doc.as_ref().is_none_or(|d| d.saving.is_none()) {
                self.hits.push((hit, Action::Close));
                c.control(hit, 5);
            }
            c.icon(Icon::Left, left + 4, mid, 16, MINT);
            c.text(left + 14, baseline(y, bar, BODY), BODY, MINT, "Notes", 44);
        }
        let Some(d) = &self.doc else { return };
        let mut right = x + w
            - if phone {
                8
            } else if c.width() <= 1500 {
                18
            } else {
                24
            };
        if !self.cached && d.can_save() {
            right -= 52;
            button(c, &mut self.hits, Area { x: right, y: mid - 14, w: 52, h: 28 }, "Save", BG, Action::Save);
            right -= 10;
        }
        let status = if d.saving.is_some() {
            "Saving…"
        } else if d.dirty() {
            "Unsaved"
        } else if self.mode != Mode::Read && d.lock.is_empty() {
            "Saved"
        } else {
            ""
        };
        let sw = c.measure(12, status);
        if !status.is_empty() && right - left > sw + 330 {
            right -= sw;
            c.text(right, baseline(y, bar, 12), 12, DIM, status, sw);
            c.circle(right - 12, mid, 3., if d.dirty() { WARN } else { MINT });
            right -= 28;
        }
        let show_icons = w >= 520;
        let step = if show_icons { 70 } else { 46 };
        right -= 3 * step + 4;
        c.rounded(right, mid - 15, step * 3 + 4, 30, 7, mix(BG, WHITE, 0.08));
        for (i, (mode, label, icon)) in
            [(Mode::Read, "Read", Icon::Eye), (Mode::Edit, "Edit", Icon::Pencil), (Mode::Split, "Split", Icon::Sidebar)]
                .into_iter()
                .enumerate()
        {
            let hit = Area { x: right + 2 + i as i32 * step, y: mid - 13, w: step, h: 26 };
            let active = self.mode == mode;
            if active {
                c.rounded(hit.x, hit.y, hit.w, hit.h, 5, mix(PANEL, WHITE, 0.16));
            }
            let ink = if active { WHITE } else { SUB };
            c.control(hit, 5);
            let mut pen = hit.x + (step - c.measure(12, label) - if show_icons { 20 } else { 0 }) / 2;
            if show_icons {
                c.icon(icon, pen + 7, mid, 14, ink);
                pen += 20;
            }
            c.text(pen, baseline(y, bar, 12), 12, ink, label, step);
            self.hits.push((hit, Action::Layout(mode)));
        }
        if !phone && right - left > 80 {
            let base = baseline(y, bar, 14);
            let mut pen = left;
            let mut file = d.path.as_str();
            if let Some((folder, name)) = d.path.rsplit_once('/')
                && right - left > 190
            {
                c.icon(Icon::Folder, left + 8, mid, 16, DIM);
                pen = super::list::label(
                    c,
                    left + 28,
                    base,
                    folder,
                    ((right - left - 60) / 2).min(460),
                    (14, TextStyle::Normal),
                    SUB,
                ) + 12;
                pen = c.text(pen, base, 14, DIM, "/", 12) + 12;
                file = name;
            }
            super::list::label(c, pen, base, file, right - pen - 14, (14, TextStyle::Strong), WHITE);
        }
    }

    fn draw_document(&mut self, c: &mut Canvas, a: Area) {
        let Area { x, y, w, h } = a;
        let pad = if w < 400 { 12 } else { 20 };
        let Some(d) = &mut self.doc else {
            let msg = if self.loading.is_some() {
                "Loading…"
            } else if !self.open_error.is_empty() {
                &self.open_error
            } else if !self.entries.is_empty() {
                "No note selected."
            } else {
                ""
            };
            c.text(x + pad, y + 26, BODY, DIM, msg, w - 2 * pad);
            return;
        };
        let mut top = y;
        if let Some(conflict) = &d.conflict {
            let msg = if !d.error.is_empty() {
                &d.error
            } else if self.loading.is_some() {
                "Loading server version…"
            } else if !conflict.exists {
                "Deleted on server. Saving blocked."
            } else if d.revision.is_none() {
                "Path already exists. Saving blocked."
            } else {
                "Changed on server. Saving blocked."
            };
            c.text(x + pad, top + 23, 14, WARN, msg, w - pad * 2);
            let mut bx = x + pad;
            for (label, action) in [
                ("Copy draft", Action::Copy),
                (if conflict.show { "Hide server" } else { "Compare" }, Action::Compare),
                ("Load server", Action::Reload),
            ] {
                if self.loading.is_some() && !matches!(action, Action::Copy) {
                    break;
                }
                let width = c.measure(BODY, label) + 18;
                if bx + width > x + w - pad {
                    bx = x + pad;
                    top += 36
                }
                button(
                    c,
                    &mut self.hits,
                    Area { x: bx, y: top + 34, w: width, h: 30 },
                    label,
                    if matches!(action, Action::Reload) { WARN } else { WHITE },
                    action,
                );
                if !conflict.exists {
                    break;
                }
                bx += width + 6;
            }
            top += 74;
        } else {
            let msg = if !d.lock.is_empty() {
                d.lock.to_owned()
            } else if !d.error.is_empty() {
                format!("Save failed: {}", d.error)
            } else if !d.warning.is_empty() {
                format!("Saved to disk. Commit failed: {}", d.warning)
            } else {
                String::new()
            };
            if !msg.is_empty() {
                c.text(x + pad, top + 24, 13, WARN, &msg, w - 2 * pad);
                top += 34;
            }
        }
        let mut preview_area = Area { x, y: top, w, h: y + h - top };
        let compare = d.conflict.as_ref().is_some_and(|c| c.show);
        if self.mode != Mode::Read {
            let mut body = preview_area;
            if self.mode == Mode::Split || compare {
                if w < 600 {
                    body.h /= 2;
                    preview_area.y += body.h;
                    preview_area.h -= body.h;
                    c.rect(x, preview_area.y, w, 1, EDGE);
                } else {
                    body.w /= 2;
                    preview_area.x += body.w;
                    preview_area.w -= body.w;
                    c.rect(preview_area.x, top, 1, preview_area.h, EDGE);
                }
            }
            self.body_area = Some(body);
            let feedback = c.target(body);
            c.wash(Area { w: 4, ..body }, 0, feedback);
            self.hits.push((body, Action::Body));
            let viewport = pane(c, body, "Markdown", Some(d.body.location()));
            d.body.source(c, viewport, self.focus == Focus::Body, d.position, &mut self.hits, false);
            if self.mode == Mode::Edit {
                d.position = None;
            }
        }
        if compare {
            if let Some(remote) = d.conflict.as_mut().and_then(|c| c.remote.as_mut()) {
                let viewport = pane(c, preview_area, "Server version", Some(remote.location()));
                remote.source(c, viewport, false, None, &mut self.hits, true);
            }
        } else if self.mode != Mode::Edit {
            let viewport = pane(c, preview_area, "Preview", None);
            self.preview_height = viewport.h;
            if viewport.w < 40 || viewport.h <= 0 {
                return;
            }
            if d.preview.as_ref().is_none_or(|layout| !layout.fits(c, viewport.w)) {
                d.preview = Some(preview::Layout::new(c, &d.body.text, viewport.w, &|link| d.link(link)));
            }
            let layout = d.preview.as_ref().unwrap();
            if let Some(position) = d.position.take() {
                self.preview_scroll = layout.scroll_at(position);
            }
            let mut height = layout.height();
            if height == 0 {
                c.text(viewport.x, viewport.y + 16, BODY, DIM, "Empty note.", viewport.w);
                height = ROW;
            }
            let max = (height + 8 - viewport.h).max(0);
            self.preview_scroll = self.preview_scroll.clamp(0, max);
            layout.draw(c, viewport, self.preview_scroll, &mut self.hits, Action::Link, Action::Pan);
            editor::scrollbar(c, Area { w: viewport.w + 8, ..viewport }, self.preview_scroll, max);
        }
    }

    pub(super) fn render(&mut self, c: &mut Canvas, a: Area) {
        self.hits.clear();
        self.list_area = None;
        self.body_area = None;
        c.rect(a.x, a.y, a.w, a.h, BG);
        let phone = a.w < 680 || self.mode == Mode::Split && a.w < 1000;
        let list = if phone {
            a.w
        } else if c.width() <= 1725 {
            245
        } else {
            316
        };
        let open = self.doc.is_some() || self.loading.is_some() || !self.open_error.is_empty();
        if !phone || !open {
            self.draw_list(c, Area { w: list, ..a });
        }
        if !phone || open {
            let offset = if phone { 0 } else { list };
            let document = Area { x: a.x + offset, w: a.w - offset, ..a };
            self.toolbar(c, document, phone);
            let bar = head(c.height());
            self.draw_document(c, Area { y: a.y + bar, h: a.h - bar, ..document });
        }
        if self.popup_open() {
            self.dialog(c);
        }
    }

    fn dialog(&mut self, c: &mut Canvas) {
        self.hits.clear();
        let popup = crate::popup::Popup::dialog(c, if self.confirm.is_some() { 78 } else { 132 });
        let Area { x, y, w, .. } = popup.body;
        let label = if let Some(next) = &self.confirm {
            let reload = matches!(next, Action::Reload);
            popup.draw(
                c,
                "Notes",
                if reload { "Replace draft with server version?" } else { "Discard unsaved changes?" },
                0,
                0,
            );
            c.text(x + 21, y + 40, 14, SUB, "Your local edits will be lost.", w - 42);
            "Discard"
        } else {
            popup.draw(c, "Notes", "New note", 0, 0);
            c.styled_text(x + 21, y + 34, (14, TextStyle::Strong), WHITE, "Note path", w - 42);
            let field = Area { x: x + 21, y: y + 49, w: w - 42, h: 36 };
            c.rounded(field.x, field.y, field.w, field.h, 7, crate::popup::control());
            c.outline(field, 7, if self.invalid { WARN } else { MINT });
            c.icon(Icon::Document, field.x + 18, field.y + 18, 16, SUB);
            c.control(field, 7);
            self.name.as_mut().unwrap().field(
                c,
                Area { x: field.x + 35, w: field.w - 44, ..field },
                14,
                true,
                "folder/note.md",
            );
            self.hits.push((field, Action::Name));
            let hint = if self.invalid {
                "Use a relative path like folder/note.md"
            } else {
                "Use a relative path to create the note in a folder."
            };
            c.text(x + 21, y + 105, 12, if self.invalid { WARN } else { SUB }, hint, w - 42);
            "Create note"
        };
        let [cancel, ok] = popup.footer(c, label);
        self.hits.extend(popup.dismiss().map(|r| (r, Action::Cancel)));
        self.hits.push((cancel, Action::Cancel));
        self.hits.push((ok, if self.confirm.is_some() { Action::Confirm } else { Action::Create }));
    }
}
