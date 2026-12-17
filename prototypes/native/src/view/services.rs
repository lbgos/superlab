use super::{Layout, fit};
use crate::{hub::Guest, paint::*, storage::shared::right};
use serde::Deserialize;

#[derive(Deserialize, serde::Serialize)]
pub struct Services {
    checks: Vec<Check>,
    pub(super) speed: Option<Speed>,
}

#[derive(Deserialize, serde::Serialize)]
struct Check {
    guest: String,
    name: String,
    up: bool,
    version: Option<String>,
    ms: u64,
}

#[derive(Deserialize, serde::Serialize)]
pub(super) struct Speed {
    stale: bool,
    data: Option<Vec<Test>>,
}

#[derive(Deserialize, serde::Serialize)]
struct Test {
    at: u64,
    failed: bool,
    download: Option<f64>,
    upload: Option<f64>,
    ping: Option<f64>,
}

impl Services {
    fn checks<'a>(&'a self, g: &Guest) -> impl Iterator<Item = &'a Check> {
        let guest = format!("{}/{}", g.host, g.vmid.unwrap_or_default());
        self.checks.iter().filter(move |c| c.guest == guest)
    }

    pub(super) fn height(&self, g: &Guest) -> i32 {
        self.checks(g).count() as i32 * ROW
    }

    pub(super) fn draw(&self, c: &mut Canvas, g: &Guest, x: i32, mut y: i32, w: i32) {
        for check in self.checks(g) {
            let base = baseline(y, ROW, BODY);
            let tone = if check.up { MINT } else { WARN };
            c.dot(x + 13, y + ROW / 2, tone);
            let version = check.version.as_deref().unwrap_or("—");
            fit(c, x + 34, base, BODY, WHITE, &check.name, w - 146 - c.measure(BODY, version).min(64));
            right(c, x + w - 104, base, BODY, DIM, version, 64);
            right(c, x + w - 60, base, BODY, tone, if check.up { "Up" } else { "Down" }, 42);
            right(c, x + w, base, BODY, SUB, &format!("{} ms", check.ms), 58);
            y += ROW;
        }
    }
}

impl Speed {
    pub(super) fn height(&self, l: &Layout) -> i32 {
        if l.right - l.left < 580 { 76 } else { 48 }
    }

    pub(super) fn draw(&self, c: &mut Canvas, l: &Layout, y: i32) {
        let (x, w) = (l.left, l.right - l.left);
        let compact = w < 580;
        let mid = y + if compact { 17 } else { 22 };
        let tests = self.data.as_deref().unwrap_or_default();
        let Some(last) = tests.last() else {
            c.dot(x + 4, mid, WARN);
            c.text(x + 18, mid + 5, BODY, SUB, "Speedtest unavailable", w - 18);
            return;
        };
        let tone = if self.stale || last.failed { WARN } else { MINT };
        c.dot(x + 4, mid, tone);
        let t = last.at as libc::time_t;
        let mut tm = std::mem::MaybeUninit::uninit();
        // SAFETY: localtime_r initializes the caller-owned structure on success.
        if !unsafe { libc::localtime_r(&t, tm.as_mut_ptr()) }.is_null() {
            let tm = unsafe { tm.assume_init() };
            let stamp = format!("{:02}/{:02}  {:02}:{:02}", tm.tm_mday, tm.tm_mon + 1, tm.tm_hour, tm.tm_min);
            c.text(x + 18, mid + 5, BODY, if self.stale { WARN } else { SUB }, &stamp, 106);
        }
        let (mut left, base) = if compact { (x, mid + 43) } else { (x + 134, mid + 5) };
        if let (Some(d), Some(u), Some(p)) = (last.download, last.upload, last.ping) {
            for (name, value, ink) in [
                ("Down", format!("{d:.1}"), MINT),
                ("Up", format!("{u:.1} Mbps"), SERIES[1]),
                ("Ping", format!("{p:.1} ms"), SUB),
            ] {
                left = c.text(left, base, 12, DIM, name, 42) + 5;
                left = c.text(left, base, BODY, ink, &value, l.right - left) + if w < 370 { 8 } else { 18 };
            }
        } else {
            left = c.text(left, base, BODY, WARN, "Test failed", 110) + 20;
        }
        if compact {
            left = x + 126
        }
        let width = l.right - left - 4;
        if width < 30 {
            return;
        }
        let peak = tests.iter().flat_map(|t| [t.download, t.upload]).flatten().fold(1., f64::max);
        let first = tests[0].at;
        for (upload, ink) in [(false, MINT), (true, SERIES[1])] {
            let mut previous = None;
            for t in tests {
                let x = left + ((t.at - first) as f64 / (last.at - first).max(1) as f64 * width as f64) as i32;
                if let Some(v) = if upload { t.upload } else { t.download } {
                    let y = mid + 13 - (v / peak * 26.) as i32;
                    if let Some(p) = previous
                        && p != (x, y)
                    {
                        c.line(0, 0, &[p, (x, y)], ink);
                    }
                    c.circle(x, y, 1.8, ink);
                    previous = Some((x, y));
                } else {
                    previous = None;
                    if !upload {
                        c.dot(x, mid, WARN)
                    }
                }
            }
        }
    }
}
