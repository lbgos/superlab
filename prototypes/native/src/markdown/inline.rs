use super::{Link, Resolver};
use std::rc::Rc;

#[derive(Default, Clone)]
pub(super) struct Run<'a> {
    pub text: &'a str,
    pub link: Option<Rc<str>>,
    pub code: bool,
    pub strong: bool,
    pub emphasis: bool,
}

// Stop at the next matching delimiter. A backtick after whitespace that starts a
// new word is usually the next opener in a paste with a missing closing tick.
fn span<'a>(before: &str, token: &str, rest: &'a str) -> Option<(&'a str, &'a str)> {
    let ch = token.as_bytes()[0] as char;
    let code = ch == '`';
    if code && before.ends_with(char::is_alphanumeric) && rest.starts_with(char::is_whitespace) {
        return None;
    }
    if !code && (rest.starts_with(char::is_whitespace) || ch == '_' && before.ends_with(char::is_alphanumeric)) {
        return None;
    }
    let mut start = 0;
    while let Some(pos) = rest[start..].find(ch) {
        let i = start + pos;
        let n = rest[i..].bytes().take_while(|&b| b == ch as u8).count();
        start = i + n;
        // Two touching code spans share a run of delimiters. Consume only
        // the closer here so the next opener is still visible to parse().
        if code
            && n == 2 * token.len()
            && i > 0
            && !rest[..i].ends_with(char::is_whitespace)
            && rest[start..].contains(token)
        {
            return Some((&rest[..i], &rest[i + token.len()..]));
        }
        if n != token.len() {
            continue;
        }
        let (body, after) = (&rest[..i], &rest[start..]);
        if !code && body.ends_with(char::is_whitespace) {
            return None;
        }
        if !code && (body.ends_with('\\') || ch == '_' && after.starts_with(char::is_alphanumeric)) {
            continue;
        }
        if body.trim().is_empty() || body.ends_with(char::is_whitespace) && (!code || !body.starts_with(' ')) {
            return None;
        }
        let body = if code && body.starts_with(' ') && body.ends_with(' ') { &body[1..i - 1] } else { body };
        return Some((body, after));
    }
    None
}

fn link<'a>(resolve: &Resolver<'_>, rest: &'a str) -> Option<(&'a str, Option<String>, &'a str)> {
    if let Some(rest) = rest.strip_prefix('[') {
        let end = rest.find(['[', ']'])?;
        let after = rest[end..].strip_prefix("]]")?;
        let inner = &rest[..end];
        let (target, label) = inner.split_once('|').unwrap_or((inner, inner));
        let target = target.split('#').next()?.trim();
        if target.is_empty() || label.trim().is_empty() {
            return None;
        }
        let url = resolve(Link::Wiki(target));
        return Some((label.trim(), url, after));
    }
    let end = rest.find(['[', ']'])?;
    let label = &rest[..end];
    let dest = rest[end..].strip_prefix("](")?;
    let mut depth = 0;
    for (i, ch) in dest.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' if depth == 0 => {
                let href = dest[..i].trim();
                return Some((if label.is_empty() { href } else { label }, resolve(Link::Href(href)), &dest[i + 1..]));
            }
            ')' => depth -= 1,
            '[' => break,
            _ => {}
        }
    }
    None
}

pub(super) fn inline<'a>(resolve: &Resolver<'_>, text: &'a str) -> Vec<Run<'a>> {
    let mut out = vec![];
    parse(resolve, Run { text, ..Run::default() }, &mut out, 0);
    out
}

// Inline syntax never crosses a source line or a table cell. Keep unmatched
// punctuation literal, including both underscores in ordinary identifiers.
fn parse<'a>(resolve: &Resolver<'_>, style: Run<'a>, out: &mut Vec<Run<'a>>, depth: usize) {
    let text = style.text;
    let mut rest = text;
    let mut plain = text;
    while depth < 4
        && let Some(i) = rest.find(['[', '`', '*', '_', '\\'])
    {
        rest = &rest[i..];
        let marker = rest.as_bytes()[0];
        let n = if marker == b'\\' { 1 } else { rest.bytes().take_while(|&b| b == marker).count() };
        let next = &rest[1..];
        let before = &text[..text.len() - rest.len()];
        let mut part = style.clone();
        let after;
        if marker == b'\\' && next.as_bytes().first().is_some_and(u8::is_ascii_punctuation) {
            part.text = &next[..1];
            after = &next[1..];
        } else if marker == b'['
            && style.link.is_none()
            && let Some((label, url, tail)) = link(resolve, next)
        {
            part.text = label;
            part.link = url.map(Rc::from);
            after = tail;
        } else if matches!(marker, b'`' | b'*' | b'_')
            && (n <= 3 || marker == b'`')
            && let Some((body, tail)) = span(before, &rest[..n], &rest[n..])
        {
            part.text = body;
            part.code = marker == b'`';
            part.strong |= !part.code && n >= 2;
            part.emphasis |= !part.code && n != 2;
            after = tail;
        } else {
            rest = &rest[n..];
            continue;
        }
        if plain.len() > rest.len() {
            out.push(Run { text: &plain[..plain.len() - rest.len()], ..style.clone() });
        }
        if part.code || marker == b'\\' || !part.text.contains(['`', '*', '_', '[', '\\']) {
            out.push(part);
        } else {
            parse(resolve, part, out, depth + 1);
        }
        rest = after;
        plain = after;
    }
    if !plain.is_empty() {
        out.push(Run { text: plain, ..style });
    }
}
