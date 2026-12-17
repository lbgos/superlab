use super::*;

fn exact(value: Option<u64>) -> String {
    let Some(n) = value else { return "—".into() };
    let raw = n.to_string();
    let mut s = String::new();
    for (i, ch) in raw.chars().enumerate() {
        if i > 0 && (raw.len() - i).is_multiple_of(3) {
            s.push(',');
        }
        s.push(ch);
    }
    format!("{s} bytes")
}

const MEMBER: i32 = 60;
const FIGURE: i32 = 42;

pub(super) fn draw(c: &mut Canvas, u: &Unit, hosts: &[Host], page: &mut Page, hits: &mut Vec<(Area, Action)>) {
    let p = u.pool();
    let cols = crate::popup::Columns::new(c, 640);
    let width = cols.width;
    let title = wrap(c, &p.name, 22, width - 50);
    let title_h = 86 + (title.len() as i32 - 1) * 26;
    let mut figures = vec![("Used", p.used), ("Free", p.free), ("Size", p.size)];
    if let (Some(size), Some(used), Some(free)) = (p.size, p.used, p.free)
        && let Some(reserved) = size.checked_sub(used).and_then(|n| n.checked_sub(free)).filter(|n| *n > 0)
    {
        figures.push(("Reserved", Some(reserved)));
    }
    let status = match u.state {
        State::Unavailable if u.partial().is_none() => Some(("Unavailable".into(), critical())),
        State::Unknown => Some(("Status unknown".into(), WARN)),
        _ if p.stale => Some((u.stale_note(), WARN)),
        _ if p.fraction().is_none() => Some(("Usage unknown".into(), DIM)),
        _ => None,
    };
    let same = if u.same.is_empty() {
        vec![]
    } else {
        wrap(c, &format!("Same free space · {}", u.same.join(", ")), BODY, width)
    };
    let summary_h = if p.fraction().is_some() { 96 } else { 0 };
    let summary = title_h + summary_h + if status.is_some() { ROW } else { 0 };
    let facts = FIGURE * figures.len() as i32 + 20 * same.len() as i32;
    let hosts_h = 42 + u.members.len() as i32 * MEMBER;
    let h = if cols.step > 0 { summary.max(facts + 14) + hosts_h } else { summary + facts + hosts_h };
    let popup = crate::popup::Popup::new(c, cols.frame, h + 24);
    popup.draw(c, "", "Storage", 0, 0);
    hits.extend(popup.dismiss().map(|a| (a, Action::Close)));
    let viewport = popup.body;
    let left = popup.frame.x + cols.pad;
    c.set_bounds(Some(viewport));
    let mut y = page.position(viewport, h, None);
    let origin = y;
    icon(c, left + 17, y + title_h / 2, u.ink(), p);
    for line in title {
        header::display(c, left + 48, y + 39, 22, WHITE, &line);
        y += 26;
    }
    ellipsis(c, left + 48, y + 35, SUB, p.kind_name(), width - 48);
    y += 60;
    c.rect(left, y, width, 1, EDGE);
    if let Some((text, ink)) = status {
        c.text(left, y + 21, BODY, ink, &text, width);
        y += ROW;
    }
    if p.fraction().is_some() {
        let ink = if p.stale { DIM } else { u.alarm().unwrap_or(u.ink()) };
        let text = p.percent();
        let tx = header::display(c, left, y + 48, 40, ink, text.trim_end_matches('%'));
        c.text(tx + 2, y + 48, 25, ink, "%", 34);
        meter(c, Area { x: left, y: y + 64, w: width, h: 16 }, u);
        y += summary_h;
    }
    let facts_x = left + cols.step;
    let end = facts_x + width;
    if cols.step > 0 {
        y = origin + 14;
    }
    for (label, n) in figures {
        c.rect(facts_x, y, width, 1, EDGE);
        c.text(facts_x, y + 26, BODY, SUB, label, 76);
        // Keep byte precision available without repeating the capacity table.
        if y >= viewport.y && c.target(Area { x: facts_x, y, w: width, h: FIGURE }) != Feedback::Idle {
            right(c, end, y + 26, BODY, WHITE, &exact(n), width - 70);
        } else {
            let text = bytes(n);
            let (value, unit) = text.split_once(' ').unwrap_or((&text, ""));
            let tone = if p.stale || label == "Size" { DIM } else { WHITE };
            let unit_w = c.measure(BODY, unit);
            right(c, end - unit_w - 4, y + 28, 19, tone, value, 86);
            right(c, end, y + 28, BODY, DIM, unit, unit_w + 2);
        }
        y += FIGURE;
    }
    for text in same {
        c.text(facts_x, y + 13, BODY, DIM, &text, width);
        y += 20;
    }
    if cols.step > 0 {
        y = origin + summary.max(facts + 14);
    }
    c.rect(left, y, width + cols.step, 1, EDGE);
    c.text(left, y + 28, 16, WHITE, if p.shared || p.network { "Mounted on" } else { "Host" }, width);
    y += 42;
    for m in &u.members {
        c.rect(left, y, width, 1, EDGE);
        identity::face(&m.host).draw(c, left, y + MEMBER / 2, 46);
        let host = hosts.iter().find(|h| h.id == m.host);
        let (sub, ink) = if p.shared && m.status == State::Unavailable {
            ("Unavailable".into(), critical())
        } else if p.shared && m.stale {
            ("Last known".into(), WARN)
        } else if p.shared && m.status == State::Unknown {
            ("Unknown".into(), WARN)
        } else {
            (host.map_or_else(String::new, Host::kind), DIM)
        };
        let name = display(&m.host);
        let room = width - 60;
        if c.measure(16, &name) <= room {
            c.text(left + 58, y + 28, 16, WHITE, &name, room);
        } else {
            ellipsis(c, left + 58, y + 28, WHITE, &name, room);
        }
        c.text(left + 58, y + 46, BODY, ink, &sub, room);
        hits.push((Area { x: left, y, w: width, h: MEMBER }, Action::Fleet(m.host.clone())));
        y += MEMBER;
    }
    c.rect(left, y, width, 1, EDGE);
    let start = hits.len() - u.members.len();
    visible_controls(c, &mut hits[start..], viewport);
    if h + 24 > viewport.h {
        let limit = h + 24 - viewport.h;
        let thumb = (viewport.h * viewport.h / (h + 24)).max(16);
        c.rect(end + 10, viewport.y + page.scroll * (viewport.h - thumb) / limit, 3, thumb, mix(EDGE, DIM, 0.5));
    }
    c.set_clip(None);
}
