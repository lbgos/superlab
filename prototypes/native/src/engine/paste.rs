//! Image paste into the focused editable field of a page. The caller has already checked
//! focus and editability in the page's isolated world, after an explicit native paste.
use super::{Browser, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;

const BYTES: usize = 32 << 20;
const SIDE: u32 = 4096;
const PIXELS: u64 = 8_000_000;

/// A PNG signature and IHDR within the agreed bounds. The image itself is not decoded here.
pub(super) fn valid(png: &[u8]) -> bool {
    if png.len() > BYTES
        || png.len() < 45
        || !png.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
        || !png.ends_with(b"\0\0\0\0IEND\xaeB`\x82")
    {
        return false;
    }
    let side = |at: usize| u32::from_be_bytes([png[at], png[at + 1], png[at + 2], png[at + 3]]);
    let (width, height) = (side(16), side(20));
    (1..=SIDE).contains(&width) && (1..=SIDE).contains(&height) && u64::from(width) * u64::from(height) <= PIXELS
}

// Keep bytes out of evaluated source and the shared Chromium clipboard. Only the
// same focused editor gets the File, and only its paste handlers decide what to do.
const DELIVER: &str = r#"function (encoded) {
    const target = globalThis.superlabPasteTarget?.deref();
    delete globalThis.superlabPasteTarget;
    if (!target?.isConnected || !target.matches(':focus') || !target.ownerDocument.hasFocus()
        || !document.hasFocus() || document.hidden) return;
    if (!target.isContentEditable && (target.matches(':disabled') || target.readOnly ||
        !(target.tagName === 'TEXTAREA' || (target.tagName === 'INPUT' && target.type === 'text')))) return;

    const raw = atob(encoded);
    const bytes = new Uint8Array(raw.length);
    for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
    const data = new DataTransfer();
    data.items.add(new File([bytes], 'image.png', {type: 'image/png'}));
    target.dispatchEvent(new ClipboardEvent('paste', {
        clipboardData: data, bubbles: true, cancelable: true, composed: true
    }));
}"#;

pub(super) fn deliver(browser: &mut Browser, session: &str, context: u64, png: Vec<u8>) -> Result<u64> {
    browser.send(
        session,
        "Runtime.callFunctionOn",
        json!({
            "executionContextId": context,
            "functionDeclaration": DELIVER,
            "arguments": [{"value": STANDARD.encode(png)}],
            "silent": true,
            "returnByValue": true
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::valid;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut data = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        data.extend(width.to_be_bytes());
        data.extend(height.to_be_bytes());
        data.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
        data.extend(b"\0\0\0\0IEND\xaeB`\x82");
        data
    }

    #[test]
    fn only_bounded_png_headers() {
        assert!(valid(&png(4096, 1953)));
        assert!(!valid(&png(4097, 1)));
        assert!(!valid(&png(4096, 1954)));
        assert!(!valid(&png(0, 10)));
        assert!(!valid(b"GIF89a"));
        assert!(!valid(&png(10, 10)[..33]));
        let mut oversized = png(1, 1);
        oversized.splice(33..33, std::iter::repeat_n(0, super::BYTES));
        assert!(!valid(&oversized));
    }
}
