//! Aggregate only timestamps for the visible Code guest. A key is paired with
//! the first presented commit *submitted after* it. No pixel or key inspection.
use serde_json::json;
use std::{
    collections::VecDeque,
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

static LOG: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

// Only fixed diagnostics and driver metadata, never Chromium stderr or page events.
pub fn log(message: &str) {
    let Some(path) = LOG.get() else { return };
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    let line = format!("{stamp} {}\n", message.chars().filter(|c| !c.is_control()).take(256).collect::<String>());
    let Ok(mut file) =
        fs::OpenOptions::new().append(true).create(true).custom_flags(libc::O_NOFOLLOW).mode(0o600).open(path)
    else {
        return;
    };
    if file.metadata().is_ok_and(|m| m.len() + line.len() as u64 > 32768) && file.set_len(0).is_err() {
        return;
    }
    let _ = file.write_all(line.as_bytes());
}

static STATE: LazyLock<Mutex<Samples>> = LazyLock::new(Default::default);
const MINUTE: Duration = Duration::from_secs(60);
const CAP: usize = 6000;

pub enum Frame {
    Submitted(i64),
    Presented { at: i64, refresh: u32, nominal: Option<u32> },
    Discarded,
}

#[derive(Clone, Copy, Default)]
struct Presentation {
    interval: Option<u32>,
    latency: Option<u32>,
    // Thousandths of a refresh period, just as the other samples are thousandths of a millisecond.
    vblanks: Option<u32>,
    nominal: bool,
    pre_commit_gap: Option<u32>,
    hitch: Option<u32>,
}

// Both directions are flushed once per dispatch batch. Measure the oldest
// request of each kind through its flush, including any work in between.
#[derive(Default)]
pub struct Forwarding {
    pub attach: Option<i64>,
    pub commit: Option<i64>,
    pub callback: Option<i64>,
}

impl Forwarding {
    pub fn flushed(&mut self, guest: Option<i64>) {
        if guest.is_none() && self.commit.is_none() && self.attach.is_none() {
            return;
        }
        let host = now();
        let batch = std::mem::take(self);
        let mut s = STATE.lock().unwrap();
        if s.visible_since.is_none() || !s.path.starts_with("Wayland") {
            return;
        }
        if let Some(start) = batch.attach {
            push(&mut s.attach, micros(host - start), CAP);
        }
        if let Some(start) = batch.commit {
            push(&mut s.commit, micros(host - start), CAP);
        }
        if let Some((start, guest)) = batch.callback.zip(guest) {
            push(&mut s.callback, micros(guest - start), CAP);
        }
        s.dirty = true;
    }
}

#[derive(Default, Clone)]
struct Samples {
    path: &'static str,
    renderer: String,
    node: Option<String>,
    visible_since: Option<i64>,
    feedback: bool,
    dirty: bool,
    fallback: Option<i64>,
    last: Option<i64>,
    frames: VecDeque<Option<Presentation>>,
    attach: VecDeque<u32>,
    commit: VecDeque<u32>,
    callback: VecDeque<u32>,
    pending: VecDeque<i64>,
    keys: VecDeque<u32>,
}

pub fn stamp(clock: u32) -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime writes one timespec to the provided storage.
    unsafe { libc::clock_gettime(clock as _, &mut ts) };
    ts.tv_sec * 1_000_000_000 + ts.tv_nsec
}

pub fn now() -> i64 {
    stamp(libc::CLOCK_MONOTONIC as u32)
}

pub fn display(path: &'static str, renderer: &str, node: Option<&str>) {
    log(&format!("Code display {path}, render node {}, renderer {renderer}", node.unwrap_or("none")));
    let mut s = STATE.lock().unwrap();
    *s = Samples {
        path,
        node: node.map(String::from),
        dirty: s.visible_since.is_some(),
        renderer: renderer.chars().take(160).collect(),
        visible_since: s.visible_since,
        ..Samples::default()
    };
}

pub fn visible(show: bool) {
    let mut s = STATE.lock().unwrap();
    if show {
        s.visible_since.get_or_insert_with(now);
        s.dirty = true;
    } else {
        s.visible_since = None;
        s.pending.clear();
        s.last = None;
        s.fallback = None;
    }
}

pub fn key() {
    let mut s = STATE.lock().unwrap();
    if s.visible_since.is_some() {
        push(&mut s.pending, now(), 32);
    }
}

pub fn decoded() {
    let mut s = STATE.lock().unwrap();
    if s.visible_since.is_some() && s.path == "Chromium screencast" {
        s.fallback = Some(now());
    }
}

pub fn record(commit: i64, frame: Frame, direct: bool) {
    let mut s = STATE.lock().unwrap();
    // A warm guest may commit while hidden and receive feedback on reveal.
    if s.visible_since.is_some_and(|start| commit >= start) && s.path.starts_with("Wayland") == direct {
        s.frame(commit, frame);
    }
}

fn push<T>(q: &mut VecDeque<T>, item: T, cap: usize) {
    if q.len() == cap {
        q.pop_front();
    }
    q.push_back(item);
}

fn micros(ns: i64) -> u32 {
    (ns / 1000).clamp(0, i64::from(u32::MAX)) as u32
}

impl Samples {
    fn frame(&mut self, commit: i64, frame: Frame) {
        self.feedback = !matches!(frame, Frame::Submitted(_));
        self.dirty = true;
        let at = match frame {
            Frame::Discarded => {
                push(&mut self.frames, None, CAP);
                return;
            }
            Frame::Submitted(at) | Frame::Presented { at, .. } => at,
        };
        let interval = self.last.replace(at).filter(|&last| last < at).map(|last| at - last);
        let mut sample = Presentation { interval: interval.map(micros), ..Presentation::default() };
        if let Frame::Presented { refresh, nominal, .. } = frame
            && self.path.starts_with("Wayland")
            && at >= commit
        {
            let latency = at - commit;
            sample.latency = Some(micros(latency));
            // A zero refresh is legal (e.g. VRR). Use only a known monitor
            // mode as an estimate, never the guest's synthetic 60 Hz default.
            let period = if refresh == 0 { nominal.unwrap_or(0) } else { refresh };
            if period > 0 {
                sample.nominal = refresh == 0;
                sample.vblanks = Some((latency as f64 * 1000. / f64::from(period)).round() as u32);
                // Round to the nearest vblank. A long interval with a prompt
                // presentation can be idle time or upstream work in Chromium.
                let late = i64::from(period) * 3 / 2;
                if let Some(gap) = interval.filter(|&gap| gap > late) {
                    if latency > late {
                        // Exclude idle time before the commit and time already
                        // covered by the preceding presentation.
                        sample.hitch = Some(micros(gap.min(latency)));
                    } else {
                        sample.pre_commit_gap = Some(micros(gap));
                    }
                }
            }
        }
        push(&mut self.frames, Some(sample), CAP);
        while let Some(&key) = self.pending.front()
            && key <= commit
        {
            self.pending.pop_front();
            if at >= key {
                push(&mut self.keys, micros(at - key), 512);
            }
        }
    }

    fn summary(&self) -> String {
        let frames = self.frames.iter().flatten();
        let mut keys: Vec<_> = self.keys.iter().copied().collect();
        keys.sort_unstable();
        let intervals = stats(frames.clone().filter_map(|f| f.interval));
        let mut report = json!({
            "path":self.path,"renderer":self.renderer,"render_node":self.node,
            "source":if self.feedback {"wp_presentation"} else {"submission"},
            "intervals":intervals["n"],"frame_ms":intervals,
            "dropped_frames":self.feedback.then_some(self.frames.len()-frames.clone().count()),
            "keys":keys.len(),"key_to_next_frame_p95_ms":percentile(&keys,95)
        });
        if self.path.starts_with("Wayland") {
            report["commit_forward_ms"] = stats(self.commit.iter().copied());
            report["attach_forward_ms"] = stats(self.attach.iter().copied());
            report["callback_forward_ms"] = stats(self.callback.iter().copied());
            if self.feedback {
                report["commit_to_present_ms"] = stats(frames.clone().filter_map(|f| f.latency));
                report["commit_to_present_vblanks"] = stats(frames.clone().filter_map(|f| f.vblanks));
                report["nominal_refresh_samples"] = json!(frames.clone().filter(|f| f.nominal).count());
                report["pre_commit_gap_ms"] = stats(frames.clone().filter_map(|f| f.pre_commit_gap));
                report["hitch_ms"] = stats(frames.filter_map(|f| f.hitch));
            }
        }
        report.to_string() + "\n"
    }
}

fn percentile(v: &[u32], p: usize) -> Option<f64> {
    (!v.is_empty()).then(|| f64::from(v[(v.len() * p).div_ceil(100) - 1]) / 1000.)
}

fn stats(values: impl Iterator<Item = u32>) -> serde_json::Value {
    let mut v: Vec<_> = values.collect();
    v.sort_unstable();
    json!({"n": v.len(), "p50": percentile(&v,50), "p95": percentile(&v,95),
        "p99": percentile(&v,99), "max": percentile(&v,100)})
}

// Use the existing event-loop deadline. No worker, polling, or writes when idle.
pub struct Report {
    parent: Option<Option<crate::guest_surface::ParentClock>>,
    file: std::path::PathBuf,
    due: Option<Instant>,
    allowed: Instant,
}
impl Report {
    pub fn new(root: &Path) -> Self {
        let _ = LOG.set(root.join("code-display.log"));
        let file = root.join("code-timing.json");
        let age = file.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).unwrap_or(MINUTE);
        Self { parent: None, file, due: None, allowed: Instant::now() + MINUTE.saturating_sub(age) }
    }

    // Return the submit timestamp when no compositor clock is available.
    pub fn before_present(&mut self, window: &std::sync::Arc<winit::window::Window>) -> Option<i64> {
        let decoded = STATE.lock().unwrap().fallback.take()?;
        let clock = self.parent.get_or_insert_with(|| crate::guest_surface::ParentClock::new(window));
        if let Some(c) = clock {
            c.request(decoded);
            None
        } else {
            Some(decoded)
        }
    }

    pub fn tick(&mut self, now: Instant, quitting: bool) -> Option<Instant> {
        if let Some(Some(clock)) = &mut self.parent {
            clock.drain();
        }
        let mut s = STATE.lock().unwrap();
        if s.visible_since.is_none() || s.path != "Chromium screencast" {
            self.parent = None;
        }
        if s.visible_since.is_none() && !s.dirty {
            self.due = None;
            return None;
        }
        let due = *self.due.get_or_insert_with(|| (now + Duration::from_secs(45)).max(self.allowed));
        if !quitting && now < due {
            return Some(due);
        }
        self.due = s.visible_since.is_some().then_some(now + MINUTE);
        if s.dirty && now >= self.allowed {
            let snapshot = s.clone();
            s.dirty = false;
            drop(s);
            let line = snapshot.summary();
            self.allowed = now + MINUTE;
            let tmp = self.file.with_extension(format!("{}.tmp", std::process::id()));
            if let Ok(mut file) = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)
                && (file.write_all(line.as_bytes()).is_err() || fs::rename(&tmp, &self.file).is_err())
            {
                let _ = fs::remove_file(tmp);
            }
        }
        self.due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_count_long_intervals_with_a_late_commit_as_hitches() {
        let mut s = Samples { path: "Wayland DMA-BUF", ..Samples::default() };
        let presented = |at| Frame::Presented { at, refresh: 10_000_000, nominal: Some(16_666_667) };
        s.frame(1_000_000, presented(10_000_000));
        // Same 60 ms between presentations. Only the second commit was waiting.
        s.frame(65_000_000, presented(70_000_000));
        s.frame(71_000_000, presented(130_000_000));
        s.frame(131_000_000, presented(140_000_000));
        let report: serde_json::Value = serde_json::from_str(&s.summary()).unwrap();
        assert_eq!(report["intervals"], 3);
        assert_eq!(report["frame_ms"]["p99"], 60.);
        assert_eq!(report["pre_commit_gap_ms"]["n"], 1);
        assert_eq!(report["hitch_ms"]["n"], 1);
        assert_eq!(report["hitch_ms"]["max"], 59.);
        assert_eq!(report["commit_to_present_ms"]["max"], 59.);
        assert_eq!(report["commit_to_present_vblanks"]["max"], 5.9);
        assert_eq!(report["nominal_refresh_samples"], 0);
        assert!(s.summary().len() < 2048);
    }

    #[test]
    fn missing_refresh_uses_only_a_known_mode_and_submission_is_not_feedback() {
        let mut s = Samples { path: "Wayland shared memory", ..Samples::default() };
        s.frame(0, Frame::Presented { at: 10_000_000, refresh: 0, nominal: None });
        s.frame(11_000_000, Frame::Presented { at: 40_000_000, refresh: 0, nominal: Some(10_000_000) });
        s.frame(41_000_000, Frame::Presented { at: 70_000_000, refresh: 0, nominal: None });
        let report: serde_json::Value = serde_json::from_str(&s.summary()).unwrap();
        assert_eq!(report["commit_to_present_ms"]["n"], 3);
        assert_eq!(report["commit_to_present_vblanks"]["n"], 1);
        assert_eq!(report["nominal_refresh_samples"], 1);
        assert_eq!(report["hitch_ms"]["n"], 1);
        s.frame(71_000_000, Frame::Submitted(71_000_000));
        let report: serde_json::Value = serde_json::from_str(&s.summary()).unwrap();
        assert!(report.get("hitch_ms").is_none());
        assert_eq!(report["source"], "submission");
    }

    #[test]
    fn discarded_and_older_commits_do_not_ack_keys() {
        let mut s = Samples::default();
        let presented = |at| Frame::Presented { at, refresh: 10_000_000, nominal: None };
        s.pending.extend([3_000_000, 19_000_000]);
        s.frame(1_000_000, presented(10_000_000));
        s.frame(8_000_000, Frame::Discarded);
        assert!(s.keys.is_empty());
        s.frame(15_000_000, presented(20_000_000));
        s.frame(23_000_000, presented(40_000_000));
        let report: serde_json::Value = serde_json::from_str(&s.summary()).unwrap();
        assert_eq!(report["key_to_next_frame_p95_ms"], 21.);
        assert_eq!(report["keys"], 2);
        assert_eq!(report["dropped_frames"], 1);
        assert_eq!(report["frame_ms"]["p50"], 10.);
        assert_eq!(report["frame_ms"]["p99"], 20.);
        for i in 0..6100 {
            s.frame(0, presented(50_000_000 + 1000 * i));
        }
        assert_eq!(s.frames.len(), 6000);
        assert!(s.summary().len() < 2048);
    }
}
