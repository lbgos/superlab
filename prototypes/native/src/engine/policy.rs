use super::{Profile, Result};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use percent_encoding::percent_decode_str;
use url::Url;

pub(super) const DENIED: &str = "Navigation blocked by browser policy.";
pub(super) const EXTENSION: &str = "chrome-extension";

pub(super) fn http(raw: &str) -> Option<Url> {
    if raw.len() > 16384 || raw.contains(['\n', '\r', '\t', '\\']) {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

/// A page of an extension with a well-formed ID. Installation is checked separately.
pub(super) fn extension_page(raw: &str) -> Option<Url> {
    if raw.len() > 16384 || raw.contains(['\n', '\r', '\t', '\\']) {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    (url.scheme() == EXTENSION
        && url.host_str().is_some_and(super::extensions::valid_id)
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

/// A document URL a tab can show: the web, or an extension page.
pub(super) fn page(raw: &str) -> Option<Url> {
    http(raw).or_else(|| extension_page(raw))
}

/// Scheme, host and port. Unlike `Url::origin`, two pages of one extension share it.
pub(super) fn site(url: &Url) -> String {
    format!("{}://{}:{}", url.scheme(), url.host_str().unwrap_or_default(), url.port_or_known_default().unwrap_or(0))
}

pub(super) fn pair(url: &Url) -> bool {
    let path = percent_decode_str(url.path()).decode_utf8_lossy();
    path.trim_matches(['/', '\\']).eq_ignore_ascii_case("pair")
}

fn sensitive(text: &str) -> bool {
    let text = percent_decode_str(text).decode_utf8_lossy();
    let lower = text.to_ascii_lowercase();
    if lower
        .match_indices('/')
        .any(|(i, _)| !lower[i + 1..].is_empty() && (lower[..i].ends_with("token") || lower[..i].ends_with("ticket")))
    {
        return true;
    }
    text.split(['?', '#', '&', ';', '/']).any(|part| {
        let Some((key, _)) = part.split_once('=') else { return false };
        let key = key.trim().to_ascii_lowercase().replace(['-', '_'], "");
        matches!(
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
        ) || key.ends_with("token")
            || key.ends_with("ticket")
            || key.starts_with("xamz")
            || key.starts_with("xgoog")
    })
}

pub(super) fn display(mut url: Url) -> String {
    if pair(&url) || sensitive(url.as_str()) {
        url.set_query(None);
        url.set_fragment(None);
        if sensitive(url.path()) {
            url.set_path("/");
        }
    }
    url.into()
}

pub(super) fn external(raw: &str) -> Option<String> {
    let url = http(raw)?;
    (!pair(&url) && !sensitive(url.as_str())).then(|| url.into())
}

#[test]
fn credential_links_are_neither_forwarded_nor_displayed() {
    for address in [
        "https://example.com/?authToken=sample",
        "https://example.com/#Ws%5FTiCket=sample",
        "https://example.com/callback/oneTimeToken%3Dsample",
        "https://example.com/callback/sessionToken/sample",
    ] {
        assert!(external(address).is_none());
        assert!(!display(http(address).unwrap()).contains("sample"));
    }
}

pub(super) fn title(raw: &str) -> String {
    if raw.contains("://") || sensitive(raw) || raw.to_lowercase().contains("/pair") {
        return String::new();
    }
    raw.chars().filter(|c| !c.is_control()).take(256).collect()
}

impl Profile {
    pub(super) fn normalized(self) -> Result<Self> {
        fn origin(raw: &str) -> Result<String> {
            let url = http(raw).ok_or(DENIED)?;
            if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
                return Err(DENIED);
            }
            Ok(url.origin().ascii_serialization())
        }
        let profile = match self {
            Self::T3(s) => Self::T3(origin(&s)?),
            Self::Space(s) => Self::Space(s),
        };
        if profile.key().is_empty() || profile.key().len() > 180 {
            return Err(DENIED);
        }
        Ok(profile)
    }

    fn key(&self) -> &str {
        match self {
            Self::Space(s) | Self::T3(s) => s,
        }
    }

    pub(super) fn partition(&self) -> String {
        let name = match self {
            Self::Space(_) => "space",
            Self::T3(_) => "t3",
        };
        format!("{name}-{}", URL_SAFE_NO_PAD.encode(self.key()))
    }

    pub(super) fn origin(&self) -> Option<&str> {
        match self {
            Self::Space(_) => None,
            Self::T3(s) => Some(s),
        }
    }

    /// Only ordinary Spaces load extensions. App profiles never do.
    pub(super) fn extensions(&self) -> bool {
        matches!(self, Self::Space(_))
    }

    pub(super) fn allows(&self, url: &Url, main: bool) -> bool {
        if pair(url) && (!main || self.origin().is_none()) {
            return false;
        }
        self.origin().is_none_or(|origin| url.origin().ascii_serialization() == origin)
    }

    pub(super) fn navigation(&self, address: &str, pairing: bool) -> Result<Url> {
        if self.extensions()
            && !pairing
            && let Some(url) = extension_page(address)
        {
            return Ok(url);
        }
        let url = http(address).ok_or(DENIED)?;
        let credential = pair(&url) && (url.query().is_some() || url.fragment().is_some());
        if self.allows(&url, true) && credential == pairing { Ok(url) } else { Err(DENIED) }
    }
}
