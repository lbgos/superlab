//! Timing notes on stderr while SUPERLAB_TRACE is set, one `TRACE <ms> <text>` line per event.
//! Never prints a URL, a title or page text.
use std::{fmt::Arguments, sync::OnceLock, time::Instant};

static START: OnceLock<Option<Instant>> = OnceLock::new();

fn start() -> Option<Instant> {
    *START.get_or_init(|| std::env::var_os("SUPERLAB_TRACE").is_some().then(Instant::now))
}

pub fn on() -> bool {
    start().is_some()
}

pub fn note(text: Arguments) {
    if let Some(start) = start() {
        eprintln!("TRACE {:.1} {text}", start.elapsed().as_secs_f64() * 1e3);
    }
}

macro_rules! trace {
    ($($arg:tt)*) => {
        if $crate::trace::on() {
            $crate::trace::note(format_args!($($arg)*));
        }
    };
}
