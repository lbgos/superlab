//! Chrome Web Store installs, as Chromium's own updater does them: the CRX3 package comes from
//! Google's update service over HTTPS, every signature must verify, the developer key must match
//! the requested ID, and the Web Store's publisher proof must be present. The engine then loads
//! the unpacked copy with that key pinned in its manifest, so the ID and data stay the same.
use super::{
    Result,
    extensions::{self, Staging},
};
use aws_lc_rs::{
    digest::{SHA256, digest},
    signature::{
        ECDSA_P256_SHA256_ASN1, RSA_PKCS1_1024_8192_SHA256_FOR_LEGACY_USE_ONLY, RSA_PKCS1_2048_8192_SHA256,
        UnparsedPublicKey,
    },
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    time::Duration,
};
use ureq::Agent;

const STORE: &str = "Cannot install from the Chrome Web Store.";
const NETWORK: &str = "Cannot reach the Chrome Web Store. Try again.";
const INVALID: &str = "The Chrome Web Store package failed verification.";
const LARGE: &str = "The extension package is too large.";
const DOWNLOAD: u64 = 128 << 20;
const UNPACKED: u64 = 512 << 20;
const FILES: usize = 20_000;
const HOPS: usize = 6;

/// SHA-256 of the Chrome Web Store's ECDSA P-256 publisher key, from Chromium's
/// components/crx_file/crx_verifier.cc (kPublisherKeyHash).
const PUBLISHER: [u8; 32] = [
    0x61, 0xf7, 0xf2, 0xa6, 0xbf, 0xcf, 0x74, 0xcd, 0x0b, 0xc1, 0xfe, 0x24, 0x97, 0xcc, 0x9b, 0x04, 0x25, 0x4c, 0x65,
    0x8f, 0x79, 0xf2, 0x14, 0x53, 0x92, 0x86, 0x7e, 0xa8, 0x36, 0x63, 0x67, 0xcf,
];

pub(super) fn install(id: &str, store: &Path, version: &str) -> Result<Staging> {
    #[cfg(test)]
    if let Some(package) = tests::PACKAGE.lock().unwrap().clone() {
        return unpack(id, &package, store, &PUBLISHER);
    }
    let package = download(id, version)?;
    unpack(id, &package, store, &PUBLISHER)
}

fn agent() -> Agent {
    Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .https_only(true)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(90)))
        .build()
        .into()
}

// Only Google's update service and its download host. No credentials or cookies are sent.
fn allowed(url: &url::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && matches!(url.host_str(), Some("clients2.google.com" | "clients2.googleusercontent.com"))
}

fn download(id: &str, version: &str) -> Result<Vec<u8>> {
    let version =
        if !version.is_empty() && version.len() <= 32 && version.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            version
        } else {
            "159.0.0.0"
        };
    let mut url = url::Url::parse(&format!(
        "https://clients2.google.com/service/update2/crx?response=redirect&prodversion={version}&acceptformat=crx3&x=id%3D{id}%26installsource%3Dondemand%26uc"
    ))
    .map_err(|_| STORE)?;
    let agent = agent();
    for _ in 0..HOPS {
        if !allowed(&url) {
            return Err(STORE);
        }
        let mut response = agent.get(url.as_str()).call().map_err(|_| NETWORK)?;
        let status = response.status().as_u16();
        if (300..400).contains(&status) {
            let location = response.headers().get("location").and_then(|v| v.to_str().ok()).ok_or(STORE)?;
            url = url.join(location).map_err(|_| STORE)?;
            continue;
        }
        if status == 204 || status == 404 {
            return Err("The Chrome Web Store has no compatible version of this extension.");
        }
        if status != 200 {
            return Err(NETWORK);
        }
        return match response.body_mut().with_config().limit(DOWNLOAD).read_to_vec() {
            Ok(bytes) => Ok(bytes),
            Err(ureq::Error::BodyExceedsLimit(_)) => Err(LARGE),
            Err(_) => Err(NETWORK),
        };
    }
    Err(STORE)
}

pub(super) fn id_of(key: &[u8]) -> String {
    digest(&SHA256, key).as_ref()[..16].iter().flat_map(|b| [b >> 4, b & 15]).map(|n| char::from(b'a' + n)).collect()
}

// Length-delimited protobuf fields. Other wire types are skipped.
fn fields(mut data: &[u8]) -> Option<Vec<(u64, &[u8])>> {
    fn varint(data: &mut &[u8]) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = data.split_first()?;
            *data = rest;
            value |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Some(value);
            }
        }
        None
    }
    let mut out = Vec::new();
    while !data.is_empty() {
        let tag = varint(&mut data)?;
        let skip = match tag & 7 {
            0 => {
                varint(&mut data)?;
                0
            }
            1 => 8,
            5 => 4,
            2 => {
                let len = usize::try_from(varint(&mut data)?).ok()?;
                let (value, rest) = (data.get(..len)?, data.get(len..)?);
                out.push((tag >> 3, value));
                data = rest;
                0
            }
            _ => return None,
        };
        data = data.get(skip..)?;
        if out.len() > 64 {
            return None;
        }
    }
    Some(out)
}

fn single<'a>(fields: &[(u64, &'a [u8])], number: u64) -> Option<&'a [u8]> {
    let mut found = fields.iter().filter(|(n, _)| *n == number);
    let value = found.next()?.1;
    found.next().is_none().then_some(value)
}

// Strict DER: one element with its exact length.
fn der(data: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
    let (&t, rest) = data.split_first()?;
    let (&first, rest) = rest.split_first()?;
    if t != tag {
        return None;
    }
    let (len, rest) = match first {
        0..=0x7f => (usize::from(first), rest),
        0x81 => (usize::from(*rest.first().filter(|n| **n >= 0x80)?), &rest[1..]),
        0x82 => {
            let len = usize::from(u16::from_be_bytes([*rest.first()?, *rest.get(1)?]));
            (Some(len).filter(|n| *n >= 0x100)?, &rest[2..])
        }
        _ => return None,
    };
    Some((rest.get(..len)?, rest.get(len..)?))
}

const RSA: &[u8] = &[0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00];
const P256: &[u8] =
    &[0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];

/// The public key inside a SubjectPublicKeyInfo of the given algorithm.
fn spki<'a>(key: &'a [u8], algorithm: &[u8]) -> Option<&'a [u8]> {
    let (info, rest) = der(key, 0x30)?;
    let (id, bits) = der(info, 0x30)?;
    let (bits, end) = der(bits, 0x03)?;
    (rest.is_empty() && end.is_empty() && id == algorithm).then_some(())?;
    bits.strip_prefix(&[0])
}

/// Verifies a CRX3 package for `id` and returns its ZIP archive and developer key.
fn verify<'a>(id: &str, crx: &'a [u8], publisher: &[u8; 32]) -> Option<(&'a [u8], &'a [u8])> {
    if crx.get(..4)? != b"Cr24" || crx.get(4..8)? != 3u32.to_le_bytes() {
        return None;
    }
    let size = usize::try_from(u32::from_le_bytes(crx.get(8..12)?.try_into().ok()?)).ok()?;
    let header = crx.get(12..12usize.checked_add(size)?)?;
    let zip = crx.get(12 + size..).filter(|z| !z.is_empty())?;
    let header = fields(header)?;
    let signed = single(&header, 10000)?;
    let crx_id = single(&fields(signed)?, 1)?;
    if crx_id.len() != 16 || crx_id.iter().flat_map(|b| [b >> 4, b & 15]).map(|n| char::from(b'a' + n)).ne(id.chars()) {
        return None;
    }
    let mut message = Vec::with_capacity(20 + signed.len() + zip.len());
    message.extend_from_slice(b"CRX3 SignedData\0");
    message.extend_from_slice(&u32::try_from(signed.len()).ok()?.to_le_bytes());
    message.extend_from_slice(signed);
    message.extend_from_slice(zip);
    let (mut developer, mut store, mut legacy) = (None, false, false);
    let proofs: Vec<_> = header.iter().filter(|(n, _)| matches!(n, 2 | 3)).collect();
    if proofs.is_empty() || proofs.len() > 8 {
        return None;
    }
    // Every proof must verify, as in Chromium.
    for (kind, proof) in proofs {
        let proof = fields(proof)?;
        let (key, signature) = (single(&proof, 1)?, single(&proof, 2)?);
        if *kind == 2 {
            let public = spki(key, RSA)?;
            if UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, public).verify(&message, signature).is_err() {
                UnparsedPublicKey::new(&RSA_PKCS1_1024_8192_SHA256_FOR_LEGACY_USE_ONLY, public)
                    .verify(&message, signature)
                    .ok()?;
                legacy = true;
            }
        } else {
            let public = spki(key, P256)?;
            UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, public).verify(&message, signature).ok()?;
            store |= digest(&SHA256, key).as_ref() == publisher;
        }
        if id_of(key) == id {
            developer = Some(key);
        }
    }
    // Old store items may have a 1024-bit developer key. Chromium accepts them only with the store's proof.
    (store && !(legacy && developer.is_none())).then_some(())?;
    Some((zip, developer?))
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |c, _| if c & 1 == 1 { (c >> 1) ^ 0xedb8_8320 } else { c >> 1 })
    })
}

fn u16_at(data: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?)))
}

fn u32_at(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?)))
}

/// Files of a ZIP archive: stored or deflated, plain relative names, bounded sizes. No ZIP64.
pub(super) fn entries(zip: &[u8]) -> Option<Vec<(PathBuf, Vec<u8>)>> {
    let floor = zip.len().saturating_sub(22 + 0xffff);
    let end = (floor..=zip.len().checked_sub(22)?).rev().find(|&i| zip[i..].starts_with(b"PK\x05\x06"))?;
    let count = u16_at(zip, end + 10)?;
    let mut at = usize::try_from(u32_at(zip, end + 16)?).ok()?;
    if count > FILES {
        return None;
    }
    let (mut out, mut total) = (Vec::new(), 0u64);
    for _ in 0..count {
        if !zip.get(at..)?.starts_with(b"PK\x01\x02") {
            return None;
        }
        let (flags, method) = (u16_at(zip, at + 8)?, u16_at(zip, at + 10)?);
        let (crc, packed, size) = (u32_at(zip, at + 16)?, u32_at(zip, at + 20)?, u32_at(zip, at + 24)?);
        let (name_len, extra, comment) = (u16_at(zip, at + 28)?, u16_at(zip, at + 30)?, u16_at(zip, at + 32)?);
        let local = usize::try_from(u32_at(zip, at + 42)?).ok()?;
        let name = std::str::from_utf8(zip.get(at + 46..at + 46 + name_len)?).ok()?;
        at += 46 + name_len + extra + comment;
        // Encrypted entries and ZIP64 sizes are never valid in an extension package.
        if flags & 1 != 0 || packed == 0xffff_ffff || size == 0xffff_ffff {
            return None;
        }
        total += size;
        if total > UNPACKED {
            return None;
        }
        if name.ends_with('/') {
            continue;
        }
        let path = Path::new(name);
        if name.contains('\\') || !path.components().all(|c| matches!(c, Component::Normal(_))) {
            return None;
        }
        if !zip.get(local..)?.starts_with(b"PK\x03\x04") {
            return None;
        }
        let start = local + 30 + u16_at(zip, local + 26)? + u16_at(zip, local + 28)?;
        let data = zip.get(start..start.checked_add(usize::try_from(packed).ok()?)?)?;
        let data = match method {
            0 => data.to_vec(),
            8 => miniz_oxide::inflate::decompress_to_vec_with_limit(data, usize::try_from(size).ok()?).ok()?,
            _ => return None,
        };
        if data.len() as u64 != size || crc32(&data) as u64 != crc {
            return None;
        }
        out.push((path.to_owned(), data));
    }
    Some(out)
}

/// Verifies and unpacks a Web Store package into `store/store/<id>`, replacing an older copy.
fn unpack(id: &str, crx: &[u8], store: &Path, publisher: &[u8; 32]) -> Result<Staging> {
    if !extensions::valid_id(id) {
        return Err(STORE);
    }
    let (zip, key) = verify(id, crx, publisher).ok_or(INVALID)?;
    let files = entries(zip).ok_or(INVALID)?;
    let base = store.join("store");
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&base).map_err(|_| STORE)?;
    let staging = base.join(format!(".{id}.partial"));
    let _ = fs::remove_dir_all(&staging);
    let result = (|| {
        fs::DirBuilder::new().mode(0o700).create(&staging).map_err(|_| STORE)?;
        for (path, data) in &files {
            // Chromium's own verification data does not apply to an unpacked copy.
            if path.starts_with("_metadata") {
                continue;
            }
            let target = staging.join(path);
            fs::DirBuilder::new().recursive(true).mode(0o700).create(target.parent().unwrap()).map_err(|_| STORE)?;
            let mut file =
                fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&target).map_err(|_| INVALID)?;
            file.write_all(data).map_err(|_| STORE)?;
        }
        // The developer key keeps the Web Store ID for the unpacked copy.
        let mut manifest = extensions::manifest(&staging).ok_or(INVALID)?;
        manifest["key"] = Value::String(STANDARD.encode(key));
        fs::write(staging.join("manifest.json"), serde_json::to_vec(&manifest).map_err(|_| STORE)?)
            .map_err(|_| STORE)?;
        Ok(Staging { dir: staging.clone(), target: base.join(id) })
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A downloaded package that the engine tests install without network access.
    pub(in super::super) static PACKAGE: std::sync::Mutex<Option<Vec<u8>>> = std::sync::Mutex::new(None);
    /// uBlock Origin Lite, a public MV3 extension.
    pub(in super::super) const LIVE: &str = "ddkjiahejlhfcafbddmgiahcphecmpfh";

    // Fetches a real package from Google and checks every proof, including the store's.
    // Set SUPERLAB_WEBSTORE_SAVE to keep it for chromium_web_store.
    #[test]
    #[ignore = "requires network access to the Chrome Web Store"]
    fn live_web_store_package() {
        let package = download(LIVE, "159.0.8154.6").unwrap();
        let (zip, key) = verify(LIVE, &package, &PUBLISHER).expect("verified store package");
        assert_eq!(id_of(key), LIVE);
        assert!(entries(zip).unwrap().iter().any(|(path, _)| path == Path::new("manifest.json")));
        eprintln!("verified {} bytes", package.len());
        if let Some(path) = std::env::var_os("SUPERLAB_WEBSTORE_SAVE") {
            fs::write(path, &package).unwrap();
        }
    }
    use aws_lc_rs::{
        rand::SystemRandom,
        signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
    };

    fn key() -> (EcdsaKeyPair, Vec<u8>) {
        let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_ASN1_SIGNING).unwrap();
        let mut spki = vec![0x30, 0x59, 0x30, 0x13];
        spki.extend_from_slice(P256);
        spki.extend_from_slice(&[0x03, 0x42, 0x00]);
        spki.extend_from_slice(pair.public_key().as_ref());
        (pair, spki)
    }

    fn zip(files: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let (mut out, mut central) = (Vec::new(), Vec::new());
        for (name, data, deflate) in files {
            let packed = if *deflate { miniz_oxide::deflate::compress_to_vec(data, 6) } else { data.to_vec() };
            let method: u16 = if *deflate { 8 } else { 0 };
            let offset = out.len() as u32;
            let mut header = Vec::new();
            header.extend_from_slice(&method.to_le_bytes());
            header.extend_from_slice(&[0; 4]);
            header.extend_from_slice(&crc32(data).to_le_bytes());
            header.extend_from_slice(&(packed.len() as u32).to_le_bytes());
            header.extend_from_slice(&(data.len() as u32).to_le_bytes());
            header.extend_from_slice(&(name.len() as u16).to_le_bytes());
            header.extend_from_slice(&[0; 2]);
            out.extend_from_slice(b"PK\x03\x04\x14\0\0\0");
            out.extend_from_slice(&header);
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&packed);
            central.extend_from_slice(b"PK\x01\x02\x14\0\x14\0\0\0");
            central.extend_from_slice(&header);
            central.extend_from_slice(&[0; 10]);
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let start = out.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(b"PK\x05\x06\0\0\0\0");
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&start.to_le_bytes());
        out.extend_from_slice(&[0; 2]);
        out
    }

    fn field(number: u64, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for mut value in [number << 3 | 2, data.len() as u64] {
            while value >= 0x80 {
                out.push(value as u8 | 0x80);
                value >>= 7;
            }
            out.push(value as u8);
        }
        out.extend_from_slice(data);
        out
    }

    fn crx(signers: &[(&EcdsaKeyPair, &[u8])], id: &[u8], zip: &[u8]) -> Vec<u8> {
        let signed = field(1, id);
        let mut message = b"CRX3 SignedData\0".to_vec();
        message.extend_from_slice(&(signed.len() as u32).to_le_bytes());
        message.extend_from_slice(&signed);
        message.extend_from_slice(zip);
        let mut header = Vec::new();
        for (pair, spki) in signers {
            let signature = pair.sign(&SystemRandom::new(), &message).unwrap();
            header.extend(field(3, &[field(1, spki), field(2, signature.as_ref())].concat()));
        }
        header.extend(field(10000, &signed));
        let mut out = b"Cr24".to_vec();
        out.extend_from_slice(&3u32.to_le_bytes());
        out.extend_from_slice(&(header.len() as u32).to_le_bytes());
        out.extend(header);
        out.extend_from_slice(zip);
        out
    }

    #[test]
    fn web_store_packages_need_every_signature_the_id_key_and_the_store_proof() {
        let (developer, developer_key) = key();
        let (publisher, publisher_key) = key();
        let (other, other_key) = key();
        let store: [u8; 32] = digest(&SHA256, &publisher_key).as_ref().try_into().unwrap();
        let id = id_of(&developer_key);
        let hash = digest(&SHA256, &developer_key);
        let raw = &hash.as_ref()[..16];
        let archive = zip(&[
            ("manifest.json", br#"{"manifest_version":3,"name":"Fixture","version":"1"}"#, true),
            ("js/a.js", b"console.log(1)", false),
            ("_metadata/verified_contents.json", b"[]", false),
        ]);
        let package = crx(&[(&developer, &developer_key), (&publisher, &publisher_key)], raw, &archive);
        let root = std::env::temp_dir().join(format!("superlab-webstore-{}", std::process::id()));
        let place = |staging: Staging| extensions::stage(&staging.dir, &staging.target).unwrap();
        place(unpack(&id, &package, &root, &store).unwrap()).finish(true);
        let dir = root.join("store").join(&id);
        fs::write(dir.join("previous"), b"").unwrap();
        // An update Chromium refuses puts the previous copy back; an accepted one replaces it.
        place(unpack(&id, &package, &root, &store).unwrap()).finish(false);
        assert!(dir.join("previous").exists());
        place(unpack(&id, &package, &root, &store).unwrap()).finish(true);
        assert!(!dir.join("previous").exists());
        assert_eq!(fs::read_dir(root.join("store")).unwrap().count(), 1);
        // A copy an interrupted update moved aside comes back when the Space starts again.
        fs::write(dir.join("previous"), b"").unwrap();
        fs::rename(&dir, root.join("store").join(format!(".{id}.previous"))).unwrap();
        fs::create_dir(root.join("store").join(format!(".{id}.partial"))).unwrap();
        extensions::sweep(&root);
        assert!(dir.join("previous").exists());
        assert_eq!(fs::read_dir(root.join("store")).unwrap().count(), 1);
        let manifest = extensions::manifest(&dir).unwrap();
        assert_eq!(id_of(&STANDARD.decode(manifest["key"].as_str().unwrap()).unwrap()), id);
        assert_eq!(fs::read(dir.join("js/a.js")).unwrap(), b"console.log(1)");
        assert!(!dir.join("_metadata").exists());

        // Without the store's proof, with an unknown proof, for another ID, or altered: refused.
        let unsigned = crx(&[(&developer, &developer_key)], raw, &archive);
        let foreign = crx(&[(&developer, &developer_key), (&other, &other_key)], raw, &archive);
        let mut altered = package.clone();
        *altered.last_mut().unwrap() ^= 1;
        let mut mislabeled = package.clone();
        let at = mislabeled.windows(16).position(|w| w == raw).unwrap();
        mislabeled[at] ^= 1;
        for bad in [&unsigned, &foreign, &altered, &mislabeled] {
            assert!(verify(&id, bad, &store).is_none());
        }
        assert!(verify(&id_of(&other_key), &package, &store).is_none());
        assert!(verify(&id, &package, &PUBLISHER).is_none());

        // Paths may not leave the folder.
        for name in ["../x", "/etc/x", "a\\b"] {
            assert!(entries(&zip(&[(name, b"x", false)])).is_none(), "{name}");
        }
        fs::remove_dir_all(root).unwrap();
    }
}
