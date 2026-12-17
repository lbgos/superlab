use super::{Action, History, Phase, Preview, Shutdown, Target};
use crate::{
    maintenance::layout::{Page, RED, area},
    paint::*,
};

impl Shutdown {
    pub(in crate::shell) fn draw(&mut self, c: &mut Canvas) {
        let popup = crate::popup::Popup::new(c, (c.width() - 24).min(560), 620);
        popup.draw(c, "Fleet", "Graceful shutdown", 0, 0);
        self.cancel = popup.close;
        let target = &self.target;
        let viewport = popup.body;
        let ready = self.ready();
        self.controls.draw_on(c, viewport, crate::popup::surface(), |p| {
            let identity = target.identity();
            p.heading(&identity, &target.name);
            let label = if target.vmid.is_some() { "Proxmox host" } else { "Fleet ID" };
            p.y += p.lines(p.x, p.y, p.w, SUB, &format!("{label}   ·   {}", target.host));
            p.y += 16;
            p.rule();
            match &self.phase {
                Phase::Checking => p.message(SUB, "Checking shutdown impact…"),
                Phase::Review(preview) => {
                    impact(p, preview, target);
                    if ready {
                        p.y += 12;
                        p.rule();
                        let prompt = if self.verified { "Verified. Type" } else { "Type" };
                        p.message(WHITE, &format!("{prompt} {} to confirm", target.id));
                        let enabled = self.typed == target.id;
                        let field = area(p.x, p.y, p.w, 42);
                        p.rect(p.x, p.y, p.w, 42, MINT);
                        p.rect(p.x + 1, p.y + 1, p.w - 2, 40, PANEL);
                        let mut text = self.typed.as_str();
                        while !text.is_empty() && p.c.measure(14, text) > p.w - 28 {
                            text = &text[1..];
                        }
                        p.text(field.x + 12, field.y + 26, field.w - 20, 14, WHITE, text);
                        p.rect(field.x + 13 + p.c.measure(14, text), field.y + 12, 1, 18, WHITE);
                        p.y += 54;
                        let label = if target.vmid.is_some() {
                            format!("Shut down {identity}")
                        } else {
                            "Shut down host".into()
                        };
                        p.button(area(p.x, p.y, p.w, 44), enabled.then_some(Action::Confirm), &label, RED);
                        p.y += 44;
                    }
                }
                Phase::Sending(_) => p.message(WARN, "Sending shutdown request…"),
                Phase::Running(id) => {
                    p.heading("Shutdown in progress", &format!("#{id}"));
                    if let Some(end) = self.deadline_us {
                        let remaining = end.div_ceil(1_000_000).saturating_sub(crate::maintenance::layout::now());
                        p.message(SUB, &format!("Deadline in {remaining}s"));
                    }
                    p.message(SUB, "Waiting for the hub. Closing this view won’t cancel the request.");
                }
                Phase::Unconfirmed(history) => {
                    p.heading("Outcome unknown", "");
                    p.message(WARN, "Check the target before acting again. No automatic retry.");
                    p.rule();
                    p.heading("Recent operations on this target", "");
                    match history {
                        History::Loading => p.message(SUB, "Loading history…"),
                        History::Unavailable => p.message(SUB, "Couldn’t load history. Check the target directly."),
                        History::Recent(rows) if rows.is_empty() => {
                            p.message(SUB, "No matches in the last 20 operations.");
                        }
                        History::Recent(rows) => {
                            p.message(SUB, "These entries may belong to other requests.");
                            for row in rows {
                                let time = timestamp(row.started_at);
                                p.rule();
                                p.message(WHITE, &format!("#{} · {} · {time}", row.id, row.state));
                            }
                        }
                    }
                }
                Phase::Finished(title, message, ink) => {
                    p.heading(title, "");
                    p.message(*ink, message);
                }
            }
        });
    }
}

fn timestamp(started_at: Option<u64>) -> String {
    let Some(seconds) = started_at.and_then(|t| libc::time_t::try_from(t).ok()) else {
        return "Time unknown".into();
    };
    let mut out = std::mem::MaybeUninit::<libc::tm>::uninit();
    // gmtime_r initializes the caller-owned struct on success.
    let tm = unsafe {
        if libc::gmtime_r(&seconds, out.as_mut_ptr()).is_null() {
            return "Time unknown".into();
        }
        out.assume_init()
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
        i64::from(tm.tm_year) + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

fn impact(p: &mut Page<'_, Action>, preview: &Preview, target: &Target) {
    if !preview.blockers.is_empty() {
        p.heading("Shutdown blocked", "");
        for reason in &preview.blockers {
            p.message(WARN, &reason.message);
        }
    }
    p.heading("Impact", "");
    if let Some(hostname) = &preview.identity.hostname
        && hostname != &target.host
        && hostname != &target.name
    {
        p.y += p.lines(p.x, p.y, p.w, SUB, &format!("Hostname   ·   {hostname}"));
    }
    if target.vmid.is_some() {
        p.message(SUB, "Only this guest receives the request. Its services will go offline if it shuts down.");
    } else {
        if let Some(count) = preview.sessions {
            p.message(SUB, &format!("Login sessions   ·   {count}"));
        }
        if !preview.guests.is_empty() {
            p.message(SUB, "No guest will be shut down automatically.");
            for g in &preview.guests {
                let kind = match g.kind.as_str() {
                    "container" => "CT",
                    "vm" => "VM",
                    _ => "Guest",
                };
                p.rule();
                p.message(
                    if g.status == "stopped" { SUB } else { WARN },
                    &format!("{kind} {}   ·   {}   ·   {}", g.vmid, g.name.as_deref().unwrap_or("Unnamed"), g.status),
                );
            }
        } else {
            p.message(SUB, "This machine and its services will go offline.");
        }
    }
    for job in &preview.active_jobs {
        p.message(
            if job.blocking { WARN } else { SUB },
            &format!("{}   ·   {}   ·   {}", job.source, job.kind, job.subject),
        );
    }
    for warning in &preview.warnings {
        p.message(WARN, warning);
    }
}
