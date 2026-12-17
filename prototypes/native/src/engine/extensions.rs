//! Extensions for Space profiles. Chromium loads, verifies and runs them in the same headless
//! browser as the Space's tabs and persists them in the profile. The native shell asks for every
//! change explicitly; nothing here is reachable from page content.
use super::{Actor, Id, Result, cdp::Message, page::Page, policy};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use tiny_skia::Pixmap;

#[derive(Clone)]
pub struct Extension {
    pub id: String,
    pub name: String,
    pub version: String,
    pub enabled: bool,
    /// Has a toolbar action. A click may open a popup or only notify the extension.
    pub action: bool,
    pub options: bool,
    /// Installed from the Chrome Web Store rather than a local folder.
    pub store: bool,
    pub icon: Option<Pixmap>,
    pub permissions: Vec<String>,
    pub hosts: Vec<String>,
}

pub enum ExtensionRequest {
    Refresh,
    /// An unpacked extension folder the user picked. The engine copies it, then asks for `Review`.
    InstallFolder(PathBuf),
    /// A Chrome Web Store item ID the user chose. The engine downloads and verifies it, then asks for `Review`.
    InstallStore(String),
    /// The user's answer to `ExtensionEvent::Review`. Approval installs the reviewed copy; otherwise it is deleted.
    Review {
        token: u64,
        allow: bool,
    },
    Enable(String, bool),
    Remove(String),
    Options(String),
    /// Toolbar click for `tab`. `popup` is a new host id for the popup surface.
    Action {
        tab: Id,
        extension: String,
        popup: Id,
    },
}

pub enum ExtensionEvent {
    List(Vec<Extension>),
    /// A complete private copy of an install, described from its own manifest. Chromium has not seen it
    /// and none of its code ran. `extension.enabled` is its state after approval.
    Review {
        token: u64,
        extension: Extension,
    },
    /// The extension opened a tab. Show it as a new tab in this Space.
    Open(String),
    /// The outcome of one `InstallStore`. On success it follows the `List` that includes the extension.
    /// A second request for an ID still in progress shares this result.
    StoreResult {
        id: String,
        result: Result<()>,
    },
    Error(&'static str),
}

const FAILED: &str = "Chromium could not load this extension.";
const FOLDER: &str = "Choose a folder that contains an extension manifest.json.";
const CHANGE: &str = "Cannot change the extension.";
const MISSING: &str = "The extension is no longer installed.";
const STORE: &str = "Cannot install from the Chrome Web Store.";
const ACCESS: &str = "This extension asks for more access than can be reviewed.";
/// The `StoreResult` of an install the user declined.
pub const CANCELED: &str = "Installation canceled.";
// Review shows every requested permission and host whole. Larger requests are refused instead.
const GRANTS: usize = 1000;
const GRANT: usize = 2048;
// Unique across Spaces, for review tokens and staging folders.
static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn serial() -> u64 {
    SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}
const FIND: Duration = Duration::from_secs(3);
const POPUP: Duration = Duration::from_millis(1500);
// A page's window.open also creates a target. Its own Page.windowOpen event may arrive later.
const STRAY: Duration = Duration::from_millis(400);
const FILES: usize = 20_000;
const BYTES: u64 = 512 << 20;

pub fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

struct Action {
    popup: Id,
    owner: String,
    extension: String,
    deadline: Instant,
    probes: HashMap<String, String>,
    trigger: Option<u64>,
    // Targets created after the click. Older extension pages can still report changes.
    created: HashSet<String>,
}

struct Management {
    target: String,
    session: String,
    ready: bool,
    queue: Vec<(String, bool)>,
    // Changes Chromium has not answered yet: request id, extension, wanted state.
    pending: Vec<(u64, String, bool)>,
}

/// Makes Chromium refuse the next enable or disable, as it does for an ID it does not know.
#[cfg(test)]
pub(super) static REFUSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One installed extension. `dir` is relative to the Space's extension store.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Entry {
    id: String,
    dir: String,
    enabled: bool,
}

#[derive(Default)]
pub(super) struct State {
    // Chromium does not persist extensions loaded over CDP. This registry does,
    // and every new browser for the Space loads its enabled entries before any tab.
    registry: Option<Vec<Entry>>,
    loaded: HashSet<String>,
    actions: Vec<Action>,
    management: Option<Management>,
    work: usize,
    // Installs Chromium is loading, by request id. Tabs keep working meanwhile.
    loading: HashMap<u64, (Option<String>, Staged)>,
    // Web Store IDs from download until Chromium answers.
    stores: HashSet<String>,
    // Copies waiting for the user's approval, by token.
    reviews: HashMap<u64, Review>,
    // Disabled extensions whose files changed after Chromium loaded them.
    stale: HashSet<String>,
    strays: HashMap<String, Option<(String, Instant)>>,
    opened: Vec<(String, Instant)>,
}

impl State {
    /// Chromium state from the previous browser process no longer applies.
    /// Returns the Web Store installs it was still loading, which now failed.
    fn reset(&mut self) -> Vec<String> {
        let mut lost = Vec::new();
        for (_, (store, staged)) in self.loading.drain() {
            staged.finish(false);
            lost.extend(store);
        }
        let (work, registry, mut stores) = (self.work, self.registry.take(), std::mem::take(&mut self.stores));
        stores.retain(|id| !lost.contains(id));
        let reviews = std::mem::take(&mut self.reviews);
        *self = Self { work, registry, stores, reviews, ..Self::default() };
        lost
    }

    pub(super) fn busy(&self) -> bool {
        self.work > 0
            || !self.loading.is_empty()
            || !self.actions.is_empty()
            || self.management.as_ref().is_some_and(|m| !m.queue.is_empty() || !m.pending.is_empty())
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        let actions = self.actions.iter().map(|a| a.deadline);
        let strays = self.strays.values().flatten().map(|(_, at)| *at);
        actions.chain(strays).min()
    }

    pub(super) fn forget(&mut self, popup: Id) {
        self.actions.retain(|a| a.popup != popup);
    }

    pub(super) fn destroyed(&mut self, target: &str) {
        self.strays.remove(target);
    }

    pub(super) fn window_open(&mut self, url: &str) {
        let now = Instant::now();
        self.opened.retain(|(_, at)| now.duration_since(*at) < Duration::from_secs(5));
        self.opened.push((url.to_owned(), now));
    }

    /// Replies and events for extension work, not for a tab.
    pub(super) fn packet(&self, packet: &Value) -> bool {
        let session = packet["sessionId"].as_str().unwrap_or_default();
        let id = packet["id"].as_u64();
        id.is_some_and(|id| self.loading.contains_key(&id))
            || self
                .management
                .as_ref()
                .is_some_and(|m| m.session == session || m.pending.iter().any(|(p, ..)| Some(*p) == id))
            || self.actions.iter().any(|a| a.probes.contains_key(session) || (id.is_some() && a.trigger == id))
    }
}

fn private(path: &Path) -> Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(path).map_err(|_| FAILED)?;
    super::cdp::private(path).map_err(|_| FAILED)
}

fn clean(text: &str, limit: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(limit).collect()
}

fn read(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let file = fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut data = Vec::new();
    file.take(limit + 1).read_to_end(&mut data).ok()?;
    (data.len() as u64 <= limit).then_some(data)
}

// Only plain relative paths inside the extension folder.
fn inside(dir: &Path, relative: &str) -> Option<PathBuf> {
    let relative = Path::new(relative.trim_start_matches('/'));
    relative.components().all(|c| matches!(c, Component::Normal(_))).then(|| dir.join(relative))
}

pub(super) fn manifest(dir: &Path) -> Option<Value> {
    let data = read(&dir.join("manifest.json"), 1 << 20)?;
    // Chromium accepts a UTF-8 byte order mark.
    let data = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&data);
    serde_json::from_slice::<Value>(data).ok().filter(Value::is_object)
}

fn localized(dir: &Path, manifest: &Value, raw: &str) -> String {
    let key = raw.strip_prefix("__MSG_").and_then(|s| s.strip_suffix("__"));
    let (Some(key), Some(locale)) = (key, manifest["default_locale"].as_str()) else { return raw.to_owned() };
    let Some(messages) = inside(dir, &format!("_locales/{locale}/messages.json"))
        .and_then(|path| read(&path, 1 << 20))
        .and_then(|data| serde_json::from_slice::<Value>(&data).ok())
    else {
        return raw.to_owned();
    };
    let found = messages.as_object().and_then(|m| m.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)));
    found.and_then(|(_, v)| v["message"].as_str()).unwrap_or(raw).to_owned()
}

fn icon(dir: &Path, manifest: &Value) -> Option<Pixmap> {
    let icons = match &manifest["action"]["default_icon"] {
        Value::String(path) => {
            return inside(dir, path).and_then(|p| read(&p, 1 << 20)).and_then(|d| Pixmap::decode_png(&d).ok());
        }
        Value::Object(map) if !map.is_empty() => map,
        _ => manifest["icons"].as_object()?,
    };
    let mut sizes: Vec<(u32, &str)> =
        icons.iter().filter_map(|(size, path)| Some((size.parse().ok()?, path.as_str()?))).collect();
    sizes.sort_by_key(|(size, _)| (*size < 32, size.abs_diff(48)));
    sizes.iter().find_map(|(_, path)| {
        let data = read(&inside(dir, path)?, 1 << 20)?;
        Pixmap::decode_png(&data).ok()
    })
}

fn entries(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

/// Permissions, and every host the extension can reach: host permissions and content script matches.
fn grants(manifest: &Value) -> (Vec<String>, Vec<String>) {
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_owned);
    let permissions = entries(&manifest["permissions"]).map(text).collect();
    let scripts = entries(&manifest["content_scripts"]).flat_map(|script| entries(&script["matches"]));
    let mut seen = HashSet::new();
    let hosts =
        entries(&manifest["host_permissions"]).chain(scripts).map(text).filter(|h| seen.insert(h.clone())).collect();
    (permissions, hosts)
}

fn reviewable(manifest: &Value) -> Result<()> {
    let scripts = entries(&manifest["content_scripts"]).map(|s| entries(&s["matches"]).count()).sum::<usize>();
    if entries(&manifest["permissions"]).count() + entries(&manifest["host_permissions"]).count() + scripts > GRANTS {
        return Err(ACCESS);
    }
    let (permissions, hosts) = grants(manifest);
    let whole = |g: &String| g.len() <= GRANT && !g.chars().any(char::is_control);
    permissions.iter().chain(&hosts).all(whole).then_some(()).ok_or(ACCESS)
}

/// The ID Chromium gives an unpacked copy: from the manifest key, otherwise from its absolute path.
fn unpacked_id(manifest: &Value, target: &Path) -> Option<String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let bytes = match manifest["key"].as_str() {
        Some(key) => STANDARD.decode(key).ok()?,
        None => {
            fs::canonicalize(target.parent()?).ok()?.join(target.file_name()?).into_os_string().into_encoded_bytes()
        }
    };
    Some(super::webstore::id_of(&bytes))
}

/// Puts back copies an interrupted update moved aside and deletes unfinished ones.
pub(super) fn sweep(store: &Path) {
    for base in [store.join("local"), store.join("store")] {
        for entry in fs::read_dir(&base).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(rest) = name.strip_prefix('.') else { continue };
            let target = base.join(rest.split('.').next().unwrap_or_default());
            if !(name.ends_with(".previous") && !target.exists() && fs::rename(entry.path(), &target).is_ok()) {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
}

fn options_page(manifest: &Value) -> Option<String> {
    let page = manifest["options_ui"]["page"].as_str().or_else(|| manifest["options_page"].as_str())?;
    inside(Path::new(""), page).map(|_| page.trim_start_matches('/').to_owned())
}

fn describe(id: &str, enabled: bool, dir: &Path, store: bool) -> Extension {
    let manifest = manifest(dir).unwrap_or_default();
    let name = localized(dir, &manifest, manifest["name"].as_str().unwrap_or(id));
    Extension {
        id: id.to_owned(),
        name: clean(&name, 80),
        version: clean(manifest["version"].as_str().unwrap_or_default(), 32),
        enabled,
        action: manifest["action"].is_object(),
        options: options_page(&manifest).is_some(),
        store,
        icon: icon(dir, &manifest),
        permissions: grants(&manifest).0,
        hosts: grants(&manifest).1,
    }
}

fn copy(source: &Path, target: &Path, depth: usize, count: &mut (usize, u64)) -> Result<()> {
    fs::DirBuilder::new().mode(0o700).create(target).map_err(|_| FAILED)?;
    for entry in fs::read_dir(source).map_err(|_| FOLDER)? {
        let entry = entry.map_err(|_| FOLDER)?;
        let kind = entry.file_type().map_err(|_| FOLDER)?;
        count.0 += 1;
        if count.0 > FILES || depth > 32 {
            return Err("The extension folder is too large.");
        }
        let to = target.join(entry.file_name());
        if kind.is_dir() {
            copy(&entry.path(), &to, depth + 1, count)?;
        } else if kind.is_file() {
            let mut from = fs::File::open(entry.path()).map_err(|_| FOLDER)?;
            let mut out =
                fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&to).map_err(|_| FAILED)?;
            count.1 += std::io::copy(&mut (&mut from).take(BYTES - count.1 + 1), &mut out).map_err(|_| FAILED)?;
            if count.1 > BYTES {
                return Err("The extension folder is too large.");
            }
        } else {
            // Links could point outside the folder the user chose.
            return Err("The extension folder contains links. Copy the real files and try again.");
        }
    }
    Ok(())
}

/// A complete private copy in a hidden folder next to `target`, where approval moves it.
pub(super) struct Staging {
    pub(super) dir: PathBuf,
    pub(super) target: PathBuf,
}

pub(super) struct Review {
    store: Option<String>,
    id: String,
    staging: Staging,
}

/// A new copy in place for Chromium. The copy it replaced waits in `backup` until Chromium accepts it.
pub(super) struct Staged {
    pub(super) dir: PathBuf,
    backup: Option<PathBuf>,
}

impl Staged {
    /// Keeps the new copy once Chromium accepted it. Otherwise the previous copy comes back.
    pub(super) fn finish(self, accepted: bool) {
        if !accepted {
            let _ = fs::remove_dir_all(&self.dir);
        }
        if let Some(backup) = self.backup {
            if accepted {
                let _ = fs::remove_dir_all(backup);
            } else {
                let _ = fs::rename(backup, &self.dir);
            }
        }
    }
}

/// Moves a complete copy into place, so an update can't leave half a folder.
pub(super) fn stage(staging: &Path, target: &Path) -> Result<Staged> {
    let backup = staging.with_extension("previous");
    let _ = fs::remove_dir_all(&backup);
    let backup = match fs::rename(target, &backup) {
        Ok(()) => Some(backup),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err(FAILED),
    };
    if fs::rename(staging, target).is_err() {
        if let Some(backup) = backup {
            let _ = fs::rename(backup, target);
        }
        return Err(FAILED);
    }
    Ok(Staged { dir: target.to_owned(), backup })
}

fn unpack_folder(source: PathBuf, store: PathBuf, serial: u64) -> Result<Staging> {
    let meta = fs::symlink_metadata(&source).map_err(|_| FOLDER)?;
    if !source.is_absolute() || !meta.is_dir() || manifest(&source).is_none() {
        return Err(FOLDER);
    }
    // The same source folder keeps the same copy, so Chromium keeps its ID and data on update.
    let canonical = fs::canonicalize(&source).map_err(|_| FOLDER)?;
    let slot = canonical
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
    let base = store.join("local");
    private(&base)?;
    let staging = base.join(format!(".{slot:016x}.{serial}.partial"));
    let result = copy(&canonical, &staging, 0, &mut (0, 0));
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    Ok(Staging { dir: staging, target: base.join(format!("{slot:016x}")) })
}

impl Actor {
    pub(super) fn space(&self) -> &str {
        match &self.profile {
            super::Profile::Space(name) => name,
            super::Profile::T3(_) => "",
        }
    }

    pub(super) fn store(&self) -> PathBuf {
        self.root.join("chromium-v1").join(self.profile.partition()).join("extensions")
    }

    fn report(&self, event: ExtensionEvent) {
        self.out.extension(self.space(), event);
    }

    /// Drop the browser once no tab or extension work needs it.
    fn settle(&mut self) {
        if !self.pages.values().any(|p| !p.popup) && !self.extensions.busy() {
            self.pages.clear();
            self.browser = None;
            self.reset_extensions();
        }
    }

    pub(super) fn extension(&mut self, request: ExtensionRequest) {
        if !self.profile.extensions() {
            return self.report(ExtensionEvent::Error(policy::DENIED));
        }
        let result = match request {
            ExtensionRequest::Refresh => self.list(),
            ExtensionRequest::InstallFolder(source) => {
                let (store, serial) = (self.store(), serial());
                self.spawn(None, move || unpack_folder(source, store, serial))
            }
            ExtensionRequest::InstallStore(id) => {
                if !self.extensions.stores.contains(&id) {
                    self.install_store(id);
                }
                Ok(())
            }
            ExtensionRequest::Review { token, allow } => {
                if let Some(review) = self.extensions.reviews.remove(&token) {
                    self.decide(review, allow);
                }
                Ok(())
            }
            ExtensionRequest::Enable(id, enabled) => {
                let result = self.enable(id, enabled);
                if result.is_err() {
                    // The list shows the state that still applies.
                    let _ = self.list();
                }
                result
            }
            ExtensionRequest::Remove(id) => self.remove(&id),
            ExtensionRequest::Options(id) => self.options(&id),
            ExtensionRequest::Action { tab, extension, popup } => {
                if let Err(error) = self.action(tab, extension, popup) {
                    self.close_popup(popup);
                    if error != MISSING {
                        self.report(ExtensionEvent::Error(error));
                    }
                }
                Ok(())
            }
        };
        if let Err(error) = result {
            self.report(ExtensionEvent::Error(error));
        }
        self.settle();
    }

    fn install_store(&mut self, id: String) {
        if !valid_id(&id) {
            return self.outcome(Some(id), Err(STORE));
        }
        // The update service picks the package for this Chromium version.
        let version = self
            .launch()
            .and_then(|browser| browser.call("", "Browser.getVersion", json!({})))
            .ok()
            .and_then(|v| v["product"].as_str()?.split_once('/').map(|(_, v)| v.to_owned()))
            .unwrap_or_default();
        let (store, job) = (self.store(), id.clone());
        self.extensions.stores.insert(id.clone());
        if let Err(error) = self.spawn(Some(id.clone()), move || super::webstore::install(&job, &store, &version)) {
            self.outcome(Some(id), Err(error));
        }
    }

    /// Reports how an install ended: Web Store installs to their requester, other failures as errors.
    fn outcome(&mut self, store: Option<String>, result: Result<()>) {
        match store {
            Some(id) => {
                self.extensions.stores.remove(&id);
                self.report(ExtensionEvent::StoreResult { id, result });
            }
            None => {
                if let Err(error) = result {
                    self.report(ExtensionEvent::Error(error));
                }
            }
        }
    }

    pub(super) fn reset_extensions(&mut self) {
        for id in self.extensions.reset() {
            self.report(ExtensionEvent::StoreResult { id, result: Err(FAILED) });
        }
    }

    fn spawn(&mut self, store: Option<String>, work: impl FnOnce() -> Result<Staging> + Send + 'static) -> Result<()> {
        private(&self.store())?;
        let tx = self.tx.clone();
        thread::Builder::new()
            .spawn(move || {
                let _ = tx.send(Message::Unpacked(store, work()));
            })
            .map_err(|_| FAILED)?;
        self.extensions.work += 1;
        Ok(())
    }

    pub(super) fn unpacked(&mut self, store: Option<String>, result: Result<Staging>) {
        self.extensions.work -= 1;
        let result = result.and_then(|staging| {
            let described = self.describe_staged(&store, &staging);
            match described {
                Ok((id, extension)) => {
                    let token = serial();
                    self.extensions.reviews.insert(token, Review { store: store.clone(), id, staging });
                    self.report(ExtensionEvent::Review { token, extension });
                    Ok(())
                }
                Err(error) => {
                    let _ = fs::remove_dir_all(&staging.dir);
                    Err(error)
                }
            }
        });
        if let Err(error) = result {
            self.outcome(store, Err(error));
        }
        self.settle();
    }

    /// What the user approves: the copy's own manifest, with its ID and its state after approval.
    fn describe_staged(&mut self, store: &Option<String>, staging: &Staging) -> Result<(String, Extension)> {
        let manifest = manifest(&staging.dir).ok_or(FOLDER)?;
        reviewable(&manifest)?;
        let id = match store {
            Some(id) => id.clone(),
            None => unpacked_id(&manifest, &staging.target).ok_or(FOLDER)?,
        };
        let enabled = self.registry()?.iter().find(|e| e.id == id).is_none_or(|e| e.enabled);
        let extension = describe(&id, enabled, &staging.dir, store.is_some());
        Ok((id, extension))
    }

    fn decide(&mut self, review: Review, allow: bool) {
        let Review { store, id, staging } = review;
        if !allow {
            let _ = fs::remove_dir_all(&staging.dir);
            if store.is_some() {
                self.outcome(store, Err(CANCELED));
            }
            return;
        }
        let staged = match stage(&staging.dir, &staging.target) {
            Ok(staged) => staged,
            Err(error) => {
                let _ = fs::remove_dir_all(&staging.dir);
                return self.outcome(store, Err(error));
            }
        };
        // An update keeps a disabled extension disabled, so nothing loads it now.
        if self.registry().is_ok_and(|registry| registry.iter().any(|e| e.id == id && !e.enabled)) {
            let result = self.register(id.clone(), &staged.dir, false);
            staged.finish(result.is_ok());
            if result.is_ok() && self.extensions.loaded.contains(&id) {
                self.extensions.stale.insert(id);
            }
            let result = result.and_then(|()| self.list());
            return self.outcome(store, result);
        }
        let request = staged
            .dir
            .to_str()
            .ok_or(FAILED)
            .and_then(|path| self.launch()?.send("", "Extensions.loadUnpacked", json!({"path":path})));
        match request {
            Ok(request) => {
                self.extensions.loading.insert(request, (store, staged));
            }
            Err(error) => {
                staged.finish(false);
                self.outcome(store, Err(error));
            }
        }
    }

    /// Deletes copies the user never answered for, when the Space's engine stops.
    pub(super) fn discard_reviews(&mut self) {
        for (_, review) in self.extensions.reviews.drain() {
            let _ = fs::remove_dir_all(review.staging.dir);
        }
    }

    fn loaded(&mut self, store: Option<String>, staged: Staged, reply: &Value) {
        let id = reply["result"]["id"].as_str().filter(|id| valid_id(id)).map(str::to_owned);
        let result = id.ok_or(FAILED).and_then(|id| {
            self.extensions.loaded.insert(id.clone());
            self.register(id, &staged.dir, true)
        });
        staged.finish(result.is_ok());
        let result = result.and_then(|()| self.list());
        self.outcome(store, result);
    }

    fn register(&mut self, id: String, dir: &Path, enabled: bool) -> Result<()> {
        let relative = dir.strip_prefix(self.store()).map_err(|_| FAILED)?.to_str().ok_or(FAILED)?.to_owned();
        let registry = self.registry()?;
        if let Some(old) = registry.iter().position(|e| e.id == id || e.dir == relative) {
            let old = registry.remove(old);
            if old.dir != relative {
                let _ = fs::remove_dir_all(self.store().join(&old.dir));
            }
        }
        self.registry()?.push(Entry { id, dir: relative, enabled });
        self.save()
    }

    fn load(&mut self, dir: &Path) -> Result<String> {
        let path = dir.to_str().ok_or(FAILED)?;
        let browser = self.browser.as_mut().ok_or(FAILED)?;
        // Large extensions, such as content blockers with rule sets, take seconds on a busy machine.
        let reply = browser
            .call_within("", "Extensions.loadUnpacked", json!({"path":path}), Duration::from_secs(30))
            .map_err(|_| FAILED)?;
        let id = reply["id"].as_str().filter(|id| valid_id(id)).ok_or(FAILED)?.to_owned();
        self.extensions.loaded.insert(id.clone());
        Ok(id)
    }

    fn registry(&mut self) -> Result<&mut Vec<Entry>> {
        if self.extensions.registry.is_none() {
            let path = self.store().join("registry.json");
            let entries = match read(&path, 4 << 20) {
                Some(data) => serde_json::from_slice::<Vec<Entry>>(&data).map_err(|_| FAILED)?,
                None if !path.exists() => Vec::new(),
                None => return Err(FAILED),
            };
            // Only well-formed entries inside the store.
            let entries = entries.into_iter().filter(|e| valid_id(&e.id) && inside(Path::new(""), &e.dir).is_some());
            self.extensions.registry = Some(entries.collect());
        }
        Ok(self.extensions.registry.as_mut().unwrap())
    }

    fn save(&mut self) -> Result<()> {
        let store = self.store();
        private(&store)?;
        let data = serde_json::to_vec(self.registry()?).map_err(|_| FAILED)?;
        let partial = store.join("registry.json.partial");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&partial)
            .map_err(|_| FAILED)?;
        std::io::Write::write_all(&mut file, &data).map_err(|_| FAILED)?;
        file.sync_all().map_err(|_| FAILED)?;
        fs::rename(&partial, store.join("registry.json")).map_err(|_| FAILED)
    }

    /// Loads the Space's enabled extensions into a new browser, before any tab navigates.
    pub(super) fn restore(&mut self) {
        let entries = match self.registry() {
            Ok(registry) => registry.iter().filter(|e| e.enabled).cloned().collect::<Vec<_>>(),
            Err(error) => return self.report(ExtensionEvent::Error(error)),
        };
        let mut failed = false;
        for entry in entries {
            let dir = self.store().join(&entry.dir);
            match self.load(&dir) {
                Ok(id) if id == entry.id => {}
                _ => failed = true,
            }
        }
        if failed {
            self.report(ExtensionEvent::Error("An installed extension could not be loaded."));
        }
    }

    /// Whether an enabled extension has this ID. Page navigation requires it.
    pub(super) fn installed(&mut self, id: &str) -> Result<bool> {
        Ok(self.registry()?.iter().any(|e| e.id == id && e.enabled) && self.extensions.loaded.contains(id))
    }

    fn list(&mut self) -> Result<()> {
        let store = self.store();
        let list = self
            .registry()?
            .iter()
            .map(|e| describe(&e.id, e.enabled, &store.join(&e.dir), e.dir.starts_with("store/")))
            .collect();
        self.report(ExtensionEvent::List(list));
        Ok(())
    }

    fn path(&mut self, id: &str) -> Result<PathBuf> {
        let dir = self.registry()?.iter().find(|e| e.id == id).map(|e| e.dir.clone()).ok_or(MISSING)?;
        Ok(self.store().join(dir))
    }

    fn remove(&mut self, id: &str) -> Result<()> {
        let path = self.path(id)?;
        let popups: Vec<_> = self.pages.values().filter(|p| p.popup && p.url.contains(id)).map(|p| p.id).collect();
        for popup in popups {
            self.close_popup(popup);
        }
        if self.extensions.loaded.remove(id)
            && let Some(browser) = self.browser.as_mut()
        {
            browser.call("", "Extensions.uninstall", json!({"id":id})).map_err(|_| CHANGE)?;
        }
        self.registry()?.retain(|e| e.id != id);
        self.save()?;
        // Chromium leaves an unpacked folder in place. Ours is a private copy.
        let _ = fs::remove_dir_all(&path);
        self.list()
    }

    fn options(&mut self, id: &str) -> Result<()> {
        let path = self.path(id)?;
        let page = manifest(&path).as_ref().and_then(options_page).ok_or(MISSING)?;
        self.list()?;
        self.report(ExtensionEvent::Open(format!("chrome-extension://{id}/{page}")));
        Ok(())
    }

    // Chromium exposes enabling only to its own extensions page. A hidden target hosts it.
    /// The registry records a change only after Chromium applied it.
    fn enable(&mut self, id: String, enabled: bool) -> Result<()> {
        let path = self.path(&id)?;
        if self.registry()?.iter().any(|e| e.id == id && e.enabled == enabled) {
            return self.list();
        }
        self.launch()?;
        // An extension disabled before this browser started is not loaded, so not running.
        if !self.extensions.loaded.contains(&id) {
            if enabled && self.load(&path)? != id {
                return Err(FAILED);
            }
            return self.applied(&id, enabled);
        }
        // Chromium still holds the files a disabled extension had before its update.
        if enabled && self.extensions.stale.remove(&id) && self.load(&path)? != id {
            return Err(FAILED);
        }
        if self.extensions.management.is_none() {
            let browser = self.launch()?;
            let created = browser
                .call("", "Target.createTarget", json!({"url":"about:blank","hidden":true}))
                // Chromium makes hidden targets only next to a tab, which a Space may not have open.
                .or_else(|_| browser.call("", "Target.createTarget", json!({"url":"about:blank","background":true})))?;
            let target = created["targetId"].as_str().ok_or(CHANGE)?.to_owned();
            let attached = browser.call("", "Target.attachToTarget", json!({"targetId":target,"flatten":true}))?;
            let session = attached["sessionId"].as_str().ok_or(CHANGE)?.to_owned();
            browser.call(&session, "Page.enable", json!({}))?;
            browser.send(&session, "Page.navigate", json!({"url":"chrome://extensions/"}))?;
            self.extensions.management =
                Some(Management { target, session, ready: false, queue: Vec::new(), pending: Vec::new() });
        }
        self.extensions.management.as_mut().unwrap().queue.push((id, enabled));
        self.flush()
    }

    fn flush(&mut self) -> Result<()> {
        let Some(m) = self.extensions.management.as_mut().filter(|m| m.ready) else { return Ok(()) };
        let Some(browser) = self.browser.as_mut() else { return Ok(()) };
        for (id, enabled) in m.queue.drain(..) {
            #[allow(unused_mut)]
            let mut target = json!(id);
            #[cfg(test)]
            if REFUSE.swap(false, std::sync::atomic::Ordering::Relaxed) {
                target = json!("a".repeat(32));
            }
            // Chromium's resulting state, not the request, decides what is recorded.
            let expression = format!(
                "chrome.management.setEnabled({target}, {enabled}).then(() => chrome.management.get({target})).then(e => e.enabled)"
            );
            let request = browser.send(
                &m.session,
                "Runtime.evaluate",
                json!({"expression":expression,"awaitPromise":true,"returnByValue":true,"silent":true}),
            )?;
            m.pending.push((request, id, enabled));
        }
        Ok(())
    }

    /// Records a change Chromium applied and reports the list.
    fn applied(&mut self, id: &str, enabled: bool) -> Result<()> {
        if let Some(entry) = self.registry()?.iter_mut().find(|e| e.id == id) {
            entry.enabled = enabled;
        }
        let saved = self.save();
        self.list()?;
        saved
    }

    fn action(&mut self, tab: Id, extension: String, popup: Id) -> Result<()> {
        let owner = self.pages.get(&tab).filter(|p| !p.popup && !p.session.is_empty()).ok_or(MISSING)?;
        let (scale, target) = (owner.scale(), owner.target.clone());
        if !self.installed(&extension)? {
            return Err(MISSING);
        }
        let mut page = Page::popup(popup, self.out.clone(), tab, scale);
        page.url = format!("chrome-extension://{extension}/");
        self.pages.insert(popup, page);
        // triggerAction needs the tab target, which CDP does not link to its page.
        // Each tab reports its page when it auto-attaches.
        let browser = self.browser.as_mut().ok_or(MISSING)?;
        let tabs = browser.call("", "Target.getTargets", json!({"filter":[{"type":"tab"}]}))?;
        let mut probes = HashMap::new();
        for info in tabs["targetInfos"].as_array().into_iter().flatten() {
            let Some(id) = info["targetId"].as_str() else { continue };
            let attached = browser.call("", "Target.attachToTarget", json!({"targetId":id,"flatten":true}))?;
            let Some(session) = attached["sessionId"].as_str() else { continue };
            browser.send(
                session,
                "Target.setAutoAttach",
                json!({"autoAttach":true,"waitForDebuggerOnStart":false,"flatten":true}),
            )?;
            probes.insert(session.to_owned(), id.to_owned());
        }
        if probes.is_empty() {
            return Err(MISSING);
        }
        self.extensions.actions.push(Action {
            popup,
            owner: target,
            extension,
            deadline: Instant::now() + FIND,
            probes,
            trigger: None,
            created: HashSet::new(),
        });
        Ok(())
    }

    fn detach(&mut self, probes: HashMap<String, String>) {
        if let Some(browser) = self.browser.as_mut() {
            for session in probes.into_keys() {
                let _ = browser.send("", "Target.detachFromTarget", json!({"sessionId":session}));
            }
        }
    }

    pub(super) fn extension_packet(&mut self, packet: Value) {
        if let Some((store, staged)) = packet["id"].as_u64().and_then(|id| self.extensions.loading.remove(&id)) {
            self.loaded(store, staged, &packet);
            return self.settle();
        }
        let session = packet["sessionId"].as_str().unwrap_or_default().to_owned();
        let method = packet["method"].as_str().unwrap_or_default();
        if let Some(m) = self.extensions.management.as_mut() {
            if m.session == session && method == "Page.loadEventFired" {
                m.ready = true;
                if let Err(error) = self.flush() {
                    self.report(ExtensionEvent::Error(error));
                }
                return;
            }
            if let Some(id) = packet["id"].as_u64()
                && let Some(i) = m.pending.iter().position(|(p, ..)| *p == id)
            {
                let (_, extension, enabled) = m.pending.remove(i);
                let result = if packet["result"]["result"]["value"].as_bool() == Some(enabled)
                    && packet["result"]["exceptionDetails"].is_null()
                {
                    self.applied(&extension, enabled)
                } else {
                    self.list().and(Err(CHANGE))
                };
                if let Err(error) = result {
                    self.report(ExtensionEvent::Error(error));
                }
                self.settle();
                return;
            }
        }
        let Some(i) = self.extensions.actions.iter().position(|a| {
            a.probes.contains_key(&session) || (packet["id"].is_u64() && a.trigger == packet["id"].as_u64())
        }) else {
            return;
        };
        if packet["id"].is_u64() {
            if self.extensions.actions[i].trigger == packet["id"].as_u64() && packet.get("error").is_some() {
                let action = self.extensions.actions.remove(i);
                self.close_popup(action.popup);
                self.settle();
            }
            return;
        }
        if method != "Target.attachedToTarget" {
            return;
        }
        let child = packet["params"]["targetInfo"]["targetId"].as_str().unwrap_or_default();
        let action = &mut self.extensions.actions[i];
        if child != action.owner {
            let probe = action.probes.remove_entry(&session).into_iter().collect();
            let lost = action.probes.is_empty() && action.trigger.is_none();
            self.detach(probe);
            if lost {
                let action = self.extensions.actions.remove(i);
                self.close_popup(action.popup);
                self.settle();
            }
            return;
        }
        let tab = action.probes[&session].clone();
        let probes = std::mem::take(&mut action.probes);
        let extension = action.extension.clone();
        let sent = self
            .browser
            .as_mut()
            .map(|browser| browser.send("", "Extensions.triggerAction", json!({"id":extension,"targetId":tab})));
        self.detach(probes);
        let action = &mut self.extensions.actions[i];
        match sent {
            Some(Ok(request)) => {
                action.trigger = Some(request);
                action.deadline = Instant::now() + POPUP;
            }
            _ => {
                let popup = action.popup;
                self.extensions.actions.remove(i);
                self.close_popup(popup);
            }
        }
    }

    /// A target no tab owns: an extension popup, a tab an extension opened, or a page's popup window.
    pub(super) fn stray(&mut self, info: &Value, created: bool) {
        let target = info["targetId"].as_str().unwrap_or_default();
        let url = info["url"].as_str().unwrap_or_default();
        if self.extensions.management.as_ref().is_some_and(|m| m.target == target) {
            return;
        }
        if created {
            for action in self.extensions.actions.iter_mut().filter(|a| a.trigger.is_some()) {
                action.created.insert(target.to_owned());
            }
        }
        if let Some(page) = policy::extension_page(url)
            && let Some(i) = self.extensions.actions.iter().position(|a| {
                a.trigger.is_some() && page.host_str() == Some(a.extension.as_str()) && a.created.contains(target)
            })
        {
            let action = self.extensions.actions.remove(i);
            let attached = match (self.browser.as_mut(), self.pages.get_mut(&action.popup)) {
                (Some(browser), Some(popup)) => popup.attach_popup(browser, target),
                _ => Err(MISSING),
            };
            if attached.is_err() {
                self.close_popup(action.popup);
            }
            return;
        }
        if info["type"] != "page" {
            return;
        }
        let opener = info["openerId"].as_str().unwrap_or_default();
        if created && !opener.is_empty() && self.pages.values().any(|p| p.target == opener) {
            // A page popup. The opener reports it as Event::Open.
            if let Some(browser) = self.browser.as_mut() {
                browser.close(target);
            }
            return;
        }
        if created {
            self.extensions.strays.insert(target.to_owned(), None);
        }
        if let Some(slot) = self.extensions.strays.get_mut(target)
            && !url.is_empty()
            && url != "about:blank"
        {
            *slot = Some((url.to_owned(), Instant::now() + STRAY));
        }
    }

    pub(super) fn extension_timers(&mut self) {
        let now = Instant::now();
        let expired: Vec<_> = self.extensions.actions.iter().filter(|a| a.deadline <= now).map(|a| a.popup).collect();
        for popup in expired {
            if let Some(i) = self.extensions.actions.iter().position(|a| a.popup == popup) {
                let action = self.extensions.actions.remove(i);
                self.detach(action.probes);
            }
            self.close_popup(popup);
        }
        let due: Vec<_> = self
            .extensions
            .strays
            .iter()
            .filter_map(|(target, slot)| {
                slot.as_ref().filter(|(_, at)| *at <= now).map(|(url, _)| (target.clone(), url.clone()))
            })
            .collect();
        for (target, url) in due {
            self.extensions.strays.remove(&target);
            if let Err(error) = self.adopt(&target, &url) {
                self.report(ExtensionEvent::Error(error));
            }
        }
        self.settle();
    }

    // Offscreen documents and other extension surfaces are not tabs and keep running.
    // A tab an extension opened moves to a native tab. A page popup was already reported.
    fn adopt(&mut self, target: &str, url: &str) -> Result<()> {
        let Some(browser) = self.browser.as_mut() else { return Ok(()) };
        let tabs = browser.call("", "Target.getTargets", json!({"filter":[{"type":"tab"}]}))?;
        if !tabs["targetInfos"].as_array().into_iter().flatten().any(|t| t["url"] == url) {
            return Ok(());
        }
        browser.close(target);
        let popup = self.extensions.opened.iter().any(|(opened, _)| opened == url);
        let extension =
            policy::extension_page(url).filter(|u| self.installed(u.host_str().unwrap_or_default()).unwrap_or(false));
        let address = match extension {
            Some(url) => Some(url.to_string()),
            None if !popup => policy::external(url),
            None => None,
        };
        if let Some(address) = address {
            self.list()?;
            self.report(ExtensionEvent::Open(address));
        }
        Ok(())
    }
}
