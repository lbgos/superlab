use super::{
    Action, Area, Bots, Duration, Effect, Instant, Message,
    draw::label,
    media::{MAX_BYTES, Media, Preview},
};
use crate::{paint::*, settings::config::origin};
use serde_json::{Value, json};
use tiny_skia::{FilterQuality, Paint, Pattern, Pixmap, Rect, SpreadMode, Transform};

const HEIGHT: i32 = 208;
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

#[derive(Clone)]
pub(super) enum Input {
    Zoom(String),
    Close,
    Browser(String),
    Save(String),
    Cancel(String),
}

pub(super) struct Save {
    started: Instant,
    key: String,
    path: String,
    owner: Option<std::sync::Arc<()>>,
    status: String,
    failed: bool,
}

impl Bots {
    pub(super) fn save_click(&mut self, key: String) -> Vec<Effect> {
        if self.transcript.media.save.as_ref().is_some_and(|s| s.owner.is_some() || s.key == key && s.just_started()) {
            return vec![];
        }
        let Some(chat) = self.conversation() else { return vec![] };
        let Some(item) = chat.chat.messages.iter().find(|m| m.reference.as_ref() == Some(&key)) else { return vec![] };
        let mut name = item.name.clone().unwrap_or_else(|| "download".into());
        if item.kind == "html_render" && item.mime.as_deref() == Some("text/html") && !name.ends_with(".html") {
            name.push_str(".html");
        }
        let owner = std::sync::Arc::new(());
        let path = Bots::tagged("/api/bots/native/media");
        let request = crate::ui::Download {
            path: path.clone(),
            body: json!({"bot":chat.chat.bot,"ref":key,"save":true}),
            name,
            owner: std::sync::Arc::downgrade(&owner),
        };
        self.transcript.media.save = Some(Save {
            started: Instant::now(),
            key,
            path,
            owner: Some(owner),
            status: "Saving…".into(),
            failed: false,
        });
        vec![Effect::SaveDownload(request), Effect::Redraw]
    }
}

impl Save {
    fn just_started(&self) -> bool {
        self.started.elapsed() < DOUBLE_CLICK
    }

    pub fn update(&mut self, path: &str, status: u16, body: &Value) -> bool {
        if self.path != path || self.owner.is_none() {
            return false;
        }
        if status == 102 {
            let n = body.as_u64().unwrap_or_default();
            if n != 0 {
                self.status = format!("Saving {}", bytes(n));
            }
        } else {
            self.owner = None;
            if status == 200
                && let Some(name) = body.as_str().and_then(|s| std::path::Path::new(s).file_name())
            {
                self.status = format!("Saved to Downloads/{}", name.to_string_lossy());
            } else {
                self.status = "Save failed".into();
                self.failed = true;
            }
        }
        true
    }
}

fn save_button(
    c: &mut Canvas,
    row: Area,
    right: i32,
    mid: i32,
    media: &Media,
    key: &str,
    hits: &mut Vec<(Area, Action)>,
) -> i32 {
    let active = media.save.as_ref().filter(|s| s.owner.is_some());
    if active.is_some_and(|s| s.key != key) {
        return right;
    }
    let (text, action) =
        if active.is_some() { ("Cancel", Input::Cancel(key.into())) } else { ("Save", Input::Save(key.into())) };
    let w = c.measure(12, text) + 20;
    let x = right - w;
    c.text(x + 10, mid + 5, 12, MINT, text, w);
    hits.push((Area { x, w, ..row }, Action::Media(action)));
    x
}

#[derive(Default)]
pub(super) struct Browser {
    pending: Option<String>,
    unavailable: bool,
}

fn external(base: &str, path: &str) -> Option<Effect> {
    let base = origin(base)?;
    let url = url::Url::parse(&format!("{base}{path}")).ok()?;
    if !path.starts_with("/api/assets/") || url.path() != path || url.path_segments()?.count() != 4 {
        return None;
    }
    Some(Effect::External(url.into()))
}

impl Browser {
    pub fn update(&mut self, path: &str, status: u16, body: Value) -> Vec<Effect> {
        if self.pending.as_deref() != Some(path) {
            return vec![];
        }
        self.pending = None;
        if status == 200
            && body["v"] == 1
            && let (Some(base), Some(relative)) = (body["ui"].as_str(), body["relativeUrl"].as_str())
            && let Some(open) = external(base, relative)
        {
            return vec![open];
        }
        self.unavailable = true;
        vec![Effect::Redraw]
    }
}

pub(super) fn input(media: &mut Media, bot: &str, event: Input) -> Vec<Effect> {
    match event {
        Input::Zoom(key) if media.image(&key).is_some() => media.viewer = Some(key),
        Input::Close => media.viewer = None,
        Input::Cancel(key)
            if media.save.as_ref().is_some_and(|s| s.key == key && s.owner.is_some() && !s.just_started()) =>
        {
            media.save = None
        }
        Input::Browser(key) if media.browser.pending.is_none() => {
            let path = Bots::tagged("/api/bots/native/media");
            let body = json!({"bot":bot,"ref":key,"browser":true});
            media.browser.pending = Some(path.clone());
            media.browser.unavailable = false;
            return vec![Effect::Post(path, body), Effect::Redraw];
        }
        _ => (),
    }
    vec![Effect::Redraw]
}

fn inline(m: &Message) -> Option<&str> {
    if m.size.is_some_and(|n| n > MAX_BYTES as u64)
        || !(m.kind == "image" || m.kind == "html_render" && m.mime.as_deref() == Some("image/png"))
        || !matches!(
            m.mime.as_deref(),
            None | Some("image/png" | "image/jpeg" | "image/gif" | "image/webp" | "application/octet-stream")
        )
    {
        return None;
    }
    m.reference.as_deref().filter(|r| !r.is_empty())
}

pub(super) fn height(m: &Message) -> i32 {
    if inline(m).is_some() { HEIGHT + ROW } else { ROW }
}

pub(super) fn failed(m: &Message, media: &Media) -> bool {
    match inline(m) {
        Some(key) => media.failed(key),
        None => m.kind == "image",
    }
}

fn bytes(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1 << 20 {
        format!("{:.0} KiB", n as f64 / 1024.)
    } else {
        format!("{:.1} MiB", n as f64 / 1048576.)
    }
}

fn clipped(a: Area, view: Area) -> Option<Area> {
    let y = a.y.max(view.y);
    let h = (a.y + a.h).min(view.y + view.h) - y;
    (a.w > 0 && h > 0).then_some(Area { y, h, ..a })
}

fn picture(c: &mut Canvas, view: Area, area: Area, image: &Pixmap, center: bool) -> Option<Area> {
    let scale = (area.w as f32 / image.width() as f32).min(area.h as f32 / image.height() as f32);
    let w = ((image.width() as f32 * scale).round() as i32).max(1);
    let h = ((image.height() as f32 * scale).round() as i32).max(1);
    let x = if center { area.x + (area.w - w) / 2 } else { area.x };
    let y = area.y + (area.h - h) / 2;
    let hit = clipped(Area { x, y, w, h }, view)?;
    // Canvas' text clip is private. Clip the destination without changing the pattern origin.
    let px = |n: i32| (n as f32 * c.scale).round();
    let rect = Rect::from_ltrb(px(x), px(hit.y), px(x + w), px(hit.y + hit.h))?;
    let transform = Transform::from_scale(scale * c.scale, scale * c.scale).post_translate(px(x), px(y));
    let paint = Paint {
        shader: Pattern::new(image.as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, 1., transform),
        anti_alias: false,
        ..Default::default()
    };
    c.frame.fill_rect(rect, &paint, Transform::identity(), None);
    Some(hit)
}

pub(super) fn draw(
    c: &mut Canvas,
    view: Area,
    top: i32,
    m: &Message,
    index: usize,
    media: &mut Media,
    hits: &mut Vec<(Area, Action)>,
) {
    let x = view.x;
    let mut row = Area { y: top, h: ROW, ..view };
    c.set_clip(Some(view));
    let mut unavailable = failed(m, media);
    if !unavailable && let Some(key) = inline(m) {
        let area = Area { y: top, h: HEIGHT, ..view };
        row.y += HEIGHT;
        if clipped(area, view).is_some() {
            match media.visit(key) {
                Preview::Ready(image) => {
                    if let Some(hit) = picture(c, view, area, image, false) {
                        hits.push((hit, Action::Media(Input::Zoom(key.into()))));
                    }
                }
                Preview::Unavailable => {
                    unavailable = true;
                    row.y = top;
                }
                Preview::Loading => {
                    let mid = top + HEIGHT / 2;
                    c.icon(Icon::Grid, x + 8, mid, 15, DIM);
                    c.text(x + 22, mid + 5, BODY, DIM, "Loading image…", view.w - 22);
                }
            }
        }
    }
    if let Some(hit) = clipped(row, view) {
        c.control(hit, 4);
        if let Some(key) = &m.reference {
            hits.push((hit, Action::Media(Input::Browser(key.clone()))));
        }
        let mid = row.y + ROW / 2;
        let (icon, fallback) = match m.kind.as_str() {
            _ if unavailable => (Icon::Grid, "Image unavailable"),
            "image" => (Icon::Grid, "Image"),
            "html_render" => (Icon::Code, "Preview"),
            _ => (Icon::Document, "File"),
        };
        c.icon(icon, x + 8, mid, 14, DIM);
        let failed_name;
        let name = match m.name.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(name) if unavailable => {
                failed_name = format!("{name} · unavailable");
                &failed_name
            }
            Some(name) => name,
            None => fallback,
        };
        let size = m.size.map(bytes).unwrap_or_default();
        let action = if media.browser.unavailable {
            "Browser unavailable"
        } else if media.browser.pending.is_some() {
            "Opening…"
        } else if m.kind == "file" {
            "Open"
        } else {
            "Browser"
        };
        let action = if view.w < 360 { "" } else { action };
        let mut end = x + view.w - 4;
        if m.message_id.is_some() {
            let more = super::roster::ellipsis(c, hit, end, mid);
            hits.push((more, Action::Message(index)));
            end = more.x - 4;
        }
        let link = end - 19 - c.measure(12, action);
        let column = m.reference.as_deref().map_or(link, |key| save_button(c, hit, link - 6, mid, media, key, hits));
        let save = media.save.as_ref().filter(|s| Some(&s.key) == m.reference.as_ref());
        let info = column - c.measure(12, &size) - 6;
        if let Some(s) = save {
            label(c, x + 22, mid + 5, BODY, if s.failed { WARN } else { SUB }, &s.status, column - x - 26);
        } else {
            label(c, x + 22, mid + 5, BODY, SUB, name, info - x - 34);
            c.text(info, mid + 5, 12, DIM, &size, column - info);
        }
        c.text(link, mid + 5, 12, MINT, action, end - link);
        c.icon(Icon::External, end - 6, mid, 13, MINT);
    }
    c.set_clip(None);
}

pub(super) fn lightbox(c: &mut Canvas, media: &Media, hits: &mut Vec<(Area, Action)>) {
    let Some(key) = media.viewer.as_deref() else { return };
    let Some(image) = media.image(key) else { return };
    hits.clear();
    let popup = crate::popup::Popup::new(c, c.width() - 32, c.height());
    popup.draw(c, "Bots", "Image", 0, 112);
    hits.push((Area { x: 0, y: 0, w: c.width(), h: c.height() }, Action::Media(Input::Close)));
    let area = popup.body;
    let close = popup.close;
    let left = save_button(c, close, close.x - 5, close.y + 16, media, key, hits);
    if let Some(s) = media.save.as_ref().filter(|s| s.key == key) {
        label(c, area.x + 140, close.y + 21, BODY, if s.failed { WARN } else { SUB }, &s.status, left - area.x - 148);
    }
    let bounds = Area { x: area.x + 16, y: area.y + 12, w: area.w - 32, h: area.h - 16 };
    picture(c, area, bounds, image, true);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn refused_preview_releases_the_reserved_height_in_the_cached_timeline() {
        use crate::bots::{Conversation, Transcript};
        let mut chat = Conversation::default();
        chat.messages.push(Message {
            id: "picture".into(),
            kind: "image".into(),
            reference: Some("opaque".into()),
            ..Message::default()
        });
        chat.messages.push(Message {
            id: "notes".into(),
            kind: "file".into(),
            reference: Some("notes".into()),
            ..Message::default()
        });
        let mut log = Transcript::default();
        let mut canvas = Canvas::new();
        let view = Area { x: 0, y: 0, w: 420, h: 180 };
        canvas.start(420, 180, 1.);
        let mut paint = |log: &mut Transcript| {
            let mut hits = vec![];
            log.media.begin();
            log.paint(&mut canvas, view, &chat, &[], (None, &Default::default()), &mut hits);
            log.media.finish();
            hits
        };
        log.media.live();
        paint(&mut log);
        assert!(log.scroll.max > 0);
        let Some(Effect::Post(path, _)) = log.media.poll("main") else { panic!() };
        log.media.update(&path, 403, Value::Null);
        let hits = paint(&mut log);
        assert_eq!(log.scroll.max, 0);
        assert_eq!(hits.len(), 4);
        assert!(matches!(&hits[1].1, Action::Media(Input::Save(k)) if k=="opaque"));
        assert!(matches!(&hits[3].1, Action::Media(Input::Save(k)) if k=="notes"));
        let hits: Vec<_> = hits.into_iter().filter(|(_, a)| matches!(a, Action::Media(Input::Browser(_)))).collect();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].0.h, ROW);
        assert_eq!(hits[1].0.y - hits[0].0.y, ROW);
        assert!(log.media.deadline().is_none());
    }

    #[test]
    fn save_needs_a_click_and_drops_the_transfer_on_cancel_or_chat_change() {
        use crate::bots::{Conversation, Loaded};
        use crate::ui::Screen;
        let mut bots = Bots { active: Some("main".into()), ..Bots::default() };
        let mut chat = Conversation { bot: "main".into(), ..Conversation::default() };
        chat.messages.push(Message {
            kind: "file".into(),
            name: Some("a.txt".into()),
            reference: Some("selected".into()),
            ..Message::default()
        });
        bots.cache.push_front(Loaded { chat, at: 0 });
        let hit = Area { x: 0, y: 0, w: 50, h: 28 };
        let action = Action::Media(Input::Save("selected".into()));
        assert!(!bots.act(action.clone()).iter().any(|e| matches!(e, Effect::SaveDownload(_))));
        bots.hits.push((hit, action));
        let first = bots.click(4, 4);
        let Effect::SaveDownload(request) = &first[0] else { panic!() };
        assert_eq!(request.body, json!({"bot":"main","ref":"selected","save":true}));
        assert!(bots.click(4, 4).is_empty());
        bots.hits.push((hit, Action::Media(Input::Cancel("selected".into()))));
        bots.click(4, 4);
        assert_eq!(request.owner.strong_count(), 1);
        bots.transcript.media.save.as_mut().unwrap().started -= DOUBLE_CLICK;
        bots.act(Action::Media(Input::Cancel("selected".into())));
        assert_eq!(request.owner.strong_count(), 0);
        bots.hits.push((hit, Action::Media(Input::Save("selected".into()))));
        let second = bots.click(4, 4);
        let Effect::SaveDownload(next) = &second[0] else { panic!() };
        bots.update(&request.path, 200, json!("/Downloads/a.txt"));
        assert_eq!(next.owner.strong_count(), 1);
        bots.update(&next.path, 200, json!("/Downloads/a.txt"));
        assert!(bots.click(4, 4).is_empty());
        bots.transcript.media.save.as_mut().unwrap().started -= DOUBLE_CLICK;
        let third = bots.click(4, 4);
        let Effect::SaveDownload(last) = &third[0] else { panic!() };
        bots.transcript.reset_media();
        assert_eq!(last.owner.strong_count(), 0);
    }

    #[test]
    fn browser_requests_the_selected_asset_and_preserves_the_signed_path() {
        let mut m = Message {
            kind: "html_render".into(),
            reference: Some("opaque".into()),
            mime: Some("text/html".into()),
            ..Message::default()
        };
        assert_eq!(height(&m), ROW);
        m.mime = Some("image/png".into());
        assert_eq!(inline(&m), Some("opaque"));
        m.size = Some(MAX_BYTES as u64 + 1);
        assert_eq!(height(&m), ROW);
        let mut media = Media::default();
        let effects = input(&mut media, "work:1", Input::Browser(m.reference.unwrap()));
        let Effect::Post(path, request) = &effects[0] else { panic!() };
        assert!(path.starts_with("/api/bots/native/media?"));
        assert_eq!(request, &json!({"bot":"work:1","ref":"opaque","browser":true}));
        let body = json!({"v":1,"ui":"https://bots.example","relativeUrl":"/api/assets/a.b/My%20chart.html"});
        assert!(media.browser.update("old", 200, body.clone()).is_empty());
        let effects = media.browser.update(path, 200, body);
        assert!(
            matches!(&effects[..], [Effect::External(url)] if url=="https://bots.example/api/assets/a.b/My%20chart.html")
        );
        assert!(external("file:///etc", "/api/assets/a.b/x").is_none());
        assert!(external("https://bots.example", "/api/assets/a.b/%2e%2e").is_none());
    }
}
