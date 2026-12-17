//! Only visible attachments of a live chat get a ticket. Previews stay in memory.
use super::{Bots, Effect, Message};
use base64::{Engine, engine::general_purpose::STANDARD};
use resvg::usvg::{self, ImageKind};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tiny_skia::{FilterQuality, Paint, Pattern, Pixmap, SpreadMode, Transform};

pub(super) const MAX_BYTES: usize = 8 << 20;
/// Header caps before any decoder runs: 8192 px per side and 8 MP total.
const MAX_EDGE: u32 = 8192;
const MAX_PIXELS: u32 = 8 << 20;
const PREVIEW: u32 = 1600;

type Size = (u32, u32);

fn size(w: u32, h: u32) -> Option<Size> {
    ((1..=MAX_EDGE).contains(&w) && (1..=MAX_EDGE).contains(&h) && w * h <= MAX_PIXELS).then_some((w, h))
}

fn le16(data: &[u8]) -> Option<u32> {
    Some(u16::from_le_bytes(data.get(..2)?.try_into().ok()?) as u32)
}

fn be16(data: &[u8]) -> Option<u32> {
    Some(u16::from_be_bytes(data.get(..2)?.try_into().ok()?) as u32)
}

fn jpeg(data: &[u8]) -> Option<Size> {
    let mut rest = data.strip_prefix(&[0xff, 0xd8])?;
    let mut frame = None;
    let mut scans = 0;
    while !rest.is_empty() {
        rest = rest.strip_prefix(&[0xff])?;
        while rest.first() == Some(&0xff) {
            rest = &rest[1..];
        }
        let (&marker, tail) = rest.split_first()?;
        if marker == 0xd9 && scans > 0 && tail.is_empty() {
            return frame;
        }
        let len = be16(tail)? as usize;
        let segment = tail.get(2..len)?;
        rest = tail.get(len..)?;
        match marker {
            0xc0..=0xc2 if frame.is_none() => {
                frame = Some(size(be16(segment.get(3..)?)?, be16(segment.get(1..)?)?)?);
            }
            0xda if frame.is_some() && scans < 128 => {
                scans += 1;
                // Stuffed bytes and restart markers belong to the scan. A second SOF must not
                // override the dimensions we checked, even in a progressive stream.
                loop {
                    let i = rest.iter().position(|&b| b == 0xff)?;
                    rest = &rest[i..];
                    if !matches!(rest.get(1)?, 0 | 0xd0..=0xd7) {
                        break;
                    }
                    rest = &rest[2..];
                }
            }
            0xc4 | 0xdb | 0xdd | 0xe0..=0xef | 0xfe => (),
            _ => return None,
        }
    }
    None
}

fn gif(data: &[u8]) -> Option<Size> {
    if !matches!(data.get(..6)?, b"GIF87a" | b"GIF89a") || data.last() != Some(&0x3b) {
        return None;
    }
    let canvas = size(le16(&data[6..])?, le16(data.get(8..)?)?)?;
    let flags = *data.get(10)?;
    let palette = if flags & 128 != 0 { 6 << (flags & 7) } else { 0 };
    let mut rest = data.get(13 + palette..)?;
    // Only the first frame descriptor is read; decoding stops after the first frame.
    // Its rectangle can differ from the logical screen.
    while rest.first() == Some(&0x21) {
        rest = rest.get(2..)?;
        loop {
            let (&len, tail) = rest.split_first()?;
            rest = tail.get(len as usize..)?;
            if len == 0 {
                break;
            }
        }
    }
    let descriptor = rest.strip_prefix(&[0x2c])?.get(..9)?;
    let (w, h) = size(le16(&descriptor[4..])?, le16(&descriptor[6..])?)?;
    (le16(descriptor)? + w <= canvas.0 && le16(&descriptor[2..])? + h <= canvas.1).then_some(canvas)
}

fn webp(data: &[u8]) -> Option<Size> {
    let length = u32::from_le_bytes(data.get(4..8)?.try_into().ok()?) as usize;
    if !data.starts_with(b"RIFF") || data.get(8..12)? != b"WEBP" || length != data.len() - 8 {
        return None;
    }
    let mut rest = &data[12..];
    let mut canvas = None;
    let mut frame = None;
    while !rest.is_empty() {
        let kind = rest.get(..4)?;
        let len = u32::from_le_bytes(rest.get(4..8)?.try_into().ok()?) as usize;
        let chunk = rest.get(8..8 + len)?;
        rest = rest.get(8 + len + (len & 1)..)?;
        match kind {
            b"VP8X" if canvas.is_none() && frame.is_none() && len == 10 && chunk[0] & 2 == 0 => {
                let dim = |i: usize| 1 + u32::from_le_bytes([chunk[i], chunk[i + 1], chunk[i + 2], 0]);
                canvas = Some(size(dim(4), dim(7))?);
            }
            b"VP8 " if frame.is_none() && chunk.get(3..6)? == [0x9d, 1, 0x2a] => {
                frame = Some(size(le16(&chunk[6..])? & 0x3fff, le16(chunk.get(8..)?)? & 0x3fff)?);
            }
            b"VP8L" if frame.is_none() && chunk.first() == Some(&0x2f) => {
                let bits = u32::from_le_bytes(chunk.get(1..5)?.try_into().ok()?);
                frame = Some(size(1 + (bits & 0x3fff), 1 + ((bits >> 14) & 0x3fff))?);
            }
            b"ALPH" | b"ICCP" | b"EXIF" | b"XMP " if canvas.is_some() => (),
            _ => return None,
        }
    }
    if canvas.is_some() && canvas != frame {
        return None;
    }
    frame
}

fn checked(mime: &str, data: Vec<u8>) -> Option<(Size, ImageKind)> {
    if data.is_empty() || data.len() > MAX_BYTES {
        return None;
    }
    // The hub uses octet-stream when an image item has no MIME metadata.
    let mime = match mime {
        "application/octet-stream" if data.starts_with(b"\x89PNG") => "image/png",
        "application/octet-stream" if data.starts_with(&[0xff, 0xd8]) => "image/jpeg",
        "application/octet-stream" if data.starts_with(b"GIF") => "image/gif",
        "application/octet-stream" if data.starts_with(b"RIFF") => "image/webp",
        _ => mime,
    };
    Some(match mime {
        "image/png"
            if data.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR") && data.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82") =>
        {
            let w = u32::from_be_bytes(data.get(16..20)?.try_into().ok()?);
            let h = u32::from_be_bytes(data.get(20..24)?.try_into().ok()?);
            (size(w, h)?, ImageKind::PNG(Arc::new(data)))
        }
        "image/jpeg" => (jpeg(&data)?, ImageKind::JPEG(Arc::new(data))),
        "image/gif" => (gif(&data)?, ImageKind::GIF(Arc::new(data))),
        "image/webp" => (webp(&data)?, ImageKind::WEBP(Arc::new(data))),
        _ => return None,
    })
}

fn gif_first_frame<R: Read>(reader: R, canvas: Size) -> Option<Pixmap> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = options.read_info(reader).ok()?;
    if size(u32::from(decoder.width()), u32::from(decoder.height())) != Some(canvas) {
        return None;
    }
    let first = decoder.read_next_frame().ok()??;
    let (w, h) = size(u32::from(first.width), u32::from(first.height))?;
    if u32::from(first.left) + w > canvas.0 || u32::from(first.top) + h > canvas.1 {
        return None;
    }
    if first.buffer.len() != w as usize * h as usize * 4 {
        return None;
    }
    let mut frame = Pixmap::new(w, h)?;
    for (src, dst) in first.buffer.as_chunks::<4>().0.iter().zip(frame.data_mut().as_chunks_mut::<4>().0.iter_mut()) {
        let a = src[3] as f64 / 255.0;
        *dst =
            [(src[0] as f64 * a + 0.5) as u8, (src[1] as f64 * a + 0.5) as u8, (src[2] as f64 * a + 0.5) as u8, src[3]];
    }
    let factor = (PREVIEW as f32 / canvas.0.max(canvas.1) as f32).min(1.);
    let scaled = |v: u32| ((v as f32 * factor).round() as u32).max(1);
    let mut result = Pixmap::new(scaled(canvas.0), scaled(canvas.1))?;
    let rect = tiny_skia::Size::from_wh(frame.width() as f32, frame.height() as f32)?.to_rect(0., 0.)?;
    let pattern = Pattern::new(frame.as_ref(), SpreadMode::Pad, FilterQuality::Bicubic, 1., Transform::default());
    let paint = Paint { shader: pattern, ..Default::default() };
    result.fill_rect(rect, &paint, Transform::from_scale(factor, factor), None);
    result.pixels().iter().any(|p| p.alpha() != 0).then_some(result)
}

fn decode(mime: &str, data: Vec<u8>) -> Option<Pixmap> {
    let (dims, image) = checked(mime, data)?;
    if let ImageKind::GIF(data) = &image {
        return gif_first_frame(data.as_slice(), dims);
    }
    // resvg exposes its raster decoders through <image>. Only this constant document is parsed.
    let options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(move |_, _| Some(image.clone())),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"><image xlink:href="raster"/></svg>"#,
        &options,
    ).ok()?;
    if tree.size().to_int_size().dimensions() != dims {
        return None;
    }
    let factor = (PREVIEW as f32 / dims.0.max(dims.1) as f32).min(1.);
    let scaled = |v: u32| ((v as f32 * factor).round() as u32).max(1);
    let mut result = Pixmap::new(scaled(dims.0), scaled(dims.1))?;
    resvg::render(&tree, Transform::from_scale(factor, factor), &mut result.as_mut());
    // A failed decoder leaves the transparent surface untouched.
    result.pixels().iter().any(|p| p.alpha() != 0).then_some(result)
}

pub(super) fn unpack(body: Value) -> Option<Pixmap> {
    let encoded = body["data"].as_str()?;
    if body["v"] != 1
        || encoded.len() > MAX_BYTES.div_ceil(3) * 4
        || (encoded.len() == MAX_BYTES.div_ceil(3) * 4 && !encoded.ends_with('='))
    {
        return None;
    }
    decode(body["mime"].as_str()?, STANDARD.decode(encoded).ok()?)
}

pub(super) enum Preview<'a> {
    Ready(&'a Pixmap),
    Loading,
    Unavailable,
}

#[derive(Default)]
pub(super) struct Media {
    live: bool,
    visible: Vec<String>,
    previews: HashMap<String, Pixmap>,
    failed: HashSet<String>,
    layout_changed: bool,
    request: Option<(String, String)>,
    worker: Option<(String, JoinHandle<Option<Pixmap>>)>,
    due: Option<Instant>,
    pub viewer: Option<String>,
    pub browser: super::files::Browser,
    pub save: Option<super::files::Save>,
}

impl Media {
    pub fn live(&mut self) {
        self.live = true;
        self.schedule();
    }

    pub fn begin(&mut self) {
        self.visible.clear();
    }

    pub fn take_layout_change(&mut self) -> bool {
        std::mem::take(&mut self.layout_changed)
    }

    // Keep refusals across scrolling, but only while the corresponding attachments exist.
    pub fn retain(&mut self, messages: &[Message]) {
        if !self.failed.is_empty() {
            let refs: HashSet<_> = messages.iter().filter_map(|m| m.reference.as_deref()).collect();
            self.failed.retain(|key| refs.contains(key.as_str()));
        }
    }

    pub fn failed(&self, key: &str) -> bool {
        self.failed.contains(key)
    }

    fn complete(&mut self, key: String, result: Option<Pixmap>) {
        if let Some(image) = result {
            self.previews.insert(key, image);
        } else {
            self.layout_changed |= self.failed.insert(key);
        }
    }

    pub fn visit(&mut self, reference: &str) -> Preview<'_> {
        if self.failed(reference) {
            return Preview::Unavailable;
        }
        if !self.visible.iter().any(|v| v == reference) {
            if self.visible.len() >= 8 {
                self.complete(reference.into(), None);
                return Preview::Unavailable;
            }
            self.visible.push(reference.into());
        }
        match self.previews.get(reference) {
            Some(image) => Preview::Ready(image),
            None => Preview::Loading,
        }
    }

    pub fn finish(&mut self) {
        self.previews.retain(|key, _| self.visible.contains(key));
        if self.viewer.as_ref().is_some_and(|key| !self.previews.contains_key(key)) {
            self.viewer = None;
        }
        self.schedule();
    }

    fn schedule(&mut self) {
        if self.layout_changed && self.worker.is_none() {
            self.due = Some(Instant::now());
        } else if self.live && self.worker.is_none() && self.request.is_none() {
            self.due = self.next().map(|_| Instant::now());
        }
    }

    fn next(&self) -> Option<&String> {
        self.visible.iter().find(|key| !self.previews.contains_key(*key) && !self.failed(key))
    }

    pub fn image(&self, reference: &str) -> Option<&Pixmap> {
        self.previews.get(reference)
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.due
    }

    pub fn poll(&mut self, bot: &str) -> Option<Effect> {
        if self.due.is_none_or(|t| t > Instant::now()) {
            return None;
        }
        self.due = None;
        if self.layout_changed && self.worker.is_none() {
            return Some(Effect::Redraw);
        }
        if let Some((key, worker)) = self.worker.take() {
            if !worker.is_finished() {
                self.worker = Some((key, worker));
                self.due = Some(Instant::now() + Duration::from_millis(16));
                return None;
            }
            let result = worker.join().ok().flatten();
            if self.visible.contains(&key) {
                self.complete(key, result);
            }
            return Some(Effect::Redraw);
        }
        let key = self.next()?.clone();
        let path = Bots::tagged("/api/bots/native/media");
        let body = json!({"bot": bot, "ref": key});
        self.request = Some((path.clone(), key));
        Some(Effect::Post(path, body))
    }

    pub fn update(&mut self, path: &str, status: u16, body: Value) -> Vec<Effect> {
        if self.save.as_mut().is_some_and(|s| s.update(path, status, &body)) {
            return vec![Effect::Redraw];
        }
        if self.request.as_ref().is_none_or(|(p, _)| p != path) {
            return self.browser.update(path, status, body);
        }
        let Some((_, key)) = self.request.take() else { return vec![] };
        if self.visible.contains(&key) {
            if status == 200
                && let Ok(worker) = thread::Builder::new().spawn(move || unpack(body))
            {
                self.worker = Some((key, worker));
                self.due = Some(Instant::now() + Duration::from_millis(16));
                return vec![];
            }
            self.complete(key, None);
        }
        vec![Effect::Redraw]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Solid 2x2 pixels, encoded with Pillow.
    const PNG: &str =
        "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAFklEQVR42mP8z/CfgYGBiYGBgYGBAQAYEgICJc/ODgAAAABJRU5ErkJggg==";
    const JPEG: &str = concat!(
        "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcp",
        "LDAxNDQ0Hyc5PTgyPC4zNDL/2wBDAQkJCQwLDBgNDRgyIRwhMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIy",
        "MjIyMjIyMjIyMjIyMjL/wAARCAACAAIDASIAAhEBAxEB/8QAFQABAQAAAAAAAAAAAAAAAAAAAAX/xAAUEAEAAAAAAAAAAAAA",
        "AAAAAAAA/8QAFAEBAAAAAAAAAAAAAAAAAAAAB//EABQRAQAAAAAAAAAAAAAAAAAAAAD/2gAMAwEAAhEDEQA/AJABLL7/2Q=="
    );
    const WEBP: &str =
        "UklGRj4AAABXRUJQVlA4IDIAAADQAQCdASoCAAIAAUAmJaACdLoB+AADsAD+694v/eM/3Gf7jP/l9//JsvkB/yA//knAAA==";
    const GIF: &str = "R0lGODdhAgACAIEAAP8A/wAAAAAAAAAAACwAAAAAAgACAAAIBgABCAQQEAA7";

    #[test]
    fn bounded_rasters_reject_truncation_size_and_pixel_bombs_before_decode() {
        for (mime, encoded) in [("image/png", PNG), ("image/jpeg", JPEG), ("image/webp", WEBP), ("image/gif", GIF)] {
            let mut data = STANDARD.decode(encoded).unwrap();
            assert_eq!(decode(mime, data.clone()).map(|p| (p.width(), p.height())), Some((2, 2)), "{mime}");
            assert!(decode("application/octet-stream", data.clone()).is_some());
            for end in 0..data.len() {
                assert!(decode(mime, data[..end].to_vec()).is_none(), "{mime} at {end}");
            }
            for side in [4096u16, 8193] {
                let mut bomb = data.clone();
                match mime {
                    "image/png" => bomb[16..24].copy_from_slice(&u32::from(side).to_be_bytes().repeat(2)),
                    "image/jpeg" => {
                        let start = bomb.windows(2).position(|w| w == [0xff, 0xc0]).unwrap() + 5;
                        bomb[start..start + 4].copy_from_slice(&side.to_be_bytes().repeat(2));
                    }
                    "image/webp" => bomb[26..30].copy_from_slice(&side.to_le_bytes().repeat(2)),
                    _ => bomb[6..10].copy_from_slice(&side.to_le_bytes().repeat(2)),
                }
                assert!(checked(mime, bomb).is_none(), "{mime}");
            }
            data.resize(MAX_BYTES + 1, 0);
            assert!(checked(mime, data).is_none());
        }
    }

    #[test]
    fn decode_bombs_are_refused_from_headers_before_decode() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&30000u32.to_be_bytes());
        png.extend_from_slice(&30000u32.to_be_bytes());
        png.extend_from_slice(b"\0\0\0\0IEND\xaeB\x60\x82");

        let mut jpeg = vec![0xff, 0xd8, 0xff, 0xc0];

        jpeg.extend_from_slice(&[0x00, 0x11, 0x08, 0x75, 0x30, 0x75, 0x30]);
        jpeg.extend_from_slice(&[0; 9]);

        let mut webp = b"RIFF\0\0\0\0WEBPVP8X".to_vec();
        webp.extend_from_slice(&10u32.to_le_bytes());
        webp.extend_from_slice(&[0, 0, 0, 0]);
        webp.extend_from_slice(&[0x2f, 0x75, 0x00]);
        webp.extend_from_slice(&[0x2f, 0x75, 0x00]);
        let len = (webp.len() - 8) as u32;
        webp[4..8].copy_from_slice(&len.to_le_bytes());

        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&30000u16.to_le_bytes());
        gif.extend_from_slice(&30000u16.to_le_bytes());
        gif.extend_from_slice(&[0, 0, 0]);
        let frame = [0x2c, 0, 0, 0, 0, 2, 0, 2, 0, 0, 2, 0, 2, 0, 0, 0x02, 0x02, 0x44, 0x01, 0x00];
        for _ in 0..4000 {
            gif.extend_from_slice(&frame);
        }
        gif.push(0x3b);

        for (mime, data) in [("image/png", png), ("image/jpeg", jpeg), ("image/webp", webp), ("image/gif", gif)] {
            assert!(checked(mime, data.clone()).is_none(), "{mime}");
            assert!(decode(mime, data.clone()).is_none(), "{mime}");
            assert!(unpack(json!({"v":1,"mime":mime,"data":STANDARD.encode(data)})).is_none(), "{mime}");
        }
    }

    #[test]
    fn gif_first_frame_decode_stops_after_first_frame() {
        struct Counting<'a> {
            data: &'a [u8],
            pos: usize,
            read: usize,
        }
        impl std::io::Read for Counting<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = buf.len().min(self.data.len() - self.pos);
                buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
                self.pos += n;
                self.read += n;
                Ok(n)
            }
        }
        let gif = STANDARD.decode(GIF).unwrap();
        let mut file = gif[..25].to_vec();
        file[4] = b'9';
        let first = gif[25..44].to_vec();
        let mut later = first.clone();
        later[13] = 3;
        later[15] = 0x0c;
        file.extend_from_slice(&first);
        for _ in 1..10_000 {
            file.extend_from_slice(&later);
        }
        file.push(0x3b);
        let size = file.len();
        assert!(size > 180_000, "{size}");

        let mut reader = Counting { data: &file, pos: 0, read: 0 };
        let frame = gif_first_frame(&mut reader, (2, 2)).unwrap();
        assert_eq!((frame.width(), frame.height()), (2, 2));
        for p in frame.pixels() {
            assert_eq!((p.red(), p.green(), p.blue(), p.alpha()), (255, 0, 255, 255));
        }
        assert!(reader.read <= 25 + 19 + 8192, "read {} of {size}", reader.read);
        assert!(reader.read < size / 10);

        let decoded = decode("image/gif", file).unwrap();
        for p in decoded.pixels() {
            assert_eq!((p.red(), p.green(), p.blue(), p.alpha()), (255, 0, 255, 255));
        }
    }

    #[test]
    fn gif_first_frame_descriptor_must_fit_canvas_and_caps() {
        let gif = STANDARD.decode(GIF).unwrap();
        let mut outside = gif.clone();
        outside[26..28].copy_from_slice(&1u16.to_le_bytes());
        assert!(checked("image/gif", outside.clone()).is_none());
        assert!(decode("image/gif", outside).is_none());

        let mut oversized = gif;
        oversized[30..32].copy_from_slice(&8193u16.to_le_bytes());
        assert!(checked("image/gif", oversized.clone()).is_none());
        assert!(decode("image/gif", oversized).is_none());
    }

    #[test]
    fn small_canvas_cannot_hide_a_large_frame() {
        let mut gif = STANDARD.decode(GIF).unwrap();
        gif[30..34].copy_from_slice(&4096u16.to_le_bytes().repeat(2));
        assert!(checked("image/gif", gif).is_none());
        let mut webp = STANDARD.decode(WEBP).unwrap();
        webp.splice(12..12, *b"VP8X\x0a\0\0\0\0\0\0\0\0\0\0\0\0\0");
        let len = (webp.len() - 8) as u32;
        webp[4..8].copy_from_slice(&len.to_le_bytes());
        assert!(checked("image/webp", webp).is_none());
        assert!(checked("image/svg+xml", b"<svg/>".to_vec()).is_none());
        assert!(unpack(json!({"v":1,"mime":"text/html","data":PNG})).is_none());
        assert!(unpack(json!({"v":1,"mime":"image/png","data":"!"})).is_none());
    }

    #[test]
    fn only_live_visible_refs_are_fetched_once_and_late_replies_are_ignored() {
        let mut frame = Media::default();
        frame.visit("opaque");
        frame.visit("opaque");
        frame.finish();
        assert!(frame.poll("bot").is_none());
        frame.live();
        let Some(Effect::Post(path, body)) = frame.poll("bot") else { panic!() };
        assert_eq!(body, json!({"ref":"opaque","bot":"bot"}));
        assert!(!path.contains("opaque"));
        frame.finish();
        assert!(frame.deadline().is_none());
        frame.update("other", 200, Value::Null);
        assert!(frame.request.is_some());
        frame.update(&path, 502, Value::Null);
        assert!(frame.take_layout_change());
        assert!(matches!(frame.visit("opaque"), Preview::Unavailable));
        frame.finish();
        assert!(frame.deadline().is_none());
        frame.begin();
        frame.finish();
        assert!(frame.previews.is_empty());
        assert!(frame.failed("opaque"));
        frame.retain(&[]);
        assert!(!frame.failed("opaque"));
    }
}
