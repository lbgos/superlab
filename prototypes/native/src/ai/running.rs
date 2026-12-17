use super::*;

const LINE: i32 = 46;
use std::collections::{BTreeMap, HashSet};

#[derive(Deserialize, serde::Serialize)]
pub(super) struct Status {
    agents: Source<Vec<Process>>,
    gpus: Source<Vec<Gpu>>,
    heartbeats: Vec<Beat>,
    alerts: Vec<Alert>,
}

#[derive(Deserialize, serde::Serialize)]
struct Alert {
    kind: String,
    subject: String,
}

#[derive(Deserialize, serde::Serialize)]
struct Beat {
    kind: String,
    id: String,
    state: String,
    model: Option<String>,
    metrics: BTreeMap<String, f64>,
    at: Option<u64>,
}

#[derive(Deserialize, serde::Serialize)]
struct Process {
    name: String,
    pid: Option<u32>,
    state: String,
    cpu_secs: Option<f64>,
    rss_kb: Option<u64>,
    age_secs: Option<u64>,
}

#[derive(Deserialize, serde::Serialize)]
struct Gpu {
    id: String,
    name: String,
    util_pct: Option<f64>,
    mem_used_mb: Option<f64>,
    mem_total_mb: Option<f64>,
    temp_c: Option<f64>,
    power_w: Option<f64>,
}

fn duration(t: u64, cpu: bool) -> String {
    match t {
        86400.. if !cpu => format!("{}d {}h", t / 86400, t % 86400 / 3600),
        3600.. => format!("{}h {:02}m", t / 3600, t % 3600 / 60),
        60.. if cpu => format!("{}m {:02}s", t / 60, t % 60),
        60.. => format!("{}m", t / 60),
        _ => format!("{t}s"),
    }
}

fn memory(kb: u64) -> String {
    if kb >= 1048576 {
        format!("{:.1} GiB", kb as f64 / 1048576.)
    } else if kb >= 1024 {
        format!("{:.0} MiB", kb as f64 / 1024.)
    } else {
        format!("{kb} KiB")
    }
}

#[derive(Default)]
pub(super) struct Running {
    pub feed: Feed<Status>,
    pub cached: bool,
    pub enabled: bool,
    pub asking: bool,
    pub advice: Option<Result<String, String>>,
    pub target: Option<String>,
    pub jump: bool,
}

impl Running {
    pub fn label(&self) -> String {
        self.feed.data.as_ref().map_or_else(
            || "Running".into(),
            |s| format!("Running {}", s.heartbeats.len() + s.agents.data.as_ref().map_or(0, Vec::len)),
        )
    }

    pub fn triage(&mut self, status: u16, body: Value) {
        if !self.asking {
            self.enabled = status == 200 && body["enabled"] == true;
            return;
        }
        self.asking = false;
        self.advice = Some(if (200..300).contains(&status) {
            body["advice"].as_str().filter(|s| !s.is_empty()).map(str::to_owned).ok_or_else(|| "Empty response".into())
        } else {
            Err(failure(status))
        });
    }

    pub fn draw(&mut self, p: &mut Page) -> Option<i32> {
        let (x, w) = (p.x, p.w);
        let phone = w < 560;
        // The hero counts each section once; the headings below add only what a count cannot say.
        let count = |n: Option<usize>, label| n.map(|n| Stat::count(label, n, WHITE));
        let data = self.feed.data.as_ref();
        let stats: Vec<_> = [
            count(data.map(|s| s.heartbeats.len()), "Sessions"),
            count(data.and_then(|s| s.agents.data.as_ref().map(Vec::len)), "Processes"),
            count(data.and_then(|s| s.gpus.data.as_ref().map(Vec::len)), "GPUs"),
        ]
        .into_iter()
        .flatten()
        .collect();
        p.hero(&stats, 0);
        if let Some(advice) = &self.advice {
            match advice {
                Ok(text) => {
                    p.note(text, WHITE);
                    p.note("Shared anonymous alert counts only.", DIM);
                }
                Err(e) => p.note(&format!("Advice unavailable · {e}"), RED),
            }
        }
        let s = self.feed.show(p, "running agents")?;
        let mut target_y = None;
        let silent: HashSet<_> = s.alerts.iter().filter(|a| a.kind == "stale").map(|a| a.subject.as_str()).collect();
        let mut beats: Vec<_> =
            s.heartbeats.iter().map(|b| (silent.contains(format!("{}:{}", b.kind, b.id).as_str()), b)).collect();
        beats.sort_by_key(|(off, b)| (*off, &b.kind, &b.id));
        let y = p.y.max(p.top);
        let sessions = beats.iter().map(|(_, b)| (&b.id, None));
        let processes = s.agents.data.iter().flatten().map(|a| (&a.name, a.pid));
        let gpus = s.gpus.data.iter().flatten().map(|gpu| (&gpu.id, None));
        p.c.motion.rows(Area { x, y, w, h: p.c.height() - y }, sessions.chain(processes).chain(gpus));
        let quiet = beats.iter().filter(|(off, _)| *off).count();
        let summary = if quiet > 0 { format!("{quiet} silent") } else { String::new() };
        if heading(p, Section::Sessions, "Sessions", &summary) {
            if beats.is_empty() {
                p.note("No heartbeats", DIM);
            } else {
                let cols = [("Source", 0), ("State", 26), ("Model", 38), ("Metrics", 58), ("Heartbeat", 86)];
                headers(p, &cols);
                for (off, b) in beats {
                    let selected = self.target.as_deref() == Some(&format!("session:{}/{}", b.kind, b.id));
                    highlight(p, selected, &mut target_y);
                    let live = matches!(
                        b.state.to_ascii_lowercase().as_str(),
                        "ok" | "running" | "active" | "busy" | "idle" | "ready" | "up"
                    );
                    let state = if off { "silent" } else { &b.state };
                    let ink = if off || !live { WARN } else { MINT };
                    let metrics = b
                        .metrics
                        .iter()
                        .map(|(k, v)| format!("{k} {}", (v * 10.).round() / 10.))
                        .collect::<Vec<_>>()
                        .join("  ·  ");
                    let age = b
                        .at
                        .map_or_else(|| "—".into(), |t| if self.cached { header::age(t) } else { relative(t, p.now) });
                    let name = format!("{}   ·   {}", b.id, b.kind);
                    if let Some(t) = b.at {
                        let area = if phone {
                            Area { x, y: p.y, w, h: 33 }
                        } else {
                            Area { x: x + w * 86 / 100, y: p.y, w: w * 14 / 100, h: LINE }
                        };
                        p.hints.push((area, stamp(t)));
                    }
                    let model = b.model.as_deref().unwrap_or("—");
                    row(
                        p,
                        &cols,
                        &name,
                        Some(ink),
                        &[
                            Field::plain(state, if off { WARN } else { SUB }),
                            Field::plain(model, SUB),
                            Field::plain(&metrics, WHITE),
                            Field::plain(&age, if off || self.cached { WARN } else { DIM }),
                        ],
                    );
                }
            }
        }
        p.y += 26;
        let processes = s.agents.data.as_deref().unwrap_or_default();
        let total = processes.iter().map(|a| a.rss_kb).sum::<Option<u64>>();
        let summary =
            total.filter(|_| !processes.is_empty()).map_or(String::new(), |n| format!("{} resident", memory(n)));
        if heading(p, Section::Processes, "Processes", &summary)
            && let Some(procs) = s.agents.show(p, "Processes")
        {
            if procs.is_empty() {
                p.note("No agent processes running", DIM);
            } else {
                let mut procs: Vec<_> = procs.iter().collect();
                procs.sort_by_key(|a| (std::cmp::Reverse(a.rss_kb), &a.name));
                let peak = procs[0].rss_kb.unwrap_or_default().max(1) as f64;
                let cols = [("Process", 0), ("PID", 28), ("State", 40), ("CPU time", 54), ("Memory", 68), ("Age", 89)];
                headers(p, &cols);
                for a in procs {
                    highlight(p, self.target.as_deref() == Some(&format!("proc:{}", a.name)), &mut target_y);
                    let state = match a.state.as_str() {
                        "R" => "running",
                        "S" => "sleeping",
                        "D" => "disk wait",
                        "T" => "stopped",
                        "t" => "traced",
                        "Z" => "zombie",
                        "I" => "idle",
                        "" => "—",
                        other => other,
                    };
                    let ink = match a.state.as_str() {
                        "R" => MINT,
                        "D" | "Z" => WARN,
                        _ => DIM,
                    };
                    let pid = a.pid.map_or_else(|| "—".into(), |n| n.to_string());
                    let cpu = a.cpu_secs.map_or_else(|| "—".into(), |t| duration(t.round() as u64, true));
                    let rss = a.rss_kb.map_or_else(|| "—".into(), memory);
                    let age = a.age_secs.map_or_else(|| "—".into(), |t| duration(t, false));
                    row(
                        p,
                        &cols,
                        &a.name,
                        Some(ink),
                        &[
                            Field::plain(&pid, DIM),
                            Field::plain(state, if ink == WARN { WARN } else { SUB }),
                            Field::plain(&cpu, WHITE),
                            Field { text: &rss, ink: WHITE, bar: a.rss_kb.map(|kb| kb as f64 / peak) },
                            Field::plain(&age, DIM),
                        ],
                    );
                }
            }
        }
        p.y += 26;
        if heading(p, Section::Gpus, "GPUs", "")
            && let Some(gpus) = s.gpus.show(p, "GPUs")
        {
            if gpus.is_empty() {
                p.note("No GPUs found", DIM);
            } else {
                let cols = [("GPU", 0), ("Utilisation", 30), ("Memory", 51), ("Temp", 79), ("Power", 90)];
                headers(p, &cols);
                for g in gpus {
                    let util = g.util_pct.map(|v| v / 100.);
                    let mem =
                        g.mem_used_mb.zip(g.mem_total_mb).filter(|(_, t)| *t > 0.).map(|(used, total)| used / total);
                    let pct = |f: Option<f64>| f.map_or_else(|| "—".into(), |f| format!("{:.0}%", f * 100.));
                    let mut details = g.id.clone();
                    if let Some((used, total)) = g.mem_used_mb.zip(g.mem_total_mb) {
                        details.push_str(&format!(" · {:.0} of {:.0} MiB", used, total));
                    }
                    p.hints.push((Area { x, y: p.y, w, h: if phone { 96 } else { LINE } }, details));
                    let temp = g.temp_c.map_or_else(|| "—".into(), |v| format!("{v:.0} °C"));
                    let power = g.power_w.map_or_else(|| "—".into(), |v| format!("{v:.0} W"));
                    row(
                        p,
                        &cols,
                        if g.name.is_empty() { &g.id } else { &g.name },
                        None,
                        &[
                            Field::meter(&pct(util), util),
                            Field::meter(&pct(mem), mem),
                            Field::plain(&temp, WHITE),
                            Field::plain(&power, SUB),
                        ],
                    );
                }
            }
        }
        if target_y.is_some() && std::mem::take(&mut self.jump) { target_y } else { None }
    }
}

fn heading(p: &mut Page, section: Section, title: &str, sub: &str) -> bool {
    let open = p.section(section, title);
    p.right(p.x + p.w, p.y + 20, p.w - p.c.measure(20, title) - 34, BODY, SUB, sub);
    p.y += 40;
    if !open {
        p.line();
    }
    open
}

fn highlight(p: &mut Page, selected: bool, target_y: &mut Option<i32>) {
    if selected {
        target_y.get_or_insert(p.y);
        p.c.rect(p.x - 9, p.y + 2, p.w + 18, LINE - 2, mix(BG, MINT, 0.12));
        p.c.rect(p.x - 9, p.y + 2, 3, LINE - 2, MINT);
    }
}

fn headers(p: &mut Page, cols: &[(&str, i32)]) {
    if p.w >= 560 {
        for &(name, offset) in cols {
            p.text(p.x + p.w * offset / 100, p.y + 14, p.w * (100 - offset) / 100, 12, DIM, name);
        }
        p.y += 28;
    }
    p.line();
}

struct Field<'a> {
    text: &'a str,
    ink: u32,
    bar: Option<f64>,
}

impl<'a> Field<'a> {
    fn plain(text: &'a str, ink: u32) -> Self {
        Self { text, ink, bar: None }
    }
    fn meter(text: &'a str, bar: Option<f64>) -> Self {
        let ink = match bar {
            Some(f) if f >= 0.95 => RED,
            Some(f) if f >= 0.85 => WARN,
            _ => WHITE,
        };
        Self { text, ink, bar }
    }
}

fn row(p: &mut Page, cols: &[(&str, i32)], name: &str, dot: Option<u32>, values: &[Field]) {
    let phone = p.w < 560;
    let y = p.y;
    let dx = if dot.is_some() { 15 } else { 0 };
    if let Some(ink) = dot {
        p.c.dot(p.x + 5, y + LINE / 2, ink);
    }
    let name_w = if phone { p.w } else { p.w * cols[1].1 / 100 - 8 } - dx;
    let mut bottom = p.wrap(p.x + dx, y + 14, name_w, WHITE, name) + 12;
    let mut col = 0;
    let mut top = bottom;
    for (i, v) in values.iter().enumerate() {
        let (label, pct) = cols[i + 1];
        let (x, y, w) = if phone {
            let span = match label {
                "Metrics" => 3,
                "Memory" if cols.len() == 6 => 2,
                "Model" => 2,
                _ => 1,
            };
            if col + span > 3 {
                col = 0;
                top = bottom;
            }
            let x = p.x + col * p.w / 3;
            let w = p.w * span / 3 - 7;
            p.text(x, top + 13, w, 12, DIM, label);
            col += span;
            (x, top + 18, w)
        } else {
            let next = cols.get(i + 2).map_or(100, |c| c.1);
            (p.x + p.w * pct / 100, y + 14, p.w * (next - pct) / 100 - 7)
        };
        bottom = bottom.max(p.wrap(x, y, w, v.ink, v.text) + 12);
        if let Some(f) = v.bar {
            let start = p.c.measure(BODY, v.text) + 10;
            p.ticks(x + start, y + 4, (w - start).min(82), f, v.ink);
        }
    }
    p.y = bottom.max(y + LINE);
    p.line();
}
