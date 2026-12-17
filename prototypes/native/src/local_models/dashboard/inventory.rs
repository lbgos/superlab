use super::*;

fn gib(n: u64) -> String {
    if n > 0 && n < 52 { "<0.1".into() } else { format!("{:.1}", n as f64 / 1024.) }
}

impl Board<'_> {
    fn memory_card(&mut self, a: Area, index: Option<usize>, card_data: Option<&MemoryCard>) {
        card(self.c, a);
        let pad = if a.w < 440 { 14 } else { 18 };
        let x = a.x + pad;
        let y = a.y + 28;
        let w = a.w - 2 * pad;
        let title = index.map_or_else(|| "System RAM".into(), |i| format!("GPU {i}"));
        self.c.icon(if index.is_some() { Icon::Compute } else { Icon::Fleet }, x + 8, y - 5, 17, DIM);
        let end = strong(self.c, x + 26, y, 14, WHITE, &title, w - 26);
        let Some(g) = card_data else {
            self.c.text(
                x,
                y + 29,
                13,
                DIM,
                if self.s.telemetry_unavailable { "Exporter unavailable" } else { "RAM unavailable" },
                w,
            );
            let b = Area { x: x - 4, y: y + 38, w: w.min(185), h: 28 };
            self.hit(b, Action::ChooseServer);
            self.c.text(x, b.y + 19, 12, MINT, "Select server in Settings", b.w);
            return;
        };
        let total = g.used.saturating_add(g.free);
        let mut stats = vec![];
        if let Some(n) = g.util {
            stats.push(format!("{n}% busy"));
        }
        if let Some(n) = g.temp.filter(|v| *v > 0) {
            stats.push(format!("{n} °C"));
        }
        if let Some(n) = g.power.filter(|v| *v > 0.) {
            stats.push(format!("{n:.0} W"));
        }
        let stats = stats.join("   |   ");
        let sw = self.c.measure(12, &stats);
        let split = a.w < 440 || end + 20 + self.c.measure(13, &g.name) + sw > x + w;
        self.c.text(end + 9, y, 13, SUB, &g.name, x + w - end - 12 - if split { 0 } else { sw + 8 });
        if split {
            self.c.text(x, y + 20, 12, WHITE, &stats, w);
        } else {
            self.c.text(x + w - sw, y, 12, WHITE, &stats, sw + 1);
        }
        let base = a.y + if self.wide { 76 } else { 68 };
        let used = strong(self.c, x + 44, base, 14, WHITE, &gib(g.used), 74);
        let total_text = if total.is_multiple_of(1024) { (total / 1024).to_string() } else { gib(total) };
        self.c.text(x, base, 12, SUB, if index.is_some() { "VRAM" } else { "RAM" }, 43);
        self.c.text(used + 4, base, 12, DIM, &format!("/ {total_text} GiB"), 105);
        right(
            self.c,
            Area { x: x + w - 116, y: base - 11, w: 116, h: 14 },
            12,
            SUB,
            &format!("{} GiB free", gib(g.free)),
            false,
        );
        self.c.rounded(x, base + 13, w, 9, 3, mix(PANEL, WHITE, 0.13));
        let mut start = x;
        let mut n = 0u64;
        let mut cursor = x;
        let mut line = base + if self.wide { 45 } else { 41 };
        for (label, amount) in g.holders() {
            let color = if g.services.contains_key(&label) {
                SERIES[2]
            } else if g.models.contains_key(&label) {
                self.dot(&label)
            } else {
                mix(PANEL, WHITE, 0.5)
            };
            n += amount;
            let end = x + (w as f64 * n as f64 / total.max(1) as f64).round() as i32;
            self.c.rect(start, base + 13, (end - start - 1).max(0), 9, color);
            start = end;
            let label = if label == "Other" && g.models.is_empty() && g.services.is_empty() {
                "Unattributed".into()
            } else {
                label
            };
            let value = format!("{} GiB", gib(amount));
            let size = if a.w < 440 { 11 } else { 12 };
            let vw = self.c.measure(size, &value);
            let width = self.c.measure(size, &label) + vw + 19;
            if cursor > x && cursor + width > x + w {
                cursor = x;
                line += 17;
            }
            if line > a.y + a.h - 6 {
                continue;
            }
            self.c.dot(cursor + 3, line - 4, color);
            let right = self.c.text(cursor + 12, line, size, WHITE, &label, x + w - cursor - vw - 18);
            cursor = self.c.text(right + 5, line, size, DIM, &value, vw + 1) + 15;
        }
    }
    pub(super) fn inventory(&mut self, a: Area) -> i32 {
        let t = self.s.telemetry.as_ref();
        let gpus = t.map_or(&[][..], |t| t.gpus.as_slice());
        let ram = t.and_then(|t| t.ram.as_ref()).or(self.view.ram.as_ref());
        let count = gpus.len() as i32 + 1;
        let columns = count.min((a.w / 320).max(1));
        let gap = if self.wide { 16 } else { 12 };
        let card_h = if gpus.is_empty() && ram.is_none() {
            96
        } else if self.wide {
            CARD
        } else {
            138
        };
        for i in 0..count {
            let x = (a.w + gap) * (i % columns) / columns;
            let w = (a.w + gap) * (i % columns + 1) / columns - x - gap;
            let gpu = gpus.get(i as usize);
            self.memory_card(
                Area { x: a.x + x, y: a.y + i / columns * (card_h + gap), w, h: card_h },
                gpu.map(|_| i as usize),
                gpu.or(ram),
            );
        }
        let mut y = a.y + ((count - 1) / columns + 1) * (card_h + gap) - gap;
        let models: Vec<_> = self.s.models.iter().filter(|m| self.view.matches(&m.name)).collect();
        let slots: Vec<_> =
            t.into_iter().flat_map(|t| &t.slots).filter(|s| s.busy && self.view.matches(&s.model)).collect();
        let sec = if self.wide { 58 } else { 48 };
        let section = Area { y, h: sec, ..a };
        self.heading(section, "Models", models.len());
        if let Some(name) = &self.view.filter {
            let b = Area { x: a.x + 101, y: y + sec / 2 - 12, w: 90, h: 28 };
            self.hit(b, Action::Filter(None));
            self.c.text(b.x + 5, b.y + 19, 12, MINT, "Show all ×", 84);
            let room = a.w - 191 - if self.wide { 0 } else { 132 };
            if room > 0 {
                self.c.text(b.x + b.w, b.y + 19, 12, SUB, name, room);
            }
        }
        if !self.wide {
            let b = Area { x: a.x + a.w - 122, y: y + sec / 2 - 12, w: 122, h: 28 };
            self.hit(b, Action::Slots);
            let label = if t.is_some() { format!("Active slots · {}", slots.len()) } else { "Slots · —".into() };
            right(self.c, Area { w: 102, ..b }, 12, SUB, &label, false);
            self.c.icon(if self.view.slots { Icon::Close } else { Icon::Down }, b.x + 114, b.y + 14, 14, SUB);
        }
        y += sec;
        if !self.wide && self.view.slots {
            y = self.slots(Area { y, ..a }, &slots) + 10;
        }
        let forge: Vec<_> = self
            .view
            .jobs
            .iter()
            .flat_map(|j| j.model_usage.iter().filter(|u| self.view.matches(&u.model)).map(move |u| (j, u)))
            .collect();
        let jobs_h = if !forge.is_empty() { sec + forge.len() as i32 * if a.w < 680 { 58 } else { 37 } } else { 0 };
        let slot_h = if self.wide { sec + HEAD + 46 * slots.len().max(1) as i32 } else { 0 };
        let available = a.y + a.h - y - HEAD - slot_h - jobs_h;
        let h = if self.wide {
            (available / models.len().max(1) as i32).clamp(48, 76)
        } else if a.w < 900 {
            80
        } else {
            40
        };
        self.model_header(Area { y, h: HEAD, ..a });
        y += HEAD;
        if models.is_empty() {
            self.c.text(
                a.x + 16,
                y + 25,
                13,
                DIM,
                if self.view.filter.is_some() { "Model no longer listed" } else { "No models" },
                a.w - 24,
            );
            y += 40;
        }
        for (i, m) in models.iter().enumerate() {
            let extra = i32::from(self.wide && h < 76 && i < (available - h * models.len() as i32).max(0) as usize);
            let h = h + extra;
            if y + h >= self.top && y < self.bottom {
                self.model(Area { y, h, ..a }, m, i + 1 == models.len());
            }
            y += h;
        }
        if !forge.is_empty() {
            let jobs = forge.iter().map(|(j, _)| j.id).collect::<std::collections::BTreeSet<_>>();
            self.heading(Area { y, h: sec, ..a }, "Forge jobs", jobs.len());
            right(
                self.c,
                Area { y, h: sec, ..a },
                12,
                DIM,
                if a.w >= 480 { "Reported tokens · per job" } else { "Job tokens" },
                false,
            );
            y += sec;
            for (i, (job, u)) in forge.iter().enumerate() {
                let h = if a.w < 680 { 58 } else { 37 };
                let row = Area { y, h, ..a };
                if y + h < self.top || y >= self.bottom {
                    y += h;
                    continue;
                }
                if forge.len() == 1 {
                    card(self.c, row);
                } else {
                    self.row(row, PANEL, i + 1 == forge.len());
                }
                self.hit(row, Action::Forge(job.id));
                let id = format!(
                    "#{}  ·  {}",
                    job.id,
                    job.worker.as_deref().or(self.view.worker.as_deref()).unwrap_or("Worker unknown")
                );
                let x = self.c.text(a.x + 14, y + 23, 13, MINT, &id, if h > 37 { a.w - 126 } else { a.w / 3 });
                let status = job.label();
                self.c.text(x + 12, y + 23, 12, SUB, &status, 108);
                let mid = if h > 37 { a.x + 14 } else { a.x + (a.w * 38 / 100).max(x + 115 - a.x) };
                let base = y + h - 14;
                let tokens = u.tokens();
                let tw = self.c.measure(12, &tokens);
                self.c.dot(mid + 3, base - 4, self.dot(&u.model));
                let model_end = self.c.text(mid + 14, base, 13, WHITE, &u.model, a.x + a.w - mid - tw - 52);
                if a.w >= 900 {
                    self.c.text(
                        model_end + 16,
                        base,
                        12,
                        DIM,
                        &format!("{} · {}", job.repo, job.recipe),
                        a.x + a.w - model_end - tw - 54,
                    );
                }
                self.c.text(a.x + a.w - tw - 16, base, 12, SUB, &tokens, tw + 1);
                y += h;
            }
        }
        if self.view.forge_error {
            self.c.text(a.x, y + 22, 12, WARN, "Forge history incomplete", a.w);
            y += 30;
        }
        if self.wide {
            self.heading(Area { y, h: sec, ..a }, "Active slots", slots.len());
            y = self.slots(Area { y: y + sec, ..a }, &slots);
        }
        y
    }
    fn model_header(&mut self, a: Area) {
        self.table_head(a);
        if a.w < 900 {
            self.c.text(a.x + 14, a.y + 21, 12, DIM, "Model  ·  State", a.w);
            return;
        }
        self.model_cells(a, None);
    }
    fn model_cells(&mut self, a: Area, m: Option<&Model>) {
        let t = self.s.telemetry.as_ref();
        let gpu: Vec<_> = t
            .into_iter()
            .flat_map(|t| &t.gpus)
            .enumerate()
            .filter_map(|(i, g)| Some((i, *g.models.get(&m?.name)?)))
            .collect();
        let vram = (!gpu.is_empty()).then(|| gib(gpu.iter().map(|p| p.1).sum()));
        let device = (!gpu.is_empty())
            .then(|| format!("GPU {}", gpu.iter().map(|p| p.0.to_string()).collect::<Vec<_>>().join("+")));
        let ram = t.and_then(|t| t.ram.as_ref());
        let disk = t.and_then(|t| t.sizes.get(&m?.name)).map(|n| format!("{:.1}", *n as f64 / 1073741824.));
        let model_ram = ram.and_then(|r| r.models.get(&m?.name)).map(|n| gib(*n));
        let mut count = 0;
        let mut sum = 0.;
        let mut rates = 0;
        if let Some(m) = m {
            for r in self.rows.iter().filter(|r| r.model == m.name) {
                count += 1;
                if (200..300).contains(&r.status)
                    && let Some(v) = r.tokens.as_ref().and_then(|t| t.tokens_per_second).filter(|n| *n > 0.)
                {
                    sum += v;
                    rates += 1;
                }
            }
        }
        let requests = (!self.s.history_unavailable).then(|| count.to_string());
        let speed = (rates > 0).then(|| format!("{:.1}", sum / rates as f64));
        let narrow = a.w < 900;
        let has_ram = ram.is_some_and(|r| !r.models.is_empty());
        if narrow {
            let mut parts = vec![missing(device), format!("{} VRAM", missing(vram))];
            if has_ram {
                parts.push(format!("{} RAM", missing(model_ram)));
            }
            parts.push(format!("{} GiB disk", missing(disk)));
            self.c.text(a.x + 14, a.y + 55, 11, SUB, &parts.join("  ·  "), a.w - 24);
            self.c.text(
                a.x + 14,
                a.y + 72,
                11,
                SUB,
                &format!("{} requests  ·  {} tok/s", missing(requests), missing(speed)),
                a.w - 24,
            );
            return;
        }
        let left = a.x + 16;
        let avail = a.w - 212;
        let state = left + avail * 25 / 100;
        let dev = left + avail * 40 / 100;
        let start = dev + avail * 10 / 100;
        let end = a.x + a.w - 196;
        if m.is_none() {
            self.c.text(left, a.y + 21, 12, DIM, "Model", state - left);
            self.c.text(state, a.y + 21, 12, DIM, "State", dev - state);
        }
        let size = if m.is_none() { 12 } else { 13 };
        let ink = if m.is_some() { SUB } else { DIM };
        let device = if m.is_none() { "Device".into() } else { missing(device) };
        self.c.text(dev, baseline(a.y, a.h, size), size, ink, &device, start - dev + 8);
        let mut cols = vec![("VRAM", vram)];
        if has_ram {
            cols.push(("RAM", model_ram));
        }
        cols.extend([("Disk", disk), ("Requests", requests), ("Avg tok/s", speed)]);
        for (i, (label, text)) in cols.iter().enumerate() {
            let w = (end - start) / cols.len() as i32;
            let text = if m.is_some() {
                missing(text.clone())
            } else if w >= 84 && i < cols.len() - 2 {
                format!("{label} · GiB")
            } else {
                label.to_string()
            };
            let bold = m.is_some() && *label == "Avg tok/s";
            right(
                self.c,
                Area { x: start + i as i32 * w, w: w - 4, ..a },
                size,
                if bold { WHITE } else { ink },
                &text,
                bold,
            );
        }
    }
    fn model(&mut self, a: Area, m: &Model, last: bool) {
        let pending = self.s.pending.as_ref().filter(|p| p.model == m.name);
        let t = self.s.telemetry.as_ref();
        let busy = t.is_some_and(|t| t.slots.iter().any(|s| s.model == m.name && s.busy));
        let idle = t.map_or(0, |t| t.slots.iter().filter(|s| s.model == m.name && !s.busy).count());
        let loaded = m.state == "ready";
        self.row(a, if loaded { mix(PANEL, MINT, 0.028) } else { PANEL }, last);
        let narrow = a.w < 900;
        let x = a.x + 16;
        let width = if narrow { a.w - 206 } else { (a.w - 212) * 25 / 100 };
        let state = x + width;
        let mid = a.y + if narrow { 20 } else { a.h / 2 };
        let recent = self.s.loads.iter().find(|r| r.model == m.name && r.at >= self.cut);
        let error =
            self.view.refusal.as_ref().filter(|(id, _)| *id == m.name).map(|(_, status)| failure(*status)).or_else(
                || {
                    recent
                        .filter(|r| {
                            pending.is_none()
                                && !matches!(
                                    (r.action.as_str(), m.state.as_str()),
                                    ("load", "ready") | ("unload", "available")
                                )
                        })
                        .and_then(|r| r.error.as_deref())
                },
            );
        let (status, tone) = if let Some(p) = pending {
            (if p.action == "load" { "Loading" } else { "Unloading" }, WARN)
        } else if busy {
            ("Generating", MINT)
        } else {
            match m.state.as_str() {
                "ready" => ("Loaded", SUB),
                "available" => ("Available", DIM),
                "loading" => ("Loading", WARN),
                "stopping" => ("Unloading", WARN),
                "failed" => ("Load failed", RED),
                _ => ("Unknown", WARN),
            }
        };
        let info = if let Some(p) = pending {
            Some(format!("{} s{}", p.seconds, p.limit.map_or(String::new(), |n| format!(" / {n} s"))))
        } else if let Some(ttl) = m.ttl.filter(|n| *n > 0 && loaded) {
            Some(if ttl % 60 == 0 { format!("{} min idle timeout", ttl / 60) } else { format!("{ttl} s idle timeout") })
        } else {
            recent
                .filter(|r| r.action == "load" && r.error.is_none())
                .map(|r| format!("Last load {}", seconds(r.duration_ms)))
        };
        let mut info = info.unwrap_or_default();
        if idle > 0 {
            if !info.is_empty() {
                info.push_str(" · ");
            }
            info.push_str(&crate::ui::count(idle, "idle slot"));
        }
        let note = error.unwrap_or(&info);
        let two = !note.is_empty();
        let sy = mid + if two { -1 } else { 5 };
        let details_y = mid + 15;
        let note_ink = if error.is_some() { RED } else { DIM };
        self.model_name(Area { x, y: sy - 15, w: width - 4, h: 21 }, &m.name);
        if two {
            self.c.text(x + 14, details_y, 11, note_ink, note, width - 18);
        }
        if narrow {
            right(self.c, Area { x: a.x + a.w - 110, y: a.y + 58, w: 96, h: 18 }, 11, tone, status, false);
        } else {
            self.c.text(state, mid + 5, 13, tone, status, (a.w - 212) * 15 / 100 - 4);
        }
        self.model_cells(a, Some(m));
        let b = Area { x: a.x + a.w - 84, y: mid - 14, w: 68, h: 28 };
        if m.shareable() {
            let copy = Area { x: b.x - 92, w: 84, ..b };
            self.hit(copy, Action::Copy(m.name.clone(), m.endpoint.clone()));
            self.c.icon(Icon::Share, copy.x + 11, mid, 14, SUB);
            self.c.text(
                copy.x + 24,
                mid + 4,
                12,
                SUB,
                if self.view.copied.as_ref() == Some(&m.name) { "Copied" } else { "Copy link" },
                60,
            );
        } else {
            self.c.text(b.x - 84, mid + 4, 11, DIM, "Local only", 82);
        }
        if self.s.pending.is_none() && matches!(m.state.as_str(), "available" | "ready" | "failed") {
            let load = m.state == "available";
            let text = if load { "Load" } else { "Unload" };
            let ink = if self.view.waiting {
                DIM
            } else if load {
                MINT
            } else {
                WHITE
            };
            let color = if load { MINT } else { WHITE };
            self.c.rounded(b.x, b.y, b.w, b.h, 6, mix(PANEL, color, 0.14));
            self.c.rounded(b.x + 1, b.y + 1, b.w - 2, b.h - 2, 5, mix(PANEL, color, if load { 0.085 } else { 0.05 }));
            if !self.view.waiting {
                self.hit(b, Action::Control(m.name.clone(), if load { "load" } else { "unload" }));
            }
            self.c.text(b.x + (b.w - self.c.measure(12, text)) / 2, mid + 4, 12, ink, text, b.w);
        }
    }
    fn slots(&mut self, a: Area, slots: &[&Slot]) -> i32 {
        let x = a.x + 16;
        let w = a.w - 32;
        let mut y = a.y;
        if slots.is_empty() {
            card(self.c, Area { h: 50, ..a });
            self.c.text(
                x,
                y + 30,
                13,
                DIM,
                if self.s.telemetry.is_some() { "No active slots" } else { "Slot telemetry unavailable" },
                w,
            );
            return y + 50;
        }
        let compact = w < 650;
        let context = x + w * 23 / 100;
        let end = x + w * 69 / 100;
        if !compact {
            self.table_head(Area { y, h: HEAD, ..a });
            self.c.text(x, y + 21, 12, DIM, "Model", context - x);
            self.c.text(context, y + 21, 12, DIM, "Context used", end - context);
            right(self.c, Area { x: end, w: w * 17 / 100, h: HEAD, ..a }, 12, DIM, "Generated", false);
            right(self.c, Area { x, w, h: HEAD, ..a }, 12, DIM, "Live tok/s", false);
            y += HEAD;
        }
        for (i, s) in slots.iter().enumerate() {
            let row = Area { y, h: if compact { 66 } else { 46 }, ..a };
            self.row(row, PANEL, i + 1 == slots.len());
            self.model_name(
                Area { x, w: if compact { w / 2 } else { context - x }, h: if compact { 30 } else { row.h }, ..row },
                &s.model,
            );
            let label = format!("{} / {}", missing(s.used.map(number)), missing(s.context.map(number)));
            let bar = if compact { x } else { context };
            let end = if compact { x + w } else { end };
            let cy = if compact { y + 47 } else { y + 23 };
            let right_x = end - self.c.measure(13, &label);
            let width = right_x - bar - 16;
            if let Some((used, total)) = s.used.zip(s.context).filter(|(u, t)| *t > 0 && u <= t) {
                self.c.rounded(bar, cy - 3, width, 6, 3, mix(PANEL, WHITE, 0.13));
                self.c.rounded(
                    bar,
                    cy - 3,
                    (width as f64 * used as f64 / total as f64) as i32,
                    6,
                    3,
                    self.dot(&s.model),
                );
            }
            self.c.text(right_x, cy + 5, 13, SUB, &label, end - right_x + 1);
            let generated = missing(s.generated.map(number));
            let speed = missing(s.speed.map(|n| format!("{n:.1}")));
            if compact {
                right(self.c, Area { x, w, h: 30, ..row }, 11, SUB, &format!("{generated} out · {speed} tok/s"), false);
            } else {
                right(self.c, Area { x: end, w: w * 17 / 100, ..row }, 13, SUB, &generated, false);
                right(self.c, Area { x, w, ..row }, 13, WHITE, &speed, true);
            }
            y += row.h;
        }
        y
    }
}
