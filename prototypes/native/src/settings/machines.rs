//! Presentation overrides are local to one hub. Routes and power targets always use the original IDs.
use super::*;
use crate::shell::identity;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};

pub(crate) const ICONS: &[paint::Icon] = &[
    paint::Icon::Tower,
    paint::Icon::Rack,
    paint::Icon::Server,
    paint::Icon::Laptop,
    paint::Icon::Cube,
    paint::Icon::Compute,
    paint::Icon::Database,
    paint::Icon::Drive,
    paint::Icon::Network,
    paint::Icon::Globe,
    paint::Icon::Home,
    paint::Icon::Code,
    paint::Icon::Mail,
    paint::Icon::Archive,
    paint::Icon::Agent,
    paint::Icon::Layers,
];

#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub(crate) struct Override {
    pub hub: String,
    pub key: String,
    pub name: String,
    pub icon: Option<usize>,
    pub png: String,
    pub package_icon: String,
}

impl Override {
    pub fn image(&self) -> Option<Pixmap> {
        if !self.package_icon.is_empty() {
            return mods::package::with(|p| {
                p.icons.iter().find(|(key, _)| key == &self.package_icon).map(|(_, icon)| icon.clone())
            })
            .flatten();
        }
        thumbnail(&self.png)
    }
}

pub(crate) fn thumbnail(png: &str) -> Option<Pixmap> {
    if png.is_empty() || png.len() > 100_000 {
        return None;
    }
    decode(&STANDARD.decode(png).ok()?, 128)
}

fn decode(data: &[u8], limit: u32) -> Option<Pixmap> {
    if !data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    for start in [16, 20] {
        let size = u32::from_be_bytes(data.get(start..start + 4)?.try_into().ok()?);
        if !(1..=limit).contains(&size) {
            return None;
        }
    }
    Pixmap::decode_png(data).ok()
}

pub(crate) fn import(path: &Path) -> Option<String> {
    let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut data = vec![];
    file.take(4 * 1024 * 1024 + 1).read_to_end(&mut data).ok()?;
    if data.len() > 4 * 1024 * 1024 {
        return None;
    }
    let source = decode(&data, 2048)?;
    let mut icon = Pixmap::new(128, 128)?;
    let scale = 128. / source.width().max(source.height()) as f32;
    let transform = Transform::from_scale(scale, scale)
        .post_translate((128. - source.width() as f32 * scale) / 2., (128. - source.height() as f32 * scale) / 2.);
    icon.draw_pixmap(
        0,
        0,
        source.as_ref(),
        &PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() },
        transform,
        None,
    );
    Some(STANDARD.encode(icon.encode_png().ok()?))
}

pub(super) struct Machine {
    pub guest: Option<crate::local_models::server::GuestRef>,
    pub key: String,
    pub label: String,
    pub detail: String,
}

#[derive(Default)]
pub(super) struct Picker {
    pub selected: String,
    pub list: Vec<Machine>,
    pub files: Vec<(String, PathBuf, bool)>,
}

impl Picker {
    pub fn populate(&mut self, body: serde_json::Value) {
        let Ok(status) = serde_json::from_value::<crate::hub::Status>(body) else {
            return;
        };
        self.list.clear();
        for host in &status.hosts {
            self.list.push(Machine {
                guest: None,
                key: host.id.clone(),
                label: crate::storage::shared::title_case(&host.id),
                detail: host.platform().into(),
            });
        }
        for guest in status.guests.iter().filter(|g| !g.template) {
            self.list.push(Machine {
                guest: crate::local_models::server::GuestRef::from_guest(guest),
                key: guest.key(),
                label: guest.name.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| guest.identity()),
                detail: format!("{} · {}", identity::display(&guest.host), guest.identity()),
            });
        }
        self.list.sort_by_key(|m| m.key != self.selected);
    }

    fn directory(&mut self, path: &Path) -> bool {
        let Ok(entries) = fs::read_dir(path) else {
            return false;
        };
        let mut files = Vec::new();
        for item in entries.flatten() {
            let name = item.file_name().to_string_lossy().into_owned();
            let Ok(kind) = item.file_type() else { continue };
            if name.starts_with('.') || name.contains(char::is_control) {
                continue;
            }
            if kind.is_dir() || kind.is_file() && name.to_ascii_lowercase().ends_with(".png") {
                files.push((name, item.path(), kind.is_dir()));
            }
        }
        files.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
        if let Some(parent) = path.parent() {
            files.insert(0, ("Parent folder".into(), parent.into(), true));
        }
        self.files = files;
        true
    }
}

impl Settings {
    pub(super) fn name(&self) -> String {
        self.config
            .machines
            .iter()
            .find(|m| m.hub == self.hub && m.key == self.picker.selected)
            .map(|m| m.name.clone())
            .unwrap_or_default()
    }

    pub(super) fn customize(&mut self, edit: impl FnOnce(&mut Override)) {
        if self.picker.selected.is_empty() {
            return;
        }
        let list = &mut self.config.machines;
        let mut entry = list
            .iter()
            .position(|m| m.hub == self.hub && m.key == self.picker.selected)
            .map(|i| list.remove(i))
            .unwrap_or_else(|| Override {
                hub: self.hub.clone(),
                key: self.picker.selected.clone(),
                ..Default::default()
            });
        edit(&mut entry);
        if !entry.name.is_empty() || entry.icon.is_some() || !entry.png.is_empty() || !entry.package_icon.is_empty() {
            list.push(entry);
        }
        self.save();
    }

    pub(super) fn machine_action(&mut self, action: Action) {
        match action {
            Action::Machine(i) => {
                let Some(m) = self.picker.list.get(i) else { return };
                self.picker.selected = if m.key == self.picker.selected { String::new() } else { m.key.clone() };
                self.picker.files.clear();
                self.reset_fields();
            }
            Action::PackageIcon(index) => {
                if let Some(Some(key)) = mods::package::with(|p| p.icons.get(index).map(|(key, _)| key.clone())) {
                    self.customize(|m| {
                        m.icon = None;
                        m.png.clear();
                        m.package_icon = key;
                    });
                }
            }
            Action::Icon(icon) => {
                self.picker.files.clear();
                self.customize(|m| {
                    m.package_icon.clear();
                    m.icon = icon;
                    m.png.clear();
                });
            }
            Action::Choose(index) => {
                let (path, folder) = if let Some(i) = index {
                    let Some((_, path, folder)) = self.picker.files.get(i) else { return };
                    (path.clone(), *folder)
                } else if !self.picker.files.is_empty() {
                    self.picker.files.clear();
                    return;
                } else {
                    (std::env::home_dir().unwrap_or_default(), true)
                };
                if folder {
                    if !self.picker.directory(&path) {
                        self.status = Some(("Folder unavailable", true));
                    }
                } else if let Some(png) = import(&path) {
                    self.picker.files.clear();
                    self.customize(|m| {
                        m.icon = None;
                        m.package_icon.clear();
                        m.png = png;
                    });
                } else {
                    self.status = Some(("Use a PNG up to 2048 px", true));
                }
            }
            _ => unreachable!(),
        }
        self.targets.clear();
    }
}
