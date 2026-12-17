use std::borrow::Cow;

fn sensitive(word: &str) -> bool {
    let key = word.trim_start_matches('-').to_ascii_lowercase();
    matches!(
        key.as_str(),
        "key" | "apikey" | "authorization" | "password" | "passwd" | "secret" | "token" | "cookie" | "bearer"
    ) || ["_key", "-key", "token", "password", "secret", "authorization", "cookie"]
        .iter()
        .any(|suffix| key.ends_with(suffix))
}

// A prose word after a colon stays readable; values with digits, symbols, quotes or capitals do not.
fn value_like(s: &str) -> bool {
    let token = s.split(|c: char| c.is_whitespace() || ",;&|}]".contains(c)).next().unwrap_or("");
    !token.is_empty() && token.chars().any(|c| !c.is_lowercase())
}

// Scan the original string before truncation or line wrapping, including quoted shell and JSON values.
pub(super) fn credentials(text: &str) -> Cow<'_, str> {
    let mut out = String::new();
    let mut copied = 0;
    let mut tail = text;
    let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    while let Some(start) = tail.find(word) {
        tail = &tail[start..];
        let n = tail.find(|c| !word(c)).unwrap_or(tail.len());
        let key = &tail[..n];
        tail = &tail[n..];
        if !sensitive(key) {
            continue;
        }
        let after = tail;
        let quoted = after.strip_prefix(['"', '\'']).unwrap_or(after);
        let trimmed = quoted.trim_start_matches([' ', '\t']);
        let value = if let Some((delim, rest)) = trimmed
            .strip_prefix('=')
            .map(|rest| (b'=', rest))
            .or_else(|| trimmed.strip_prefix(':').map(|rest| (b':', rest)))
        {
            let spaced = rest.starts_with([' ', '\t']);
            let mut v = rest.trim_start_matches([' ', '\t']);
            let continued = v.starts_with(['\n', '\r']);
            if continued {
                v = v.trim_start_matches(char::is_whitespace);
            }
            if v.is_empty()
                || !continued && (delim == b':' && !value_like(v) || delim == b'=' && spaced && !value_like(v))
            {
                continue;
            }
            v
        } else if key.starts_with("--") && after.starts_with([' ', '\t', '\n', '\r']) {
            let mut v = after.trim_start_matches([' ', '\t']);
            if v.starts_with(['\n', '\r']) {
                v = v.trim_start_matches(char::is_whitespace);
            }
            if v.is_empty() {
                continue;
            }
            v
        } else if key.eq_ignore_ascii_case("bearer") && after.starts_with([' ', '\t']) {
            let v = after.trim_start_matches([' ', '\t']);
            if v.is_empty() || !value_like(v) {
                continue;
            }
            v
        } else {
            continue;
        };
        let begin = text.len() - value.len();
        let auth = key.to_ascii_lowercase().ends_with("authorization") || key.to_ascii_lowercase().ends_with("cookie");
        let mut quoted = None;
        let mut escaped = false;
        let mut end = value.len();
        for (i, ch) in value.char_indices() {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if let Some(q) = quoted {
                if ch == q {
                    quoted = None;
                }
            } else if matches!(ch, '"' | '\'') && i == 0 {
                quoted = Some(ch);
            } else if matches!(ch, '\n' | '\r' | '"' | '\'') || !auth && (ch.is_whitespace() || ",;&|}]".contains(ch)) {
                end = i;
                break;
            }
        }
        out.push_str(&text[copied..begin]);
        out.push_str("••••");
        copied = begin + end;
        tail = &text[copied..];
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_keys_mask_assignments_and_headers_not_prose() {
        for prose in ["The bearer of good news", "The key: opens the door", "Authorization: required for admin"] {
            assert!(matches!(credentials(prose), Cow::Borrowed(_)), "{prose}");
        }
        for (input, expected) in [
            ("KEY=fake1 sky", "KEY=•••• sky"),
            ("Authorization: Bearer fake2", "Authorization: ••••"),
            ("{\"apiKey\":\"fake3\"}", "{\"apiKey\":••••}"),
            ("--password 'fake4 with spaces'", "--password ••••"),
            ("token=fake5&ok=yes", "token=••••&ok=yes"),
            ("MY_API_KEY='private value' sky", "MY_API_KEY=•••• sky"),
            ("Bearer fake6", "Bearer ••••"),
            ("Cookie: session=fake7", "Cookie: ••••"),
            ("password: hunter2", "password: ••••"),
        ] {
            assert_eq!(credentials(input), expected, "{input}");
        }
    }

    #[test]
    fn empty_values_mask_the_first_token_on_the_next_line() {
        for (input, expected) in [
            ("Authorization:\nBasic X", "Authorization:\n••••"),
            ("--password\nX", "--password\n••••"),
            ("key: \nvalue\nnext", "key: \n••••\nnext"),
        ] {
            assert_eq!(credentials(input), expected, "{input}");
        }
    }
}
