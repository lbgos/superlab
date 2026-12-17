use super::address;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    env, fs, io,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use url::Url;

pub(super) const SPACES: usize = 12;
pub(super) const TABS: usize = 60;
const CLOSED: usize = 20;
// Keep room for every pin from sessions that allowed nine per space.
const LEGACY_PINS: usize = 9;
pub(super) const PINS: usize = SPACES * LEGACY_PINS;
pub(super) const BOOKMARKS: usize = 300;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Page {
    pub url: String,
    pub title: String,
}

impl Page {
    pub fn new_tab() -> Self {
        Self { url: String::new(), title: "New tab".into() }
    }

    pub fn blank(&self) -> bool {
        self.url.is_empty()
    }

    pub fn web(&self) -> bool {
        matches!(self.url.split_once("://"), Some(("http" | "https", _)))
    }

    pub fn extensions() -> Self {
        Self { url: "chrome://extensions/".into(), title: "Extensions".into() }
    }

    pub fn manager(&self) -> bool {
        self.url == "chrome://extensions/"
    }

    fn restorable(&self) -> bool {
        self.blank() || self.manager() || self.web()
    }

    fn validate_tab(&mut self) -> bool {
        if self.blank() {
            *self = Self::new_tab();
            true
        } else if self.manager() {
            *self = Self::extensions();
            true
        } else {
            self.validate()
        }
    }

    pub fn new(url: &Url, title: &str) -> Self {
        let kept = address::safe(url);
        let mut title = if kept == *url { address::label(title, 120) } else { String::new() };
        if title.is_empty() {
            title = kept.host_str().unwrap_or_default().trim_start_matches("www.").to_owned();
        }
        Self { url: kept.into(), title }
    }

    fn validate(&mut self) -> bool {
        let Some(url) = address::external(&self.url) else { return false };
        *self = Self::new(&url, &self.title);
        true
    }

    pub fn same(&self, other: &Self) -> bool {
        self.url.trim_end_matches('/') == other.url.trim_end_matches('/')
    }
}

#[derive(Default)]
pub(super) struct Runtime {
    pub opener: Option<u64>,
    pub live: bool,
    pub loading: bool,
    pub failed: bool,
    pub back: bool,
    pub forward: bool,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Tab {
    pub id: u64,
    pub page: Page,
    #[serde(skip)]
    pub runtime: Runtime,
}

#[derive(Serialize, Deserialize)]
pub(super) struct ClosedTab {
    pub index: usize,
    pub page: Page,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Space {
    pub id: String,
    pub name: String,
    pub active: Option<u64>,
    pub mru: Vec<u64>,
    pub split: Option<[u64; 2]>,
    pub divider: Option<u16>,
    #[serde(serialize_with = "saved_tabs")]
    pub tabs: Vec<Tab>,
    pub closed: Vec<ClosedTab>,
    #[serde(skip)]
    pub extensions: Option<Vec<crate::engine::Extension>>,
    #[serde(skip)]
    pub installing: HashMap<String, super::extensions::InstallPhase>,
    #[serde(skip)]
    pub reviews: Vec<(u64, crate::engine::Extension)>,
    #[serde(skip)]
    pub updated: Option<String>,
    pub unblocked: Vec<String>,
    pub sidebar: super::sidebar::Sidebar,
    #[serde(rename = "pins", skip_serializing)]
    legacy_pins: Vec<Page>,
    pub bookmarks: Vec<Page>,
    pub history: Vec<Page>,
}

// Installed extension pages can only be opened by the engine. Session
// restore must not become another way to navigate to one.
fn saved_tabs<S: serde::Serializer>(tabs: &[Tab], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(tabs.iter().filter(|t| t.page.restorable()))
}

impl Space {
    pub fn remember(&mut self) {
        let mut seen = HashSet::new();
        self.mru = self
            .active
            .into_iter()
            .chain(self.mru.iter().copied())
            .chain(self.tabs.iter().map(|t| t.id))
            .filter(|&id| self.tabs.iter().any(|t| t.id == id) && seen.insert(id))
            .collect();
    }

    pub fn remove_pane(&mut self, id: u64) -> Option<u64> {
        let pair = self.split.filter(|pair| pair.contains(&id))?;
        self.split = None;
        pair.into_iter().find(|&other| other != id)
    }

    pub fn close(&mut self, index: usize, pins: &[Page]) -> bool {
        let tab = self.tabs.remove(index);
        self.sidebar.remove(tab.id);
        self.sidebar.prune(&self.tabs, pins);
        if tab.page.restorable() {
            self.closed.insert(0, ClosedTab { index, page: tab.page });
            self.closed.truncate(CLOSED);
        }
        let partner = self.remove_pane(tab.id);
        if self.active == Some(tab.id) {
            self.active = partner.or_else(|| self.tabs.get(index).or_else(|| self.tabs.last()).map(|t| t.id));
        }
        self.remember();
        tab.runtime.live
    }

    pub fn visit(&mut self, page: Page) {
        self.history.retain(|p| !p.same(&page));
        self.history.insert(0, page);
        self.history.truncate(60);
    }

    pub fn current_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| Some(t.id) == self.active)
    }

    pub fn current(&self) -> Option<&Tab> {
        self.tabs.iter().find(|t| Some(t.id) == self.active)
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Store {
    pub spaces: Vec<Space>,
    #[serde(default)]
    pub pins: Vec<Page>,
    pub current: usize,
    pub(super) next: u64,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            spaces: vec![Space { id: "default".into(), name: "Home".into(), ..Default::default() }],
            pins: vec![],
            current: 0,
            next: 1,
        }
    }
}

pub(super) fn valid_space_id(id: &str) -> bool {
    id.len() <= 32
        && !id.is_empty()
        && !id.starts_with('-')
        && id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

impl Store {
    pub fn new_id(&mut self) -> u64 {
        loop {
            if self.next == 0 || self.next >= u64::MAX - 1 {
                self.next = 1;
            }
            let id = self.next;
            self.next += 1;
            if self.find(id).is_none() {
                return id;
            }
        }
    }

    pub fn find(&self, id: u64) -> Option<usize> {
        self.spaces.iter().position(|s| s.tabs.iter().any(|t| t.id == id))
    }

    pub fn add_space(&mut self, name: String) {
        let id = format!("s{:x}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos());
        if self.spaces.len() < SPACES && !self.spaces.iter().any(|s| s.id == id) {
            self.current = self.spaces.len();
            self.spaces.push(Space { id, name, ..Default::default() });
        }
    }

    fn validate(&mut self) {
        fn validate_pages(list: &mut Vec<Page>, max: usize) {
            list.truncate(max);
            let mut seen = HashSet::new();
            list.retain_mut(|p| p.validate() && seen.insert(p.url.trim_end_matches('/').to_owned()));
        }

        let mut names = HashSet::new();
        let mut ids = HashSet::new();
        let selected = self.spaces.get(self.current).map(|s| s.id.clone());
        self.spaces.retain_mut(|s| {
            if !valid_space_id(&s.id) || !names.insert(s.id.clone()) {
                return false;
            }
            s.name = address::label(&s.name, 40);
            if s.name.is_empty() {
                s.name = "Space".into();
            }
            s.unblocked
                .retain(|name| name != "all-urls" && url::Host::parse(name).is_ok_and(|h| h.to_string() == *name));
            s.tabs.truncate(TABS);
            s.tabs.retain_mut(|t| t.id > 0 && t.id < u64::MAX - 1 && t.page.validate_tab() && ids.insert(t.id));
            s.closed.truncate(CLOSED);
            s.closed.retain_mut(|t| t.index < TABS && t.page.validate_tab());
            if s.current().is_none() {
                // A transient extension options page is deliberately omitted
                // from saved_tabs. Leave a usable selection behind it.
                s.active = s.tabs.last().map(|t| t.id);
            }
            s.split = s.split.filter(|pair| {
                pair[0] != pair[1] && pair.iter().all(|id| s.tabs.iter().any(|t| t.id == *id && t.page.web()))
            });
            s.remember();
            validate_pages(&mut s.bookmarks, BOOKMARKS);
            validate_pages(&mut s.history, 60);
            true
        });
        if !self.spaces.iter().take(SPACES).any(|s| s.id == "default") {
            self.spaces.insert(0, Self::default().spaces.remove(0));
        }
        self.spaces.truncate(SPACES);
        for space in &mut self.spaces {
            space.legacy_pins.truncate(LEGACY_PINS);
            self.pins.append(&mut space.legacy_pins);
        }
        validate_pages(&mut self.pins, PINS);
        for space in &mut self.spaces {
            space.sidebar.validate(&space.tabs, &self.pins);
        }
        self.current = self.spaces.iter().position(|s| Some(&s.id) == selected.as_ref()).unwrap_or(0);
    }

    pub fn directory() -> Option<PathBuf> {
        env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute()).map(|p| p.join(".config")))
            .map(|p| p.join("superlab-native"))
    }

    pub fn load(dir: &Path) -> Option<Self> {
        let parent = dir.symlink_metadata().ok()?;
        let owner = fs::metadata("/proc/self").ok()?.uid();
        if !parent.is_dir() || parent.uid() != owner || parent.mode() & 0o022 != 0 {
            return None;
        }
        let file = dir.join("browser.json");
        let meta = file.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > 32 * 1024 * 1024 || meta.uid() != owner || meta.mode() & 0o077 != 0 {
            return None;
        }
        let mut store: Self = serde_json::from_slice(&fs::read(file).ok()?).ok()?;
        store.validate();
        Some(store)
    }

    pub fn save(&self, dir: &Path) -> io::Result<()> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let meta = dir.symlink_metadata()?;
        if !meta.is_dir() || meta.uid() != fs::metadata("/proc/self")?.uid() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if meta.mode() & 0o077 != 0 {
            fs::set_permissions(dir, fs::Permissions::from_mode(meta.mode() & 0o700))?;
        }
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let tmp = dir.join(format!(".browser-{}-{}.tmp", std::process::id(), stamp.as_nanos()));
        let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        let mut write = || -> io::Result<()> {
            use io::Write;
            f.write_all(&serde_json::to_vec(self)?)?;
            f.sync_all()?;
            fs::rename(&tmp, dir.join("browser.json"))?;
            fs::File::open(dir)?.sync_all()
        };
        let result = write();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}
