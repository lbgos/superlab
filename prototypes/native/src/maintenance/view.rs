use super::*;
use crate::paint::*;
use crate::shell::{
    header::{self, Stat},
    identity,
};
use crate::ui::count;
use layout::{Page, area};

type Ui<'a> = Page<'a, Action>;

fn bytes(n: u64) -> String {
    if n < 1024 {
        return format!("{n} B");
    }
    let mut value = n as f64;
    for unit in ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] {
        value /= 1024.;
        if value < 1024. {
            return format!("{value:.1} {unit}");
        }
    }
    unreachable!()
}

fn right(p: &mut Ui, end: i32, y: i32, ink: u32, label: &str) {
    let width = p.c.measure(BODY, label);
    p.text(end - width, y, width, BODY, ink, label);
}

fn quantity(p: &mut Ui, end: i32, mid: i32, size: u64, ink: u32) {
    let amount = bytes(size);
    let (value, unit) = amount.split_once(' ').unwrap();
    let unit_x = end - p.c.measure(BODY, unit);
    let width = p.c.measure(18, value);
    p.text(unit_x - width - 4, mid + 6, width, 18, ink, value);
    p.text(unit_x, mid + 6, end - unit_x, BODY, SUB, unit);
}

impl Maintenance {
    pub(super) fn paint(&self, c: &mut Canvas, a: Area, controls: &mut Controls<Action>) {
        let menu = a.x == 0 && a.w < 620;
        let top = header::strip(c, a);
        let lead = header::lead(a);
        // The strip says what the page acts on, where other pages name their views.
        let scope =
            self.policy["role"].as_str().map_or_else(|| "This host".into(), |role| format!("This host · {role}"));
        if self.cached {
            c.text(
                lead,
                baseline(a.y, top, 14),
                14,
                crate::paint::WARN,
                &header::age(self.received),
                a.x + a.w - lead - 16,
            );
        } else {
            c.text(lead, baseline(a.y, top, 14), 14, SUB, &scope, a.x + a.w - lead - 16);
        }
        let body = Area { y: a.y + top, h: a.h - top, ..a };
        let column = header::inset(body);
        let first = column.y + header::hero_height(column);
        c.motion.rows(Area { y: first, h: column.y + column.h - first, ..column }, self.held.iter().map(|e| e.id));
        let total = self.held.iter().fold(0u64, |sum, e| sum.saturating_add(e.size));

        controls.draw(c, body, |p| {
            p.x = column.x;
            p.w = column.w;
            p.small = menu || p.w < 540;
            self.summary(p, column, total);
            self.render(p, total);
        });
    }

    fn summary(&self, p: &mut Ui, column: Area, total: u64) {
        let mut stats = vec![];
        let amount = bytes(total);
        if self.loaded && !self.held.is_empty() {
            let (value, unit) = amount.split_once(' ').unwrap_or((&amount, ""));
            stats.push(Stat::figure("In quarantine", value, unit, WHITE));
        }
        stats.push(Stat::count("Plans", usize::from(self.plan.is_some()), WHITE));
        let a = Area { y: p.y, ..column };
        p.clipped(|c| {
            header::hero(c, a, "Maintenance", &stats, 0);
        });
        p.y += header::hero_height(a);
    }

    fn render(&self, p: &mut Ui, total: u64) {
        let (x, w) = (p.x, p.w);
        if let Some((ink, msg)) = &self.message {
            p.message(*ink, msg);
        }
        if let Some(error) = &self.load_error {
            p.message(RED, error);
        }
        if self.policy.is_null() {
            if self.unconfigured {
                p.message(SUB, "Maintenance is not configured on this server.");
            } else if self.load_error.is_none() {
                p.message(DIM, "Loading…");
            }
            return;
        }
        let auto = self.policy["clean"]["auto"].is_object() || self.policy["clean"]["auto"] == true;
        for (kind, title) in [(Kind::Cleanup, "Cache cleanup"), (Kind::Update, "Package updates")] {
            let blocked = self.blocked(kind);
            let state = blocked.unwrap_or(if kind == Kind::Cleanup && auto { "Auto" } else { "" });
            let left = x + 56 + p.c.measure(17, title) + 16;
            let stack = !state.is_empty() && left + p.c.measure(BODY, state) > x + w - 100;
            let h = if stack { 68 } else { 56 };
            let mid = p.y + h / 2;
            if p.visible(mid - 16, 32) {
                // The box is tinted: orange beside these controls would read as a warning.
                match kind {
                    Kind::Cleanup => p.c.icon(Icon::Layers, x + 22, mid, 24, MINT),
                    Kind::Update => p.c.icon(Icon::Cube, x + 22, mid, 44, SERIES[1]),
                }
            }
            let title_size = if p.c.measure(17, title) <= w - 152 { 17 } else { 14 };
            p.text(
                x + 56,
                if stack { p.y + 27 } else { baseline(p.y, h, title_size) },
                w - 152,
                title_size,
                WHITE,
                title,
            );
            let state_x = if stack { x + 56 } else { left };
            p.text(
                state_x,
                if stack { p.y + 48 } else { baseline(p.y, h, BODY) },
                x + w - state_x - 94,
                BODY,
                if blocked.is_some() { WARN } else { SERIES[0] },
                state,
            );
            p.button(
                area(x + w - 84, p.y + (h - 32) / 2, 84, 32),
                (!self.cached && self.busy.is_none() && blocked.is_none()).then_some(Action::Preview(kind)),
                "Preview",
                WHITE,
            );
            p.y += h;
            p.rule();
        }
        if let Some(plan) = &self.plan {
            self.draw_plan(p, plan);
        }
        if let Some(result) = &self.result {
            result_view(p, result);
        }
        if !self.loaded {
            return;
        }
        let details = if self.held.is_empty() {
            "Empty".to_string()
        } else if p.small {
            format!("{}  ·  {}", count(self.held.len(), "file"), bytes(total))
        } else {
            count(self.held.len(), "file")
        };
        p.y += 42;
        p.text(x, p.y, w, 20, WHITE, "Quarantine");
        if p.c.measure(20, "Quarantine") + p.c.measure(BODY, &details) + 16 > w {
            p.y += 24;
            p.text(x, p.y, w, BODY, SUB, &details);
        } else {
            right(p, x + w, p.y, SUB, &details);
        }
        p.y += 16;
        if !self.held.is_empty() && !p.small {
            p.text(x, p.y + 22, 100, BODY, SUB, "Path");
            right(p, x + w - 206, p.y + 22, SUB, "Size");
            right(p, x + w - 104, p.y + 22, SUB, "Moved");
            p.y += 36;
            p.rule();
        }
        for e in &self.held {
            self.entry(p, e, total);
        }
        if self.history > 0 {
            p.message(DIM, &format!("{} restored or purged", self.history));
        }
    }

    fn entry(&self, p: &mut Ui, e: &Entry, total: u64) {
        let (x, w, y) = (p.x, p.w, p.y);
        let path = format!("{}/{}", e.root.trim_end_matches('/'), e.rel_path);
        let meter = if p.small { (w - 284).clamp(0, 100) } else { ((w - 440) / 3).clamp(40, 160) };
        let width = if p.small { w - 36 } else { w - 350 - meter };
        let split = path.rfind('/').unwrap() + 1;
        let (parent, file) = path.split_at(split);
        let single = !path.contains('\n') && p.c.measure(14, &path) + 2 <= width;
        let height = if single {
            18
        } else {
            (layout::wrap(p.c, parent, width).len() + layout::wrap(p.c, file, width).len()) as i32 * 18
        };
        let h = height + if p.small { 48 } else { 36 };
        let mid = y + if p.small { 19 } else { h / 2 };
        // The hub gives a quarantined file no kind, so nothing about a row is colored by one.
        e.glyph(p, x, mid);
        let top = if p.small { y + 10 } else { mid - height / 2 };
        if single {
            let prefix = p.c.measure(14, parent);
            p.text(x + 36, mid + 5, prefix, 14, SUB, parent);
            p.text(x + 36 + prefix, mid + 5, width - prefix, 14, WHITE, file);
        } else {
            let h = p.lines(x + 36, top, width, SUB, parent);
            p.lines(x + 36, top + h, width, WHITE, file);
        }
        let mid = if p.small { y + h - 21 } else { mid };
        let end = if p.small { x + 120 } else { x + w - 206 };
        quantity(p, end, mid, e.size, WHITE);
        if meter >= 32 && total > 0 && p.visible(mid - 6, 12) {
            let at = if p.small { end + 12 } else { end - 108 - meter };
            p.c.meter(area(at, mid - 6, meter, 12), e.size as f64 / total as f64, SUB);
        }
        right(p, x + w - if p.small { 78 } else { 104 }, mid + 5, SUB, &relative(e.moved_at));
        let can = !self.cached && self.busy.is_none() && self.blocked(Kind::Cleanup).is_none();
        let row = mid - ROW / 2;
        p.y = y + h;
        if self.restoring.as_ref() == Some(e) && can {
            p.message(WARN, &format!("Restore {} ({}) into {}?", e.rel_path, bytes(e.size), e.root));
            p.button(area(x + w - 206, p.y, 70, 26), Some(Action::Cancel), "Cancel", WHITE);
            p.button(area(x + w - 128, p.y, 128, 26), Some(Action::Confirm(e.id)), "Confirm restore", MINT);
            p.y += 34;
        } else {
            let hot = can && p.control(Action::Restore(e.id), area(x + w - 66, row, 72, ROW));
            let ink = if hot {
                MINT
            } else if can {
                SUB
            } else {
                DIM
            };
            right(p, x + w, row + 19, ink, "Restore");
        }
        p.rule();
    }

    fn draw_plan(&self, p: &mut Ui, plan: &Plan) {
        let (x, w) = (p.x, p.w);
        let cleanup = plan.kind() == Kind::Cleanup;
        let expiry = plan.expiry();
        p.y += 36;
        p.text(x, p.y, w, 20, WHITE, if cleanup { "Cleanup plan" } else { "Update plan" });
        right(p, x + w, p.y, if plan.expires_at <= now() { WARN } else { SUB }, &expiry);
        p.y += 14;
        p.y += p.lines(x, p.y, w, SUB, &format!("Hash   {}", plan.hash)) + 5;
        let consent = match &plan.changes {
            Changes::Cleanup { files, total_bytes, sample } => {
                let item_count = count(*files, "file");
                quantity(p, x + 92, p.y + 14, *total_bytes, SERIES[0]);
                let h = p.lines(x + 108, p.y + 5, w - 108, WHITE, &format!("{item_count}  ·  Restorable until purge"));
                p.y += h + 13;
                for path in sample {
                    p.y += p.lines(x, p.y, w, SUB, path) + 3;
                }
                if sample.len() < *files {
                    p.message(
                        WARN,
                        &format!(
                            "Showing {} of {}. The plan also includes {}.",
                            sample.len(),
                            count(*files, "file"),
                            count(files - sample.len(), "unlisted file")
                        ),
                    );
                    format!(
                        "I reviewed the {} shown and agree to quarantine all {}",
                        sample.len(),
                        count(*files, "file")
                    )
                } else {
                    format!("I reviewed {}", count(*files, "file"))
                }
            }
            Changes::Update { host, actions } => {
                let shown = identity::display(host);
                let height = layout::wrap(p.c, &shown, w - 56).len() as i32 * 18 + 32;
                if p.visible(p.y + height / 2 - 22, 44) {
                    identity::face(host).draw(p.c, x, p.y + height / 2, 44);
                }
                p.y += 6 + p.lines(x + 56, p.y + 6, w - 56, WHITE, &shown);
                p.y += 8 + p.lines(x + 56, p.y + 2, w - 56, SERIES[2], &count(actions.len(), "package"));
                if !p.small {
                    package_row(p, ["Package", "Arch", "From", "To"], DIM);
                }
                for a in actions {
                    if p.small {
                        p.y += p.lines(x, p.y + 8, w, WHITE, &format!("{}  ·  {}", a.name, a.arch)) + 9;
                        p.y += p.lines(x, p.y, w, SUB, &format!("{}  to  {}", a.from, a.to)) + 8;
                        p.rule();
                    } else {
                        package_row(p, [&a.name, &a.arch, &a.from, &a.to], WHITE);
                    }
                }
                format!("I reviewed {}", count(actions.len(), "package"))
            }
        };
        let can = !self.cached && self.busy.is_none() && self.actionable(plan);
        p.y += 8;
        if plan.count() == 0 {
            p.message(SUB, "Nothing to do.");
        } else if plan.expires_at <= now() {
            p.message(WARN, "Plan expired. Preview again.");
        } else if let Some(reason) = self.blocked(plan.kind()) {
            p.message(WARN, &format!("Plan blocked · {reason}"));
        } else {
            let label = format!("{consent} in plan {}", plan.short());
            let h = p.lines(x + 27, p.y, w - 27, WHITE, &label);
            let hot = can && p.control(Action::Consent, area(x, p.y - 6, w, h + 12));
            p.rect(x, p.y + 1, 17, 17, if hot || self.confirmed { MINT } else { DIM });
            p.rect(x + 1, p.y + 2, 15, 15, BG);
            if self.confirmed {
                p.icon(x + 3, p.y + 4, Icon::Check, MINT);
            }
            p.y += h + 10;
        }
        let mut left = x;
        if plan.count() > 0 {
            p.button(
                area(x, p.y, 148, 26),
                (can && self.confirmed).then_some(Action::Apply),
                if cleanup { "Move to quarantine" } else { "Install updates" },
                RED,
            );
            if w < 228 {
                p.y += 30;
            } else {
                left += 156;
            }
        }
        p.button(area(left, p.y, 72, 26), self.busy.is_none().then_some(Action::Discard), "Discard", WHITE);
        p.y += 34;
        p.rule();
    }
}

fn package_row(p: &mut Ui, row: [&str; 4], ink: u32) {
    let mut height = 0;
    for (label, (percent, width)) in row.into_iter().zip([(0, 32), (32, 12), (44, 28), (72, 28)]) {
        height = height.max(p.lines(p.x + p.w * percent / 100, p.y + 5, p.w * width / 100 - 12, ink, label));
    }
    p.y += height + 10;
    p.rule();
}

fn result_view(p: &mut Ui, r: &Value) {
    if r.get("moved_bytes").is_some() {
        p.heading("Last cleanup", "");
        p.message(
            if r["failed"] == 0 { WHITE } else { RED },
            &format!(
                "Moved {} to quarantine  ·  {}  ·  {} failed",
                count(r["moved"].as_u64().unwrap_or(0) as usize, "file"),
                bytes(r["moved_bytes"].as_u64().unwrap_or(0)),
                r["failed"]
            ),
        );
    } else {
        p.heading("Last update", r["host"].as_str().unwrap_or(""));
        let packages = r["packages"].as_array().map_or(&[][..], Vec::as_slice);
        let updated = packages.iter().filter(|p| p["state"] == "Updated").count();
        let install = if r["install_ok"] == true { "OK" } else { "failed" };
        p.message(
            if r["outcome"] == "Complete" && r["health_problems"] == 0 && install == "OK" { MINT } else { RED },
            &format!(
                "{}  ·  Install {install}  ·  {}  ·  {updated} of {} updated",
                r["outcome"].as_str().unwrap_or("Unknown"),
                count(r["health_problems"].as_u64().unwrap_or(0) as usize, "health problem"),
                packages.len()
            ),
        );
        p.message(SUB, &format!("Rollback point   {}", r["rollback_point"].as_str().unwrap_or("—")));
        for pkg in packages {
            let state = &pkg["state"];
            if state == "Updated" || state == "Unchanged" {
                continue;
            }
            let kind = if state.get("Unexpected").is_some() { "Unexpected" } else { "Unknown" };
            p.message(
                RED,
                &format!(
                    "{}  ·  {kind}  {}",
                    pkg["action"]["name"].as_str().unwrap_or("—"),
                    state[kind].as_str().unwrap_or("")
                ),
            );
        }
    }
    p.message(DIM, &format!("Plan   {}", r["plan_id"].as_str().unwrap_or("—")));
    p.rule();
}
