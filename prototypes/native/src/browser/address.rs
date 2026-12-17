// Keep raw input in the editor and guest command only. Every other consumer gets a safe URL.
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use url::{Host, Url};

pub(super) const MAX: usize = 4096;

fn http(text: &str) -> Option<Url> {
    if text.len() > MAX || text.contains(char::is_whitespace) || text.contains(char::is_control) {
        return None;
    }
    let url = Url::parse(text).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.has_host() && url.as_str().len() <= MAX).then_some(url)
}

fn parse(text: &str) -> Option<Url> {
    if text
        .split_once("://")
        .is_some_and(|(scheme, _)| scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)))
    {
        return http(text);
    }
    let mut url = http(&format!("http://{text}"))?;
    match url.host()? {
        Host::Ipv4(_) if !text.starts_with(url.host_str()?) => return None,
        Host::Domain(name) if name.contains('.') => url.set_scheme("https").ok()?,
        Host::Domain(name) if name != "localhost" && url.port().is_none() => return None,
        _ => {}
    }
    Some(url)
}

fn private(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => {
            ip.is_private()
                || ip.is_link_local()
                || ip.is_loopback()
                || matches!(ip.octets(), [0, ..] | [100, 64..=127, ..])
        }
        Some(Host::Domain(name)) => {
            let name = name.trim_end_matches('.');
            !name.contains('.')
                || [
                    "localhost",
                    "lan",
                    "local",
                    "localdomain",
                    "internal",
                    "intranet",
                    "corp",
                    "home",
                    "home.arpa",
                    "ts.net",
                    "test",
                    "example",
                    "invalid",
                ]
                .iter()
                .any(|s| name.strip_suffix(s).is_some_and(|p| p.is_empty() || p.ends_with('.')))
        }
        _ => true,
    }
}

fn user_info(url: &Url) -> bool {
    !url.username().is_empty() || url.password().is_some()
}

pub(super) fn pairing(url: &Url) -> bool {
    (url.query().is_some_and(|q| !q.is_empty()) || url.fragment().is_some_and(|f| !f.is_empty()))
        && percent_decode_str(url.path()).decode_utf8_lossy().trim_matches('/').eq_ignore_ascii_case("pair")
}

fn credential(name: &str) -> bool {
    let key = name.trim().to_ascii_lowercase().replace(['-', '_'], "");
    key.starts_with("xamz")
        || key.starts_with("xgoog")
        || key.ends_with("token")
        || key.ends_with("ticket")
        || matches!(
            key.as_str(),
            "auth"
                | "authorization"
                | "code"
                | "key"
                | "apikey"
                | "password"
                | "passwd"
                | "pwd"
                | "secret"
                | "clientsecret"
                | "sig"
                | "signature"
                | "session"
                | "sessionid"
                | "sid"
                | "otp"
                | "jwt"
        )
}

fn key_like(w: &str) -> bool {
    let s = w.as_bytes();
    (s.len() >= 32
        && s.iter().any(u8::is_ascii_uppercase)
        && s.iter().any(u8::is_ascii_lowercase)
        && s.iter().any(u8::is_ascii_digit))
        || (s.len() >= 20
            && (w.starts_with("AKIA")
                || ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_", "glpat-", "sk-"]
                    .iter()
                    .any(|p| w.starts_with(p))))
        || (s.len() >= 15 && w.starts_with("xox") && s[4] == b'-')
        || (w.starts_with("eyJ") && w.split('.').filter(|s| s.len() >= 8).count() >= 3)
}

fn secret(text: &str) -> bool {
    let decoded = percent_decode_str(text).decode_utf8_lossy();
    let lower = decoded.to_ascii_lowercase();
    // Also catch a pairing destination embedded in a redirect or a page title.
    if lower.match_indices(['?', '#']).any(|(i, _)| lower[..i].trim_end_matches('/').ends_with("/pair"))
        || (lower.contains("-----begin ") && lower.contains("private key-----"))
        || lower.match_indices('/').any(|(i, _)| {
            !lower[i + 1..].is_empty() && (lower[..i].ends_with("token") || lower[..i].ends_with("ticket"))
        })
    {
        return true;
    }
    for (i, _) in decoded.match_indices('=') {
        let name = decoded[..i]
            .trim_end()
            .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
            .next()
            .unwrap_or_default();
        if !name.is_empty() && credential(name) {
            return true;
        }
    }
    let mut auth = false;
    for word in decoded.split_whitespace() {
        if auth && word.len() >= 16 {
            return true;
        }
        auth = word.eq_ignore_ascii_case("bearer") || word.eq_ignore_ascii_case("basic");
        if word.split(|c: char| !c.is_ascii_alphanumeric() && !"+/_=.-".contains(c)).any(key_like)
            || word.split(['/', '=', '?', '#', '&', ':', ',', '(', ')']).any(key_like)
        {
            return true;
        }
        if word.contains('@') && !word.starts_with('@') {
            return true;
        }
    }
    false
}

pub(super) fn label(text: &str, max: usize) -> String {
    if text.len() > MAX || secret(text) {
        return String::new();
    }
    text.trim()
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        .take(max)
        .collect()
}

pub(super) fn safe(url: &Url) -> Url {
    let mut result = url.clone();
    let _ = result.set_username("");
    let _ = result.set_password(None);
    if pairing(url) {
        result.set_query(None);
        result.set_fragment(None);
    } else {
        if url.query_pairs().any(|(k, _)| credential(&k)) {
            result.set_query(None);
            for (k, v) in url.query_pairs().filter(|(k, _)| !credential(k)) {
                result.query_pairs_mut().append_pair(&k, &v);
            }
        }
        if url.fragment().is_some_and(|hash| {
            secret(hash) || url::form_urlencoded::parse(hash.as_bytes()).any(|(key, _)| credential(&key))
        }) {
            result.set_fragment(None);
        }
        if result.query().is_some_and(secret) {
            result.set_query(None);
        }
    }
    if secret(result.path()) {
        result.set_path("/");
    }
    result
}

pub(super) fn external(raw: &str) -> Option<Url> {
    http(raw).filter(|url| !user_info(url) && !pairing(url))
}

pub(super) fn short(raw: &str) -> &str {
    let base = raw.split(['?', '#']).next().unwrap_or_default().split_once("://").map_or(raw, |(_, s)| s);
    base.strip_prefix("www.").unwrap_or(base).trim_end_matches('/')
}

pub(super) fn template(raw: &str) -> Option<String> {
    const MARK: &str = "superlabterms";
    let text = raw.trim();
    if text.len() > 2048 || text.to_ascii_lowercase().contains(MARK) {
        return None;
    }
    let url = if text.contains("%s") {
        http(&text.replace("%s", MARK))?
    } else {
        let mut base = parse(text)?;
        if base.query().is_some() || base.fragment().is_some() {
            return None;
        }
        base.set_path(&format!("{}/search", base.path().trim_end_matches('/')));
        base.set_query(Some("q=superlabterms"));
        base
    };
    if url.scheme() != "https"
        || url.fragment().is_some()
        || user_info(&url)
        || url.host_str()?.contains(MARK)
        || url.as_str().matches(MARK).count() != 1
        || safe(&url) != url
    {
        return None;
    }
    Some(url.as_str().replace(MARK, "%s"))
}

pub(super) enum Choice {
    Open(Url),
    Search(Url, String),
}

pub(super) fn bang(text: &str) -> Option<(&str, &'static str)> {
    let word = text.split_whitespace().next()?;
    let key = word.strip_prefix('!')?;
    include_str!("../../assets/bangs.txt").lines().find_map(|line| {
        let (names, url) = line.split_once(' ')?;
        names.split(',').any(|name| key.eq_ignore_ascii_case(name)).then_some((word, url))
    })
}

fn search(text: &str, engine: Option<&str>) -> Option<Choice> {
    let terms = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let url = if let Some(template) = engine {
        const COMPONENT: &percent_encoding::AsciiSet =
            &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');
        let encoded = utf8_percent_encode(&terms, COMPONENT).to_string();
        external(&template.replace("%s", &encoded))?
    } else {
        Url::parse_with_params("https://html.duckduckgo.com/html/", &[("q", &terms)]).ok()?
    };
    (url.as_str().len() <= MAX).then_some(Choice::Search(url, terms))
}

fn filename(url: &Url) -> bool {
    const EXTENSIONS: &str = "js mjs cjs jsx ts tsx json htm html txt yaml yml toml css scss lock log ini cfg conf csv exe dll pdf png jpg jpeg gif svg webp";
    url.port().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && EXTENSIONS.split_whitespace().any(|e| url.host_str().unwrap_or_default().rsplit('.').next() == Some(e))
}

pub(super) fn choices(text: &str, engine: Option<&str>) -> Result<Vec<Choice>, &'static str> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(vec![]);
    }
    if text.len() > MAX {
        return Err("Address or search is too long.");
    }
    if let Some((scheme, rest)) = text.split_once(':') {
        let scheme = scheme.trim().to_ascii_lowercase();
        if matches!(
            scheme.as_str(),
            "javascript"
                | "vbscript"
                | "livescript"
                | "file"
                | "blob"
                | "about"
                | "view-source"
                | "filesystem"
                | "intent"
                | "mailto"
                | "chrome"
                | "chrome-extension"
                | "edge"
                | "moz-extension"
                | "resource"
                | "jar"
        ) || (scheme == "data" && (rest.contains('/') || rest.trim().starts_with([',', ';'])))
            || (rest.starts_with("//") && !matches!(scheme.as_str(), "http" | "https"))
        {
            return Err("Only http and https addresses open here.");
        }
    }
    if !text.contains(['/', '?', '#', ':', ' ']) && key_like(text) {
        return Err("Possible credential. Search blocked.");
    }
    if let Some(url) = parse(text) {
        if user_info(&url) {
            return Err("Addresses with a user name or password are blocked.");
        }
        let mut options = Vec::new();
        let file = filename(&url);
        if !text.contains("://")
            && !private(&url)
            && !secret(text)
            && !pairing(&url)
            && safe(&url) == url
            && let Some(find) = search(text, engine)
        {
            options.push(find);
        }
        if file {
            options.push(Choice::Open(url));
        } else {
            options.insert(0, Choice::Open(url));
        }
        return Ok(options);
    }
    if text.contains("://") || secret(text) {
        return Err("Possible credential or invalid address. Search blocked.");
    }
    for word in text.split_whitespace() {
        let word = word.trim_matches(['(', ')', ',', ';', '"', '\'']);
        let host = word.split([':', '/', '?', '#']).next().unwrap_or_default();
        if word.parse::<std::net::Ipv6Addr>().is_ok()
            || (host != word && host.contains('.') && parse(host).is_some_and(|u| private(&u)))
            || parse(word)
                .is_some_and(|u| private(&u) && !matches!(u.host_str(), Some("localhost" | "[::1]" | "127.0.0.1")))
        {
            return Err("This names a private address. Search blocked.");
        }
    }
    if let Some((name, template)) = bang(text) {
        let query = text[name.len()..].trim();
        if query.is_empty() {
            let mut home = Url::parse(template).map_err(|_| "Invalid bang.")?;
            home.set_path("/");
            home.set_query(None);
            return Ok(vec![Choice::Open(home)]);
        }
        return search(query, Some(template)).map(|s| vec![s]).ok_or("Too long to search.");
    }
    search(text, engine).map(|s| vec![s]).ok_or("Too long to search.")
}
