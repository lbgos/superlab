mod atomic;
mod edit;
use edit::Document;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use std::sync::Arc;
use std::{
    env, fs,
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use url::Url;

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[serde(alias = "iris")]
    Dusk,
    #[serde(alias = "ocean")]
    Marine,
    #[serde(alias = "grove")]
    Pine,
    Rose,
    Ember,
    #[default]
    Obsidian,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    System,
    Light,
    #[default]
    Dark,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Background {
    Neutral,
    Pure,
    #[default]
    #[serde(rename = "theme")]
    Tinted,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Accent {
    Mint,
    Blue,
    Violet,
    Pink,
    Orange,
    Gold,
    #[default]
    Theme,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Face {
    System,
    #[default]
    Inter,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Appearance {
    pub reduce_motion: bool,
    pub theme: Theme,
    pub mode: Mode,
    pub canvas: Background,
    pub accent: Accent,
    pub font: Face,
}

#[derive(Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Sidebar {
    pub hidden: std::collections::BTreeSet<String>,
    pub expanded: std::collections::BTreeSet<String>,
}

impl Default for Sidebar {
    fn default() -> Self {
        Self { expanded: ["browser".into()].into(), hidden: Default::default() }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Prefs {
    pub sidebar: Sidebar,
    pub fold: Option<bool>,
    pub show_tabs: bool,
    pub sidebar_width: Option<u16>,
    pub sidebar_height: Option<u16>,
    pub warm_code: bool,
    pub square_hyprland_corners: bool,
    pub direct_drawing: bool,
    pub browser_direct: bool,
    pub blocking: bool,
    pub instant_open: bool,
    pub resume: bool,
    pub refresh: Refresh,
    pub dictation_enabled: bool,
    pub voice_commands: bool,
    pub ask: bool,
    pub auto_update: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Refresh {
    Manual,
    Fast,
    #[default]
    Normal,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            sidebar: Sidebar::default(),
            fold: None,
            show_tabs: true,
            sidebar_width: None,
            sidebar_height: None,
            warm_code: true,
            square_hyprland_corners: true,
            direct_drawing: true,
            browser_direct: true,
            blocking: true,
            instant_open: true,
            resume: true,
            refresh: Refresh::Normal,
            dictation_enabled: true,
            voice_commands: true,
            ask: false,
            auto_update: true,
        }
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Degoog,
    #[default]
    DuckDuckGo,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Search {
    pub engine: Engine,
    pub degoog: String,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    #[serde(skip)]
    pub(crate) source: Option<Arc<Document>>,
    /// Missing means an upgrade. An explicit empty list means core only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mods: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local: Option<crate::shell::mods::package::Package>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub machines: Vec<super::machines::Override>,
    pub host_order: std::collections::BTreeMap<String, Vec<String>>,
    pub model_servers: std::collections::BTreeMap<String, crate::local_models::server::GuestRef>,
    pub quota_order: std::collections::BTreeMap<String, Vec<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub home_highlights: Vec<crate::home::Highlight>,
    pub home_pins: std::collections::BTreeMap<String, Vec<String>>,
    pub appearance: Appearance,
    pub prefs: Prefs,
    pub search: Search,
    pub code: String,
    pub bots: String,
    /// An OpenAI-compatible transcription URL. Empty leaves dictation off.
    pub dictation: String,
}

pub(super) fn directory() -> io::Result<PathBuf> {
    let absolute = |key| env::var_os(key).map(PathBuf::from).filter(|p| p.is_absolute());
    let root = absolute("XDG_CONFIG_HOME").or_else(|| absolute("HOME").map(|p| p.join(".config")));
    Ok(root.ok_or(io::ErrorKind::NotFound)?.join("superlab-native"))
}

#[derive(Default)]
pub(super) enum Recovery {
    #[default]
    Clean,
    Archived(PathBuf),
    Partial,
    Unsupported,
    Blocked,
}

impl Recovery {
    pub fn warning(&self) -> Option<(&'static str, bool)> {
        match self {
            Self::Clean => None,
            Self::Archived(_) => Some(("Unreadable settings backed up", true)),
            Self::Partial => Some(("Some settings use defaults", true)),
            Self::Unsupported => Some(("Unsupported settings format", true)),
            Self::Blocked => Some(("Settings read-only", true)),
        }
    }
}

fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.mode() & 0o400 == 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn writable(dir: &Path) -> io::Result<()> {
    let parent = dir.symlink_metadata()?;
    if !parent.is_dir() || parent.mode() & 0o300 != 0o300 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    match dir.join("settings.json").symlink_metadata() {
        Ok(m) if m.is_file() && m.mode() & 0o600 == 0o600 => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        _ => Err(io::ErrorKind::PermissionDenied.into()),
    }
}

// Leave the original in place until a complete replacement is ready. Never
// reuse a backup name for different contents, even across app restarts.
fn archive(dir: &Path, data: &[u8]) -> io::Result<PathBuf> {
    for n in 0..1000 {
        let path =
            dir.join(if n == 0 { "settings.unreadable.json".into() } else { format!("settings.unreadable.{n}.json") });
        let mut file = match fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if read_file(&path).is_ok_and(|old| old == data) {
                    return Ok(path);
                }
                continue;
            }
            Err(e) => return Err(e),
        };
        let result = file.write_all(data).and_then(|_| file.sync_all()).and_then(|_| fs::File::open(dir)?.sync_all());
        if let Err(e) = result {
            let _ = fs::remove_file(&path);
            return Err(e);
        }
        return Ok(path);
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

// Set by the motion renderer integration when it consumes Appearance::reduce_motion.
pub(super) const MOTION_AVAILABLE: bool = true;

impl Config {
    fn salvaged(input: &Document) -> Self {
        let mut kept = json!({});
        let known = serde_json::to_value(Self::default()).unwrap_or_default();
        for (key, raw) in input {
            if known.get(key).is_none() && !matches!(key.as_str(), "machines" | "home_highlights" | "mods" | "local") {
                continue;
            }
            let Ok(mut value) = serde_json::from_str::<Value>(raw.get()) else { continue };
            let valid = |v: &Value| serde_json::from_value::<Self>(json!({(key.as_str()):v})).is_ok();
            if !valid(&value) {
                match (key.as_str(), &mut value) {
                    ("prefs" | "appearance" | "search", Value::Object(group)) => {
                        group.retain(|name, v| valid(&json!({(name.as_str()):v})));
                    }
                    ("machines" | "home_highlights" | "mods", Value::Array(items)) => {
                        if key == "machines" {
                            for item in items.iter_mut().filter_map(Value::as_object_mut) {
                                item.retain(|name, v| valid(&json!([{(name.as_str()):v}])));
                            }
                        }
                        items.retain(|item| valid(&json!([item])));
                    }
                    ("mods", _) => value = json!([]),
                    _ => continue,
                }
            }
            kept[key] = value;
        }
        serde_json::from_value(kept).unwrap_or_default()
    }

    pub fn load() -> Self {
        Self::open(false).0
    }

    pub(super) fn open(recover: bool) -> (Self, Recovery) {
        match directory() {
            Ok(dir) => Self::open_at(&dir, recover),
            Err(_) => (Self::default(), Recovery::Blocked),
        }
    }

    fn open_at(dir: &Path, recover: bool) -> (Self, Recovery) {
        if recover
            && writable(dir).is_ok()
            && let Ok(_guard) = atomic::lock(dir)
        {
            atomic::cleanup(dir);
        }
        let data = match read_file(&dir.join("settings.json")) {
            Ok(data) => data,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if dir.exists() && writable(dir).is_err() {
                    return (Self { mods: Some(vec![]), ..Default::default() }, Recovery::Blocked);
                }
                return (Self::default(), Recovery::Clean);
            }
            Err(_) => return (Self { mods: Some(vec![]), ..Default::default() }, Recovery::Blocked),
        };
        let writable = writable(dir).is_ok();
        let (mut config, source, state) = match serde_json::from_slice::<Document>(&data) {
            Ok(source) => {
                let (config, state) = match serde_json::from_slice::<Self>(&data) {
                    Ok(config) => (config, Recovery::Clean),
                    Err(_) => (Self::salvaged(&source), Recovery::Partial),
                };
                (config, source, if writable { state } else { Recovery::Blocked })
            }
            Err(_) if serde_json::from_slice::<&RawValue>(&data).is_ok() => {
                return (Self { mods: Some(vec![]), ..Self::default() }, Recovery::Unsupported);
            }
            Err(_) => {
                let backup = if recover && writable { archive(dir, &data).ok() } else { None };
                let source = Document::from([("mods".into(), RawValue::from_string("[]".into()).unwrap())]);
                (
                    Self { mods: Some(vec![]), ..Self::default() },
                    source,
                    backup.map_or(Recovery::Blocked, Recovery::Archived),
                )
            }
        };
        config.source = Some(Arc::new(source));
        config.code = server_origin(&config.code).unwrap_or_default();
        config.bots = origin(&config.bots).unwrap_or_default();
        config.search.degoog = template(&config.search.degoog).unwrap_or_default();
        config.dictation = crate::dictation::endpoint(&config.dictation).unwrap_or_default();
        if config.search.degoog.is_empty() {
            config.search.engine = Engine::DuckDuckGo;
        }
        (config, state)
    }

    pub(super) fn invalid_code(&self) -> bool {
        self.code.is_empty() && self.source.as_deref().and_then(|v| v.get("code")).is_some_and(|v| v.get() != "\"\"")
    }

    pub fn save(&self) -> io::Result<()> {
        self.save_at(&directory()?, &Recovery::Clean, None).map(drop)
    }

    pub(super) fn save_checked(
        &mut self,
        recovery: &Recovery,
        before: &Self,
        choice: Option<(&str, &str)>,
    ) -> io::Result<()> {
        let mut baseline = serde_json::to_value(before)?;
        // An explicit selection replaces a future value even when the UI
        // already drew that option as its fallback. Still check for conflicts.
        if let Some((group, field)) = choice
            && let Some(fields) = baseline[group].as_object_mut()
        {
            fields.remove(field);
        }
        self.source = Some(Arc::new(self.save_at(&directory()?, recovery, Some(&baseline))?));
        Ok(())
    }

    fn save_at(&self, dir: &Path, recovery: &Recovery, before: Option<&Value>) -> io::Result<Document> {
        if matches!(recovery, Recovery::Blocked | Recovery::Unsupported) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let folder = atomic::lock(dir)?;
        writable(dir)?;
        if dir.metadata()?.mode() & 0o077 != 0 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        let path = dir.join("settings.json");
        let read = || match read_file(&path) {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        };
        let original = read()?;
        let mut seen = self.source.as_deref().cloned().unwrap_or_default();
        let mut disk = match (&original, recovery) {
            (None, Recovery::Clean) if self.source.is_none() => Document::new(),
            (Some(data), Recovery::Archived(copy)) if read_file(copy)? == *data => seen.clone(),
            (Some(data), _) => {
                let Ok(value) = serde_json::from_slice::<Document>(data) else {
                    if serde_json::from_slice::<&RawValue>(data).is_err() {
                        archive(dir, data)?;
                    }
                    return Err(io::ErrorKind::InvalidData.into());
                };
                if !matches!(recovery, Recovery::Clean | Recovery::Partial) || self.source.is_none() {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                value
            }
            _ => return Err(io::ErrorKind::InvalidData.into()),
        };
        if let Some(before) = before {
            edit::apply(&mut seen, &mut disk, before, &serde_json::to_value(self)?)?;
        } else if original.is_none() {
            disk = serde_json::from_slice(&serde_json::to_vec(self)?)?;
            seen = disk.clone();
        }
        atomic::replace(dir, &folder, &serde_json::to_vec(&disk)?, || {
            // Editors and sync tools need not honor the directory lock.
            if read()? != original {
                return Err(io::ErrorKind::InvalidData.into());
            }
            writable(dir)
        })?;
        Ok(seen)
    }
}

fn address(text: &str) -> Option<Url> {
    if text.is_empty()
        || text.len() > 2048
        || text.contains(['\\', '#'])
        || text.contains(char::is_whitespace)
        || text.contains(char::is_control)
    {
        return None;
    }
    let url = if text.contains("://") {
        Url::parse(text).ok()?
    } else {
        let mut url = Url::parse(&format!("http://{text}")).ok()?;
        match url.host()? {
            url::Host::Domain("localhost") => {}
            url::Host::Domain(host) if host.contains('.') => url.set_scheme("https").ok()?,
            url::Host::Domain(_) if url.port().is_none() => return None,
            url::Host::Ipv4(ip) if !text.starts_with(&ip.to_string()) => return None,
            _ => {}
        }
        url
    };
    (matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

pub(super) fn server_origin(raw: &str) -> Option<String> {
    let url = address(raw)?;
    (url.path() == "/" && url.query().is_none() && url.port() != Some(0)).then(|| url.origin().ascii_serialization())
}

pub fn origin(raw: &str) -> Option<String> {
    let url = address(raw.trim())?;
    url.query().is_none().then(|| url.origin().ascii_serialization())
}

fn credential(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    key.starts_with("x-amz-")
        || key.starts_with("x-goog-")
        || matches!(
            key.as_str(),
            "access_token"
                | "id_token"
                | "refresh_token"
                | "token"
                | "auth"
                | "authorization"
                | "code"
                | "key"
                | "apikey"
                | "api_key"
                | "api-key"
                | "password"
                | "passwd"
                | "pwd"
                | "secret"
                | "client_secret"
                | "sig"
                | "signature"
                | "session"
                | "sessionid"
                | "session_id"
                | "sid"
                | "ticket"
                | "otp"
                | "jwt"
        )
}

pub fn template(raw: &str) -> Option<String> {
    const MARK: &str = "superlabterms";
    let text = raw.trim();
    let has_terms = text.contains("%s");
    if has_terms && (!text.contains("://") || text.matches("%s").count() != 1) || text.contains(MARK) {
        return None;
    }
    let mut url = address(&text.replace("%s", MARK))?;
    if url.scheme() != "https" || url.host_str()?.contains(MARK) || url.query_pairs().any(|(k, _)| credential(&k)) {
        return None;
    }
    if has_terms {
        let path = percent_encoding::percent_decode_str(url.path()).decode_utf8_lossy();
        if url.as_str().matches(MARK).count() != 1 || path.trim_matches('/').eq_ignore_ascii_case("pair") {
            return None;
        }
    } else {
        if url.query().is_some() {
            return None;
        }
        url.set_path(&format!("{}/search", url.path().trim_end_matches('/')));
        url.set_query(Some("q=superlabterms"));
    }
    let result = url.as_str().replace(MARK, "%s");
    (result.len() <= 2048).then_some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("settings-{name}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        dir
    }

    #[test]
    fn home_pin_order_round_trips_for_only_the_edited_hub() {
        let dir = fixture("home-pins");
        fs::write(dir.join("settings.json"), r#"{"home_pins":{"https://other.example":["sensor.a"]}}"#).unwrap();
        let (mut config, state) = Config::open_at(&dir, false);
        let before = serde_json::to_value(&config).unwrap();
        config.home_pins.insert("https://hub.example".into(), vec!["sensor.b".into(), "sensor.a".into()]);
        config.save_at(&dir, &state, Some(&before)).unwrap();
        let (saved, _) = Config::open_at(&dir, false);
        assert_eq!(saved.home_pins["https://hub.example"], ["sensor.b", "sensor.a"]);
        assert_eq!(saved.home_pins["https://other.example"], ["sensor.a"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn malformed_settings_require_an_exact_backup_before_replacement() {
        let dir = fixture("recovery");
        let file = dir.join("settings.json");
        for data in [b"".as_slice(), b"not JSON", br#"{"code":"https://example.invalid""#] {
            fs::write(&file, data).unwrap();
            let (settings, state) = Config::open_at(&dir, true);
            assert_eq!(fs::read(&file).unwrap(), data);
            let Recovery::Archived(ref copy) = state else { panic!("missing recovery copy") };
            assert_eq!(read_file(copy).unwrap(), data);
            assert!(settings.save_at(&dir, &Recovery::Clean, None).is_err());
            assert_eq!(fs::read(&file).unwrap(), data);
            settings.save_at(&dir, &state, None).unwrap();
            assert!(serde_json::from_slice::<Config>(&fs::read(&file).unwrap()).is_ok());
            assert_eq!(read_file(copy).unwrap(), data);
        }
        fs::write(&file, b"{").unwrap();
        let (settings, state) = Config::open_at(&dir, true);
        fs::write(&file, b"{changed").unwrap();
        assert!(settings.save_at(&dir, &state, None).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"{changed");
        assert!(
            fs::read_dir(&dir).unwrap().flatten().any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with("settings.unreadable")
                && fs::read(entry.path()).unwrap() == b"{changed")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bad_types_do_not_erase_sibling_keys_or_machine_art() {
        let dir = fixture("types");
        let file = dir.join("settings.json");
        let data=br#"{"code":"https://code.example","bots":"https://bots.example","appearance":{"theme":"rose","reduce_motion":1},"prefs":{"ask":"yes","warmCode":false},"machines":[{"key":"hvx1","name":"Oak","icon":2,"png":false}],"mods":["notes",1]}"#;
        fs::write(&file, data).unwrap();
        let (settings, state) = Config::open_at(&dir, true);
        assert!(matches!(state, Recovery::Partial));
        settings.save_at(&dir, &state, None).unwrap();
        let (after, state) = Config::open_at(&dir, true);
        assert!(matches!(state, Recovery::Partial));
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&file).unwrap()).unwrap(),
            serde_json::from_slice::<Value>(data).unwrap()
        );
        assert_eq!(after.code, "https://code.example");
        assert_eq!(after.bots, "https://bots.example");
        assert!(after.appearance.theme == Theme::Rose);
        assert!(!after.prefs.ask && !after.prefs.warm_code);
        assert_eq!(after.machines[0].name, "Oak");
        assert_eq!(after.machines[0].icon, Some(2));
        assert_eq!(after.mods, Some(vec![String::from("notes")]));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn owner_settings_preserve_unknown_text_and_nested_values() {
        let dir = fixture("raw");
        let file = dir.join("settings.json");
        let data = r#"{"prefs":{"voiceCommands":true,"next":1.2000e+03},"custom":{ "x" : 12345678901234567890123, "y": "\u0063" }}"#;
        fs::write(&file, data).unwrap();
        let (before, state) = Config::open_at(&dir, true);
        let mut after = before.clone();
        after.prefs.voice_commands = false;
        after.save_at(&dir, &state, Some(&serde_json::to_value(&before).unwrap())).unwrap();
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.contains(r#"{ "x" : 12345678901234567890123, "y": "\u0063" }"#) && text.contains("1.2000e+03"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn owner_settings_preserve_future_types() {
        let dir = fixture("future");
        let file = dir.join("settings.json");
        let data = r#"{"machines":[{"key":"hvx1","name":"Oak","icon":"rocket"}],"mods":["forge",7],"prefs":{"voiceCommands":true}}"#;
        fs::write(&file, data).unwrap();
        let (before, state) = Config::open_at(&dir, true);
        let mut after = before.clone();
        after.prefs.voice_commands = false;
        after.save_at(&dir, &state, Some(&serde_json::to_value(&before).unwrap())).unwrap();
        assert_eq!(after.machines[0].name, "Oak");
        assert!(after.machines[0].icon.is_none());
        assert_eq!(after.mods, Some(vec!["forge".to_owned()]));
        assert!(state.warning().is_some());
        assert!(!dir.join("settings.unreadable.json").exists());
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&file).unwrap()).unwrap(),
            serde_json::from_str::<Value>(&data.replace("true", "false")).unwrap()
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn read_only_and_interrupted_saves_keep_the_original() {
        let dir = fixture("permissions");
        let file = dir.join("settings.json");
        fs::write(&file, b"{}").unwrap();
        for (target, mode) in [(&file, 0o400), (&dir, 0o500)] {
            fs::set_permissions(target, fs::Permissions::from_mode(mode)).unwrap();
            let (config, state) = Config::open_at(&dir, true);
            assert!(matches!(state, Recovery::Blocked));
            assert!(config.save_at(&dir, &state, None).is_err());
            assert!(config.save_at(&dir, &Recovery::Clean, None).is_err());
            assert_eq!(fs::metadata(target).unwrap().mode() & 0o777, mode);
            assert_eq!(fs::read(&file).unwrap(), b"{}");
            fs::set_permissions(target, fs::Permissions::from_mode(if mode == 0o400 { 0o600 } else { 0o700 })).unwrap();
        }
        let partial = dir.join(format!("settings.{}.tmp", std::process::id()));
        fs::write(&partial, b"{").unwrap();
        assert!(Config::default().save_at(&dir, &Recovery::Clean, None).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"{}");
        fs::remove_dir_all(dir).unwrap();
    }
}
