//! A single offline contribution slot. A refresh replaces the whole validated
//! snapshot in the profile, so even a restart during an edit keeps the old art.
use crate::settings::machines;
use serde::{Deserialize, Serialize};
use std::{cell::RefCell, fs, io::Read, os::unix::fs::OpenOptionsExt, path::Path};
use tiny_skia::Pixmap;

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub publisher: String,
    pub version: u32,
    api: u32,
    icons: Vec<String>,
    operation: String,
    pub action: String,
    pub setting: String,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
pub struct Package {
    pub manifest: Manifest,
    images: Vec<String>,
    pub enabled: bool,
    pub shortcut: bool,
}

fn word(s: &str) -> bool {
    (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl Manifest {
    fn validate(&self) -> Result<(), &'static str> {
        if self.operation != "showMemory" {
            return Err("Unknown operation");
        }
        if self.api != 1
            || self.version == 0
            || !word(&self.id)
            || !(1..=12).contains(&self.icons.len())
            || self.icons.iter().enumerate().any(|(i, n)| !word(n) || self.icons[..i].contains(n))
            || [&self.name, &self.publisher, &self.action, &self.setting].iter().any(|s| {
                s.trim().is_empty()
                    || s.chars().count() > 36
                    || !s.chars().all(|c| c.is_alphanumeric() || " -&".contains(c))
            })
        {
            return Err("Invalid manifest");
        }
        Ok(())
    }
}

impl Package {
    pub fn load(root: &Path, old: Option<&Self>) -> Result<Self, &'static str> {
        let dir = root.join("mods");
        let folder = dir.join("local");
        for path in [&dir, &folder] {
            if !path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                return Err("No local package");
            }
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(folder.join("manifest.json"))
            .map_err(|_| "Manifest unavailable")?;
        if !file.metadata().is_ok_and(|m| m.is_file() && m.len() <= 8192) {
            return Err("Invalid manifest");
        }
        let mut bytes = vec![];
        file.take(8193).read_to_end(&mut bytes).map_err(|_| "Manifest unavailable")?;
        let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|_| "Invalid manifest")?;
        manifest.validate()?;
        if let Some(previous) = old
            && (previous.manifest.id != manifest.id || previous.manifest.publisher != manifest.publisher)
        {
            return Err("Different local package");
        }
        let images = manifest
            .icons
            .iter()
            .map(|name| machines::import(&folder.join(format!("{name}.png"))).ok_or("Invalid package icon"))
            .collect::<Result<_, _>>()?;
        Ok(Self { manifest, images, enabled: old.is_some_and(|p| p.enabled), shortcut: old.is_none_or(|p| p.shortcut) })
    }
}

pub struct Contribution {
    pub manifest: Manifest,
    pub icons: Vec<(String, Pixmap)>,
    pub shortcut: bool,
}

thread_local! {
    static LOCAL: RefCell<Option<Contribution>>=const{RefCell::new(None)};
}

pub fn register(package: Option<&Package>) {
    LOCAL.set(package.filter(|p| p.enabled).and_then(|p| {
        p.manifest.validate().ok()?;
        if p.images.len() != p.manifest.icons.len() {
            return None;
        }
        let icons = p
            .manifest
            .icons
            .iter()
            .zip(&p.images)
            .map(|(name, png)| Some((format!("{}/{}", p.manifest.id, name), machines::thumbnail(png)?)))
            .collect::<Option<Vec<_>>>()?;
        Some(Contribution { manifest: p.manifest.clone(), icons, shortcut: p.shortcut })
    }));
}

pub fn with<R>(read: impl FnOnce(&Contribution) -> R) -> Option<R> {
    LOCAL.with_borrow(|p| p.as_ref().map(read))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_operation_or_path_supplied_by_a_package_is_executed() {
        let json = serde_json::json!({"id":"test","publisher":"Lab","version":1,"api":1,"name":"Demo",
            "operation":"showMemory","action":"Memory","setting":"Memory shortcut","icons":["atlas"]});
        let mut m: Manifest = serde_json::from_value(json.clone()).unwrap();
        assert!(m.validate().is_ok());
        m.operation = "refresh".into();
        assert_eq!(m.validate(), Err("Unknown operation"));
        m.operation = "showMemory".into();
        for bad in ["..", "/etc", "a/b", "https://outside", "a\\b", ""] {
            m.icons = vec![bad.into()];
            assert!(m.validate().is_err());
        }
        let mut extra = json;
        extra["script"] = serde_json::json!("invalid");
        assert!(serde_json::from_value::<Manifest>(extra).is_err());
    }
}
