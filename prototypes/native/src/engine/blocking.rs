//! Official Manifest V3 distribution. The browser's private CDP connection is
//! the only caller of the extension setup page. Never inject into a visited page.
use super::{Browser, Result, cdp, webstore};
use aws_lc_rs::digest::{SHA256, digest};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

// https://github.com/uBlockOrigin/uBOL-home/releases/tag/2026.1214.1444
const ARCHIVE: &[u8] = include_bytes!("../../assets/ublock/uBOLite_2026.1214.1444.chromium.zip");
const CHECKSUM: &str = "44d797ceb216896ee5bc61534f04fea7c147ab64b6fc216883499e92000c8fda";
pub(super) const ERROR: &str = "Could not configure uBlock Origin Lite.";

fn install(home: &Path) -> Result<PathBuf> {
    let dir = home.join(format!("ubol-{CHECKSUM}"));
    if dir.is_dir() {
        cdp::private(&dir)?;
        return Ok(dir);
    }
    use std::fmt::Write;
    let mut hash = String::with_capacity(64);
    for byte in digest(&SHA256, ARCHIVE).as_ref() {
        write!(hash, "{byte:02x}").unwrap();
    }
    if hash != CHECKSUM {
        return Err(ERROR);
    }
    let staging = home.join(".ubol-install");
    let _ = fs::remove_dir_all(&staging);
    cdp::private(&staging)?;
    for (path, data) in webstore::entries(ARCHIVE).ok_or(ERROR)? {
        let target = staging.join(path);
        fs::create_dir_all(target.parent().unwrap()).and_then(|()| fs::write(target, data)).map_err(|_| ERROR)?;
    }
    fs::write(staging.join("superlab.html"), "<!doctype html>").map_err(|_| ERROR)?;
    fs::rename(staging, &dir).map_err(|_| ERROR)?;
    Ok(dir)
}

impl Browser {
    pub(super) fn load_blocker(&mut self, home: &Path, exceptions: Option<&[String]>) -> Result<()> {
        let path = install(home)?;
        let extension = self.call("", "Extensions.loadUnpacked", json!({"path":path}))?;
        let id = extension["id"].as_str().ok_or(ERROR)?;
        let url = format!("chrome-extension://{id}/superlab.html");
        // Chromium permits hidden targets only once another frame exists.
        // A cold profile may have no frame yet, even after loading the worker.
        let blank = self.call("", "Target.createTarget", json!({"url":"about:blank","background":true}))?;
        let target = self.call("", "Target.createTarget", json!({"url":url,"background":true,"hidden":true}))?;
        self.close(blank["targetId"].as_str().ok_or(ERROR)?);
        let session = self.call("", "Target.attachToTarget", json!({"targetId":target["targetId"],"flatten":true}))?;
        let session = session["sessionId"].as_str().ok_or(ERROR)?;
        // The target starts at about:blank. Wait only for the local extension
        // document, before enabling network interception or opening a tab.
        for _ in 0..100 {
            if self
                .call(session, "Runtime.evaluate", json!({"expression":"location.href"}))
                .is_ok_and(|v| v["result"]["value"] == url)
            {
                self.blocker = Some(session.to_owned());
                return self.configure_blocker(exceptions);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err(ERROR)
    }

    pub(super) fn configure_blocker(&mut self, exceptions: Option<&[String]>) -> Result<()> {
        let session = self.blocker.clone().ok_or(ERROR)?;
        let modes = match exceptions {
            Some(sites) => json!({"none":sites,"basic":[],"optimal":[],"complete":["all-urls"]}),
            None => json!({"none":["all-urls"],"basic":[],"optimal":[],"complete":[]}),
        };
        let expression = format!("({})({modes})", include_str!("blocking.js"));
        let result = self.call(
            &session,
            "Runtime.evaluate",
            json!({"expression":expression,"awaitPromise":true,"returnByValue":true}),
        )?;
        (result["result"]["value"] == true).then_some(()).ok_or(ERROR)
    }
}
