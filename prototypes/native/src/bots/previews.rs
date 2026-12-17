use super::{Action, Area, Bots, Effect, Message, Value, cards::post, draw::label};
use crate::paint::*;
use serde_json::json;
use std::{
    collections::VecDeque,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tiny_skia::{FilterQuality, Paint, Pattern, Pixmap, Rect, SpreadMode, Transform};

const HEIGHT: i32 = 68;
const THUMB: i32 = 48;
const MAX_IMAGES: usize = 24;

fn links(m: &Message) -> Vec<&str> {
    let mut links = vec![];
    if m.kind != "text" || m.streaming {
        return links;
    }
    let Some(text) = m.text.as_deref() else { return links };
    for word in text.split(|ch: char| ch.is_whitespace() || "<>()[]\"'`".contains(ch)) {
        let Some(pos) = word.find("http") else { continue };
        let link = word[pos..].trim_end_matches(['.', ',', ';', ':', '!', '?']);
        if link.len() <= 8192
            && (link.starts_with("https://") || link.starts_with("http://"))
            && !links.contains(&link)
            && let Ok(url) = url::Url::parse(link)
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
        {
            links.push(link);
            if links.len() == 2 {
                break;
            }
        }
    }
    links
}

pub(super) fn source(m: &Message) -> Option<String> {
    let url = url::Url::parse(links(m).first()?).ok()?;
    Some(url.host_str()?.to_owned())
}

fn valid_image_url(url: &str) -> bool {
    url.len() <= 8192
        && url.starts_with("https://")
        && !url.contains(['\0', '\r', '\n'])
        && url::Url::parse(url).is_ok()
}

#[derive(Clone)]
pub(super) enum Tap {
    Open(String),
    Retry(String),
}

enum ImageState {
    Ready(Pixmap),
    Failed,
}

#[derive(Default)]
pub(super) struct Previews {
    loaded: VecDeque<(String, Option<String>, Option<String>)>,
    queue: VecDeque<String>,
    request: Option<(String, String)>,
    due: Option<Instant>,
    images: VecDeque<(String, ImageState)>,
    image_queue: VecDeque<String>,
    image_request: Option<(String, String)>,
    image_due: Option<Instant>,
    worker: Option<(String, JoinHandle<Option<Pixmap>>)>,
    worker_due: Option<Instant>,
}

impl Previews {
    pub fn height(m: &Message) -> i32 {
        HEIGHT * links(m).len() as i32
    }

    pub fn deadline(&self) -> Option<Instant> {
        let free = self.request.is_none() && self.image_request.is_none();
        let metadata = self.due.filter(|_| free && !self.queue.is_empty());
        let image = self.image_due.filter(|_| free && self.worker.is_none() && !self.image_queue.is_empty());
        metadata.into_iter().chain(image).chain(self.worker_due).min()
    }

    pub fn poll(&mut self) -> Option<Effect> {
        let now = Instant::now();
        if self.worker_due.is_some_and(|due| due <= now) {
            self.worker_due = None;
            if let Some((url, worker)) = self.worker.take() {
                if !worker.is_finished() {
                    self.worker = Some((url, worker));
                    self.worker_due = Some(now + Duration::from_millis(16));
                    return None;
                }
                let result = worker.join().ok().flatten();
                self.remember_image(url, result);
                return Some(Effect::Redraw);
            }
        }
        if self.request.is_some() || self.image_request.is_some() {
            return None;
        }
        if self.due.is_some_and(|due| due <= now)
            && let Some(url) = self.queue.pop_front()
        {
            let (path, effect) = post("linkPreview", json!({"url":url}));
            self.request = Some((path, url));
            return Some(effect);
        }
        if self.image_due.is_some_and(|due| due <= now)
            && self.worker.is_none()
            && let Some(url) = self.image_queue.pop_front()
        {
            let path = Bots::tagged("/api/bots/native/preview");
            self.image_request = Some((path.clone(), url.clone()));
            return Some(Effect::Post(path, json!({"url":url})));
        }
        None
    }

    pub fn pending(&self, path: &str) -> bool {
        self.request.as_ref().is_some_and(|(p, _)| p == path)
            || self.image_request.as_ref().is_some_and(|(p, _)| p == path)
    }

    pub fn receive(&mut self, path: &str, status: u16, body: &mut Value) {
        let ok = status == 200 && body["v"] == 1;
        if self.request.as_ref().is_some_and(|(p, _)| p == path) {
            let Some((_, url)) = self.request.take() else { return };
            let title = body["title"].as_str().filter(|s| ok && !s.is_empty() && s.len() <= 4096).map(str::to_owned);
            let image = body["image"].as_str().filter(|s| ok && valid_image_url(s)).map(str::to_owned);
            self.loaded.retain(|(u, _, _)| u != &url);
            self.loaded.push_front((url, title, image));
            self.loaded.truncate(64);
            return;
        }
        if self.image_request.as_ref().is_some_and(|(p, _)| p == path) {
            let Some((_, url)) = self.image_request.take() else { return };
            if ok {
                let response = std::mem::take(body);
                self.worker_due = Some(Instant::now() + Duration::from_millis(16));
                match thread::Builder::new().name("preview-image".into()).spawn(move || super::media::unpack(response))
                {
                    Ok(worker) => self.worker = Some((url, worker)),
                    Err(_) => self.remember_image(url, None),
                }
            } else {
                self.remember_image(url, None);
            }
        }
    }

    fn remember_image(&mut self, url: String, result: Option<Pixmap>) {
        self.images.retain(|(u, _)| u != &url);
        self.images.push_front((
            url,
            match result {
                Some(image) => ImageState::Ready(image),
                None => ImageState::Failed,
            },
        ));
        self.images.truncate(MAX_IMAGES);
        self.worker_due = None;
    }

    pub fn tap(&mut self, tap: Tap) -> Vec<Effect> {
        match tap {
            Tap::Open(url) => vec![Effect::External(url)],
            Tap::Retry(url) => {
                if let Some(index) = self.loaded.iter().position(|(u, _, _)| u == &url) {
                    if let Some(image) = self.loaded[index].2.clone() {
                        self.images.retain(|(u, _)| u != &image);
                        self.image_queue.retain(|u| u != &image);
                        if self.image_request.as_ref().is_some_and(|(_, u)| u == &image) {
                            self.image_request = None;
                        }
                        if self.worker.as_ref().is_some_and(|(u, _)| u == &image) {
                            self.worker = None;
                            self.worker_due = None;
                        }
                    }
                    self.loaded.remove(index);
                }
                vec![Effect::Redraw]
            }
        }
    }

    fn draw_thumbnail(&self, c: &mut Canvas, view: Area, area: Area, image: &str) {
        c.set_clip(Some(view));
        c.rounded(area.x, area.y, area.w, area.h, 6, PANEL);
        match self.images.iter().find(|(u, _)| u == image).map(|(_, state)| state) {
            Some(ImageState::Ready(pixmap)) => {
                picture(c, view, Area { x: area.x + 2, y: area.y + 2, w: area.w - 4, h: area.h - 4 }, pixmap)
            }
            Some(ImageState::Failed) => c.icon(Icon::Grid, area.x + area.w / 2, area.y + area.h / 2, 18, DIM),
            None => c.icon(Icon::Globe, area.x + area.w / 2, area.y + area.h / 2, 17, DIM),
        }
    }

    pub fn draw(&mut self, c: &mut Canvas, view: Area, mut y: i32, m: &Message, hits: &mut Vec<(Area, Action)>) {
        for url in links(m) {
            let top = y;
            y += HEIGHT;
            let clipped = top.max(view.y);
            let h = y.min(view.y + view.h) - clipped;
            if h <= 0 {
                continue;
            }
            let Ok(parsed) = url::Url::parse(url) else { continue };
            let host = parsed.host_str().unwrap_or_default().to_owned();
            let loaded = self.loaded.iter().find(|(u, _, _)| u == url).cloned();
            if loaded.is_none()
                && self.request.as_ref().is_none_or(|(_, u)| u != url)
                && !self.queue.iter().any(|u| u == url)
                && self.queue.len() < 32
            {
                self.queue.push_back(url.to_owned());
                self.due = Some(Instant::now());
            }
            let (title, image) = match &loaded {
                Some((_, title, image)) => (title.as_deref(), image.as_deref()),
                None => (None, None),
            };
            if let Some(image) = image {
                let known = self.images.iter().any(|(u, _)| u == image);
                let in_flight = self.image_request.as_ref().is_some_and(|(_, u)| u == image)
                    || self.worker.as_ref().is_some_and(|(u, _)| u == image);
                if !known && !in_flight && !self.image_queue.iter().any(|u| u == image) && self.image_queue.len() < 32 {
                    self.image_queue.push_back(image.to_owned());
                    self.image_due = Some(Instant::now());
                }
            }
            let x = view.x;
            let w = if view.w < 440 { view.w } else { 320 };
            c.set_clip(Some(view));
            c.rounded(x, top + 6, w, 56, 17, mix(PANEL, MINT, 0.12));
            let text_x = if let Some(image) = image {
                self.draw_thumbnail(c, view, Area { x: x + 8, y: top + 10, w: THUMB, h: THUMB }, image);
                x + 64
            } else {
                c.icon(Icon::Globe, x + 12, top + 34, 19, SUB);
                x + 32
            };
            super::draw::strong_label(c, text_x, top + 29, 13, title.unwrap_or(host.as_str()), w - (text_x - x) - 38);
            label(
                c,
                text_x,
                top + 47,
                12,
                DIM,
                match (loaded.is_some(), title) {
                    (false, _) => "Loading…",
                    (_, None) => "No preview",
                    _ => host.as_str(),
                },
                w - (text_x - x) - 38,
            );
            hits.push((Area { x, y: clipped, w, h }, Action::Preview(Tap::Open(url.into()))));
            if loaded.is_some() && title.is_none() {
                c.icon(Icon::Reload, x + w - 16, top + 34, 16, MINT);
                hits.push((Area { x: x + w - 32, y: clipped, w: 32, h }, Action::Preview(Tap::Retry(url.into()))));
            } else {
                c.icon(Icon::External, x + w - 16, top + 34, 14, DIM);
            }
            c.set_clip(None);
        }
    }
}

fn picture(c: &mut Canvas, view: Area, area: Area, image: &Pixmap) {
    if area.w <= 0 || area.h <= 0 || image.width() == 0 || image.height() == 0 {
        return;
    }
    let scale = (area.w as f32 / image.width() as f32).min(area.h as f32 / image.height() as f32);
    let w = ((image.width() as f32 * scale).round() as i32).max(1);
    let h = ((image.height() as f32 * scale).round() as i32).max(1);
    let x = area.x + (area.w - w) / 2;
    let y = area.y + (area.h - h) / 2;
    let left = x.max(view.x);
    let right = (x + w).min(view.x + view.w);
    let top = y.max(view.y);
    let bottom = (y + h).min(view.y + view.h);
    if right <= left || bottom <= top {
        return;
    }
    let px = |n: i32| (n as f32 * c.scale).round();
    let Some(rect) = Rect::from_ltrb(px(left), px(top), px(right), px(bottom)) else { return };
    let transform = Transform::from_scale(scale * c.scale, scale * c.scale).post_translate(px(x), px(y));
    let paint = Paint {
        shader: Pattern::new(image.as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, 1., transform),
        anti_alias: false,
        ..Default::default()
    };
    c.frame.fill_rect(rect, &paint, Transform::identity(), None);
}

#[test]
fn only_two_distinct_web_links_and_no_user_info() {
    let m = Message {
        kind: "text".into(),
        text: Some("[a](https://a.example) http://u:p@x https://a.example. http://b.example! https://c.example".into()),
        ..Default::default()
    };
    assert_eq!(links(&m), ["https://a.example", "http://b.example"]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PNG: &str =
        "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAFklEQVR42mP8z/CfgYGBiYGBgYGBAQAYEgICJc/ODgAAAABJRU5ErkJggg==";

    fn message(url: &str) -> Message {
        Message { kind: "text".into(), text: Some(format!("See {url}")), ..Default::default() }
    }

    #[test]
    fn thumbnails_fetch_once_per_visible_link_and_decode_off_thread() {
        let mut previews = Previews::default();
        let mut canvas = Canvas::new();
        canvas.start(600, 300, 1.);
        let view = Area { x: 0, y: 0, w: 600, h: 300 };
        let mut hits = vec![];
        let m = message("https://example.org/story");
        previews.draw(&mut canvas, view, 12, &m, &mut hits);
        let Some(Effect::Post(path, body)) = previews.poll() else { panic!("metadata request") };
        assert_eq!(body["endpoint"], "linkPreview");
        let mut response = json!({"v":1,"title":"Story","image":"https://cdn.example.org/a.png"});
        previews.receive(&path, 200, &mut response);
        previews.draw(&mut canvas, view, 12, &m, &mut hits);
        let Some(Effect::Post(image_path, image_body)) = previews.poll() else { panic!("image request") };
        assert!(image_path.starts_with("/api/bots/native/preview?"));
        assert!(!image_path.contains("cdn.example.org"));
        assert_eq!(image_body, json!({"url":"https://cdn.example.org/a.png"}));
        assert!(previews.poll().is_none() && previews.deadline().is_none());
        let mut body = json!({"v":1,"mime":"image/png","data":PNG});
        previews.receive(&image_path, 200, &mut body);
        let mut ready = false;
        for _ in 0..200 {
            if let Some(Effect::Redraw) = previews.poll() {
                ready = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(ready);
        assert!(matches!(&previews.images[0].1, ImageState::Ready(_)));
        previews.draw(&mut canvas, view, 12, &m, &mut hits);
        assert!(previews.poll().is_none() && previews.deadline().is_none());
    }

    #[test]
    fn failed_thumbnail_shows_a_placeholder_and_does_not_retry_or_accept_http_images() {
        let mut previews = Previews::default();
        let mut canvas = Canvas::new();
        canvas.start(600, 300, 1.);
        let view = Area { x: 0, y: 0, w: 600, h: 300 };
        let mut hits = vec![];
        let m = message("https://example.org/story");
        let mut insecure = json!({"v":1,"title":"Story","image":"http://cdn.example.org/a.png"});
        previews.request = Some(("/meta".into(), "https://example.org/story".into()));
        previews.receive("/meta", 200, &mut insecure);
        assert!(previews.loaded[0].2.is_none());
        previews.draw(&mut canvas, view, 12, &m, &mut hits);
        assert!(previews.poll().is_none() && previews.deadline().is_none());

        let mut failed = Previews::default();
        failed.loaded.push_front((
            "https://example.org/story".into(),
            Some("Story".into()),
            Some("https://cdn.example.org/bad.png".into()),
        ));
        failed.draw(&mut canvas, view, 12, &m, &mut hits);
        let Some(Effect::Post(path, _)) = failed.poll() else { panic!("image request") };
        let mut error = Value::Null;
        failed.receive(&path, 502, &mut error);
        assert!(matches!(&failed.images[0].1, ImageState::Failed));
        failed.draw(&mut canvas, view, 12, &m, &mut hits);
        assert!(failed.poll().is_none() && failed.deadline().is_none());

        let mut broken = Previews::default();
        broken.loaded.push_front((
            "https://example.org/story".into(),
            Some("Story".into()),
            Some("https://cdn.example.org/broken.png".into()),
        ));
        broken.draw(&mut canvas, view, 12, &m, &mut hits);
        let Some(Effect::Post(path, _)) = broken.poll() else { panic!("image request") };
        let mut body = json!({"v":1,"mime":"image/png","data":"AAAA"});
        broken.receive(&path, 200, &mut body);
        for _ in 0..200 {
            if let Some(Effect::Redraw) = broken.poll() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(&broken.images[0].1, ImageState::Failed));
    }

    #[test]
    fn decode_bomb_thumbnails_fail_with_the_placeholder_state() {
        let mut previews = Previews::default();
        previews.loaded.push_front((
            "https://example.org/story".into(),
            Some("Story".into()),
            Some("https://cdn.example.org/bomb.png".into()),
        ));
        let mut canvas = Canvas::new();
        canvas.start(600, 300, 1.);
        let view = Area { x: 0, y: 0, w: 600, h: 300 };
        let mut hits = vec![];
        let m = message("https://example.org/story");
        previews.draw(&mut canvas, view, 12, &m, &mut hits);
        let Some(Effect::Post(path, _)) = previews.poll() else { panic!("image request") };
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&30000u32.to_be_bytes());
        png.extend_from_slice(&30000u32.to_be_bytes());
        png.extend_from_slice(b"\0\0\0\0IEND\xaeB\x60\x82");
        use base64::Engine;
        let encoded = base64::engine::general_purpose::STANDARD.encode(png);
        let mut body = json!({"v":1,"mime":"image/png","data":encoded});
        previews.receive(&path, 200, &mut body);
        for _ in 0..200 {
            if let Some(Effect::Redraw) = previews.poll() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(&previews.images[0].1, ImageState::Failed));
        previews.draw(&mut canvas, view, 12, &m, &mut hits);
        assert!(previews.poll().is_none() && previews.deadline().is_none());
    }
}
