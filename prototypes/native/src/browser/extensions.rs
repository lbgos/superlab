use super::*;
use crate::engine::{ExtensionEvent, ExtensionRequest as Request};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InstallPhase {
    Preparing,
    Installing,
    Updating,
}

impl InstallPhase {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Preparing => "Preparing…",
            Self::Installing => "Installing…",
            Self::Updating => "Updating…",
        }
    }
}

#[derive(Clone)]
pub(super) enum Ext {
    List,
    Installed,
    Store,
    Folder,
    Install(String),
    Update(String),
    Remove(String),
    Confirm,
    Review(u64, bool),
    Enable(String, bool),
    Options(String),
    Run(String),
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|c| matches!(c, b'a'..=b'p'))
}

pub(super) fn store_id(raw: &str) -> Option<String> {
    let url = address::external(raw)?;
    if url.origin().ascii_serialization() != "https://chromewebstore.google.com" {
        return None;
    }
    let path = url.path().trim_end_matches('/').strip_prefix("/detail/")?;
    let (slug, id) = path.split_once('/')?;
    (!slug.is_empty() && valid_id(id)).then(|| id.into())
}

impl Space {
    pub(super) fn extension(&self, id: &str) -> Option<&crate::engine::Extension> {
        self.extensions.iter().flatten().find(|e| e.id == id)
    }

    fn can_update(&self, id: &str) -> bool {
        self.current().is_some_and(|t| t.page.manager()) && self.extension(id).is_some_and(|e| e.store)
    }
}

impl Browser {
    pub(super) fn request(&mut self, request: Request) {
        self.commands.push(Action::Extensions { space: self.active_space().to_owned(), request });
    }

    // Review belongs to the initiating Space. If the user left the listing,
    // keep it in the extension manager without interrupting another site.
    pub(super) fn review(&self) -> Option<&(u64, crate::engine::Extension)> {
        if self.chrome.panel != Panel::Browser || self.chrome.editor.is_some() {
            return None;
        }
        let space = self.space();
        let tab = space.current()?;
        if tab.page.manager() {
            return space.reviews.first();
        }
        if space.reviews.is_empty() || tab.runtime.failed || tab.runtime.loading {
            return None;
        }
        let id = store_id(&tab.page.url)?;
        space.reviews.iter().find(|(_, e)| e.store && e.id == id)
    }

    pub fn extension_event(&mut self, space: &str, event: ExtensionEvent) -> Vec<Effect> {
        let Some(index) = self.store.spaces.iter().position(|s| s.id == space) else { return vec![] };
        match event {
            ExtensionEvent::List(list) => self.store.spaces[index].extensions = Some(list),
            ExtensionEvent::Review { token, extension } => {
                self.store.spaces[index].reviews.push((token, extension));
                if index == self.store.current && self.review().is_some_and(|(active, _)| *active == token) {
                    self.chrome = Chrome::default();
                    self.commands.push(Action::Focus(false));
                }
            }
            ExtensionEvent::StoreResult { id, result } => {
                let s = &mut self.store.spaces[index];
                let phase = s.installing.remove(&id);
                s.reviews.retain(|(_, e)| !e.store || e.id != id);
                match result {
                    Ok(()) if phase == Some(InstallPhase::Updating) => s.updated = Some(id),
                    Err(message) if index == self.store.current && message != crate::engine::CANCELED => {
                        self.chrome.message = message
                    }
                    _ => {}
                }
            }
            _ if index != self.store.current => return vec![],
            ExtensionEvent::Error(message) => self.chrome.message = message,
            ExtensionEvent::Open(raw) => {
                if let Some(url) = address::external(&raw) {
                    self.open(index, url, "", None);
                } else {
                    self.open_extension(&raw);
                }
                return self.effects();
            }
        }
        vec![Effect::Redraw]
    }

    // Options pages are per-profile capabilities. Only trusted engine events
    // may open them. Never put a private path or query into history or storage.
    fn open_extension(&mut self, raw: &str) {
        let Ok(url) = Url::parse(raw) else { return };
        let Some(id) = url.host_str() else { return };
        if url.scheme() != "chrome-extension"
            || !valid_id(id)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
        {
            return;
        }
        if self.space().tabs.len() == TABS {
            self.chrome.message = "This space has 60 tabs. Close one first.";
            return;
        }
        let name = self.space().extension(id).map(|e| e.name.as_str()).unwrap_or("Extension");
        let page = Page {
            url: format!("chrome-extension://{id}/"),
            title: format!("Extension · {}", address::label(name, 80)),
        };
        let id = self.store.new_id();
        self.space_mut().tabs.push(Tab {
            id,
            page,
            runtime: Runtime { live: true, loading: true, ..Default::default() },
        });
        self.commands.push(Action::Open { id, space: self.active_space().to_owned(), url: url.into() });
        self.select(self.store.current, Some(id));
    }

    pub(super) fn extension(&mut self, action: Ext) {
        match &action {
            Ext::Install(id) | Ext::Update(id) | Ext::Remove(id) | Ext::Enable(id, _)
                if self.space().installing.contains_key(id) =>
            {
                return;
            }
            _ => {}
        }
        match action {
            Ext::List => {
                self.manage(Panel::Extensions);
                self.request(Request::Refresh);
            }
            Ext::Installed => {
                if let Some(t) = self.space().tabs.iter().find(|t| t.page.manager()) {
                    self.switch_tab(t.id);
                } else if let Some(t) = self.space_mut().current_mut().filter(|t| t.page.blank()) {
                    t.page = Page::extensions();
                    let id = t.id;
                    self.switch_tab(id);
                } else if self.space().tabs.len() < TABS {
                    let id = self.store.new_id();
                    self.space_mut().tabs.push(Tab { id, page: Page::extensions(), runtime: Runtime::default() });
                    self.switch_tab(id);
                } else {
                    self.chrome.message = "This space has 60 tabs. Close one first.";
                }
            }
            Ext::Store => self.open_url("https://chromewebstore.google.com/".into()),
            Ext::Folder => self.manage(Panel::Folder),
            Ext::Install(ref id) | Ext::Update(ref id) => {
                if !crate::engine::WEB_STORE_INSTALLS {
                    return;
                }
                let space = self.space();
                let valid = match action {
                    Ext::Update(_) => space.can_update(id),
                    _ => {
                        space.extensions.is_some()
                            && space.extension(id).is_none()
                            && space
                                .current()
                                .filter(|t| !t.runtime.failed && !t.runtime.loading)
                                .and_then(|t| store_id(&t.page.url))
                                .as_ref()
                                == Some(id)
                    }
                };
                if !valid {
                    return;
                }
                let space = self.space_mut();
                space.installing.insert(id.clone(), InstallPhase::Preparing);
                space.updated = None;
                // The engine only stages and verifies here. Activation needs
                // the token returned with the exact manifest shown to the user.
                self.request(Request::InstallStore(id.clone()));
            }
            Ext::Review(token, allow) => {
                let Some((_, candidate)) = self.review().filter(|(visible, _)| *visible == token) else {
                    return;
                };
                if allow && candidate.store {
                    let id = candidate.id.clone();
                    let phase = if self.space().extension(&id).is_some() {
                        InstallPhase::Updating
                    } else {
                        InstallPhase::Installing
                    };
                    self.space_mut().installing.insert(id, phase);
                }
                self.space_mut().reviews.retain(|(id, _)| *id != token);
                self.chrome = Chrome::default();
                self.request(Request::Review { token, allow });
                if self.review().is_none() {
                    self.focus_guest();
                }
            }
            Ext::Remove(id) => self.manage(Panel::Remove(id)),
            Ext::Confirm => {
                let request = match &self.chrome.panel {
                    Panel::Folder => {
                        let path =
                            self.chrome.editor.as_ref().map(|e| PathBuf::from(e.text.trim())).unwrap_or_default();
                        if !path.is_absolute() || path.parent().is_none() {
                            self.chrome.message = "Enter the full path to an extension folder.";
                            return;
                        }
                        Request::InstallFolder(path)
                    }
                    Panel::Remove(id) => Request::Remove(id.clone()),
                    _ => return,
                };
                self.manage(Panel::Browser);
                self.request(request);
            }
            Ext::Enable(id, on) => self.request(Request::Enable(id, on)),
            Ext::Options(id) => self.request(Request::Options(id)),
            Ext::Run(extension) => {
                let Some(tab) = self.space().current().filter(|t| t.runtime.live).map(|t| t.id) else { return };
                self.manage(Panel::Browser);
                // The host maps browser tab IDs to guest IDs and allocates the popup.
                self.request(Request::Action { tab, extension, popup: 0 });
            }
        }
    }
}
