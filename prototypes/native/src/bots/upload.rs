use super::{Action, Area, Bots, Effect, Focus, Value, json, label};
use crate::{
    paint::*,
    shell::SelectedFile,
    ui::{Screen, Upload},
};
use std::sync::Arc;

const MIB: u64 = 1 << 20;
const CHUNK: u64 = Upload::CHUNK_BYTES as u64;
const API: &str = "/api/bots/native/upload";

#[derive(Clone)]
pub(in crate::bots) enum Attachment {
    Pick,
    Remove(usize),
    Show(usize),
}

#[derive(Default)]
pub(super) struct Files {
    entries: Vec<Entry>,
    first: usize,
    pub(super) queued: bool,
    pub(super) error: Option<&'static str>,
}

struct Entry {
    name: String,
    size: u64,
    mime: &'static str,
    state: State,
}

enum State {
    Uploading { file: Arc<SelectedFile>, path: String, offset: u64 },
    Ready(String),
    Failed,
}

fn mime(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("txt") => "text/plain",
        Some("md") => "text/markdown",
        Some("csv") => "text/csv",
        Some("json") => "application/json",
        Some("pdf") => "application/pdf",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

impl Entry {
    fn image(&self) -> bool {
        self.mime.starts_with("image/") && self.size <= 10 * MIB
    }

    fn metadata(&self) -> Value {
        json!({"type": if self.image() { "image" } else { "file" },
            "name":self.name,"sizeBytes":self.size,"mimeType":self.mime})
    }

    fn start(&mut self, bot: &str, file: Arc<SelectedFile>, offset: u64, token: Option<&str>) -> Effect {
        let mut body = self.metadata();
        body["bot"] = bot.into();
        body["offset"] = offset.into();
        if self.size > CHUNK {
            body["chunkBytes"] = CHUNK.into();
        }
        if let Some(token) = token {
            body["upload"] = token.into();
        }
        let path = Bots::tagged(API);
        let len = (self.size - offset).min(CHUNK) as usize;
        let upload = Upload { path: path.clone(), body, file: Arc::downgrade(&file), offset, len };
        self.state = State::Uploading { file, path, offset };
        Effect::Upload(upload)
    }

    fn advance(&mut self, bot: &str, status: u16, body: Value) -> Option<Effect> {
        let State::Uploading { file, offset, .. } = std::mem::replace(&mut self.state, State::Failed) else {
            return None;
        };
        if status != 200 || body["v"] != 1 {
            return None;
        }
        let next = offset + CHUNK;
        if next < self.size {
            let token = body["upload"].as_str().filter(|s| !s.is_empty())?;
            if body["offset"] == next {
                return Some(self.start(bot, file, next, Some(token)));
            }
        } else {
            let attachment = &body["attachment"];
            let id = attachment["id"].as_str().filter(|s| s.starts_with("pending-"))?;
            let mut expected = self.metadata();
            expected["id"] = id.into();
            if attachment == &expected {
                self.state = State::Ready(id.into());
            }
        }
        None
    }
}

impl Files {
    pub(super) fn empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn uploading(&self) -> bool {
        self.entries.iter().any(|e| matches!(e.state, State::Uploading { .. }))
    }

    pub(super) fn failed(&self) -> bool {
        self.entries.iter().any(|e| matches!(e.state, State::Failed))
    }

    pub(super) fn names(&self) -> String {
        self.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>().join(", ")
    }

    pub(super) fn attachments(&self) -> Option<Vec<Value>> {
        self.entries
            .iter()
            .map(|entry| {
                let State::Ready(id) = &entry.state else { return None };
                let mut value = entry.metadata();
                value["id"] = id.as_str().into();
                Some(value)
            })
            .collect()
    }

    fn add(&mut self, bot: &str, selection: Result<Arc<SelectedFile>, &'static str>) -> Result<Effect, &'static str> {
        let file = selection?;
        let size = file.size();
        let name = file.name();
        if name.trim() != name || name.encode_utf16().count() > 255 {
            return Err("Invalid file name");
        }
        if size == 0 {
            return Err("Empty file");
        }
        if size > 300 * MIB {
            return Err("File exceeds 300 MiB");
        }
        if self.entries.len() >= 500 || self.entries.iter().map(|e| e.size).sum::<u64>() + size > 4 << 30 {
            return Err("Attachment limit reached");
        }
        let mut entry = Entry { name: name.into(), size, mime: mime(name), state: State::Failed };
        if entry.image() && self.entries.iter().filter(|e| e.image()).map(|e| e.size).sum::<u64>() + size > 80 * MIB {
            return Err("Images exceed 80 MiB");
        }
        let effect = entry.start(bot, file, 0, None);
        self.first = self.entries.len();
        self.entries.push(entry);
        Ok(effect)
    }
}

impl Bots {
    pub(in crate::bots) fn attachment_target(&self) -> Option<&str> {
        if !self.can_focus() || !self.enabled() || self.draft().is_some_and(|d| d.locked()) {
            return None;
        }
        self.active.as_deref()
    }

    pub(in crate::bots) fn attach(&mut self, selection: Result<Arc<SelectedFile>, &'static str>) -> Vec<Effect> {
        let Some(bot) = self.drop_target().map(str::to_owned) else { return vec![] };
        let mut effects = self.focus(Focus::Compose);
        let draft = self.drafts.entry(bot.clone()).or_default();
        match draft.files.add(&bot, selection) {
            Ok(effect) => {
                draft.edited();
                effects.push(effect);
            }
            Err(error) => draft.files.error = Some(error),
        }
        self.hits.clear();
        effects.push(Effect::Redraw);
        effects
    }

    pub(in crate::bots) fn attachment(&mut self, action: Attachment) -> Option<Effect> {
        if matches!(action, Attachment::Pick) {
            return self.drop_target().map(|_| Effect::PickFile);
        }
        let draft = self.draft_mut()?;
        match action {
            Attachment::Remove(i) if draft.pending.is_none() && i < draft.files.entries.len() => {
                draft.files.entries.remove(i);
                draft.files.queued = false;
                draft.edited();
            }
            Attachment::Show(i) => draft.files.first = i,
            _ => {}
        }
        None
    }

    pub(in crate::bots) fn uploaded(&mut self, path: &str, status: u16, body: Value) -> Vec<Effect> {
        let Some((bot, files, i)) = self.drafts.iter_mut().find_map(|(bot, draft)| {
            let files = &mut draft.files;
            let i = files.entries.iter().position(|e| matches!(&e.state, State::Uploading {path: p,..} if p==path))?;
            Some((bot.clone(), files, i))
        }) else {
            return vec![];
        };
        let mut effects = vec![Effect::Redraw];
        self.hits.clear();
        if let Some(next) = files.entries[i].advance(&bot, status, body) {
            effects.push(next);
        } else if matches!(files.entries[i].state, State::Failed) {
            files.first = i;
            files.queued = false;
        } else if files.queued && !files.uploading() {
            files.queued = false;
            effects.extend(self.send_draft(bot));
        }
        effects
    }

    pub(super) fn paint_files(&mut self, c: &mut Canvas, area: Area, hue: u32) {
        let Some(draft) = self.draft() else { return };
        let files = &draft.files;
        let count = files.entries.len();
        if count == 0 {
            return;
        }
        let n = (area.w / 174).max(1) as usize;
        let paged = count > n;
        let width = ((area.w - if paged { 56 } else { 0 }) / n as i32).min(230);
        let start = files.first.min(count.saturating_sub(n));
        let mut buttons = Vec::new();
        for (i, e) in files.entries.iter().enumerate().skip(start).take(n) {
            let x = area.x + (i - start) as i32 * width;
            let y = area.y;
            let w = width - 5;
            c.rounded(x, y, w, 24, 5, EDGE);
            let (ink, status) = match &e.state {
                State::Uploading { offset, .. } => (hue, format!("{}%", offset * 100 / e.size)),
                State::Ready(_) => (SUB, String::new()),
                State::Failed => (WARN, "Failed".into()),
            };
            let right = x + w - 26 - c.measure(12, &status);
            label(c, x + 7, y + 16, 12, WHITE, &e.name, right - x - 12);
            c.text(right, y + 16, 12, ink, &status, w);
            let close = Area { x: x + w - 24, y, w: 24, h: 24 };
            c.icon(Icon::Close, close.x + 12, y + 12, 15, if draft.pending.is_some() { DIM } else { SUB });
            if draft.pending.is_none() {
                buttons.push((close, Attachment::Remove(i)));
            }
        }
        if paged {
            for (dx, icon, index, enabled) in
                [(56, Icon::Left, start.saturating_sub(n), start > 0), (28, Icon::Right, start + n, start + n < count)]
            {
                let button = Area { x: area.x + area.w - dx, y: area.y, w: 26, h: 24 };
                c.icon(icon, button.x + 13, button.y + 12, 16, if enabled { SUB } else { DIM });
                if enabled {
                    buttons.push((button, Attachment::Show(index)));
                }
            }
        }
        for (area, action) in buttons {
            self.button(c, area, Action::Attachment(action));
        }
    }
}
