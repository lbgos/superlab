//! Read a committed tree directly. Never check out files, follow links, run filters or accept arbitrary refs.
use super::*;
use std::io::{BufRead, BufReader};

// Only these static reasons may cross the MCP boundary. Git diagnostics
// and private filenames stay local.
#[derive(Debug)]
pub(crate) struct Refusal(pub &'static str);

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Refusal {}

fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.env_clear()
        .env("PATH", SAFE_PATH)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args(["-c", "core.fsmonitor=false", "-C"])
        .arg(dir)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

pub(crate) fn resolve(dir: &Path, revision: Option<&str>) -> Result<String> {
    if let Some(s) = revision {
        ensure!((7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit()), "expected a Git commit hash");
    }
    let out =
        git(dir).args(["rev-parse", "--verify", &format!("{}^{{commit}}", revision.unwrap_or("HEAD"))]).output()?;
    ensure!(out.status.success(), "unknown commit");
    let hash = String::from_utf8(out.stdout)?.trim().to_string();
    ensure!(
        git(dir).args(["merge-base", "--is-ancestor", &hash, "HEAD"]).status()?.success(),
        "commit outside trusted history"
    );
    Ok(hash)
}

pub(crate) fn pack_commit(dir: &Path, commit: &str, limit: u64) -> Result<Vec<u8>> {
    let mut tree = git(dir).args(["ls-tree", "-rz", "--full-tree", commit]).stdout(Stdio::piped()).spawn()?;
    let mut listing = Vec::new();
    let cap = limit.saturating_add((MAX_ENTRIES * 90) as u64);
    let read = tree.stdout.take().unwrap().take(cap.saturating_add(1)).read_to_end(&mut listing);
    let listed = tree.wait()?;
    ensure!(read? <= cap as usize, Refusal("tree listing exceeds the snapshot limit"));
    ensure!(listed.success(), Refusal("Git cannot list this commit"));
    let mut blobs = git(dir).args(["cat-file", "--batch"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let result: Result<Vec<u8>> = (|| {
        let mut input = blobs.stdin.take().unwrap();
        let mut output = BufReader::new(blobs.stdout.take().unwrap());
        let mut files = Vec::new();
        let mut total = MAGIC.len() + 4;
        for item in listing.split(|b| *b == 0).filter(|s| !s.is_empty()) {
            let (info, name) = std::str::from_utf8(item)
                .context(Refusal("filename is not UTF-8"))?
                .split_once('\t')
                .context("invalid tree")?;
            ensure!(!info.starts_with("120000 "), Refusal("commit contains a symlink"));
            ensure!(!info.starts_with("160000 "), Refusal("commit contains a submodule"));
            let (mode, oid) = info.split_once(" blob ").context(Refusal("expected regular files"))?;
            ensure!(matches!(mode, "100644" | "100755"), Refusal("unsupported file mode"));
            ensure!(files.len() < MAX_ENTRIES, Refusal("too many files"));
            safe_rel_path(name).context(Refusal("unsafe or overlong path"))?;
            writeln!(input, "{oid}")?;
            let mut header = String::new();
            output.read_line(&mut header)?;
            let len: usize =
                header.trim_end().strip_prefix(&format!("{oid} blob ")).context("invalid blob")?.parse()?;
            total = total.saturating_add(13 + name.len()).saturating_add(len);
            ensure!(total as u64 <= limit, Refusal("committed files exceed the snapshot byte limit"));
            let mut data = vec![0; len];
            output.read_exact(&mut data)?;
            let mut end = [0];
            output.read_exact(&mut end)?;
            ensure!(end[0] == b'\n', "truncated blob");
            files.push((name.to_owned(), mode == "100755", data));
        }
        Ok(encode(&files))
    })();
    let status = blobs.wait()?;
    let bytes = result?;
    ensure!(status.success(), Refusal("Git cannot read the commit contents"));
    Ok(bytes)
}
