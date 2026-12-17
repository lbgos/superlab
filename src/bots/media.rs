//! Signed rejects assets. Never accept a URL or a local path from the client.
use super::*;
use Failure::*;
use axum::body::{Body, to_bytes};
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::os::{fd::AsRawFd, unix::process::CommandExt};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::thread;
use tokio::sync::Semaphore;

const MIB: usize = 1 << 20;
const MEDIA: usize = 8 * MIB;
const CHUNK: usize = 50 * MIB;
const MAX_FILE: usize = 300 * MIB;
const UPLOAD_PREFIX: &str = "/api/attachments/upload/";
const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
static DOWNLOADS: Semaphore = Semaphore::const_new(4);
static UPLOADS: Semaphore = Semaphore::const_new(1);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Media {
    bot: String,
    #[serde(rename = "ref")]
    reference: String,
    #[serde(default)]
    browser: bool,
    #[serde(default)]
    save: bool,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Request {
    Asset(Media),
    Range { download: String },
}

#[derive(Clone)]
struct Grant {
    bot: String,
    path: String,
    size: Option<usize>,
    offset: usize,
    touched: Instant,
}

#[derive(Default)]
pub(super) struct Grants(Mutex<HashMap<ChatHash, Grant>>);

impl Grants {
    fn issue(self: &Arc<Self>, session: &[u8], grant: Grant) -> Reply<Response> {
        let token = crate::auth::random_token().map_err(|_| Unavailable)?;
        let key = OpenChats::id(session, &token);
        let mut grants = self.0.lock().map_err(|_| Unavailable)?;
        if grants.len() >= 16 {
            return Err(Busy);
        }
        grants.insert(key, grant);
        let store = self.clone();
        tokio::spawn(async move {
            let idle = Duration::from_secs(60);
            let mut delay = idle;
            loop {
                tokio::time::sleep(delay).await;
                let Ok(mut grants) = store.0.lock() else { return };
                let Some(grant) = grants.get(&key) else { return };
                delay = idle.saturating_sub(grant.touched.elapsed());
                if delay.is_zero() {
                    grants.remove(&key);
                    return;
                }
            }
        });
        Ok(Json(json!({"url":"/api/bots/native/media","download":token})).into_response())
    }

    fn read(&self, key: ChatHash, chats: &OpenChats, session: &[u8], bots: &Bots) -> Reply<Response> {
        let grant = self
            .0
            .lock()
            .map_err(|_| Unavailable)?
            .get(&key)
            .filter(|g| g.touched.elapsed() < Duration::from_secs(60))
            .cloned()
            .ok_or(Off)?;
        chats.check(session, &grant.bot)?;
        let offset = grant.offset;
        let mut data = String::new();
        let result = transfer(bots, &grant.path, Transfer::Range(offset), &mut data)
            .and_then(|size| if grant.size.is_some_and(|expected| expected != size) { Err(Changed) } else { Ok(size) });
        let mut grants = self.0.lock().map_err(|_| Unavailable)?;
        let grant = grants.get_mut(&key).filter(|g| g.offset == offset).ok_or(Off)?;
        let size = match result {
            Ok(size) => size,
            Err(err) => {
                grants.remove(&key);
                return Err(err);
            }
        };
        if offset + MIB < size {
            grant.size = Some(size);
            grant.offset += MIB;
            grant.touched = Instant::now();
        } else {
            grants.remove(&key);
        }
        drop(grants);
        Ok(Json(json!({"data":data,"size":size,"offset":offset})).into_response())
    }
}

pub(super) async fn download(
    Extension(session): Extension<Session>,
    Extension(bots): Extension<Arc<Bots>>,
    Extension(chats): Extension<Arc<OpenChats>>,
    Extension(grants): Extension<Arc<Grants>>,
    body: Result<Json<Request>, JsonRejection>,
) -> Reply<Response> {
    let Json(req) = body.map_err(|_| Invalid)?;
    let permit = DOWNLOADS.try_acquire().map_err(|_| Busy)?;
    blocking(move || {
        let _permit = permit;
        let req = match req {
            Request::Asset(req) => req,
            Request::Range { download } => {
                return grants.read(OpenChats::id(session.key(), &download), &chats, session.key(), &bots);
            }
        };
        chats.check(session.key(), &req.bot)?;
        let (visible, raw) = bots.visible(&req.bot)?;
        let item = visible
            .items
            .iter()
            .find(|v| v["ref"] == req.reference && matches!(v["kind"].as_str(), Some("file" | "image" | "html_render")))
            .ok_or(Unknown)?;
        let size = item["size"].as_u64().unwrap_or_default();
        if size > MAX_FILE as u64 {
            return Err(Invalid);
        }
        let browser = req.browser || req.save || size > MEDIA as u64;
        let mut resource = resource(&req, &raw)?;
        if browser {
            browser_resource(&mut resource, item);
        }
        let signed = bots.exchange("assets.createUrl", json!({"resource":resource}))?;
        if browser {
            let relative = browser_path(&signed)?;
            if req.save {
                let grant = Grant {
                    bot: req.bot,
                    path: relative.into(),
                    size: item["size"].as_u64().map(|s| s as usize),
                    offset: 0,
                    touched: Instant::now(),
                };
                return grants.issue(session.key(), grant);
            }
            let ui = bots.ui.as_ref().unwrap_or(&bots.base);
            return Ok(Json(json!({"v":1,"ui":ui,"relativeUrl":relative})).into_response());
        }
        let path = asset_path(&signed)?;
        let mime = item["mime"].as_str().filter(|m| valid_mime(m)).unwrap_or("application/octet-stream");
        let mut response = format!(r#"{{"v":1,"mime":{},"data":""#, json!(mime));
        transfer(&bots, &path, Transfer::Preview, &mut response)?;
        response.push_str("\"}");
        Ok(([(header::CONTENT_TYPE, "application/json")], response).into_response())
    })
    .await
}

fn resource(req: &Media, raw: &Value) -> Reply<Value> {
    if req.reference.starts_with("view/") {
        let (_, path, _) = items(&raw["projection"]["visibleTurnItems"])
            .filter(|r| {
                r["visibility"] == "local" && r["sourceThreadId"] == req.bot && r["item"]["threadId"] == req.bot
            })
            .filter_map(|r| timeline::viewed_image(&r["item"]))
            .find(|(reference, _, _)| *reference == req.reference)
            .ok_or(Unknown)?;
        return Ok(json!({"_tag":"media-file","threadId":req.bot,"path":path}));
    }
    if let Some((index, id)) = req.reference.strip_prefix("tool/").and_then(|s| s.split_once('/')) {
        let index = index.parse::<usize>().ok().filter(|n| *n < 8).ok_or(Invalid)?;
        Ok(json!({"_tag":"tool-output-image","threadId":req.bot,"itemId":id,"index":index}))
    } else if plain_id(&req.reference) {
        Ok(json!({"_tag":"attachment","attachmentId":req.reference}))
    } else {
        Err(Invalid)
    }
}

fn browser_resource(resource: &mut Value, item: &Value) {
    if resource["_tag"] != "attachment" {
        return;
    }
    let download = item["size"].as_u64().is_some_and(|size| size > MEDIA as u64);
    resource["disposition"] = json!(if download { "attachment" } else { "inline" });
    if let Some(mime) = item["mime"].as_str().filter(|m| valid_mime(m)) {
        resource["mimeType"] = json!(mime);
    }
    let name = item["name"].as_str().unwrap_or_default();
    if item["kind"] == "html_render" && item["mime"] == "text/html" {
        // Match rejects' htmlRenderFileName, including its UTF-16 length limit.
        let clean = name
            .split(|c: char| c.is_whitespace() || c.is_control() || r#"\/:*?"<>|"#.contains(c))
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let units: Vec<_> = clean.encode_utf16().take(120).collect();
        let title = String::from_utf16_lossy(&units);
        let title = if title.is_empty() { "Page" } else { title.trim_end() };
        resource["fileName"] = json!(format!("{title}.html"));
    } else if !name.trim().is_empty()
        && name.encode_utf16().count() <= 255
        && !name.contains(['/', '\\'])
        && !name.contains(char::is_control)
    {
        resource["fileName"] = json!(name.trim());
    }
}

fn signed_token(token: &str) -> bool {
    let segment = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
    token.len() <= 4096
        && token.split_once('.').is_some_and(|(claims, signature)| segment(claims) && segment(signature))
}

fn asset_parts(signed: &Value) -> Reply<(&str, &str)> {
    signed["relativeUrl"]
        .as_str()
        .and_then(|s| s.strip_prefix("/api/assets/"))
        .and_then(|s| s.split_once('/'))
        .filter(|(token, _)| signed_token(token))
        .ok_or(Changed)
}

fn browser_path(signed: &Value) -> Reply<&str> {
    let (_, name) = asset_parts(signed)?;
    if name.is_empty()
        || matches!(name, "." | "..")
        || !name.bytes().all(|c| c.is_ascii_alphanumeric() || b"%-_.!~*'()".contains(&c))
    {
        return Err(Changed);
    }
    signed["relativeUrl"].as_str().filter(|url| url.len() <= 4096).ok_or(Changed)
}

fn asset_path(signed: &Value) -> Reply<String> {
    let (token, _) = asset_parts(signed)?;
    // The final component is cosmetic. Keep even an encoded filename out of the request.
    Ok(format!("/api/assets/{token}/asset"))
}

#[derive(Clone, Copy)]
enum Transfer<'a> {
    Preview,
    Upload(&'a str, usize),
    Range(usize),
}

fn range_size(status: &str, offset: usize, bytes: usize) -> Reply<usize> {
    if bytes == 0 || bytes > MIB {
        return Err(Changed);
    }
    let (range, size) = status.strip_prefix("206 bytes ").and_then(|s| s.split_once('/')).ok_or(Changed)?;
    let size = size.parse::<usize>().map_err(|_| Changed)?;
    if size > MAX_FILE
        || bytes != size.saturating_sub(offset).min(MIB)
        || range != format!("{offset}-{}", offset + bytes - 1)
    {
        return Err(Changed);
    }
    Ok(size)
}

// The signed URL travels over a separate pipe. Neither process arguments nor diagnostics contain it.
fn transfer(bots: &Bots, path: &str, kind: Transfer<'_>, response: &mut String) -> Reply<usize> {
    let upload = if let Transfer::Upload(data, len) = kind { Some((data, len)) } else { None };
    let limit = if matches!(kind, Transfer::Range(_)) { MIB } else { MEDIA };
    let config = &bots.config;
    let header = if upload.is_some() { config.owner_header_file.as_ref().ok_or(Off)? } else { &config.header_file };
    let mut file = std::ffi::OsString::from("@");
    file.push(header);
    let (reader, mut writer) = io::pipe().map_err(|_| Unavailable)?;
    let fd = reader.as_raw_fd();
    let mut cmd = Command::new(&config.curl);
    cmd.env_clear()
        .arg("--disable")
        .args([
            "--silent",
            "--fail",
            "--globoff",
            "--max-redirs",
            "0",
            "--proto",
            if bots.base.starts_with("https:") { "=https" } else { "=http" },
        ])
        .args(["--max-filesize", &limit.to_string()])
        .arg("--header")
        .arg(file)
        .args(["--config", &format!("/dev/fd/{fd}")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if matches!(kind, Transfer::Preview) {
        cmd.args(["--max-time", &config.timeout_secs.to_string()]);
    } else {
        cmd.args([
            "--connect-timeout",
            &config.timeout_secs.to_string(),
            "--speed-limit",
            "1",
            "--speed-time",
            "30",
            "--max-time",
            "300",
        ]);
    }
    if let Transfer::Range(offset) = kind {
        cmd.args([
            "--range",
            &format!("{offset}-{}", offset + MIB - 1),
            "--write-out",
            "%{stderr}%{response_code} %header{content-range}",
        ]);
    } else {
        cmd.args(["--write-out", "%{stderr}%{response_code}"]);
    }
    if let Some(ca) = &config.ca_file {
        cmd.arg("--cacert").arg(ca);
    }
    if let Some((_, len)) = upload {
        cmd.args([
            "--request",
            "POST",
            "--upload-file",
            "-",
            "--header",
            "Content-Type: application/octet-stream",
            "--header",
            "Expect:",
            "--header",
            "Transfer-Encoding:",
            "--header",
            &format!("Content-Length: {len}"),
        ]);
    }
    // SAFETY: only async-signal-safe fcntl and prctl in the child. reader lives through spawn.
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) == -1 || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|_| Unavailable)?;
    drop(reader);
    let result = (|| {
        writeln!(writer, "url = \"{}{path}\"", bots.base).map_err(|_| Unreachable)?;
        drop(writer);
        let mut stdin = child.stdin.take().ok_or(Unavailable)?;
        if let Some((data, len)) = upload {
            decode(data, len, &mut stdin)?;
        }
        drop(stdin);
        let mut stdout = child.stdout.take().ok_or(Unavailable)?;
        let mut bytes = 0;
        if upload.is_some() {
            if stdout.read(&mut [0]).map_err(|_| Unreachable)? != 0 {
                return Err(Changed);
            }
        } else {
            bytes = encode(stdout.take(limit as u64 + 1), response)?;
        }
        let mut status = String::new();
        child.stderr.take().ok_or(Unavailable)?.take(128).read_to_string(&mut status).map_err(|_| Unreachable)?;
        if status.len() == 128 {
            return Err(Changed);
        }
        if !child.wait().map_err(|_| Unreachable)?.success() {
            return Err(Unreachable);
        }
        if let Transfer::Range(offset) = kind {
            return range_size(&status, offset, bytes);
        }
        if status != if upload.is_some() { "204" } else { "200" } {
            return Err(Changed);
        }
        Ok(bytes)
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

// Encode directly into the final JSON. No separate raw asset or error body is retained.
fn encode(mut src: impl Read, out: &mut String) -> Reply<usize> {
    let mut buf = [0; 48 * 1024];
    let mut total = 0;
    loop {
        let mut n = 0;
        while n < buf.len() {
            let count = src.read(&mut buf[n..]).map_err(|_| Unreachable)?;
            if count == 0 {
                break;
            }
            n += count;
            total += count;
            if total > MEDIA {
                return Err(Changed);
            }
        }
        out.reserve(n.div_ceil(3) * 4);
        for block in buf[..n].chunks(3) {
            let a = block[0];
            let b = block.get(1).copied().unwrap_or(0);
            let c = block.get(2).copied().unwrap_or(0);
            let chr = |x: u8| BASE64[(x & 63) as usize] as char;
            out.push(chr(a >> 2));
            out.push(chr(a << 4 | b >> 4));
            out.push(if block.len() > 1 { chr(b << 2 | c >> 6) } else { '=' });
            out.push(if block.len() > 2 { chr(c) } else { '=' });
        }
        if n < buf.len() {
            break;
        }
    }
    if total == 0 {
        return Err(Changed);
    }
    Ok(total)
}

fn decode(data: &str, len: usize, dest: impl Write) -> Reply<()> {
    if data.len() != len.div_ceil(3) * 4 || len == 0 {
        return Err(Invalid);
    }
    let mut out = io::BufWriter::with_capacity(48 * 1024, dest);
    let mut table = [u8::MAX; 256];
    for (n, c) in BASE64.iter().enumerate() {
        table[*c as usize] = n as u8;
    }
    let mut remaining = len;
    for block in data.as_bytes().as_chunks::<4>().0 {
        let n = remaining.min(3);
        let mut word = 0u32;
        for (i, b) in block.iter().enumerate() {
            word <<= 6;
            if i > n {
                if *b != b'=' {
                    return Err(Invalid);
                }
            } else {
                let v = table[*b as usize];
                if v == u8::MAX {
                    return Err(Invalid);
                }
                word |= u32::from(v);
            }
        }
        if (n == 1 && word & 65535 != 0) || (n == 2 && word & 255 != 0) {
            return Err(Invalid);
        }
        out.write_all(&word.to_be_bytes()[1..=n]).map_err(|_| Unreachable)?;
        remaining -= n;
    }
    out.flush().map_err(|_| Unreachable)
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Attachment {
    id: String,
    r#type: String,
    name: String,
    mime_type: String,
    size_bytes: usize,
}

fn valid_mime(mime: &str) -> bool {
    let token = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_+.".contains(&b));
    mime.len() <= 100 && mime.split_once('/').is_some_and(|(kind, subtype)| token(kind) && token(subtype))
}

fn validate(kind: &str, name: &str, mime: &str, size: usize) -> Reply<()> {
    if name.trim().is_empty()
        || name != name.trim()
        || name.encode_utf16().count() > 255
        || matches!(name, "." | "..")
        || name.contains(['/', '\\'])
        || name.contains(char::is_control)
        || !valid_mime(mime)
        || size == 0
    {
        return Err(Invalid);
    }
    match kind {
        "image" if size <= 10 * MIB && matches!(mime, "image/png" | "image/jpeg" | "image/gif" | "image/webp") => {
            Ok(())
        }
        "file" if size <= MAX_FILE => Ok(()),
        _ => Err(Invalid),
    }
}

fn pending(id: &str) -> bool {
    let Some((uuid, suffix)) = id.strip_prefix("pending-").and_then(|s| s.split_at_checked(36)) else { return false };
    send::uuid(uuid)
        && (suffix.is_empty()
            || suffix
                .strip_prefix('-')
                .is_some_and(|ext| (1..=10).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric())))
}

pub(super) fn attachments(files: Vec<Attachment>) -> Reply<Vec<Value>> {
    if files.len() > 500 {
        return Err(Invalid);
    }
    let (mut images, mut total) = (0, 0u64);
    let mut ids = HashSet::new();
    for file in &files {
        validate(&file.r#type, &file.name, &file.mime_type, file.size_bytes)?;
        if !pending(&file.id) || !ids.insert(&file.id) {
            return Err(Invalid);
        }
        if file.r#type == "image" {
            images += file.size_bytes;
        }
        total += file.size_bytes as u64;
        if total > 4 << 30 || images > 80 * MIB {
            return Err(Invalid);
        }
    }
    Ok(files.into_iter().map(|f| json!(f)).collect())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Upload<'a> {
    bot: &'a str,
    r#type: &'a str,
    name: String,
    mime_type: &'a str,
    size_bytes: usize,
    offset: usize,
    chunk_bytes: Option<usize>,
    upload: Option<&'a str>,
    data: &'a str,
}

pub(super) async fn upload(
    Extension(_): Extension<Session>,
    Extension(bots): Extension<Arc<Bots>>,
    body: Body,
) -> Reply<Json<Value>> {
    let permit = UPLOADS.try_acquire().map_err(|_| Busy)?;
    let bytes = to_bytes(body, CHUNK.div_ceil(3) * 4 + 8192).await.map_err(|_| Invalid)?;
    blocking(move || {
        let _permit = permit;
        let req: Upload = serde_json::from_slice(&bytes).map_err(|_| Invalid)?;
        req.send(&bots).map(Json)
    })
    .await
}

impl Upload<'_> {
    fn length(&self) -> Reply<usize> {
        validate(self.r#type, &self.name, self.mime_type, self.size_bytes)?;
        let stride = self.chunk_bytes.unwrap_or(CHUNK);
        if !matches!(stride, MIB | CHUNK)
            || self.offset >= self.size_bytes
            || !self.offset.is_multiple_of(stride)
            || (self.offset == 0) != self.upload.is_none()
        {
            return Err(Invalid);
        }
        let n = stride.min(self.size_bytes - self.offset);
        if self.data.len() != n.div_ceil(3) * 4 {
            return Err(Invalid);
        }
        Ok(n)
    }

    fn send(&self, bots: &Bots) -> Reply<Value> {
        let length = self.length()?;
        if !bots.can_stop() {
            return Err(Off);
        }
        bots.listed(self.bot)?;
        let metadata =
            json!({"type":self.r#type,"name":self.name,"mimeType":self.mime_type,"sizeBytes":self.size_bytes});
        let (token, id) = if let Some(token) = self.upload {
            if !signed_token(token) {
                return Err(Invalid);
            }
            let claims = claims(token)?;
            if !metadata.as_object().ok_or(Invalid)?.iter().all(|(k, v)| claims[k] == *v) {
                return Err(Invalid);
            }
            (token.to_owned(), ident(&claims["attachmentId"]).ok_or(Invalid)?)
        } else {
            let created = bots.exchange("attachments.createUploadUrl", metadata.clone())?;
            let token = created["relativeUrl"]
                .as_str()
                .and_then(|u| u.strip_prefix(UPLOAD_PREFIX))
                .filter(|s| signed_token(s))
                .ok_or(Changed)?;
            (token.to_owned(), ident(&created["attachmentId"]).ok_or(Changed)?)
        };
        if !pending(&id) {
            return Err(Changed);
        }
        let mut path = format!("{UPLOAD_PREFIX}{token}");
        if self.offset != 0 || length != self.size_bytes {
            path.push_str(&format!("?offset={}", self.offset));
        }
        transfer(bots, &path, Transfer::Upload(self.data, length), &mut String::new())?;
        let next = self.offset + length;
        if next < self.size_bytes {
            return Ok(json!({"v":1,"upload":token,"offset":next}));
        }
        let mut attachment = metadata;
        attachment["id"] = json!(id);
        Ok(json!({"v":1,"attachment":attachment}))
    }
}

// Only rejects verifies the signature. The hub also checks that the repeated metadata agrees.
fn claims(token: &str) -> Reply<Value> {
    let (encoded, _) = token.split_once('.').ok_or(Invalid)?;
    let mut data = encoded.replace('-', "+").replace('_', "/");
    let len = data.len() * 3 / 4;
    while !data.len().is_multiple_of(4) {
        data.push('=');
    }
    let mut raw = Vec::new();
    decode(&data, len, &mut raw)?;
    let claims: Value = serde_json::from_slice(&raw).map_err(|_| Invalid)?;
    if claims["kind"] != "attachment-upload" {
        return Err(Invalid);
    }
    Ok(claims)
}

const PREVIEW_MAX: usize = 2 * MIB;
const PREVIEW_TIMEOUT: Duration = Duration::from_secs(10);
const PREVIEW_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const PREVIEW_RATE: usize = 20;
const PREVIEW_RATE_WINDOW: Duration = Duration::from_secs(60);
const PREVIEW_CACHE_ENTRIES: usize = 16;
const PREVIEW_CACHE_BYTES: usize = 4 * MIB;
const PREVIEW_SESSIONS: usize = 8;
static PREVIEWS: Semaphore = Semaphore::const_new(1);

#[cfg(test)]
pub(super) fn preview_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PreviewRequest {
    url: String,
}

#[derive(Default)]
pub(super) struct PreviewFetches(Mutex<HashMap<[u8; 32], PreviewSession>>);

struct PreviewSession {
    last: Instant,
    cache: VecDeque<(String, &'static str, Arc<Vec<u8>>)>,
    tries: VecDeque<Instant>,
}

impl Default for PreviewSession {
    fn default() -> Self {
        Self { last: Instant::now(), cache: VecDeque::new(), tries: VecDeque::new() }
    }
}

impl PreviewSession {
    fn cached(&mut self, url: &str) -> Option<(&'static str, Arc<Vec<u8>>)> {
        let index = self.cache.iter().position(|(u, _, _)| u == url)?;
        let entry = self.cache.remove(index)?;
        let result = (entry.1, entry.2.clone());
        self.cache.push_front(entry);
        Some(result)
    }

    fn remember(&mut self, url: String, mime: &'static str, data: Arc<Vec<u8>>) {
        self.cache.retain(|(u, _, _)| u != &url);
        self.cache.push_front((url, mime, data));
        while self.cache.len() > PREVIEW_CACHE_ENTRIES
            || self.cache.len() > 1
                && self.cache.iter().map(|(_, _, data)| data.len()).sum::<usize>() > PREVIEW_CACHE_BYTES
        {
            self.cache.pop_back();
        }
    }

    fn allow(&mut self) -> bool {
        let now = Instant::now();
        while self.tries.front().is_some_and(|at| now.duration_since(*at) >= PREVIEW_RATE_WINDOW) {
            self.tries.pop_front();
        }
        if self.tries.len() >= PREVIEW_RATE {
            return false;
        }
        self.tries.push_back(now);
        true
    }
}

struct PreviewTarget {
    url: String,
    host: Option<String>,
    literal: Option<IpAddr>,
}

fn valid_hostname(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        })
}

fn numeric_host(host: &str) -> bool {
    host.split('.').all(|label| match label.strip_prefix("0x") {
        Some(hex) => !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        None => label.bytes().all(|b| b.is_ascii_digit()),
    })
}

fn parse_preview_url(input: &str) -> Reply<PreviewTarget> {
    if input.is_empty() || input.len() > 8192 || input.contains('\0') {
        return Err(Invalid);
    }
    let (scheme, rest) = input.split_once("://").ok_or(Invalid)?;
    if !scheme.eq_ignore_ascii_case("https") {
        return Err(Invalid);
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, suffix) = rest.split_at(end);
    if authority.is_empty()
        || authority.len() > 260
        || !authority.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
    {
        return Err(Invalid);
    }
    let (host_raw, port) = if let Some(after) = authority.strip_prefix('[') {
        let close = after.find(']').ok_or(Invalid)?;
        let host = &after[..close];
        let tail = &after[close + 1..];
        let port = if tail.is_empty() { None } else { Some(tail.strip_prefix(':').ok_or(Invalid)?) };
        (format!("[{host}]"), port)
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) if !host.contains(':') => (host.to_owned(), Some(port)),
            _ => (authority.to_owned(), None),
        }
    };
    if port.is_some_and(|port| port != "443") {
        return Err(Invalid);
    }
    let (host, literal) = if host_raw.starts_with('[') {
        let ip: Ipv6Addr = host_raw[1..host_raw.len() - 1].parse().map_err(|_| Invalid)?;
        (format!("[{ip}]"), Some(IpAddr::V6(ip)))
    } else {
        let lower = host_raw.to_ascii_lowercase();
        if let Ok(ip) = lower.parse::<Ipv4Addr>() {
            (ip.to_string(), Some(IpAddr::V4(ip)))
        } else {
            if numeric_host(&lower) || !valid_hostname(&lower) {
                return Err(Invalid);
            }
            (lower, None)
        }
    };
    let suffix = suffix.split('#').next().unwrap_or_default();
    if !suffix.is_empty() && !suffix.starts_with(['/', '?']) {
        return Err(Invalid);
    }
    if suffix.bytes().any(|b| !(0x21..=0x7e).contains(&b) || matches!(b, b'"' | b'\\')) {
        return Err(Invalid);
    }
    let url = format!("https://{host}{suffix}");
    Ok(PreviewTarget { url, host: literal.is_none().then_some(host), literal })
}

fn global_v4(ip: Ipv4Addr) -> bool {
    let value = u32::from(ip);
    const DENY: &[(u32, u32)] = &[
        (0x0000_0000, 8),
        (0x0a00_0000, 8),
        (0x6440_0000, 10),
        (0x7f00_0000, 8),
        (0xa9fe_0000, 16),
        (0xac10_0000, 12),
        (0xc000_0000, 24),
        (0xc000_0200, 24),
        (0xc058_6300, 24),
        (0xc0a8_0000, 16),
        (0xc612_0000, 15),
        (0xc633_6400, 24),
        (0xcb00_7100, 24),
        (0xe000_0000, 3),
    ];
    !DENY.iter().any(|&(net, bits)| {
        let mask = u32::MAX << (32 - bits);
        value & mask == net
    })
}

fn global_v6(ip: Ipv6Addr) -> bool {
    let seg = ip.segments();
    if seg[0] & 0xe000 != 0x2000 {
        return false;
    }
    if seg[0] == 0x2001 && (seg[1] <= 0x01ff || seg[1] == 0x0db8) {
        return false;
    }
    if seg[0] == 0x2002 || seg[0] == 0x3fff && seg[1] & 0xf000 == 0 {
        return false;
    }
    true
}

fn global_unicast(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => global_v4(ip),
        IpAddr::V6(ip) => global_v6(ip),
    }
}

fn pick_public(addrs: impl IntoIterator<Item = IpAddr>) -> Reply<IpAddr> {
    let mut first = None;
    for ip in addrs {
        if !global_unicast(ip) {
            return Err(Refused);
        }
        first.get_or_insert(ip);
    }
    first.ok_or(Refused)
}

fn resolve_public(host: &str) -> io::Result<Vec<IpAddr>> {
    Ok((host, 443u16).to_socket_addrs()?.map(|addr| addr.ip()).collect())
}

type PreviewResolver = Arc<dyn Fn(&str) -> io::Result<Vec<IpAddr>> + Send + Sync>;

fn resolve_public_before(host: &str, resolve: &PreviewResolver, deadline: Instant) -> Reply<IpAddr> {
    let (found, result) = std::sync::mpsc::channel();
    let resolver = resolve.clone();
    let host = host.to_owned();
    thread::Builder::new()
        .name("preview-dns".into())
        .spawn(move || {
            let _ = found.send(resolver(&host));
        })
        .map_err(|_| Unreachable)?;
    match result.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Ok(addrs)) if Instant::now() < deadline => pick_public(addrs),
        Ok(Err(_)) => Err(Refused),
        _ => Err(Unreachable),
    }
}

fn image_mime(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if data.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if data.len() >= 12 && data.starts_with(b"RIFF") && &data[8..12] == b"WEBP" {
        Some("image/webp")
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some("image/gif")
    } else {
        None
    }
}

fn reap(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn fetch_preview(
    curl: &Path,
    target: &PreviewTarget,
    pin: Option<(&str, IpAddr)>,
    deadline: Instant,
) -> Reply<Vec<u8>> {
    if Instant::now() >= deadline {
        return Err(Unreachable);
    }
    let mut cmd = Command::new(curl);
    cmd.env_clear()
        .arg("--disable")
        .args(["--silent", "--globoff", "--proto", "=https", "--max-redirs", "0", "--noproxy", "*"])
        .args(["--connect-timeout", "10", "--max-time", "10", "--max-filesize", &PREVIEW_MAX.to_string()])
        .arg("--user-agent")
        .arg(PREVIEW_AGENT)
        .args(["--header", "Accept: image/png, image/jpeg, image/webp, image/gif"])
        .args(["--config", "-"])
        .args(["--write-out", "%{stderr}%{http_code}"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some((host, ip)) = pin {
        let addr = if ip.is_ipv6() { format!("[{ip}]") } else { ip.to_string() };
        cmd.args(["--resolve", &format!("{host}:443:{addr}")]);
    }
    // SAFETY: only async-signal-safe prctl in the child.
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|_| Unavailable)?;
    let config = format!("url = \"{}\"\n", target.url);
    let written = child
        .stdin
        .take()
        .ok_or(Unavailable)
        .and_then(|mut stdin| stdin.write_all(config.as_bytes()).map_err(|_| Unreachable));
    if written.is_err() {
        reap(&mut child);
        return Err(Refused);
    }
    let mut stdout = child.stdout.take().ok_or(Unavailable)?;
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut body = Vec::new();
        let result = (&mut stdout).take((PREVIEW_MAX + 1) as u64).read_to_end(&mut body).map(|_| body);
        let _ = tx.send(result);
    });
    let body = match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Ok(body)) => body,
        _ => {
            reap(&mut child);
            return Err(Refused);
        }
    };
    if body.len() > PREVIEW_MAX {
        reap(&mut child);
        return Err(Refused);
    }
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(_) => {
                reap(&mut child);
                return Err(Refused);
            }
        }
        if Instant::now() >= deadline {
            reap(&mut child);
            return Err(Refused);
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let mut code = String::new();
    if let Some(mut err) = child.stderr.take() {
        let _ = (&mut err).take(16).read_to_string(&mut code);
    }
    if !status.success() || code.trim() != "200" {
        return Err(Refused);
    }
    Ok(body)
}

impl PreviewFetches {
    fn lock(&self) -> Reply<std::sync::MutexGuard<'_, HashMap<[u8; 32], PreviewSession>>> {
        self.0.lock().map_err(|_| Unavailable)
    }

    fn prepare(map: &mut HashMap<[u8; 32], PreviewSession>, key: &[u8; 32]) {
        if map.len() >= PREVIEW_SESSIONS
            && !map.contains_key(key)
            && let Some(old) = map.iter().min_by_key(|(_, session)| session.last).map(|(key, _)| *key)
        {
            map.remove(&old);
        }
    }

    pub(super) fn fetch(&self, session: &[u8], curl: &Path, url: &str) -> Reply<(&'static str, Arc<Vec<u8>>)> {
        let resolve: PreviewResolver = Arc::new(resolve_public);
        self.fetch_with_resolver(session, curl, url, &resolve)
    }

    fn fetch_with_resolver(
        &self,
        session: &[u8],
        curl: &Path,
        input: &str,
        resolve: &PreviewResolver,
    ) -> Reply<(&'static str, Arc<Vec<u8>>)> {
        let target = parse_preview_url(input)?;
        let key: [u8; 32] = Sha256::digest(session).into();
        {
            let mut map = self.lock()?;
            Self::prepare(&mut map, &key);
            let entry = map.entry(key).or_default();
            entry.last = Instant::now();
            if let Some(hit) = entry.cached(&target.url) {
                return Ok(hit);
            }
        }
        let _permit = PREVIEWS.try_acquire().map_err(|_| Busy)?;
        {
            let mut map = self.lock()?;
            Self::prepare(&mut map, &key);
            let entry = map.entry(key).or_default();
            entry.last = Instant::now();
            if let Some(hit) = entry.cached(&target.url) {
                return Ok(hit);
            }
            if !entry.allow() {
                return Err(Busy);
            }
        }
        let deadline = Instant::now() + PREVIEW_TIMEOUT;
        let pin = match (&target.host, target.literal) {
            (_, Some(ip)) if !global_unicast(ip) => return Err(Refused),
            (_, Some(_)) => None,
            (Some(host), None) => Some((host.clone(), resolve_public_before(host, resolve, deadline)?)),
            (None, None) => return Err(Invalid),
        };
        let pin = pin.as_ref().map(|(host, ip)| (host.as_str(), *ip));
        let data = fetch_preview(curl, &target, pin, deadline)?;
        let mime = image_mime(&data).ok_or(Refused)?;
        let data = Arc::new(data);
        {
            let mut map = self.lock()?;
            Self::prepare(&mut map, &key);
            let entry = map.entry(key).or_default();
            entry.last = Instant::now();
            entry.remember(target.url, mime, data.clone());
        }
        Ok((mime, data))
    }
}

pub(super) async fn preview(
    Extension(session): Extension<Session>,
    Extension(bots): Extension<Arc<Bots>>,
    Extension(fetches): Extension<Arc<PreviewFetches>>,
    body: Result<Json<PreviewRequest>, JsonRejection>,
) -> Reply<Response> {
    let Json(req) = body.map_err(|_| Invalid)?;
    blocking(move || {
        let (mime, data) = fetches.fetch(session.key(), &bots.config.curl, &req.url)?;
        let mut response = format!(r#"{{"v":1,"mime":{},"data":""#, json!(mime));
        encode(&data[..], &mut response)?;
        response.push_str("\"}");
        Ok(([(header::CONTENT_TYPE, "application/json")], response).into_response())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_rejects_foreign_paths_and_oversized_streams_even_without_a_length() {
        for bad in [
            "https://foreign/api/assets/a.b/x",
            "//foreign",
            "/api/assets/../x",
            "/api/assets/token.sig?url=other/name",
            "/api/assets/token.sig\nurl=more/name",
        ] {
            assert!(asset_path(&json!({"relativeUrl":bad})).is_err());
        }
        assert_eq!(asset_path(&json!({"relativeUrl":"/api/assets/a.b/../../other"})).unwrap(), "/api/assets/a.b/asset");
        let req: Media = serde_json::from_value(json!({"bot":"a","ref":"tool/2/id","browser":true})).unwrap();
        assert_eq!(
            resource(&req, &Value::Null).unwrap(),
            json!({"_tag":"tool-output-image","threadId":"a","itemId":"id","index":2})
        );
        let mut data = String::new();
        assert!(matches!(encode(io::repeat(0).take((MEDIA + 1) as u64), &mut data), Err(Changed)));
        assert!(data.len() <= MEDIA.div_ceil(3) * 4);
    }

    #[test]
    fn browser_mints_the_render_and_preserves_the_encoded_filename() {
        let mut resource = json!({"_tag":"attachment","attachmentId":"report-html"});
        browser_resource(&mut resource, &json!({"kind":"html_render","name":"  Day / 1? ","mime":"text/html"}));
        assert_eq!(
            resource,
            json!({"_tag":"attachment","attachmentId":"report-html",
            "disposition":"inline","fileName":"Day 1.html","mimeType":"text/html"})
        );
        let url = "/api/assets/a.b/Day%201.html";
        assert_eq!(browser_path(&json!({"relativeUrl":url})).unwrap(), url);
        for bad in ["/api/assets/a.b/../x", "/api/assets/a.b/x?u=y", "//foreign/api/assets/a.b/x"] {
            assert!(browser_path(&json!({"relativeUrl":bad})).is_err());
        }
    }

    #[test]
    fn download_ranges_require_an_exact_bounded_partial_response() {
        let offset = MAX_FILE - MIB;
        assert_eq!(
            range_size(&format!("206 bytes {offset}-{}/{}", MAX_FILE - 1, MAX_FILE), offset, MIB).unwrap(),
            MAX_FILE
        );
        for bad in
            ["302 bytes 0-2/3", "200 bytes 0-2/3", "206 bytes 0-2/4", "206 bytes 1-3/3", "206 bytes 0-2/314572801"]
        {
            assert!(range_size(bad, 0, 3).is_err());
        }
        assert!(matches!(
            serde_json::from_value::<Request>(json!({"bot":"a","ref":"b","save":true})),
            Ok(Request::Asset(_))
        ));
        assert!(serde_json::from_value::<Request>(json!({"download":"x","url":"https://other"})).is_err());
    }

    #[test]
    fn maximum_size_download_uses_attachment_disposition() {
        let mut resource = json!({"_tag":"attachment","attachmentId":"big-bin"});
        browser_resource(&mut resource, &json!({"kind":"file","name":"big.bin","size":300*MIB}));
        assert_eq!(resource["disposition"], "attachment");
        assert_eq!(resource["fileName"], "big.bin");
    }

    #[test]
    fn stream_base64_round_trips_binary_and_rejects_truncation_and_bad_padding() {
        for n in [1, 2, 3, 4, 48 * 1024, 48 * 1024 + 2] {
            let bytes: Vec<u8> = (0..n).map(|i| i as u8).collect();
            let mut data = String::new();
            encode(bytes.as_slice(), &mut data).unwrap();
            let mut out = Vec::new();
            decode(&data, n, &mut out).unwrap();
            assert!(bytes == out);
        }
        for (bad, n) in
            [("A===", 1), ("AA==", 2), ("AA==", 3), ("AB==", 1), ("AAB=", 2), ("ab%c", 3), ("YWJj", 2), ("YWJ", 3)]
        {
            assert!(decode(bad, n, io::sink()).is_err());
        }
    }

    #[test]
    fn smaller_uploads_use_the_declared_stride_even_on_the_last_chunk() {
        let body = r#"{"bot":"a","name":"a","type":"file","mimeType":"text/plain","chunkBytes":1048576,"offset":1048576,"sizeBytes":1048579,"data":"YWJj","upload":"opaque"}"#;
        let u: Upload = serde_json::from_str(body).unwrap();
        assert_eq!(u.length().unwrap(), 3);
        for size in [0, 7, CHUNK + 1] {
            let bad = body.replace("1048576", &size.to_string());
            assert!(serde_json::from_str::<Upload>(&bad).is_ok_and(|u| u.length().is_err()));
        }
    }

    #[test]
    fn upload_checks_metadata_offsets_and_limits_before_dispatch() {
        let mut u = Upload {
            bot: "t1",
            r#type: "file",
            name: "a.txt".into(),
            mime_type: "text/plain",
            size_bytes: 3,
            offset: 0,
            chunk_bytes: None,
            upload: None,
            data: "YWJj",
        };
        assert_eq!(u.length().unwrap(), 3);
        u.size_bytes = CHUNK + 3;
        assert!(u.length().is_err());
        u.offset = CHUNK;
        assert!(u.length().is_err());
        u.upload = Some("opaque");
        assert_eq!(u.length().unwrap(), 3);
        u.offset -= 1;
        assert!(u.length().is_err());
        assert!(validate("file", "x", "text/plain", 300 * MIB).is_ok());
        assert!(validate("file", "x", "text/plain", 300 * MIB + 1).is_err());
        assert!(validate("image", "x", "image/png", 10 * MIB + 1).is_err());
        for name in ["/etc/file", "../x", "C:\\x", "a\nheader", ".", ".."] {
            assert!(validate("file", name, "text/plain", 1).is_err());
        }
        let file = |id: &str| Attachment {
            id: id.into(),
            r#type: "file".into(),
            name: "file".into(),
            mime_type: "text/plain".into(),
            size_bytes: MAX_FILE,
        };
        assert!(attachments(vec![file("existing")]).is_err());
        let files = |count| (0..count).map(|i| file(&format!("pending-00000000-0000-0000-0000-{i:012}-txt"))).collect();
        assert!(attachments(files(13)).is_ok());
        assert!(attachments(files(14)).is_err());
    }

    const PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

    struct Script {
        dir: std::path::PathBuf,
    }

    impl Script {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let dir = std::env::temp_dir().join(format!(
                "superlab-preview-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self { dir }
        }
        fn file(&self, name: &str) -> std::path::PathBuf {
            self.dir.join(name)
        }
        fn write(&self, name: &str, data: &[u8]) {
            std::fs::write(self.file(name), data).unwrap();
        }
        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.file(name)).unwrap_or_default()
        }
        fn script(&self, text: &str) -> std::path::PathBuf {
            let path = self.file("curl");
            std::fs::write(&path, text).unwrap();
            use std::os::unix::fs::PermissionsExt;
            let mut mode = std::fs::metadata(&path).unwrap().permissions();
            mode.set_mode(0o755);
            std::fs::set_permissions(&path, mode).unwrap();
            path
        }
        fn reply(&self, body: &[u8], status: u32) -> std::path::PathBuf {
            self.write("body", body);
            let text = format!(
                "#!/bin/sh\n/bin/cat > /dev/null\n/bin/cat '{}'\nprintf {status} >&2\n",
                self.file("body").display()
            );
            self.script(&text)
        }
    }

    impl Drop for Script {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn global_addr(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn fetch_body(body: &[u8], status: u32) -> Reply<(&'static str, Arc<Vec<u8>>)> {
        let fixture = Script::new();
        let curl = fixture.reply(body, status);
        let fetches = PreviewFetches::default();
        let resolve: PreviewResolver = Arc::new(|_: &str| Ok(vec![global_addr("93.184.216.34")]));
        fetches.fetch_with_resolver(b"session", &curl, "https://preview.test/image", &resolve)
    }

    #[test]
    fn preview_urls_are_https_on_443_without_userinfo_or_control_characters() {
        let target = parse_preview_url("https://EXAMPLE.com:443/a?b=1#frag").unwrap();
        assert_eq!(target.url, "https://example.com/a?b=1");
        assert_eq!(target.host.as_deref(), Some("example.com"));
        assert!(target.literal.is_none());
        let v6 = parse_preview_url("https://[2606:4700:4700::1111]/x").unwrap();
        assert!(v6.host.is_none() && v6.literal == Some(global_addr("2606:4700:4700::1111")));
        let hex_name = parse_preview_url("https://dead.beef/x").unwrap();
        assert_eq!(hex_name.host.as_deref(), Some("dead.beef"));
        for bad in [
            "http://example.com/a",
            "ftp://example.com/a",
            "https://example.com:8443/a",
            "https://user:pass@example.com/a",
            "https:///a",
            "https://exa mple.com/a",
            "https://-bad.test/a",
            "https://example..test/a",
            "https://example.test:443:443/a",
            "https://example.com/a\"b",
            "https://example.com/a\\b",
            "https://example.com/a\nb",
            "https://[::1/a",
            "https://2130706433/a",
            "https://0x7f000001/a",
            "https://127.1/a",
            "https://0177.0.0.1/a",
            "https://0x7f.0.0.1/a",
        ] {
            assert!(parse_preview_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn preview_address_check_allows_only_global_unicast_and_refuses_mixed_answers() {
        let _lock = preview_test_lock();
        for bad in [
            "0.0.0.0",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "127.0.0.1",
            "169.254.1.1",
            "100.64.0.1",
            "100.127.255.255",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fc00::1",
            "fd00::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "::ffff:8.8.8.8",
            "::ffff:7f00:1",
            "64:ff9b::808:808",
            "64:ff9b:1::1",
            "2001:db8::1",
            "2002::1",
            "100::1",
            "2001::1",
        ] {
            assert!(!global_unicast(global_addr(bad)), "{bad}");
        }
        for good in
            ["8.8.8.8", "1.1.1.1", "93.184.216.34", "2001:4860:4860::8888", "2606:4700:4700::1111", "2a00:1450::1"]
        {
            assert!(global_unicast(global_addr(good)), "{good}");
        }
        assert!(pick_public([global_addr("8.8.8.8"), global_addr("10.0.0.1")]).is_err());
        assert!(pick_public([global_addr("10.0.0.1"), global_addr("8.8.8.8")]).is_err());
        assert!(pick_public([global_addr("::ffff:8.8.8.8")]).is_err());
        assert!(pick_public(std::iter::empty::<IpAddr>()).is_err());
        assert_eq!(pick_public([global_addr("8.8.8.8")]).unwrap(), global_addr("8.8.8.8"));
        let fetches = PreviewFetches::default();
        let mixed: PreviewResolver =
            Arc::new(|_: &str| Ok(vec![global_addr("93.184.216.34"), global_addr("192.168.1.1")]));
        assert!(matches!(
            fetches.fetch_with_resolver(b"s", Path::new("/nonexistent"), "https://preview.test/a", &mixed),
            Err(Refused)
        ));
        let literal: PreviewResolver =
            Arc::new(|_: &str| -> io::Result<Vec<IpAddr>> { unreachable!("literal must not resolve") });
        assert!(matches!(
            fetches.fetch_with_resolver(b"s", Path::new("/nonexistent"), "https://10.0.0.1/a", &literal),
            Err(Refused)
        ));
        assert!(matches!(
            fetches.fetch_with_resolver(b"s", Path::new("/nonexistent"), "https://[::ffff:127.0.0.1]/a", &literal),
            Err(Refused)
        ));
    }

    #[test]
    fn preview_magic_bytes_choose_the_only_accepted_image_types() {
        assert_eq!(image_mime(PNG_BYTES), Some("image/png"));
        assert_eq!(image_mime(&[0xff, 0xd8, 0xff, 0xe0]), Some("image/jpeg"));
        assert_eq!(image_mime(b"RIFF\x08\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(image_mime(b"GIF89a\x02\0\x02\0"), Some("image/gif"));
        assert_eq!(image_mime(b"GIF87a\x02\0\x02\0"), Some("image/gif"));
        for bad in [
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".as_slice(),
            b"<?xml version=\"1.0\"?><svg/>",
            b"<!doctype html>",
            b"\x89PNG",
            b"GIF88a",
            b"RIFF\x00\x00\x00\x00WAVE",
        ] {
            assert!(image_mime(bad).is_none());
        }
    }

    #[test]
    fn preview_fetch_pins_checked_address_limits_request_and_caches_per_session() {
        let _lock = preview_test_lock();
        let fixture = Script::new();
        fixture.write("body", PNG_BYTES);
        let args = fixture.file("args").display().to_string();
        let header = fixture.file("header").display().to_string();
        let config = fixture.file("config").display().to_string();
        let count = fixture.file("count").display().to_string();
        let body = fixture.file("body").display().to_string();
        let curl = fixture.script(&format!(
            "#!/bin/sh\nprev=\nfor a in \"$@\"; do if [ \"$prev\" = --user-agent ]; then printf 'User-Agent: %s\\n' \"$a\" > '{header}'; fi; prev=$a; done\nprintf '%s\\n' \"$@\" > '{args}'\n/bin/cat > '{config}'\nprintf x >> '{count}'\n/bin/cat '{body}'\nprintf 200 >&2\n"
        ));
        let fetches = PreviewFetches::default();
        let resolve: PreviewResolver = Arc::new(|host: &str| {
            assert_eq!(host, "preview.test");
            Ok(vec![global_addr("93.184.216.34")])
        });
        let url = "https://preview.test/pic?x=1";
        let (mime, data) = fetches.fetch_with_resolver(b"session", &curl, url, &resolve).unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(&data[..], PNG_BYTES);
        assert_eq!(std::fs::read(fixture.file("count")).unwrap(), b"x");
        let args = fixture.read("args");
        for flag in [
            "--disable",
            "--silent",
            "--globoff",
            "--proto",
            "=https",
            "--max-redirs",
            "0",
            "--noproxy",
            "*",
            "--connect-timeout",
            "10",
            "--max-time",
            "10",
            "--max-filesize",
            "2097152",
            "--user-agent",
            "--config",
            "-",
            "--write-out",
        ] {
            assert!(args.lines().any(|line| line == flag), "missing {flag} in {args}");
        }
        assert!(!args.contains("https://") && !args.contains("/pic"));
        let header = fixture.read("header");
        assert_eq!(header.trim(), format!("User-Agent: {PREVIEW_AGENT}"));
        let header_lower = header.to_ascii_lowercase();
        assert!(!header_lower.contains("superlab") && !header_lower.contains("bots"), "{header}");
        assert!(
            args.lines()
                .collect::<Vec<_>>()
                .windows(2)
                .any(|pair| { pair == ["--resolve", "preview.test:443:93.184.216.34"] })
        );
        for forbidden in ["--location", "-L", "--cookie", "-b", "--referer", "-e", "--netrc"] {
            assert!(!args.lines().any(|line| line == forbidden), "unexpected {forbidden}");
        }
        assert!(fixture.read("config").contains("url = \"https://preview.test/pic?x=1\""));
        let (_, again) = fetches.fetch_with_resolver(b"session", &curl, url, &resolve).unwrap();
        assert_eq!(&again[..], PNG_BYTES);
        assert_eq!(std::fs::read(fixture.file("count")).unwrap().len(), 1);
        let _ = fetches.fetch_with_resolver(b"other", &curl, url, &resolve).unwrap();
        assert_eq!(std::fs::read(fixture.file("count")).unwrap().len(), 2);
    }

    #[test]
    fn preview_fetch_rejects_redirects_oversize_svg_and_magic_mismatches() {
        let _lock = preview_test_lock();
        assert_eq!(fetch_body(PNG_BYTES, 200).unwrap().0, "image/png");
        assert_eq!(fetch_body(&[0xff, 0xd8, 0xff, 0xe0], 200).unwrap().0, "image/jpeg");
        assert_eq!(fetch_body(b"RIFF\x08\0\0\0WEBPVP8 ", 200).unwrap().0, "image/webp");
        assert_eq!(fetch_body(b"GIF89a\x02\0\x02\0", 200).unwrap().0, "image/gif");
        for (body, status) in [
            (PNG_BYTES, 302),
            (PNG_BYTES, 404),
            (b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".as_slice(), 200),
            (b"<!doctype html>".as_slice(), 200),
            (b"\x89PNG".as_slice(), 200),
            (b"".as_slice(), 200),
        ] {
            assert!(matches!(fetch_body(body, status), Err(Refused)), "{} {status}", body.len());
        }
        let mut big = vec![0u8; PREVIEW_MAX + 1];
        big[..PNG_BYTES.len()].copy_from_slice(PNG_BYTES);
        assert!(matches!(fetch_body(&big, 200), Err(Refused)));
    }

    #[test]
    fn preview_rate_limit_is_twenty_per_minute_and_expires() {
        let _lock = preview_test_lock();
        let fixture = Script::new();
        let curl = fixture.reply(PNG_BYTES, 200);
        let fetches = PreviewFetches::default();
        for i in 0..PREVIEW_RATE {
            let url = format!("https://93.184.216.34/{i}.png");
            assert!(fetches.fetch(b"session", &curl, &url).is_ok(), "{i}");
        }
        assert!(matches!(fetches.fetch(b"session", &curl, "https://93.184.216.34/20.png"), Err(Busy)));
        assert!(fetches.fetch(b"session", &curl, "https://93.184.216.34/19.png").is_ok());
        let key: [u8; 32] = Sha256::digest(b"session").into();
        {
            let mut map = fetches.0.lock().unwrap();
            let session = map.get_mut(&key).unwrap();
            for at in &mut session.tries {
                *at = Instant::now() - Duration::from_secs(61);
            }
        }
        assert!(fetches.fetch(b"session", &curl, "https://93.184.216.34/21.png").is_ok());
    }

    #[test]
    fn preview_rate_limit_counts_refused_hosts_before_resolution() {
        let _lock = preview_test_lock();
        let fetches = PreviewFetches::default();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = calls.clone();
        let resolve: PreviewResolver = Arc::new(move |_: &str| {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(vec![global_addr("10.0.0.1")])
        });
        let mut refused = 0;
        let mut busy = 0;
        for i in 0..PREVIEW_RATE + 5 {
            let url = format!("https://preview.test/{i}.png");
            match fetches.fetch_with_resolver(b"session", Path::new("/nonexistent"), &url, &resolve) {
                Err(Refused) => refused += 1,
                Err(Busy) => busy += 1,
                _ => panic!("unexpected result"),
            }
        }
        assert_eq!(refused, PREVIEW_RATE);
        assert_eq!(busy, 5);
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), PREVIEW_RATE);
    }

    #[test]
    fn preview_dns_lookup_shares_the_ten_second_deadline_and_releases_the_permit() {
        let _lock = preview_test_lock();
        let fixture = Script::new();
        let curl = fixture.reply(PNG_BYTES, 200);
        let fetches = PreviewFetches::default();
        let slow: PreviewResolver = Arc::new(|_: &str| {
            thread::sleep(Duration::from_secs(30));
            Ok(vec![global_addr("93.184.216.34")])
        });
        let started = Instant::now();
        let result = fetches.fetch_with_resolver(b"slow", &curl, "https://preview.test/slow.png", &slow);
        let elapsed = started.elapsed();
        assert!(matches!(result, Err(Unreachable)));
        assert!(elapsed >= Duration::from_secs(9) && elapsed <= Duration::from_secs(15), "{elapsed:?}");
        let permit = PREVIEWS.try_acquire().expect("the deadline must release the preview permit");
        drop(permit);
        let fast: PreviewResolver = Arc::new(|_: &str| Ok(vec![global_addr("93.184.216.34")]));
        let next = Instant::now();
        assert!(fetches.fetch_with_resolver(b"next", &curl, "https://preview.test/next.png", &fast).is_ok());
        assert!(next.elapsed() < Duration::from_secs(5), "{:?}", next.elapsed());
    }

    #[test]
    fn preview_cache_is_bounded_and_evicts_oldest() {
        let mut session = PreviewSession::default();
        for i in 0..PREVIEW_CACHE_ENTRIES + 4 {
            session.remember(format!("u{i}"), "image/png", Arc::new(vec![0; 1024]));
        }
        assert_eq!(session.cache.len(), PREVIEW_CACHE_ENTRIES);
        assert!(session.cached("u0").is_none());
        assert!(session.cached(&format!("u{}", PREVIEW_CACHE_ENTRIES + 3)).is_some());
        let big = PREVIEW_CACHE_BYTES / 2 + 1;
        session.remember("big".into(), "image/png", Arc::new(vec![0; big]));
        assert!(session.cache.iter().map(|(_, _, data)| data.len()).sum::<usize>() <= PREVIEW_CACHE_BYTES);
    }

    #[test]
    fn preview_slow_child_is_killed_and_reaped_at_ten_seconds() {
        let _lock = preview_test_lock();
        let fixture = Script::new();
        let pid = fixture.file("pid").display().to_string();
        let curl = fixture.script(&format!("#!/bin/sh\n/bin/cat > /dev/null\necho $$ > '{pid}'\nexec /bin/sleep 60\n"));
        let fetches = PreviewFetches::default();
        let start = Instant::now();
        let result = fetches.fetch(b"session", &curl, "https://93.184.216.34/slow.png");
        let elapsed = start.elapsed();
        assert!(matches!(result, Err(Refused)));
        assert!(elapsed >= Duration::from_secs(9) && elapsed <= Duration::from_secs(15), "{elapsed:?}");
        let pid: u32 = fixture.read("pid").trim().parse().unwrap();
        assert!(!Path::new("/proc").join(pid.to_string()).exists(), "child {pid} still exists");
    }

    #[test]
    fn preview_url_is_never_logged_or_echoed_in_errors() {
        let _lock = preview_test_lock();
        let capture = crate::bots::native::panel_tests::capture::Capture::start();
        tracing::trace!("preview capture started");
        let marker = "SYNTHETIC_PREVIEW_3G";
        let fixture = Script::new();
        let curl = fixture.reply(PNG_BYTES, 200);
        let fetches = PreviewFetches::default();
        let url = format!("https://93.184.216.34/{marker}?token=secret");
        let (_, data) = fetches.fetch(b"session", &curl, &url).unwrap();
        assert_eq!(&data[..], PNG_BYTES);
        assert!(matches!(
            fetches.fetch(b"other", Path::new("/nonexistent"), &format!("http://example.com/{marker}")),
            Err(Invalid)
        ));
        let text = capture.text();
        assert!(text.contains("preview capture started"));
        assert!(!text.contains(marker) && !text.contains("token=secret"));
    }
}
