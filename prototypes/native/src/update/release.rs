//! Signed release metadata and the version embedded in every native executable.
use super::{EXE, Result, require};
use aws_lc_rs::{
    digest::{SHA256, digest},
    signature::{ED25519, UnparsedPublicKey},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use std::{env, time::Duration};
use ureq::Agent;
use url::Url;

pub(super) const LIMIT: u64 = 128 << 20;
const BUILD: &str = match option_env!("SUPERLAB_BUILD_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

#[used]
#[unsafe(link_section = ".superlab")]
static VERSION: [u8; BUILD.len()] = *BUILD.as_bytes().first_chunk().unwrap();

pub fn version() -> &'static str {
    // Keep the release ID in its own allocated ELF section, even in a stripped build.
    std::str::from_utf8(std::hint::black_box(&VERSION)).unwrap()
}

pub(super) fn number(value: &str) -> Result<[u16; 3]> {
    let mut parts = value.split('.');
    let mut result = [0; 3];
    for n in &mut result {
        let part = parts.next().ok_or("short version")?;
        *n = part.parse()?;
        require(part == n.to_string())?;
    }
    require(parts.next().is_none())?;
    Ok(result)
}

pub(super) fn hash(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(64);
    for b in digest(&SHA256, bytes).as_ref() {
        write!(hex, "{b:02x}").unwrap();
    }
    hex
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    release: String,
    signature: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    platform: String,
    version: String,
    #[serde(default)]
    revision: u64,
    size: u64,
    sha256: String,
}

fn fetch(agent: &Agent, url: &Url, limit: u64) -> Result<Vec<u8>> {
    let mut response = agent.get(url.as_str()).header("Accept-Encoding", "identity").call()?;
    require(response.status() == 200 && !response.headers().contains_key("content-encoding"))?;
    require(response.body().content_length().is_none_or(|n| n <= limit))?;
    Ok(response.body_mut().with_config().limit(limit).read_to_vec()?)
}

pub(super) struct Floor {
    pub version: String,
    pub retry: Option<(String, u64)>,
}

impl Floor {
    pub fn allows(&self, version: &str, sha: &str, revision: u64) -> Result<bool> {
        Ok(number(version)? > number(&self.version)?
            || (version == self.version
                && self.retry.as_ref().is_some_and(|(held, prior)| held == sha && revision > *prior)))
    }
}

pub(super) fn download(raw: &str, floor: &Floor) -> Result<(Vec<u8>, u64)> {
    let url = Url::parse(raw)?;
    let https = url.scheme() == "https";
    require(
        (https
            || (cfg!(debug_assertions)
                && option_env!("SUPERLAB_UPDATE_TEST_HTTP") == Some("1")
                && url.scheme() == "http"
                && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))))
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && url.query().is_none(),
    )?;
    let key: [u8; 32] = STANDARD.decode(env::var("SUPERLAB_UPDATE_KEY")?)?.try_into().map_err(|_| "invalid key")?;
    let agent: Agent = Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .https_only(https)
        .timeout_connect(Some(Duration::from_secs(5)))
        .timeout_global(Some(Duration::from_secs(90)))
        .build()
        .into();
    let envelope: Envelope = serde_json::from_slice(&fetch(&agent, &url, 4096)?)?;
    let raw = STANDARD.decode(envelope.release)?;
    UnparsedPublicKey::new(&ED25519, key)
        .verify(&raw, &STANDARD.decode(envelope.signature)?)
        .map_err(|_| "invalid signature")?;
    let m: Manifest = serde_json::from_slice(&raw)?;
    require(
        m.platform == "linux-x86_64"
            && floor.allows(&m.version, &m.sha256, m.revision)?
            && (1..=LIMIT).contains(&m.size)
            && m.sha256.len() == 64
            && m.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
    )?;
    // There is no server-supplied destination or second origin.
    let data = fetch(&agent, &url.join(EXE)?, m.size)?;
    require(data.len() as u64 == m.size && hash(&data) == m.sha256)?;
    // Apply the minimum ELF header size to the actual, authenticated file.
    require((64..=LIMIT).contains(&m.size) && elf(&data)? == m.version)?;
    Ok((data, m.revision))
}

// Read only the fixed-width little-endian ELF64 structures, never execute a candidate to identify it.
pub(super) fn elf(data: &[u8]) -> Result<&str> {
    fn word(b: &[u8], i: usize) -> usize {
        u16::from_le_bytes(b[i..i + 2].try_into().unwrap()) as usize
    }
    fn long(b: &[u8], i: usize) -> usize {
        u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize
    }
    fn wide(b: &[u8], i: usize) -> usize {
        u64::from_le_bytes(b[i..i + 8].try_into().unwrap()) as usize
    }
    let slice = |start: usize, len: usize| data.get(start..).and_then(|s| s.get(..len)).ok_or("invalid ELF range");
    let h = slice(0, 64)?;
    require(
        &h[..7] == b"\x7fELF\x02\x01\x01"
            && matches!(word(h, 16), 2 | 3)
            && word(h, 18) == 62
            && long(h, 20) == 1
            && word(h, 52) == 64
            && word(h, 54) == 56
            && word(h, 58) == 64,
    )?;
    let mut entry = false;
    let mut interpreter = false;
    for p in slice(wide(h, 32), word(h, 56) * 56)?.as_chunks::<56>().0 {
        let size = wide(p, 32);
        let segment = slice(wide(p, 8), size)?;
        if long(p, 0) == 1 {
            require(size <= wide(p, 40) && wide(p, 8) % 4096 == wide(p, 16) % 4096)?;
            entry |= long(p, 4) & 1 != 0 && wide(h, 24).checked_sub(wide(p, 16)).is_some_and(|v| v < size);
        } else if long(p, 0) == 3 {
            require(!interpreter && segment == b"/lib64/ld-linux-x86-64.so.2\0")?;
            interpreter = true;
        }
    }
    require(entry && interpreter)?;
    let sections = slice(wide(h, 40), word(h, 60) * 64)?;
    let content = |s: &[u8]| slice(wide(s, 24), wide(s, 32));
    let names = content(sections.as_chunks::<64>().0.get(word(h, 62)).ok_or("invalid section table")?)?;
    for s in sections.as_chunks::<64>().0 {
        if names.get(long(s, 0)..).is_some_and(|n| n.starts_with(b".superlab\0")) {
            let version = std::str::from_utf8(content(s)?)?;
            number(version)?;
            return Ok(version);
        }
    }
    Err("missing native version".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_new_signed_revision_can_retry_the_interrupted_digest() {
        let mut floor = Floor { version: "0.2.0".into(), retry: None };
        assert!(!floor.allows("0.2.0", "abc", 100).unwrap());
        floor.retry = Some(("abc".into(), 2));
        assert!(!floor.allows("0.2.0", "abc", 2).unwrap());
        assert!(!floor.allows("0.2.0", "def", 3).unwrap());
        assert!(!floor.allows("0.1.0", "abc", 3).unwrap());
        assert!(floor.allows("0.2.0", "abc", 3).unwrap());
        assert!(floor.allows("0.3.0", "def", 0).unwrap());
    }

    #[test]
    fn canonical_numeric_releases() {
        assert!(number("0.10.0").unwrap() > number("0.9.9").unwrap());
        for bad in ["", "0.1", "1.02.3", "1.2.3.", "1.+2.0", "1.2.65536"] {
            assert!(number(bad).is_err());
        }
    }

    #[test]
    fn read_own_release_and_reject_corrupt_offsets() {
        let mut data = std::fs::read("/proc/self/exe").unwrap();
        assert_eq!(elf(&data).unwrap(), version());
        for i in [32, 40] {
            let saved = data[i..i + 8].to_vec();
            data[i..i + 8].fill(255);
            assert!(elf(&data).is_err());
            data[i..i + 8].copy_from_slice(&saved);
        }
    }
}
