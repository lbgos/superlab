//! Parse-only socket service. Input is either a capacity probe or a sealed snapshot.
//! No paths, executables, recipe names or worker operations are accepted over this socket.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};

const MAX_BYTES: u64 = 64 << 20;
const TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const REPO: &str = "superlab";
pub(super) const RECIPE: &str = "validate-web";

#[derive(Serialize, Deserialize)]
struct Receipt {
    snapshot: String,
    ok: bool,
}

fn peer(s: &UnixStream) -> Result<u32> {
    s.set_read_timeout(Some(TIMEOUT))?;
    s.set_write_timeout(Some(TIMEOUT))?;
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the kernel writes at most len bytes and we check the returned length.
    unsafe {
        let mut cred = std::mem::MaybeUninit::<libc::ucred>::uninit();
        let rc =
            libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, cred.as_mut_ptr().cast(), &mut len);
        ensure!(rc == 0 && len as usize == size_of::<libc::ucred>(), "missing socket credentials");
        Ok(cred.assume_init().uid)
    }
}

fn call<T: DeserializeOwned>(path: &Path, uid: u32, input: &[&[u8]]) -> Result<T> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.file_type().is_socket() && meta.uid() == uid && meta.mode() & 0o077 == 0, "unsafe socket");
    let mut s = UnixStream::connect(path)?;
    ensure!(peer(&s)? == uid, "unexpected static service uid");
    for chunk in input {
        s.write_all(chunk)?;
    }
    s.shutdown(Shutdown::Write)?;
    let mut buf = Vec::new();
    s.take(REMOTE_REPLY_BYTES + 1).read_to_end(&mut buf)?;
    ensure!(buf.len() <= REMOTE_REPLY_BYTES as usize, "oversized socket reply");
    Ok(serde_json::from_slice(&buf)?)
}

pub(super) fn capacity(path: &Path, uid: u32) -> Result<forge::Capacity> {
    call(path, uid, &[b"C"])
}

pub(super) fn check(path: &Path, uid: u32, sha: &str, snap: &[u8]) -> Result<bool> {
    let r: Receipt = call(path, uid, &[b"V", sha.as_bytes(), snap])?;
    ensure!(r.snapshot == sha, "wrong static receipt");
    Ok(r.ok)
}

pub(super) fn serve(j: &Jobs, socket: &Path) -> Result<()> {
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    ensure!(uid != 0 && !j.web_submit && !j.serve_rpc && j.repo_dirs.is_empty(), "requires dedicated non-root service");
    let f = j.local()?;
    let max = f.static_limit()?.min(MAX_BYTES);
    ensure!(socket.is_absolute(), "expected absolute socket path");
    let dir = fs::symlink_metadata(socket.parent().context("socket directory")?)?;
    ensure!(dir.is_dir() && dir.uid() == uid && dir.mode() & 0o077 == 0, "need private socket directory");
    if let Ok(m) = fs::symlink_metadata(socket) {
        ensure!(
            m.file_type().is_socket()
                && m.uid() == uid
                && UnixStream::connect(socket).is_err_and(|e| e.kind() == io::ErrorKind::ConnectionRefused),
            "socket in use"
        );
        fs::remove_file(socket)?;
    }
    let listener = UnixListener::bind(socket)?;
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600))?;
    for stream in listener.incoming() {
        let _ = respond(f, stream?, uid, max);
    }
    Ok(())
}

fn respond(f: &Forge, mut s: UnixStream, uid: u32, max: u64) -> Result<()> {
    let client = peer(&s)?;
    ensure!(client == 0 || client == uid, "unauthorized socket client");
    let mut op = [0];
    s.read_exact(&mut op)?;
    let mut cap = f.capacity(true)?;
    cap.max_snapshot_bytes = max;
    if op == *b"C" {
        serde_json::to_writer(&s, &cap)?;
    } else {
        ensure!(op == *b"V" && cap.blocked.is_none(), "invalid or unavailable operation");
        let mut expected = [0; 64];
        s.read_exact(&mut expected)?;
        let mut snap = Vec::new();
        (&s).take(max + 1).read_to_end(&mut snap)?;
        ensure!(snap.len() as u64 <= max, "oversized snapshot");
        let snapshot = hex(&Sha256::digest(&snap));
        ensure!(expected == snapshot.as_bytes(), "wrong digest");
        serde_json::to_writer(&s, &Receipt { snapshot, ok: validate(&snap).is_ok() })?;
    }
    Ok(())
}

// Use the snapshot's own embedded asset manifest, never the running hub's asset list.
fn validate(snap: &[u8]) -> Result<()> {
    let mut files = BTreeMap::new();
    forge::decode(snap, MAX_BYTES, |path, _, bytes| {
        if path.starts_with("web") || path == Path::new("src/web.rs") {
            files.insert(path.to_owned(), bytes.to_vec());
        }
        Ok(())
    })?;
    let read =
        |path: &str| -> Result<&str> { Ok(std::str::from_utf8(files.get(Path::new(path)).context("missing file")?)?) };
    let manifest = read("src/web.rs")?
        .split_once("assets![")
        .context("asset list")?
        .1
        .split_once("];")
        .context("asset list end")?
        .0;
    let mut assets = BTreeSet::new();
    for line in manifest.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("//")) {
        let name = line.split_once("=>").context("asset entry")?.0.trim().trim_matches('"');
        ensure!(assets.insert(name) && files.contains_key(Path::new(&format!("web/{name}"))), "bad asset entry");
    }
    ensure!(assets.contains("index.html") && assets.contains("js/app.js"), "missing entry point");
    for &name in &assets {
        let source = format!("web/{name}");
        if name == "index.html" || name.ends_with(".css") {
            let attrs =
                if name == "index.html" { vec![("href=\"", '"'), ("src=\"", '"')] } else { vec![("url(", ')')] };
            for (prefix, end) in attrs {
                for reference in read(&source)?.split(prefix).skip(1) {
                    let target = reference.split_once(end).context("incomplete reference")?.0.trim_matches(['\'', '"']);
                    ensure!(assets.contains(target), "missing asset");
                }
            }
        } else if name.ends_with(".js") {
            for line in read(&source)?.lines().map(str::trim) {
                let Some(import) = line.strip_prefix("import ") else { continue };
                let spec = import.split_once(" from ").map_or(import, |(_, spec)| spec).trim();
                let quote = spec.chars().next().filter(|c| matches!(c, '\'' | '"')).context("import syntax")?;
                let path = spec[1..].split_once(quote).context("import path")?.0;
                let mut parts: Vec<_> = name.split('/').collect();
                parts.pop();
                for seg in path.split('/') {
                    match seg {
                        "." => (),
                        ".." => {
                            parts.pop().context("import escapes web root")?;
                        }
                        part => parts.push(part),
                    }
                }
                ensure!(assets.contains(parts.join("/").as_str()), "missing module");
            }
        }
    }
    Ok(())
}

#[test]
fn checks_the_full_console_manifest_in_the_snapshot() {
    let mut entries = vec![("src/web.rs".to_owned(), false, include_bytes!("../web.rs").to_vec())];
    for asset in crate::web::ASSETS {
        entries.push((format!("web{}", asset.path), false, asset.body.to_vec()));
    }
    assert!(validate(&forge::encode(&entries)).is_ok());
    entries.pop();
    assert!(validate(&forge::encode(&entries)).is_err());
}
