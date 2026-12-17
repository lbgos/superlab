//! Share a screened tail only when explicitly enabled on the worker. History gets one line.
use super::*;
mod terminal;

// Scope: credential positions, known token formats and key blocks in terminal output.
// Bare hex, digests, base64, printer-wrapped tokens, prose pairs and unlabelled
// values (salt, HMAC or a bare flag without a value shape) are outside the claim.
// Keep conservative opaque-value screening as an extra precaution.
fn opaque(line: &str) -> bool {
    for word in line.split(|c: char| !c.is_ascii_alphanumeric() && !"+/-_".contains(c)) {
        if word.len() < 32 || !word.bytes().any(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        if word.bytes().all(|b| b.is_ascii_hexdigit()) {
            if word.len() <= 40 {
                continue;
            }
            let begin = word.as_ptr() as usize - line.as_ptr() as usize;
            let prefix = line[..begin].trim_end_matches([' ', ':', '=', '"', '\'']);
            let label = prefix.rsplit(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or_default();
            if matches!(
                (label.to_ascii_lowercase().as_str(), word.len()),
                ("sha256" | "sha256sum" | "blake3", 64) | ("sha384", 96) | ("sha512" | "sha512sum", 128)
            ) {
                continue;
            }
            return true;
        }
        // Ordinary build paths and snake-case test names are not opaque.
        if word.contains(['/', '_', '-'])
            && (word.starts_with('/') || !word.bytes().any(|b| b.is_ascii_uppercase()))
            && word
                .split(['/', '_', '-'])
                .all(|part| part.len() < 32 || part.len() == 40 && part.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            continue;
        }
        return true;
    }
    line.split_whitespace().any(|w| {
        w.len() >= 95
            && w.split(':').take(32).filter(|v| v.len() == 2 && v.bytes().all(|b| b.is_ascii_hexdigit())).count() == 32
    })
}

fn private_name(name: &str) -> bool {
    ["pass", "pwd", "secret", "sekret", "token", "key", "auth", "credential", "cookie", "session", "sessid", "пароль"]
        .iter()
        .any(|part| name.contains(part))
        || matches!(name, "sid" | "sig")
}

fn assignment(line: &str) -> (bool, bool) {
    let mut sensitive = false;
    for (at, sep) in line.match_indices(['=', ':']) {
        let before = line[..at].trim_end_matches([' ', '\t', '"', '\'']);
        let after = &line[at + 1..];
        if before.ends_with(':') || after.starts_with([':', '=']) {
            continue;
        }
        let name =
            before.rsplit(|c: char| !c.is_alphanumeric() && !matches!(c, '-' | '_' | '.')).next().unwrap_or_default();
        if !private_name(name) {
            continue;
        }
        let value = after.trim_start_matches([' ', '\t', '>']);
        if sep == ":" {
            // A mapping key, a quoted JSON key or a credential header.
            // Rust locations, exception types and message prefixes aren't keys.
            let prefix = before[..before.len() - name.len()].trim_end_matches([' ', '\t', '"', '\'']);
            let header = matches!(name, "cookie" | "set-cookie" | "authorization" | "proxy-authorization");
            if !header
                && (!matches!(prefix, "" | "-") && !prefix.ends_with(['{', ',', ':'])
                    || name.ends_with("error")
                    || name.ends_with("exception")
                    || name.contains('.') && value.starts_with(|c: char| c.is_ascii_digit())
                    || value.contains("::")
                    || value.starts_with('&')
                    || value.split_whitespace().nth(1).is_some() && !value.starts_with(['"', '\'']))
            {
                continue;
            }
        }
        if value.is_empty() || value == "\\" {
            return (true, true);
        }
        let atom =
            value.trim_start_matches(['"', '\'']).split([' ', '\t', '"', '\'', ',', ';']).next().unwrap_or_default();
        if atom.len() >= 5 || matches!(name, "cookie" | "set-cookie" | "authorization" | "proxy-authorization") {
            sensitive = true;
        }
    }
    (sensitive, false)
}

fn positional(line: &str) -> bool {
    let mut words = line.split_whitespace().peekable();
    let mut sshpass = false;
    while let Some(word) = words.next() {
        sshpass |= word.rsplit('/').next() == Some("sshpass");
        let credential_flag = word.strip_prefix("--").is_some_and(private_name) || sshpass && word == "-p";
        if credential_flag && words.peek().is_some_and(|value| !value.starts_with("--"))
            || word
                .strip_prefix('-')
                .is_some_and(|flags| flags.ends_with('u') && flags.bytes().all(|b| b.is_ascii_alphabetic()))
                && words.peek().is_some_and(|s| s.contains(':'))
            || word.rsplit_once('@').is_some_and(|(user, _)| user.contains(':'))
            || word.starts_with("-p") && word.len() > 2 && (word == line || line.contains("mysql "))
            || word.starts_with("/user:") && words.peek().is_some()
            || matches!(word, "bearer" | "--user" | "-u") && words.peek().is_some()
            || word.starts_with('<') && word.split_once('>').is_some_and(|(tag, _)| private_name(tag))
        {
            return true;
        }
    }
    let mut words = line.split_whitespace();
    if let (Some(name), Some(_)) = (words.next(), words.next())
        && words.next().is_none()
        && (matches!(name, "password" | "passwd" | "pwd") || (name.contains('_') && private_name(name)))
        && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
    {
        return true;
    }
    (line.starts_with("machine ") && line.contains(" password ")) || line.starts_with("auth header ")
}

// Use the shared token detector, without MCP's blanket suppression of credential vocabulary.
fn log_specific(line: &str) -> (bool, bool) {
    let lower: String = line
        .chars()
        .map(|c| match c {
            '！'..='～' => char::from_u32(c as u32 - 0xfee0).unwrap(),
            _ => c,
        })
        .collect::<String>()
        .to_ascii_lowercase();
    let (assigned, next) = assignment(&lower);
    (assigned || positional(&lower) || opaque(line) || crate::notes::contains_secret_token(line), next)
}

// Collapse a whole PEM block before taking the tail, even if the window
// would start inside it. A missing BEGIN makes the entire prefix suspect.
fn without_keys(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains("-----") {
        return text.into();
    }
    let mut out = String::new();
    let mut inside = false;
    for line in text.split_inclusive('\n') {
        if line.contains("-----") {
            let marker = line.to_ascii_uppercase();
            if marker.contains("-----BEGIN") && !inside {
                inside = true;
                out.push_str(crate::mcp::WITHHELD);
                out.push('\n');
            }
            if marker.contains("-----END") {
                if !inside {
                    out.clear();
                    out.push_str(crate::mcp::WITHHELD);
                    out.push('\n');
                }
                inside = false;
                continue;
            }
        }
        if !inside {
            out.push_str(line);
        }
    }
    out.into()
}

// Resolve terminal controls before looking for block boundaries. Keep one line
// of context even outside the diagnostic/tail window, without screening whole
// multi-megabyte captures on every history request.
fn screened_tail(output: &str, count: usize) -> std::vec::IntoIter<String> {
    let output = terminal::clean(output);
    let visible = without_keys(&output);
    let truncated = visible.lines().any(|s| s == "[output truncated]");
    let mut lines = visible.lines().rev().take(count.saturating_add(1)).collect::<Vec<_>>();
    lines.reverse();
    let mut hide_next = false;
    let mut screened = Vec::with_capacity(lines.len().min(count));
    for (index, line) in lines.iter().enumerate() {
        let visible = line.rsplit('\r').next().unwrap_or_default();
        // Screen both the repainted line and the printable stream. A
        // backspace can either correct a typo or split an otherwise intact name.
        let mut clean = String::new();
        for c in visible.trim().chars() {
            if c == '\x08' {
                clean.pop();
            } else if !crate::mcp::invisible(c) {
                clean.push(c);
            }
        }
        let (raw, continuation) = if line.contains(['\r', '\x08']) {
            log_specific(&line.chars().filter(|&c| !crate::mcp::invisible(c)).collect::<String>())
        } else {
            (false, false)
        };
        let hide = hide_next || raw;
        let (sensitive, next) = log_specific(&clean);
        hide_next = clean.ends_with("[output truncated]") || next || continuation;
        if index == 0 && lines.len() > count {
            continue;
        }
        let body = truncated
            && !clean.is_empty()
            && clean.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
            && !(clean.len() <= 40 && clean.bytes().all(|b| b.is_ascii_hexdigit()));
        screened.push(if hide || body || sensitive {
            crate::mcp::WITHHELD.to_owned()
        } else {
            clean.chars().take(320).collect()
        });
    }
    screened.into_iter()
}

fn screened(output: &str) -> std::vec::IntoIter<String> {
    screened_tail(output, usize::MAX)
}

pub(super) fn purpose(text: &str) -> String {
    screened(text).next().unwrap_or_default()
}

fn tail(output: &str) -> String {
    let mut lines = Vec::new();
    let mut size = 0;
    let mut clipped = false;
    for line in screened_tail(output, 81).rev() {
        size += line.len() + 1;
        if lines.len() == 80 || size > 6000 {
            clipped = true;
            break;
        }
        lines.push(line);
    }
    lines.reverse();
    // A whole-line window can be screened again at the hub. Never label its
    // first intact clue as the fragment left by byte truncation on the worker.
    if clipped {
        lines.insert(0, "[output truncated] (whole lines omitted)".into());
    }
    lines.join("\n")
}

// Recheck older worker replies and persisted routes at the hub boundary too.
// Do this before clipping: a credential marker may be after the visible prefix.
pub(super) fn redact(mut job: JobStatus) -> JobStatus {
    job.output = None;
    if job.dispatch_error.is_some() {
        job.timing = None;
    }
    job.log = job.log.as_deref().map(tail);
    for field in [&mut job.diagnostic, &mut job.dispatch_error, &mut job.error] {
        *field = field.as_deref().and_then(|s| screened(s).next());
    }
    job.diagnostic = job.diagnostic.filter(|s| s != crate::mcp::WITHHELD);
    if let Some(e) = &mut job.error {
        *e = e.chars().take(MAX_ERROR_CHARS).collect();
    }
    job
}

impl Forge {
    pub(crate) fn diagnose(&self, mut j: JobStatus) -> JobStatus {
        if self.share_diagnostics
            && j.state == JobState::Failed
            && let Some(out) = &j.output
        {
            let lines = screened_tail(out, 128)
                .rev()
                .filter(|s| !s.is_empty() && s != crate::mcp::WITHHELD && !s.starts_with("[output truncated]"));
            let best = lines
                .clone()
                .find(|s| {
                    let s = s.to_ascii_lowercase();
                    ["error", "fail ", "panic", "fatal", "assertion"].iter().any(|word| s.contains(word))
                })
                .or_else(|| lines.into_iter().next());
            j.diagnostic = best;
        }
        j
    }

    fn with_log(&self, mut j: JobStatus) -> JobStatus {
        if self.share_diagnostics {
            j.log = j.output.take();
        }
        redact(j)
    }
}

pub(super) fn worker_log(f: &Forge, id: Option<i64>, key: Option<String>) -> Result<Reply> {
    let job = match (id, key) {
        (Some(id), None) => f.legacy_status(id).ok(),
        (None, Some(key)) => f.by_key(&key, true)?,
        _ => bail!("supply one id or pool key"),
    };
    Ok(job.map_or(Reply::NotFound, |j| Reply::Job(f.with_log(j))))
}

impl Remote {
    pub(super) fn log(&self, job: &JobStatus, key: Option<&str>) -> Option<String> {
        let id = job.id.to_string();
        let flag = key.map_or(("--id", id.as_str()), |key| ("--key", key));
        let Reply::Job(reply) = self.call(&self.rpc_argv, &["log"], &[flag], vec![], pool::PROBE).ok()? else {
            return None;
        };
        if (key.is_none() && reply.id != job.id)
            || reply.snapshot != job.snapshot
            || reply.recipe != job.recipe
            || reply.repo != job.repo
            || reply.origin != job.origin
        {
            return None;
        }
        reply.log.filter(|s| s.len() <= 6200)
    }
}

impl Jobs {
    pub(super) fn detail(&self, mut job: JobStatus) -> JobStatus {
        if matches!(job.state, JobState::Succeeded | JobState::Failed | JobState::Cancelled) {
            job.log = match &self.queue {
                Queue::Local(f) => return f.with_log(job),
                Queue::Remote(r) => r.log(&job, None),
                Queue::Pool(p) => p.log(&job),
            };
        }
        redact(job)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn terminal_controls_are_resolved_before_screening() {
        for text in [
            format!("error: ghp_\x1b[31m{}", "X".repeat(36)),
            "error: sec\x1b[31mret=fixture".into(),
            "error: au\x1b]8;;https://fixture.invalid\x1b\\th: fixture".into(),
            "error: DB_PX\x08ASS=fixture".into(),
            "progress\rerror: sec\u{9b}0mret=fixture".into(),
            "error: pass\x1b]0;title\x07word=fixture".into(),
        ] {
            assert_eq!(screened(&text).next().as_deref(), Some(crate::mcp::WITHHELD));
        }
        assert_eq!(tail("10%\r\x1b[2K\x1b[31merror: teX\x08st\x1b[0m\x1b]0;title\x07"), "error: test");
        assert_eq!(tail("line one\r\nline two"), "line one\nline two");
    }

    #[test]
    fn empty_assignments_withhold_the_next_line_even_at_the_tail_boundary() {
        for name in ["password=", "token: ", "DB-PASS = ", "\"auth\":", "api.key:", "CREDENTIAL=", "sec\x1b[0mret:"] {
            let text = format!("{name}\nerror: fixture\n{}", "ok\n".repeat(79));
            assert!(!tail(&text).contains("fixture"));
            assert!(screened(&text).rev().take(80).all(|s| !s.contains("fixture")));
        }
        assert!(tail("password=fixture\nerror: missing file").contains("error: missing file"));
    }

    #[test]
    fn a_complete_line_at_the_tail_boundary_survives_two_screens() {
        let text = format!("skip\ntest auth::login ... FAILED\n{}", "ok\n".repeat(79));
        assert!(tail(&tail(&text)).contains("test auth::login ... FAILED"));
    }

    #[test]
    fn no_fragment_after_a_capture_marker_is_public() {
        for fragment in ["cafe1234", "error: short", "abc.def", "0123456789abcdef"] {
            let text = format!("[output truncated]\n{fragment}\nerror: missing file");
            assert!(!tail(&text).contains(fragment));
            assert!(tail(&text).contains("missing file"));
            assert!(screened(&text).all(|s| !s.contains(fragment)));
        }
    }

    #[test]
    fn log_specific_guards_precede_clipping_and_cover_nested_assignments() {
        for line in [
            "error: https://ci-bot:fixture@forge.invalid/tree",
            "error: postgres://app:fixture@db.invalid",
            "db-PaSs = fixture",
            "Pwd=fixture;Initial Catalog=example",
            r#"{"auths":{"repo.invalid":{"auth":"fixture"}}}"#,
            "access.key: fixture",
            "client_CREDENTIALS = fixture",
            "error: db\u{200b}_pass=fixture",
            "error: embeddedghp_12345678901234567890",
            &format!("error: ssh-rsa {}", "TestBody".repeat(12)),
            &format!("error: {}", "abcd".repeat(16)),
            &format!("error: {} DB_PASS=fixture", "x ".repeat(240)),
        ] {
            assert_eq!(screened(line).next().as_deref(), Some(crate::mcp::WITHHELD));
        }
        for line in [
            format!("HEAD {}", "abcd".repeat(10)),
            format!("Digest: sha256:{}", "abcd".repeat(16)),
            format!("SHA512 = {}", "abcd".repeat(32)),
            "test forge::tests::a_long_snake_case_test_name_is_still_readable ... ok".into(),
            "error E7391 buffer exhausted".into(),
            "fatal: expected 3 bytes, got 1".into(),
        ] {
            assert_eq!(screened(&line).next().unwrap(), line);
        }
    }

    #[test]
    fn measure_build_logs() {
        let Some(dir) = std::env::var_os("FORGE_LOG_CORPUS").map(PathBuf::from) else { return };
        for name in ["build", "test", "clippy", "web"] {
            for suffix in ["", "-fail"] {
                let file = format!("{name}{suffix}.log");
                let text = fs::read_to_string(dir.join(&file)).unwrap();
                let start = Instant::now();
                let blocked: Vec<_> = screened(&text)
                    .enumerate()
                    .filter_map(|(i, line)| (line == crate::mcp::WITHHELD).then_some(i + 1))
                    .collect();
                // Report offsets instead of copying possible secrets into a test log.
                println!(
                    "{file} lines={} withheld={} micros={} lines_1_based={blocked:?}",
                    text.lines().count(),
                    blocked.len(),
                    start.elapsed().as_micros()
                );
                assert!(!text.is_empty());
            }
        }
    }

    #[test]
    fn a_key_block_cannot_swallow_the_surrounding_compiler_clues() {
        for kind in ["PRIVATE KEY", "private key"] {
            let text = format!(
                "error: invalid module\n-----BEGIN {kind}-----\nfixture\n-----END {kind}-----\n--> src/auth.rs:3:7"
            );
            assert_eq!(tail(&text), "error: invalid module\n[withheld]\n--> src/auth.rs:3:7");
        }
        assert_eq!(
            tail("fixture\n-----END PRIVATE KEY-----\nerror: missing module"),
            "[withheld]\nerror: missing module"
        );
    }

    #[test]
    fn a_tail_never_separates_key_material_from_its_delimiters() {
        let body = "TESTBODY".repeat(8);
        for text in [
            format!("-----BEGIN PRIVATE KEY-----\n{}-----END PRIVATE KEY-----", format!("{body}\n").repeat(150)),
            format!("[output truncated]\n{body}\n-----END PRIVATE KEY-----"),
            format!("[output truncated]\n{body}"),
        ] {
            assert!(screened(&text).all(|line| !line.contains("TESTBODY") && !line.contains("PRIVATE KEY")));
        }
    }

    #[test]
    fn only_opted_in_workers_share_bounded_screened_diagnostics() {
        let dir = crate::ops::tests::tmpdir();
        let mut ops = crate::ops::tests::load(&dir, serde_json::json!({})).unwrap();
        let Queue::Local(f) = &mut ops.jobs.as_mut().unwrap().queue else { unreachable!() };
        let snapshot = forge::encode(&[]);
        let req = JobRequest {
            repo: "app".into(),
            recipe: "build".into(),
            snapshot: hex(&Sha256::digest(&snapshot)),
            idempotency_key: "one".into(),
            origin: Origin::Mcp,
        };
        let mut j = f.receive_and_submit(&snapshot[..], &req).unwrap().job;
        j.state = JobState::Failed;
        j.output = Some(format!("{}\nerror: missing file\npassword=synthetic\n", "noise\n".repeat(10000)));
        assert!(f.diagnose(j.clone()).diagnostic.is_none());
        assert!(f.with_log(j.clone()).log.is_none());
        f.share_diagnostics = true;
        let mut old = j.clone();
        old.diagnostic = Some("error: DB_PASS=fixture".into());
        old.log = Some("error: postgres://app:fixture@db".into());
        old.error = Some("auth: fixture".into());
        old.dispatch_error = Some("access_key=fixture".into());
        let wire = serde_json::to_string(&redact(old)).unwrap();
        assert!(!wire.contains("fixture") && !wire.contains("synthetic"));
        let shared = f.with_log(f.diagnose(j));
        assert!(shared.output.is_none());
        assert_eq!(shared.diagnostic.as_deref(), Some("error: missing file"));
        let tail = shared.log.unwrap();
        assert!(tail.len() < 6200 && tail.contains("[output truncated]") && !tail.contains("synthetic"));
        fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod positions {
    use super::*;

    #[test]
    fn compiler_clues_are_not_credentials() {
        for clue in [
            "--> src/auth.rs:354:44",
            "test notes::tests::save_conflicts_and_clean_commits ... ok",
            "test fleet::tests::ssh_retry_requires_an_isolated_handshake_reset_and_stops_after_one_retry ... ok",
            "error: unknown start of token: \\u{201c}",
            "thread 'auth::tests::login_rejects_bad_password' panicked at src/auth.rs:355:62:",
            "test auth::tests::login_rejects_bad_password ... FAILED",
            "assertion failed: token refresh did not rotate key",
            "warning: unused variable: `password`",
            "Diff in /tmp/build/src/auth.rs:351:",
        ] {
            assert_eq!(tail(clue), clue);
        }
    }

    #[test]
    fn positional_credentials_are_hidden_even_in_an_error() {
        for line in [
            "error: bearer fixture",
            "ghp_aaaaaaaaaaa\rbbbbbbbbbbbbbbbbbbbbbb",
            "COOKIE: sid=fixture",
            "Set-Cookie: sid=fixture",
            "SESSIONID=fixture",
            "curl -u user:fixture https://host",
            "mysql -pfixture",
            "error: db_pass=fixture",
            "PASSWORD fixture",
            "https://fixture@host",
            "token: fixture",
        ] {
            assert_eq!(tail(line), crate::mcp::WITHHELD);
        }
    }
}

#[cfg(test)]
mod review {
    use super::*;

    #[test]
    fn credential_flags_take_the_next_argument() {
        for line in [
            "deploy --api-key V",
            "cli --client-secret fixture",
            "task --auth 'fixture'",
            "sshpass -p fixture ssh host",
            "+ /usr/bin/sshpass -p fixture scp source target",
            "run --access-token fixture",
            "run --DB_PASSWORD fixture",
        ] {
            assert_eq!(tail(line), crate::mcp::WITHHELD, "{line}");
        }
        for ordinary in
            ["missing --api-key", "usage: tool --client-secret", "cargo test -p forge", "tool --auth --help"]
        {
            assert_eq!(tail(ordinary), ordinary);
        }
    }

    #[test]
    fn positions_and_continuations() {
        for line in [
            "PHPSESSID: fixture12345",
            "curl -fsSu user:fixture12345 https://example.invalid",
            "API_TO\x08KEN=fixture12345",
            "api_key=\\\nfixture12345",
            "TOKEN = \\\n  fixture12345",
        ] {
            assert!(!tail(line).contains("fixture"), "{line}");
        }
    }

    #[test]
    fn compiler_clues_and_exceptions_are_not_assignments() {
        for line in [
            "KeyError: 'session_key'",
            "TokenExpiredError: token expired 30s ago",
            "error: invalid token: unexpected character",
            "AuthenticationFailed: cannot refresh session",
            "error: auth-service: Compilation failure",
            "  | -------------- doesn't satisfy `Key: Clone`",
            "2 | pub fn verify(password: &str, token: u32) -> bool { let secret = 4; true }",
            "    self.assertEqual(keys[\"rotated_key\"], 2)",
            "2 | let c = Config { token: String::new() };",
            " --> /rustc/20ddd01716a87c0fcf06ae4752d85a4abc15bcdf/library/std/src/thread/functions.rs:125:0",
            "  | +++++++++++++++++++++++++++++++++++++++++",
        ] {
            assert_eq!(tail(line), line.trim());
        }
    }
}
