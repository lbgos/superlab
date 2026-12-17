pub(crate) mod reorder;

use serde_json::Value;

/// POST one selected byte range as the "data" field. Removing the selection cancels queued reads.
pub struct Upload {
    pub path: String,
    pub body: Value,
    pub file: std::sync::Weak<crate::shell::SelectedFile>,
    pub offset: u64,
    pub len: usize,
}

/// Only from a Save click. Dropping the owner cancels the transfer.
pub struct Download {
    pub path: String,
    pub body: Value,
    pub name: String,
    pub owner: std::sync::Weak<()>,
}

/// One representation offered by the private browser clipboard, read from Chromium's data source.
pub struct ClipboardData {
    pub mime: String,
    pub pipe: std::io::PipeReader,
}

/// The shell performs I/O and routes replies to the screen that requested them.
pub enum Effect {
    StartModelServer(crate::hub::power::Target),
    Get(String),
    Post(String, Value),
    Put(String, Value),
    PickFile,
    Upload(Upload),
    SaveDownload(Download),
    /// A web hash route, including any query.
    Navigate(String),
    /// A browser or app URL.
    External(String),
    Copy(String),
    CopyData(Vec<ClipboardData>),
    Focus(bool),
    Redraw,
    Restart,
    Logout,
}

#[derive(Clone)]
pub enum Input {
    Enter,
    Escape,
    Tab,
    BackTab,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    Text(String),
    Drop(Result<std::sync::Arc<crate::shell::SelectedFile>, &'static str>),
    Shortcut(char),
    Hover(i32, i32),
    Scroll(i32),
    Blur,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Area {
    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x.saturating_add(self.w) && y < self.y.saturating_add(self.h)
    }
}

/// A noun that agrees with its count: one guest, two guests.
pub fn units<N: PartialEq + From<u8>>(n: N, unit: &str) -> String {
    if n == N::from(1) { unit.into() } else { format!("{unit}s") }
}

/// A count with its noun: "1 guest", "4 guests".
pub fn count<N: PartialEq + From<u8> + std::fmt::Display + Copy>(n: N, unit: &str) -> String {
    format!("{n} {}", units(n, unit))
}

pub trait Screen {
    /// The screen owns input over the whole window, including the rail.
    fn popup_open(&self) -> bool {
        false
    }

    /// Shown means the current page with the window mapped and not occluded, regardless of focus.
    fn visibility(&mut self, _shown: bool) -> Vec<Effect> {
        Vec::new()
    }

    fn enter(&mut self, _query: &str) -> Vec<Effect> {
        Vec::new()
    }

    fn update(&mut self, _path: &str, _status: u16, _body: Value) -> Vec<Effect> {
        Vec::new()
    }

    fn input(&mut self, _event: Input) -> Vec<Effect> {
        Vec::new()
    }

    /// The character before the caret of the focused text field, for dictation to continue from.
    fn before_caret(&self) -> Option<char> {
        None
    }

    fn click(&mut self, _x: i32, _y: i32) -> Vec<Effect> {
        Vec::new()
    }

    /// End a left-button gesture on release or window focus loss.
    fn release(&mut self, _x: i32, _y: i32) -> Vec<Effect> {
        Vec::new()
    }

    /// An opaque destination identity while the screen accepts file selections.
    fn drop_target(&self) -> Option<&str> {
        None
    }

    fn secondary_click(&mut self, _x: i32, _y: i32) -> Vec<Effect> {
        Vec::new()
    }

    fn refresh(&mut self) -> Vec<Effect> {
        Vec::new()
    }

    /// Whether the logical point is over an enabled hit target. The shell shows a pointer cursor there.
    fn clickable(&self, _x: i32, _y: i32) -> bool {
        false
    }

    fn draw(&mut self, c: &mut crate::paint::Canvas, area: Area);
}
