//! Opt-in presentation measurements. Never use a virtual seat
//! on a real display, even when another window steals focus during a run.
use super::{Config, Page, Shell};
use crate::engine::Command;
use std::time::{Duration, Instant};
use winit::window::Window;

static FIXTURE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub(crate) fn diagnostic() -> bool {
    FIXTURE.load(std::sync::atomic::Ordering::Relaxed)
}

static LIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub(crate) fn live() -> bool {
    LIVE.load(std::sync::atomic::Ordering::Relaxed)
}

static BROWSER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub(crate) fn browser() -> bool {
    BROWSER.load(std::sync::atomic::Ordering::Relaxed)
}
pub(crate) fn report_guest(code: bool) -> bool {
    if code { diagnostic() || live() } else { browser() }
}

pub(crate) struct Run {
    parent: Option<crate::guest_surface::ParentClock>,
    tab: Option<u64>,
    origin: String,
    start: Instant,
    index: u32,
}

impl Run {
    pub fn new(config: &Config) -> Option<Self> {
        let run = |origin: String| Self { origin, start: Instant::now(), index: 0, parent: None, tab: None };
        if std::env::var("SUPERLAB_CODE_BENCH").as_deref() == Ok("local-browser") {
            let site = if config.stdin && std::env::var_os("LAB_RUN").is_some() {
                let local = config.code.as_deref()?;
                local.strip_prefix("http://127.0.0.1:")?.parse::<u16>().ok().filter(|p| *p >= 10240)?;
                local.to_owned()
            } else if !config.stdin {
                "https://docs.python.org/3/library/stdtypes.html".to_owned()
            } else {
                return None;
            };
            BROWSER.store(true, std::sync::atomic::Ordering::Relaxed);
            return Some(run(site));
        }
        let origin = config.code.as_ref()?;
        if !config.stdin
            && origin == crate::local_t3::LOCAL_T3_ORIGIN
            && std::env::var("SUPERLAB_CODE_BENCH").as_deref() == Ok("local-code")
        {
            LIVE.store(true, std::sync::atomic::Ordering::Relaxed);
            return Some(run(origin.clone()));
        }
        let fixture = |value: &str| {
            value.strip_prefix("http://127.0.0.1:").and_then(|p| p.parse::<u16>().ok()).is_some_and(|p| p >= 10240)
        };
        (config.stdin
            && fixture(origin)
            && fixture(&config.hub)
            && std::env::var("SUPERLAB_CODE_BENCH").as_deref() == Ok("physical"))
        .then(|| {
            FIXTURE.store(true, std::sync::atomic::Ordering::Relaxed);
            run(origin.clone())
        })
    }
    pub fn step(&mut self, shell: &mut Shell, window: &std::sync::Arc<Window>) -> Option<Instant> {
        if browser() {
            return self.browser_run(shell, window);
        }
        if live() {
            return self.local(shell, window);
        }
        let deadline = |ms| self.start + Duration::from_millis(ms);
        let t = match self.index {
            0 => 1500,
            1 => 3000,
            2..=81 => 4000 + u64::from(self.index - 2) * 100,
            82..=981 => 12000 + u64::from(self.index - 82) * 10,
            982 => 21000,
            _ => 30000,
        };
        if Instant::now() < deadline(t) {
            return Some(deadline(t));
        }
        let scale = window.scale_factor();
        let send = |s: &Shell, cmd| s.host.bench_input(&self.origin, cmd);
        let at = crate::code_timing::now;
        match self.index {
            0 => {
                if shell.login.is_some() || shell.settings.origins().0 != self.origin {
                    shell.quit = true;
                    return None;
                }
                shell.navigate(Page::Code.into(), true, true);
                shell.redraw = true;
            }
            1 => {
                let size = window.inner_size();
                let hz = window.current_monitor().and_then(|m| m.refresh_rate_millihertz()).unwrap_or_default();
                eprintln!("BENCH window {} {} {scale} {hz}", size.width, size.height);
                send(shell, Command::Focus(true));
                for down in [true, false] {
                    send(
                        shell,
                        Command::Button { x: 50. * scale, y: 35. * scale, button: 0, down, count: 1, modifiers: 0 },
                    );
                }
                send(shell, Command::Move { x: 170. * scale, y: 300. * scale, modifiers: 0 });
            }
            2..=81 | 982 => {
                let (key, code) = if self.index == 982 {
                    eprintln!("BENCH stream {}", at());
                    ("Enter", "Enter")
                } else {
                    eprintln!("BENCH key {}", at());
                    if self.index.is_multiple_of(2) { ("a", "KeyA") } else { ("w", "KeyW") }
                };
                for down in [true, false] {
                    send(
                        shell,
                        Command::Key {
                            key: key.into(),
                            code: code.into(),
                            text: key.into(),
                            down,
                            repeat: false,
                            modifiers: 0,
                        },
                    );
                }
            }
            82..=981 => {
                if self.index == 82 {
                    eprintln!("BENCH scroll {}", at());
                }
                send(
                    shell,
                    Command::Scroll { x: 170. * scale, y: 300. * scale, dx: 0., dy: 48. * scale, modifiers: 0 },
                );
            }
            _ => {
                eprintln!("BENCH done {}", at());
                shell.quit = true;
                return None;
            }
        }
        self.index += 1;
        Some(Instant::now())
    }

    fn local(&mut self, shell: &mut Shell, window: &Window) -> Option<Instant> {
        let due = self.start
            + Duration::from_millis(match self.index {
                0 => 3200,
                1 => 6900,
                2..=81 => 8000 + u64::from(self.index - 2) * 100,
                82..=881 => 17000 + u64::from(self.index - 82) * 10,
                _ => 25000,
            });
        if Instant::now() < due {
            return Some(due);
        }
        let size = window.inner_size();
        let (x, y) = (size.width as f64 * 0.6, size.height as f64 * 0.46);
        let send = |cmd| shell.host.bench_input(&self.origin, cmd);
        match self.index {
            0 => {
                if shell.login.is_some() || shell.settings.origins().0 != self.origin {
                    shell.quit = true;
                    return None;
                }
                shell.navigate(Page::Code.into(), true, true);
                shell.redraw = true;
            }
            1 => {
                eprintln!(
                    "BENCH window {} {} {} {}",
                    size.width,
                    size.height,
                    window.scale_factor(),
                    window.current_monitor().and_then(|m| m.refresh_rate_millihertz()).unwrap_or_default()
                );
                send(Command::Focus(true));
                send(Command::Move { x, y, modifiers: 0 });
            }
            2..=81 => send(Command::MeasureComposer(self.index.is_multiple_of(2))),
            82..=881 => {
                if self.index == 82 {
                    eprintln!("BENCH scroll {}", crate::code_timing::now());
                }
                let dy = if (self.index - 82) % 200 < 100 { -12. } else { 12. };
                send(Command::Scroll { x, y, dx: 0., dy: dy * window.scale_factor(), modifiers: 0 });
            }
            _ => {
                eprintln!("BENCH done {}", crate::code_timing::now());
                shell.quit = true;
                return None;
            }
        }
        self.index += 1;
        Some(Instant::now())
    }

    // Only edit the native address field. No Enter, external input injection
    // or simulated page clicks, even if a public site redirects or unloads.
    fn browser_run(&mut self, shell: &mut Shell, window: &std::sync::Arc<Window>) -> Option<Instant> {
        use crate::ui::{Input, Screen};
        if let Some(p) = &mut self.parent {
            p.drain();
        }
        let due = self.start
            + Duration::from_millis(match self.index {
                0 => 3200,
                1 => 7600,
                2..=21 => 8000 + u64::from(self.index - 2) * 160,
                22..=62 => 11500 + u64::from(self.index - 22) * 110,
                63 => 16100,
                64 => 16600,
                65..=864 => 17000 + u64::from(self.index - 65) * 10,
                _ => 25000,
            });
        if Instant::now() < due {
            return Some(due);
        }
        if shell.login.is_some()
            || !Page::Browser.enabled()
            || (self.index > 0
                && (self.tab.is_none()
                    || self.tab != shell.host.browser.active_tab()
                    || shell.route.page != Page::Browser))
        {
            shell.quit = true;
            return None;
        }
        let size = window.inner_size();
        let (x, y) = (size.width as f64 * 0.55, size.height as f64 * 0.43);
        let at = crate::code_timing::now;
        match self.index {
            0 => {
                self.tab = shell.host.browser.bench_tab(&self.origin);
                if self.tab.is_none() {
                    shell.quit = true;
                    return None;
                }
                shell.navigate(Page::Browser.into(), true, true);
                shell.host.drain_browser_commands();
                shell.redraw = true;
            }
            1 => {
                eprintln!(
                    "BENCH window {} {} {} {}",
                    size.width,
                    size.height,
                    window.scale_factor(),
                    window.current_monitor().and_then(|m| m.refresh_rate_millihertz()).unwrap_or_default()
                );
                self.parent = crate::guest_surface::ParentClock::new(window);
            }
            2..=63 => {
                let action = match self.index {
                    2..=22 if self.index.is_multiple_of(2) => {
                        let Some((x, y)) = shell.host.browser.bench_field() else {
                            shell.quit = true;
                            return None;
                        };
                        let stamp = at();
                        eprintln!("BENCH click {stamp}");
                        if let Some(clock) = &self.parent {
                            clock.request(stamp);
                        }
                        shell.host.click(x, y)
                    }
                    23..=62 => {
                        if !shell.host.browser.bench_editing() {
                            shell.quit = true;
                            return None;
                        }
                        let stamp = at();
                        eprintln!("BENCH key {stamp}");
                        if let Some(clock) = &self.parent {
                            clock.request(stamp);
                        }
                        shell.host.input(if self.index.is_multiple_of(2) {
                            Input::Backspace
                        } else {
                            Input::Text("a".into())
                        })
                    }
                    _ => shell.host.input(Input::Escape),
                };
                shell.effects(action, false);
                shell.redraw = true;
            }
            64 => shell.host.bench_browser_input(Command::Move { x, y, modifiers: 0 }),
            65..=864 => {
                if self.index == 65 {
                    eprintln!("BENCH scroll {}", at());
                }
                let dy = if (self.index - 65) % 200 < 100 { 12. } else { -12. };
                shell.host.bench_browser_input(Command::Scroll {
                    x,
                    y,
                    dx: 0.,
                    dy: dy * window.scale_factor(),
                    modifiers: 0,
                });
            }
            _ => {
                eprintln!("BENCH done {}", at());
                shell.quit = true;
                return None;
            }
        }
        self.index += 1;
        Some(Instant::now())
    }
}
