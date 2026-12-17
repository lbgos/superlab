use super::*;
use crate::engine::Extension;

impl Layout<'_> {
    pub(super) fn review(&mut self, b: &Browser, token: u64, extension: &Extension) {
        let Area { x, y, w, .. } = self.body();
        let update = b.space().extension(&extension.id).is_some();
        let source = if extension.store { "Web Store · manual updates" } else { "Local folder" };
        let title = if update { "Update extension?" } else { "Install extension?" };
        self.c.text(x, y + 17, 15, WHITE, title, w);
        self.c.text(x, y + 38, 12, DIM, &extension.id, w);
        let bottom = self.bottom() - ROW - 5;
        let top = y + 48;
        let text = format!("{}  ·  {}", extension.name, extension.version);
        let mut rows = vec![];
        let mut add = |mut label: &str, color| {
            while !label.is_empty() {
                let end = line_end(self.c, label, w - 12);
                rows.push((label[..end].to_owned(), color));
                label = &label[end..];
            }
        };
        add(&text, WHITE);
        add(source, DIM);
        if !extension.enabled {
            add("This extension will stay disabled.", SUB);
        }
        for (heading, items) in [("Site access", &extension.hosts), ("Permissions", &extension.permissions)] {
            add(heading, MINT);
            if items.is_empty() {
                add("None", SUB);
            }
            for item in items {
                match item.as_str() {
                    "<all_urls>" => add("All sites (<all_urls>)", WARN),
                    "*://*/*" => add("All web pages (*://*/*)", WARN),
                    _ => add(item, WHITE),
                }
            }
        }
        let line = 22;
        let footer = bottom.min(top + line * rows.len() as i32 + 12);
        let visible = ((footer - 8 - top) / line).max(1);
        self.limit = (rows.len() as i32 - visible).max(0) * line;
        let scroll = self.scroll.min(self.limit);
        for (i, (text, color)) in rows.iter().skip((scroll / line) as usize).take(visible as usize).enumerate() {
            self.c.text(x, top + i as i32 * line + 16, BODY, *color, text, w - 12);
        }
        if self.limit > 0 {
            let track = visible * line;
            let thumb = (track * visible / rows.len() as i32).max(12);
            let offset = (i64::from(track - thumb) * i64::from(scroll) / i64::from(self.limit)) as i32;
            self.c.rounded(x + w - 4, top, 4, track, 2, EDGE);
            self.c.rounded(x + w - 4, top + offset, 4, thumb, 2, DIM);
        }
        self.c.rect(x, footer - 6, w, 1, EDGE);
        self.link(Area { x, y: footer, w: 72, h: ROW }, "Cancel", Control::Ext(Ext::Review(token, false)));
        let action = if update { "Update" } else { "Install" };
        let button = Area { x: x + w - 92, y: footer, w: 92, h: ROW };
        self.c.rounded(button.x, footer, button.w, ROW, 6, mix(PANEL, MINT, 0.14));
        self.hit(button, Control::Ext(Ext::Review(token, true)));
        self.c.text(
            button.x + (button.w - self.c.measure(BODY, action)) / 2,
            footer + 19,
            BODY,
            MINT,
            action,
            button.w,
        );
    }
}

// Measure whole prefixes; summing rounded glyph widths can hide the end
// of a host pattern. Bound each probe even for a very long manifest field.
fn line_end(c: &Canvas, label: &str, width: i32) -> usize {
    let mut lo = label.ceil_char_boundary(1);
    let mut hi = label.floor_char_boundary(512);
    if c.measure(BODY, &label[..hi]) <= width {
        return hi;
    }
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let end = label.ceil_char_boundary(mid);
        if c.measure(BODY, &label[..end]) <= width {
            lo = end;
        } else {
            hi = label.floor_char_boundary(mid - 1);
        }
    }
    lo
}

#[test]
fn long_manifest_lines_fit_without_losing_text() {
    let c = Canvas::new();
    let host = format!("https://example.org/{}?end", "líne日".repeat(240));
    let mut rest = host.as_str();
    let mut rendered = String::new();
    while !rest.is_empty() {
        let end = line_end(&c, rest, 270);
        assert!(end > 0 && c.measure(BODY, &rest[..end]) <= 270);
        rendered.push_str(&rest[..end]);
        rest = &rest[end..];
    }
    assert_eq!(rendered, host);
}
