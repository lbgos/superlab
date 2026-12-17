use super::*;

fn duration(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, s / 60 % 60),
    }
}

impl Forge {
    fn worker<'a>(&'a self, j: &'a Job) -> &'a str {
        j.worker
            .as_deref()
            .or_else(|| self.opts.workers.is_none().then_some(self.opts.worker.as_str()))
            .filter(|s| !s.is_empty() && *s != "auto")
            .unwrap_or("—")
    }

    pub(super) fn reason(&self, j: &Job) -> Option<String> {
        match j.status() {
            State::Unknown => j.dispatch_error.clone(),
            State::Failed => j
                .diagnostic
                .clone()
                .or_else(|| j.error.clone())
                .or_else(|| j.exit_code.map(|code| format!("Exit {code}"))),
            State::Queued => {
                let worker = self.opts.workers.iter().flatten().find(|a| a.id == self.worker(j));
                if let Some(reason) = worker.and_then(|w| w.issue(&j.repo, &j.recipe))
                    && reason != "worker queue full"
                {
                    return Some(reason.to_owned());
                }
                None
            }
            _ => None,
        }
    }
}

// Plot the worker's intervals, independent of the desktop clock.
fn timeline(c: &mut Canvas, j: &Job, area: Area, duration: &str) {
    let Area { x, y, w, h } = area;
    let span = 300_000;
    let at = |ago: u64| x + w - (ago.min(span) * w as u64 / span) as i32;
    let mid = y + h / 2;
    let Some(t) =
        j.timing.as_ref().filter(|t| j.active() || t.updated_ago_ms < span).filter(|_| j.status() != State::Unknown)
    else {
        c.text(x, mid + 5, 14, SUB, duration, w);
        return;
    };
    for i in 0..=5 {
        c.rect(x + w * i / 5, mid - 8, 1, 16, EDGE);
    }
    let end = if j.active() { 0 } else { t.updated_ago_ms };
    let finish = at(end);
    if finish <= x {
        return;
    }
    let work = at(end.saturating_add(t.elapsed_ms));
    let start = at(end.saturating_add(t.elapsed_ms).saturating_add(t.queued_ms));
    let label = c.measure(14, duration);
    let dx = if start - x > label + 10 {
        start - label - 10
    } else if x + w - finish > label + 10 {
        finish + 10
    } else {
        x
    };
    let dy = if dx == x { mid - 10 } else { mid + 5 };
    c.text(dx, dy, 14, SUB, duration, w);
    if work > start {
        c.rect(start, mid - 2, work - start, 4, SERIES[1]);
    }
    if finish > work || j.state != State::Queued {
        let ink = if j.state == State::Succeeded { mix(BG, MINT, 0.48) } else { j.status().ink() };
        c.rect(work, mid - 3, (finish - work).max(2), 6, ink);
    }
    if j.active() && j.status() != State::Unknown {
        c.circle(finish, mid, 3.5, j.status().ink());
    }
}

impl Page<'_> {
    pub(super) fn recent(&mut self, f: &Forge, x: i32, y: i32, w: i32) -> i32 {
        let mut rows: Vec<_> = f.jobs.iter().filter(|j| f.filter.is_empty() || j.repo == f.filter).collect();
        rows.sort_by_key(|j| match j.status() {
            State::Running => 0,
            State::Queued => 1,
            State::Unknown => 2,
            _ => 3,
        });
        let right = x + w;
        let mut pos = y;
        if !f.filter.is_empty() {
            let text = format!("{}  ×", f.filter);
            self.control(
                Area { x, y: pos, w: (self.c.measure(14, &text) + 16).min(w), h: 32 },
                4,
                Action::Navigate(ALL.into()),
            );
            self.c.text(x + 8, pos + 21, 14, MINT, &text, w - 16);
            pos += 36;
        }
        if let Some((msg, ink)) = &f.notice {
            pos = paragraph(self.c, x, pos + 16, w, *ink, msg);
        }
        if rows.is_empty() {
            self.c.text(
                x,
                pos + 30,
                16,
                SUB,
                if f.received.is_none() { "History unavailable" } else { "Build queue empty" },
                w,
            );
            return pos + 50;
        }
        let compact = w < 760;
        let chart = w >= 980;
        let agent = x + w * 21 / 100;
        let worker = x + w * 36 / 100;
        let state = if compact { right - 125 } else { x + w * 50 / 100 };
        let graph = x + w * 64 / 100;
        let actions = right - 116;
        let elapsed = actions - 100;
        let graph_width = actions - graph - 22;
        if !compact {
            for (dx, label) in [(x, "Build"), (agent, "Agent"), (worker, "Worker"), (state, "State")] {
                self.c.text(dx, pos + 26, 13, DIM, label, 96);
            }
            if chart {
                self.c.text(graph, pos + 26, 13, DIM, "5m ago", 72);
                crate::storage::shared::right(self.c, graph + graph_width, pos + 26, 13, DIM, "Now", 48);
            } else {
                self.c.text(elapsed, pos + 26, 13, DIM, "Elapsed", 96);
            }
            pos += 40;
        }
        self.c.rect(x, pos, w, 1, EDGE);
        for j in rows {
            let reason = f.reason(j);
            let h = if compact {
                if reason.is_some() { 98 } else { 76 }
            } else if j.status() == State::Failed && reason.is_some() {
                84
            } else {
                62
            };
            if pos + h <= self.top || pos > self.c.height() {
                pos += h;
                continue;
            }
            // The action column never falls through to a row underneath it,
            // including while a refresh is removing Stop or changing row heights.
            self.control(Area { x, y: pos, w: actions - x, h }, 0, Action::Open(Dialog::Job(j.id)));
            let base = pos + 25;
            let mid = pos + 31;
            let build_end = if compact { state } else { agent };
            recipe_mark(self.c, x + 14, mid, &j.recipe);
            self.c.text(x + 38, base, 15, WHITE, &j.recipe, build_end - x - 46);
            self.c.text(x + 38, base + 21, 13, SUB, &j.repo, build_end - x - 46);
            let who = j.requester();
            let machine = f.worker(j);
            let since_start = j.elapsed().map(duration).unwrap_or_else(|| "—".into());
            if !compact {
                self.c.text(agent, mid + 5, 14, WHITE, &who, worker - agent - 14);
                if machine != "—" {
                    identity::face(machine).draw(self.c, worker, mid, 32);
                }
                self.c.text(worker + 40, mid + 5, 14, SUB, &display(machine), state - worker - 50);
                if chart {
                    timeline(self.c, j, Area { x: graph, y: pos, w: graph_width, h: 62 }, &since_start);
                } else {
                    self.c.text(elapsed, mid + 5, 14, SUB, &since_start, 90);
                }
            } else {
                self.c.text(x, base + 40, 12, SUB, &format!("{who} · {machine} · {since_start}"), state - x - 8);
            }
            let sub = match j.status() {
                State::Queued | State::Unknown => reason.clone(),
                _ => None,
            };
            let sy = if compact || sub.is_some() { base } else { mid + 5 };
            state_icon(self.c, state + 7, sy - 5, j.status());
            let width = if compact {
                122
            } else if chart {
                graph - state - 8
            } else {
                elapsed - state - 8
            };
            self.c.text(state + 22, sy, 14, j.status().ink(), &j.label(), width - 22);
            if !compact && let Some(s) = sub {
                self.c.text(
                    state + 22,
                    sy + 21,
                    13,
                    if j.status() == State::Queued { WARN } else { DIM },
                    &s,
                    width - 22,
                );
            }
            if (compact || j.status() == State::Failed)
                && f.dialog != Some(Dialog::Job(j.id))
                && let Some(reason) = reason
            {
                self.c.text(
                    x + if compact { 0 } else { 38 },
                    pos + h - 12,
                    14,
                    if j.status() == State::Failed { critical() } else { WARN },
                    &reason,
                    w - 40,
                );
            }
            let ay = if compact { base + 27 } else { mid + 5 };
            if !j.active() {
                self.control(Area { x: actions, y: ay - 20, w: 54, h: 30 }, 4, Action::Open(Dialog::Job(j.id)));
                self.c.text(actions + 10, ay, 14, BLUE, "Log", 40);
            }
            let action = if f.cached.is_none() && j.cancellable() && f.cancelling.is_none() {
                Some(("Stop", RED, Action::Stop(j.id)))
            } else if f.retryable(j) {
                Some(("Retry", MINT, Action::Retry(j.id)))
            } else {
                None
            };
            if let Some((label, ink, action)) = action {
                self.control(Area { x: right - 58, y: ay - 20, w: 58, h: 30 }, 4, action);
                self.c.text(right - 48, ay, 14, ink, label, 48);
            }
            pos += h;
            self.c.rect(x, pos, w, 1, EDGE);
        }
        pos
    }
}
