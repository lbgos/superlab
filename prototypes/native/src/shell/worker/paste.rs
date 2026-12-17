use crate::ui::ClipboardData;
use std::{
    io::Read,
    os::fd::AsRawFd,
    thread,
    time::{Duration, Instant},
};
use wl_clipboard_rs::{
    copy as clipboard_copy,
    paste::{self, ClipboardType, MimeType, Seat},
};
use x11rb::{
    COPY_FROM_PARENT, CURRENT_TIME,
    connection::Connection,
    protocol::{Event, xproto::*},
};

const MAX_TEXT: usize = 1024 * 1024;
const MAX_IMAGE: usize = 32 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_millis(1500);

pub(super) enum Content {
    Text(String),
    Png(Vec<u8>),
}

pub(super) enum Target {
    Field,
    Guest,
    Prompt,
}

pub(super) fn read(clipboard: &mut arboard::Clipboard, target: Target) -> Option<Content> {
    let guest = matches!(target, Target::Guest);
    let prompt = matches!(target, Target::Prompt);
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        let get = |mime| paste::get_contents(ClipboardType::Regular, Seat::Unspecified, mime);
        if guest && wayland_prefers_image() {
            let (pipe, _) = get(MimeType::Specific("image/png")).ok()?;
            return image(read_pipe(pipe, MAX_IMAGE)?);
        }
        match get(MimeType::Text) {
            Ok((pipe, _)) => return read_text(pipe).map(Content::Text),
            Err(paste::Error::NoMimeType) if guest => {
                let (pipe, _) = get(MimeType::Specific("image/png")).ok()?;
                return image(read_pipe(pipe, MAX_IMAGE)?);
            }
            Err(
                paste::Error::MissingProtocol { .. }
                | paste::Error::SocketOpenError(_)
                | paste::Error::WaylandConnection(_),
            ) => {}
            Err(_) => return None,
        }
    }
    x11(clipboard, guest, prompt)
}

fn is_plain_text(mime: &str) -> bool {
    mime.get(..10).is_some_and(|prefix| prefix.eq_ignore_ascii_case("text/plain"))
        || mime.eq_ignore_ascii_case("UTF8_STRING")
        || mime.eq_ignore_ascii_case("TEXT")
        || mime.eq_ignore_ascii_case("STRING")
}

// An image copied from Chromium can also advertise text/html. Plain text still
// wins when it is offered, but HTML alone must not hide an image on explicit guest paste.
fn prefers_image(types: &[String]) -> bool {
    types.iter().any(|m| m.eq_ignore_ascii_case("image/png")) && !types.iter().any(|m| is_plain_text(m))
}

fn wayland_prefers_image() -> bool {
    let Ok(types) = paste::get_mime_types_ordered(ClipboardType::Regular, Seat::Unspecified) else {
        return false;
    };
    prefers_image(&types)
}

pub(super) fn write(owner: &mut arboard::Clipboard, mut data: Vec<ClipboardData>) -> bool {
    if data.len() == 1 && is_plain_text(&data[0].mime) {
        let entry = data.pop().unwrap();
        return read_text(entry.pipe).is_some_and(|text| !text.is_empty() && owner.set_text(text).is_ok());
    }
    let Some(entries) = read_entries(data) else { return false };
    let mut entries: Vec<_> = entries.into_iter().filter(|(_, bytes)| !bytes.is_empty()).collect();
    if entries.is_empty() {
        return false;
    }
    entries.sort_by_key(|(mime, _)| !is_plain_text(mime));
    if wayland_available() {
        return wayland_write(entries);
    }
    x11_write(owner, entries)
}

fn read_entries(data: Vec<ClipboardData>) -> Option<Vec<(String, Vec<u8>)>> {
    read_entries_within(data, MAX_IMAGE)
}

fn read_entries_within(data: Vec<ClipboardData>, limit: usize) -> Option<Vec<(String, Vec<u8>)>> {
    let handles: Vec<_> =
        data.into_iter().map(|entry| thread::spawn(move || (entry.mime, read_pipe(entry.pipe, limit)))).collect();
    let mut entries = Vec::with_capacity(handles.len());
    let mut total = 0usize;
    let mut ok = true;
    for handle in handles {
        let (mime, bytes) = handle.join().ok()?;
        let Some(bytes) = bytes else {
            ok = false;
            continue;
        };
        total = match total.checked_add(bytes.len()) {
            Some(total) if total <= limit => total,
            _ => {
                ok = false;
                continue;
            }
        };
        entries.push((mime, bytes));
    }
    ok.then_some(entries)
}

fn wayland_available() -> bool {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return false;
    }
    !matches!(
        wl_clipboard_rs::utils::is_primary_selection_supported(),
        Err(wl_clipboard_rs::utils::PrimarySelectionCheckError::MissingProtocol
            | wl_clipboard_rs::utils::PrimarySelectionCheckError::SocketOpenError(_)
            | wl_clipboard_rs::utils::PrimarySelectionCheckError::WaylandConnection(_)
            | wl_clipboard_rs::utils::PrimarySelectionCheckError::WaylandCommunication(_)
            | wl_clipboard_rs::utils::PrimarySelectionCheckError::NoSeats)
    )
}

fn wayland_write(entries: Vec<(String, Vec<u8>)>) -> bool {
    let mut options = clipboard_copy::Options::new();
    options.omit_additional_text_mime_types(!entries.iter().any(|(mime, _)| is_plain_text(mime)));
    let sources = entries
        .into_iter()
        .map(|(mime, bytes)| clipboard_copy::MimeSource {
            source: clipboard_copy::Source::Bytes(bytes.into_boxed_slice()),
            mime_type: clipboard_copy::MimeType::Specific(mime),
        })
        .collect();
    options.copy_multi(sources).is_ok()
}

fn x11_write(owner: &mut arboard::Clipboard, entries: Vec<(String, Vec<u8>)>) -> bool {
    let Some(text) = entries
        .iter()
        .find(|(mime, _)| is_plain_text(mime))
        .and_then(|(_, bytes)| String::from_utf8(bytes.clone()).ok())
    else {
        return entries.iter().any(|(mime, _)| mime.eq_ignore_ascii_case("image/png")) && x11_image(entries);
    };
    if entries.len() == 1 || entries.iter().all(|(mime, _)| is_plain_text(mime)) {
        return !text.is_empty() && owner.set_text(text).is_ok();
    }
    if let Some((_, bytes)) = entries.iter().find(|(mime, _)| mime.eq_ignore_ascii_case("text/html"))
        && let Ok(html) = String::from_utf8(bytes.clone())
    {
        return owner.set_html(html, Some(text)).is_ok();
    }
    !text.is_empty() && owner.set_text(text).is_ok()
}

fn x11_image(entries: Vec<(String, Vec<u8>)>) -> bool {
    // X11 fallback is outside the Wayland proxy path. Serve explicit MIME data on the selection.
    use x11rb::{
        COPY_FROM_PARENT, CURRENT_TIME,
        connection::Connection,
        protocol::{Event, xproto::*},
        wrapper::ConnectionExt,
    };
    let Ok((conn, screen)) = x11rb::connect(None) else { return false };
    let atom = |name: &[u8]| -> Option<Atom> { Some(conn.intern_atom(false, name).ok()?.reply().ok()?.atom) };
    let (Some(clipboard), Some(targets_atom), Some(atom_type)) = (atom(b"CLIPBOARD"), atom(b"TARGETS"), atom(b"ATOM"))
    else {
        return false;
    };
    let Some(root) = conn.setup().roots.get(screen).map(|r| r.root) else { return false };
    let Ok(window) = conn.generate_id() else { return false };
    if conn
        .create_window(
            0,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            COPY_FROM_PARENT,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY),
        )
        .is_err()
    {
        return false;
    }
    let mut data = Vec::new();
    for (mime, bytes) in entries {
        if let Some(atom) = atom(mime.as_bytes()) {
            data.push((atom, bytes));
        }
    }
    if data.is_empty() {
        return false;
    }
    if conn.set_selection_owner(window, clipboard, CURRENT_TIME).is_err() || conn.flush().is_err() {
        return false;
    }
    thread::spawn(move || {
        let mut targets = data.iter().map(|(atom, _)| *atom).collect::<Vec<_>>();
        targets.push(targets_atom);
        while let Ok(event) = conn.wait_for_event() {
            match event {
                Event::SelectionClear(e) if e.selection == clipboard => break,
                Event::SelectionRequest(e) if e.selection == clipboard => {
                    let mut property = e.property;
                    let mut success = false;
                    if e.target == targets_atom {
                        success = conn
                            .change_property32(PropMode::REPLACE, e.requestor, e.property, atom_type, &targets)
                            .is_ok();
                    } else if let Some((_, bytes)) = data.iter().find(|(atom, _)| *atom == e.target) {
                        success =
                            conn.change_property8(PropMode::REPLACE, e.requestor, e.property, e.target, bytes).is_ok();
                    }
                    if !success {
                        property = AtomEnum::NONE.into();
                    }
                    let _ = conn.send_event(
                        false,
                        e.requestor,
                        EventMask::NO_EVENT,
                        SelectionNotifyEvent {
                            response_type: SELECTION_NOTIFY_EVENT,
                            sequence: e.sequence,
                            time: e.time,
                            requestor: e.requestor,
                            selection: e.selection,
                            target: e.target,
                            property,
                        },
                    );
                    if conn.flush().is_err() {
                        break;
                    }
                }
                _ => {}
            }
        }
    });
    true
}

// Bound the wire payload and dimensions before passing it to Chromium.
// arboard's image API would decompress the entire image first.
fn image(bytes: Vec<u8>) -> Option<Content> {
    valid_size(&bytes).then_some(Content::Png(bytes))
}

fn valid_size(bytes: &[u8]) -> bool {
    if bytes.len() > MAX_IMAGE
        || bytes.len() < 45
        || !bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
        || !bytes.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82")
    {
        return false;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
    (1..=4096).contains(&width) && (1..=4096).contains(&height) && width * height <= 8_000_000
}

fn wait(source: &impl AsRawFd, deadline: Instant) -> Option<i16> {
    let timeout = deadline.checked_duration_since(Instant::now())?;
    let mut poll = libc::pollfd { fd: source.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd referring to a live descriptor, borrowed for this call.
    (unsafe { libc::poll(&mut poll, 1, timeout.as_millis() as i32) } > 0).then_some(poll.revents)
}

pub(super) fn read_text(pipe: impl Read + AsRawFd) -> Option<String> {
    String::from_utf8(read_pipe(pipe, MAX_TEXT)?).ok()
}

fn read_pipe(mut pipe: impl Read + AsRawFd, limit: usize) -> Option<Vec<u8>> {
    let deadline = Instant::now() + TIMEOUT;
    let mut bytes = Vec::new();
    let mut buf = [0; 16384];
    loop {
        let events = wait(&pipe, deadline)?;
        // At the exact cap, EOF is reported as a hangup with no readable
        // bytes. Any remaining payload refuses the entire paste.
        if bytes.len() == limit {
            return (events & (libc::POLLIN | libc::POLLHUP) == libc::POLLHUP).then_some(bytes);
        }
        let count = buf.len().min(limit - bytes.len());
        let n = pipe.read(&mut buf[..count]).ok()?;
        if n == 0 {
            return Some(bytes);
        }
        bytes.extend_from_slice(&buf[..n]);
    }
}

fn x11(owner: &mut arboard::Clipboard, guest: bool, prompt: bool) -> Option<Content> {
    let (conn, screen) = x11rb::connect(None).ok()?;
    let atom = |name: &[u8]| Some(conn.intern_atom(false, name).ok()?.reply().ok()?.atom);
    let (clipboard, png, incr) = (atom(b"CLIPBOARD")?, atom(b"image/png")?, atom(b"INCR")?);
    let window = conn.generate_id().ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    conn.create_window(
        0,
        window,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        COPY_FROM_PARENT,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )
    .ok()?;
    // Ask which formats are actually advertised. Some X11 owners (including
    // xclip) return arbitrary image bytes even for a UTF8_STRING request.
    let targets = atom(b"TARGETS")?;
    let utf8 = atom(b"UTF8_STRING")?;
    let text = atom(b"text/plain")?;
    let deadline = Instant::now() + TIMEOUT;
    conn.convert_selection(window, clipboard, targets, targets, CURRENT_TIME).ok()?;
    conn.flush().ok()?;
    if selection(&conn, window, clipboard, targets, deadline)? {
        let types = conn.get_property(true, window, targets, AtomEnum::ATOM, 0, 1024).ok()?.reply().ok()?;
        let has = |kind| types.value32().is_some_and(|mut values| values.any(|v| v == kind));
        if has(png) && !has(utf8) && !has(text) {
            if !guest {
                return None;
            }
            conn.convert_selection(window, clipboard, png, png, CURRENT_TIME).ok()?;
            conn.flush().ok()?;
            if !selection(&conn, window, clipboard, png, deadline)? {
                return None;
            }
            return image(read_property(&conn, window, png, incr, deadline, MAX_IMAGE)?);
        }
    }
    if prompt {
        // arboard allocates the entire selection before returning get_text.
        conn.convert_selection(window, clipboard, utf8, utf8, CURRENT_TIME).ok()?;
        conn.flush().ok()?;
        if !selection(&conn, window, clipboard, utf8, deadline)? {
            return None;
        }
        let raw = read_property(&conn, window, utf8, incr, deadline, crate::engine::MAX_PROMPT)?;
        return String::from_utf8(raw).ok().map(Content::Text);
    }
    owner.get_text().ok().filter(|s| s.len() <= MAX_TEXT).map(Content::Text)
}

fn selection(
    conn: &x11rb::rust_connection::RustConnection,
    window: Window,
    clipboard: Atom,
    format: Atom,
    deadline: Instant,
) -> Option<bool> {
    while Instant::now() < deadline {
        match conn.poll_for_event().ok()? {
            None => {
                wait(conn.stream(), deadline)?;
            }
            Some(Event::SelectionNotify(e))
                if e.requestor == window && e.selection == clipboard && e.target == format =>
            {
                return Some(e.property == format);
            }
            _ => {}
        }
    }
    None
}

fn read_property(
    conn: &x11rb::rust_connection::RustConnection,
    window: Window,
    target: Atom,
    incr: Atom,
    deadline: Instant,
    limit: usize,
) -> Option<Vec<u8>> {
    // For INCR transfers, deleting each property signals readiness for the
    // next chunk. Never allocate based on a size supplied by the owner.
    let mut incremental = false;
    let mut bytes = Vec::new();
    while Instant::now() < deadline {
        if incremental {
            match conn.poll_for_event().ok()? {
                None => {
                    wait(conn.stream(), deadline)?;
                    continue;
                }
                Some(Event::PropertyNotify(e))
                    if e.window == window && e.atom == target && e.state == Property::NEW_VALUE => {}
                _ => continue,
            }
        }
        // X11 lengths are in four-byte units. Check an unaligned last
        // chunk before asking X for the remaining words.
        if bytes.len() % 4 != 0 {
            let size = conn.get_property(false, window, target, AtomEnum::ANY, 0, 0).ok()?.reply().ok()?.bytes_after;
            if size as usize > limit - bytes.len() {
                return None;
            }
        }
        let words = (limit - bytes.len()).div_ceil(4) as u32;
        let part = conn.get_property(true, window, target, AtomEnum::ANY, 0, words).ok()?.reply().ok()?;
        if part.bytes_after != 0 || bytes.len() + part.value.len() > limit {
            return None;
        }
        if !incremental && part.type_ == incr {
            incremental = true;
            continue;
        }
        if part.type_ != target || part.format != 8 {
            return None;
        }
        bytes.extend_from_slice(&part.value);
        if !incremental || part.value.is_empty() {
            return Some(bytes);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_pipe_requires_complete_utf8_within_the_text_limit() {
        use std::io::Write;
        let transfer = |bytes: Vec<u8>| {
            let (read, mut write) = std::io::pipe().unwrap();
            let writer = std::thread::spawn(move || write.write_all(&bytes));
            let text = read_text(read);
            writer.join().unwrap().unwrap();
            text
        };
        assert_eq!(transfer("Привіт".as_bytes().to_vec()).as_deref(), Some("Привіт"));
        assert_eq!(transfer(vec![b'a'; MAX_TEXT]).unwrap().len(), MAX_TEXT);
        assert!(transfer(vec![b'a'; MAX_TEXT + 1]).is_none());
        assert!(transfer(vec![0xff]).is_none());
    }

    #[test]
    fn multi_representation_clipboard_requires_complete_bytes_within_the_cap() {
        use std::io::Write;
        let transfer = |items: &[(&str, &[u8])], limit: usize| {
            let mut writers = Vec::new();
            let mut data = Vec::new();
            for (mime, bytes) in items {
                let (reader, mut writer) = std::io::pipe().unwrap();
                let bytes = bytes.to_vec();
                writers.push(std::thread::spawn(move || writer.write_all(&bytes)));
                data.push(ClipboardData { mime: (*mime).into(), pipe: reader });
            }
            let entries = read_entries_within(data, limit);
            for writer in writers {
                writer.join().unwrap().unwrap();
            }
            entries
        };
        let png = [1u8, 2, 3, 4];
        let html = *b"<p>x</p>";
        let entries = transfer(&[("text/html", &html), ("image/png", &png)], 16).unwrap();
        assert_eq!(entries, vec![("text/html".into(), html.to_vec()), ("image/png".into(), png.to_vec())]);
        assert!(transfer(&[("text/html", &html), ("image/png", &png)], 9).is_none());
        assert!(transfer(&[("image/png", &[0; 9])], 8).is_none());
        assert_eq!(transfer(&[("image/png", &[0; 8])], 8).unwrap()[0].1.len(), 8);
    }

    #[test]
    fn plain_text_and_html_offers_are_distinguished() {
        assert!(is_plain_text("text/plain;charset=utf-8"));
        assert!(is_plain_text("UTF8_STRING"));
        assert!(!is_plain_text("text/html"));
        assert!(!is_plain_text("image/png"));
        let types = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(prefers_image(&types(&["image/png", "text/html"])));
        assert!(prefers_image(&types(&["image/png"])));
        assert!(!prefers_image(&types(&["image/png", "text/plain"])));
        assert!(!prefers_image(&types(&["text/html"])));
    }

    #[test]
    fn reject_oversized_or_truncated_images_before_decoding() {
        let mut bytes = tiny_skia::Pixmap::new(1, 1).unwrap().encode_png().unwrap();
        assert!(valid_size(&bytes));
        assert!(!valid_size(&bytes[..bytes.len() - 1]));
        for (w, h) in [(4097u32, 1u32), (1, 4097), (4096, 2000), (0, 1), (u32::MAX, u32::MAX)] {
            bytes[16..20].copy_from_slice(&w.to_be_bytes());
            bytes[20..24].copy_from_slice(&h.to_be_bytes());
            assert!(!valid_size(&bytes));
        }
    }
}
