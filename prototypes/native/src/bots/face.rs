mod glyphs;

use super::data::Bot;
use crate::paint::*;
use glyphs::GLYPHS;
use std::{cell::RefCell, collections::HashMap};
use tiny_skia::{Pixmap, Transform};

pub(super) const COUNT: usize = GLYPHS.len() - 1;

pub(super) fn key(index: usize) -> &'static str {
    GLYPHS[index].0
}

fn automatic(name: &str, music: bool) -> &'static str {
    if music {
        return "music";
    }
    let name = name.to_lowercase();
    for (icon, words) in [
        ("search", &["research", "search", "look up", "lookup"][..]),
        ("layout-grid", &["manager", "admin"]),
        ("terminal", &["agent", "code"]),
        ("server", &["homelab", "home lab", "server", "host", "infra", "ops"]),
        ("music", &["music", "song", "album"]),
        ("circle-check", &["steward", "tidy", "janitor"]),
        ("newspaper", &["brief", "digest", "news"]),
        ("inbox", &["inbox", "mail", "slack"]),
        ("graduation-cap", &["study", "learn", "quiz", "tutor"]),
        ("eye", &["watch", "monitor"]),
    ] {
        if words.iter().any(|s| name.contains(s)) {
            return icon;
        }
    }
    "bot"
}

fn raster(index: usize, px: u32, ink: u32) -> Pixmap {
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#{ink:06x}" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round">{}</svg>"##,
        GLYPHS[index].1
    );
    let tree = resvg::usvg::Tree::from_str(&svg, &Default::default()).expect("embedded icon");
    let scale = px as f32 / 24.;
    let mut image = Pixmap::new(px, px).unwrap();
    resvg::render(&tree, Transform::from_scale(scale, scale), &mut image.as_mut());
    image
}

pub(super) fn has_icon(icon: &str) -> bool {
    GLYPHS.iter().any(|g| g.0 == icon)
}

pub(super) fn glyph(c: &mut Canvas, icon: &str, x: i32, y: i32, size: i32, ink: u32) {
    thread_local! {
        static CACHE: RefCell<HashMap<(usize,u32,u32),Pixmap>> = RefCell::default();
    }
    let index = GLYPHS.iter().position(|g| g.0 == icon).unwrap_or_default();
    let px = (size as f32 * c.scale).round().max(1.) as u32;
    let ink = mix(ink, ink, 0.);
    CACHE.with_borrow_mut(|cache| {
        if cache.len() >= 512 {
            cache.clear();
        }
        let image = cache.entry((index, px, ink)).or_insert_with(|| raster(index, px, ink));
        let origin = |center: i32| (center as f32 * c.scale - px as f32 * 0.5).round() as i32;
        c.frame.draw_pixmap(
            origin(x),
            origin(y),
            image.as_ref(),
            &Default::default(),
            Transform::identity(),
            c.clip.as_ref(),
        );
    });
}

pub(super) fn avatar(c: &mut Canvas, x: i32, y: i32, size: i32, icon: Option<&str>, name: &str, music: bool) {
    let radius = size as f32 / 2.;
    let bg = mix(PANEL, MINT, 0.12);
    c.circle(x, y, radius, bg);
    let key = icon.filter(|i| GLYPHS.iter().any(|g| g.0 == *i)).unwrap_or_else(|| automatic(name, music));
    glyph(c, key, x, y, (size * 46 + 50) / 100, WHITE);
}

impl Bot {
    pub(super) fn face(&self, c: &mut Canvas, x: i32, mid: i32, size: i32) {
        avatar(c, x + size / 2, mid, size, self.icon.as_deref(), &self.name, self.kind.as_deref() == Some("music"));
    }
}

pub(super) fn stopped(c: &mut Canvas, x: i32, mid: i32) {
    c.circle(x, mid, 7., WARN);
    c.rect(x - 3, mid - 3, 6, 6, BG);
}

#[cfg(test)]
#[test]
fn web_icons_render_and_automatic_choices_match_the_web() {
    assert_eq!(COUNT, 236);
    for i in 0..GLYPHS.len() {
        assert!(raster(i, 18, 0xffffff).pixels().iter().any(|p| p.alpha() > 0), "{}", key(i));
    }
    assert_eq!(automatic("Research", false), "search");
    assert_eq!(automatic("Research", true), "music");
    assert_eq!(automatic("Steward", false), "circle-check");
}
