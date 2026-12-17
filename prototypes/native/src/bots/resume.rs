use super::data::{Bot, valid_id};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

// An allowlist, never a serialized Bot. Previews, drafts and live state stay in memory.
#[derive(Serialize, Deserialize, PartialEq)]
struct Entry {
    id: String,
    name: String,
    main: bool,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Resume {
    pub client: String,
    pub last: Option<String>,
    pub groups: BTreeMap<String, String>,
    pub pinned: BTreeSet<String>,
    pub named_groups: BTreeSet<String>,
    expanded: BTreeSet<String>,
    all_closed: bool,
    bots: Vec<Entry>,
    #[serde(skip)]
    path: Option<PathBuf>,
}

impl Resume {
    pub fn load() -> Self {
        if cfg!(test) {
            return Self::open(None);
        }
        let absolute = |key| env::var_os(key).map(PathBuf::from).filter(|p| p.is_absolute());
        let root = absolute("XDG_CONFIG_HOME").or_else(|| absolute("HOME").map(|p| p.join(".config")));
        Self::open(root.map(|p| p.join("superlab-native")))
    }

    fn open(dir: Option<PathBuf>) -> Self {
        let path = dir.filter(|p| private_dir(p).is_ok()).map(|p| p.join("bots.json"));
        let mut saved = path.as_deref().and_then(|p| read(p).ok()).unwrap_or_default();
        saved.path = path;
        saved.named_groups.extend(saved.groups.values().filter(|name| !name.is_empty()).cloned());
        if saved.client.len() != 32 || !saved.client.bytes().all(|b| b.is_ascii_hexdigit()) {
            let mut bytes = [0; 16];
            if fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).is_ok() {
                saved.client = format!("{:032x}", u128::from_le_bytes(bytes));
                saved.save();
            } else {
                saved.client.clear();
            }
        }
        saved
    }

    pub fn skeleton(&self) -> Vec<Bot> {
        self.bots
            .iter()
            .filter(|b| valid_id(&b.id) && !b.name.trim().is_empty())
            .map(|b| Bot { id: b.id.clone(), name: b.name.clone(), main: b.main, ..Bot::default() })
            .collect()
    }

    pub fn remember(&mut self, bots: &[Bot], last: Option<&str>) {
        if self.last.as_deref() == last
            && self.bots.len() == bots.len()
            && self.bots.iter().zip(bots).all(|(a, b)| a.id == b.id && a.name == b.name && a.main == b.main)
        {
            return;
        }
        self.last = last.map(str::to_owned);
        self.bots = bots.iter().map(|b| Entry { id: b.id.clone(), name: b.name.clone(), main: b.main }).collect();
        self.save();
    }

    // The empty key is the built-in All section and cannot collide with a named group.
    pub fn expanded(&self, name: &str) -> bool {
        if name.is_empty() { !self.all_closed } else { self.expanded.contains(name) }
    }

    pub fn group_available(&self, name: &str, current: Option<&str>) -> bool {
        let key = name.to_lowercase();
        !matches!(key.as_str(), "" | "all" | "needs you")
            && !self.named_groups.iter().any(|n| Some(n.as_str()) != current && n.to_lowercase() == key)
    }

    pub fn move_bot(&mut self, bot: &str, group: Option<&str>) {
        if let Some(name) = group {
            self.named_groups.insert(name.into());
            self.groups.insert(bot.into(), name.into());
            self.expanded.insert(name.into());
        } else {
            self.groups.remove(bot);
            self.all_closed = false;
        }
        self.save();
    }

    pub fn rename_group(&mut self, old: &str, name: &str) {
        self.named_groups.remove(old);
        self.named_groups.insert(name.into());
        if self.expanded.remove(old) {
            self.expanded.insert(name.into());
        }
        for group in self.groups.values_mut().filter(|g| g.as_str() == old) {
            *group = name.into();
        }
        self.save();
    }

    pub fn delete_group(&mut self, name: &str) {
        self.groups.retain(|_, group| group != name);
        self.named_groups.remove(name);
        self.expanded.remove(name);
        self.all_closed = false;
        self.save();
    }

    pub fn toggle(&mut self, name: &str) {
        if name.is_empty() {
            self.all_closed = !self.all_closed;
        } else if !self.expanded.remove(name) {
            self.expanded.insert(name.to_owned());
        }
        self.save();
    }

    pub fn save(&self) {
        if let Some(path) = &self.path {
            let _ = write(path, self);
        }
    }
}

fn private_dir(dir: &Path) -> io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || meta.mode() & 0o077 != 0 || meta.uid() != unsafe { libc::geteuid() } {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

const LIMIT: u64 = 1024 * 1024;

fn read(path: &Path) -> io::Result<Resume> {
    let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > LIMIT || meta.mode() & 0o077 != 0 || meta.uid() != unsafe { libc::geteuid() } {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut data = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut data)?;
    Ok(serde_json::from_slice(&data)?)
}

fn write(path: &Path, saved: &Resume) -> io::Result<()> {
    let data = serde_json::to_vec(saved)?;
    if data.len() as u64 > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new().mode(0o600).create_new(true).write(true).open(&tmp)?;
    let result = file.write_all(&data).and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_preserves_only_device_preferences_and_skeleton() {
        let root = env::temp_dir().join(format!("bots-resume-{}", std::process::id()));
        let device = || Resume::open(Some(root.join("one")));
        let mut first = device();
        assert!(first.expanded("") && !first.expanded("Work"));
        first.groups.insert("a".into(), "Work".into());
        first.remember(
            &[Bot {
                id: "a".into(),
                name: "Alpha".into(),
                description: Some("private".into()),
                unread: true,
                ..Bot::default()
            }],
            Some("a"),
        );
        first.toggle("Work");
        first.toggle("");
        let mut next = device();
        assert!(next.expanded("Work") && !next.expanded("") && !next.expanded("New"));
        assert_eq!(next.client.len(), 32);
        assert_eq!(first.client, next.client);
        assert_eq!(next.last.as_deref(), Some("a"));
        assert_eq!(next.groups["a"], "Work");
        let bots = next.skeleton();
        assert_eq!(bots[0].name, "Alpha");
        assert!(!bots[0].unread && bots[0].description.is_none());
        let path = next.path.as_ref().unwrap();
        assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o600);
        assert!(!fs::read_to_string(path).unwrap().contains("private"));
        let other = Resume::open(Some(root.join("two")));
        assert_ne!(other.client, next.client);
        assert!(other.groups.is_empty() && !other.expanded("Work") && other.expanded(""));
        next.toggle("Work");
        assert!(!device().expanded("Work"));
        assert!(next.named_groups.contains("Work"));
        next.move_bot("b", Some("Work"));
        next.rename_group("Work", "Office");
        let mut saved = device();
        assert!(saved.expanded("Office") && !saved.expanded("Work"));
        assert_eq!(saved.groups["a"], "Office");
        assert_eq!(saved.groups["b"], "Office");
        assert!(!saved.group_available("office", None) && !saved.group_available("All", None));
        saved.move_bot("a", None);
        saved.move_bot("b", Some("Home"));
        let mut saved = device();
        assert!(saved.named_groups.contains("Office") && saved.expanded(""));
        saved.delete_group("Home");
        assert!(device().groups.is_empty() && !device().named_groups.contains("Home"));
        assert!(other.named_groups.is_empty());
        fs::remove_dir_all(root).unwrap();
    }
}
