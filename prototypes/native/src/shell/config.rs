use crate::hub;
use serde_json::Value;
use std::{env, fs, path::PathBuf};
use url::Url;

pub struct Config {
    pub root: PathBuf,
    pub hub: String,
    pub code: Option<String>,
    pub bots: Option<String>,
    pub stdin: bool,
}

fn app_origin(raw: String) -> Result<String, &'static str> {
    if raw.is_empty() {
        return Ok(raw);
    }
    let url = (if raw.contains("://") { Url::parse(&raw) } else { Url::parse(&format!("http://{raw}")) })
        .map_err(|_| "Invalid app origin")?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("Expected an HTTP or HTTPS app origin");
    }
    Ok(url.origin().ascii_serialization())
}

// A startup control must not create or chmod the user's configuration.
// Check the same path and, on first run, the nearest existing parent.
fn can_create(path: &std::path::Path) -> bool {
    let Some(parent) = path.ancestors().skip(1).find(|p| p.symlink_metadata().is_ok()) else { return false };
    let Ok(name) = std::ffi::CString::new(parent.as_os_str().as_encoded_bytes()) else { return false };
    // SAFETY: name is a live NUL-terminated path.
    parent.is_dir() && unsafe { libc::access(name.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

impl Config {
    pub fn read() -> Result<Self, &'static str> {
        let control = crate::update::startup::control();
        let root = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute()).map(|p| p.join(".config")))
            .ok_or("Missing configuration directory")?
            .join("superlab-native");
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
            const ERROR: &str = "Expected a private Superlab configuration directory";
            if !control {
                fs::DirBuilder::new().recursive(true).mode(0o700).create(&root).map_err(|_| ERROR)?;
            }
            match fs::symlink_metadata(&root) {
                Ok(meta) => {
                    // SAFETY: geteuid takes no arguments and cannot fail.
                    if !root.is_absolute() || !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } {
                        return Err(ERROR);
                    }
                    if !control && meta.mode() & 0o077 != 0 {
                        fs::set_permissions(&root, fs::Permissions::from_mode(meta.mode() & 0o700))
                            .map_err(|_| ERROR)?;
                    }
                }
                Err(e) if control && e.kind() == std::io::ErrorKind::NotFound && can_create(&root) => {}
                Err(_) => return Err(ERROR),
            }
        }
        let defaults: Value = env::current_exe()
            .ok()
            .and_then(|p| {
                let dir = p.parent()?;
                let path = if (control || env::var_os("SUPERLAB_RESTORE_SLOT").is_some())
                    && dir.file_name()? == "superlab-native"
                {
                    dir.join("app/defaults.json")
                } else {
                    dir.join("defaults.json")
                };
                fs::read(path).ok()
            })
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let first_run = !root.join("settings.json").exists();
        let origin = |key: &str, field: &str| {
            env::var(key).ok().or_else(|| defaults[field].as_str().filter(|_| first_run).map(str::to_owned))
        };
        let saved = fs::read_to_string(root.join("hub-origin")).ok().and_then(|value| hub::origin(&value));
        let mut base = env::var("SUPERLAB_HUB_ORIGIN")
            .ok()
            .or(saved)
            .or_else(|| defaults["hubOrigin"].as_str().map(str::to_owned));
        let mut code = origin("SUPERLAB_T3_ORIGIN", "t3Origin");
        let mut bots = origin("SUPERLAB_BOTS_ORIGIN", "botsOrigin");
        let mut stdin = false;
        let mut args = env::args().skip(1 + usize::from(control));
        while let Some(arg) = args.next() {
            let (flag, value) = arg.split_once('=').map_or((arg.as_str(), None), |(k, v)| (k, Some(v.to_owned())));
            let dest = match flag {
                "--hub-origin" => &mut base,
                "--t3-origin" => &mut code,
                "--bots-origin" => &mut bots,
                "--token-stdin" if value.is_none() => {
                    stdin = true;
                    continue;
                }
                _ if arg.starts_with("https://") || arg.starts_with("http://") => {
                    base = Some(arg);
                    continue;
                }
                _ => return Err("Unknown option. Use --hub-origin, --t3-origin, --bots-origin or --token-stdin"),
            };
            *dest = Some(value.or_else(|| args.next()).ok_or("Missing origin")?);
        }
        let hub = match base {
            Some(base) => hub::origin(&base).ok_or("Use an HTTPS hub origin or HTTP on loopback")?,
            None if stdin => return Err("--token-stdin needs a hub origin"),
            None => String::new(),
        };
        let code = code.map(app_origin).transpose()?;
        let bots = bots.map(app_origin).transpose()?;
        // Mark a new profile before login creates a session. Leave old profiles untouched.
        if !control
            && first_run
            && !["session", "hub-origin", "browser.json", "instant-open", "web-profiles", "zoom", "local-t3.json"]
                .iter()
                .any(|name| root.join(name).exists())
        {
            let created = crate::settings::config::Config {
                mods: Some(vec![super::Page::Maintenance.entry().id.into()]),
                code: code.clone().unwrap_or_default(),
                bots: bots.clone().unwrap_or_default(),
                ..Default::default()
            }
            .save();
            if let Err(e) = created
                && !matches!(e.kind(), std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem)
            {
                return Err("Settings not writable");
            }
        }
        Ok(Self { root, hub, code, bots, stdin })
    }
}

pub(super) fn save_origin(root: &std::path::Path, origin: &str) -> std::io::Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let path = root.join("hub-origin");
    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() || meta.permissions().readonly() => {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let temp = root.join(format!("hub-origin.{}", std::process::id()));
    let mut file = fs::OpenOptions::new().mode(0o600).write(true).create_new(true).open(&temp)?;
    let result = (|| {
        file.write_all(origin.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}
