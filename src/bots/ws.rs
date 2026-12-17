//! RFC 6455 over loopback TCP or a verified TLS child. No upgrade data in errors.
use std::io::{Read, Write};
use std::net::Shutdown;
use std::net::{TcpStream, ToSocketAddrs};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::{net::UnixStream, process::CommandExt};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

/// RFC 6455's key suffix for `Sec-WebSocket-Accept`.
const GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_HEAD: usize = 16 << 10;
/// Largest message accepted from the server.
const MAX_FRAME: usize = 4 << 20;
const MAX_MESSAGE: usize = 4 << 20;
const TEXT: u8 = 0x1;
const BINARY: u8 = 0x2;
const CONTINUATION: u8 = 0x0;
const CLOSE: u8 = 0x8;
const PING: u8 = 0x9;
const PONG: u8 = 0xA;

enum Wire {
    Local(TcpStream),
    Tls(UnixStream),
}

pub struct Socket {
    stream: Wire,
    child: Option<Child>,
    deadline: Instant,
    /// Bytes read past what has been consumed.
    buf: Vec<u8>,
}

impl Drop for Socket {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Socket {
    /// Opens `authority` (`host:port`) and upgrades `target` (path and query). Errors never name
    /// `target`, which may carry a ticket.
    pub fn connect(authority: &str, target: &str, deadline: Instant) -> Result<Self> {
        let mut last = None;
        let mut stream = None;
        for addr in authority.to_socket_addrs().context("resolve bots origin")? {
            ensure!(addr.ip().is_loopback(), "plain WebSocket requires loopback");
            match TcpStream::connect_timeout(&addr, remaining(deadline)?) {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(e) => last = Some(e),
            }
        }
        let stream = match (stream, last) {
            (Some(s), _) => s,
            (None, Some(e)) => return Err(e).context("connect to bots origin"),
            (None, None) => bail!("bots origin resolves to no address"),
        };
        let _ = stream.set_nodelay(true);
        Self::upgrade(Wire::Local(stream), None, authority, target, deadline)
    }

    pub fn tls(exe: &Path, authority: &str, ca: Option<&Path>, target: &str, deadline: Instant) -> Result<Self> {
        let name = crate::config::strip_port(authority).trim_matches(['[', ']']);
        let verify = if name.parse::<std::net::IpAddr>().is_ok() { "-verify_ip" } else { "-verify_hostname" };
        let (parent, peer) = UnixStream::pair()?;
        let mut cmd = Command::new(exe);
        cmd.env_clear()
            .args([
                "s_client",
                "-quiet",
                "-ign_eof",
                "-nocommands",
                "-verify_return_error",
                "-connect",
                authority,
                "-servername",
                name,
                verify,
                name,
            ])
            .stdin(Stdio::from(OwnedFd::from(peer.try_clone()?)))
            .stdout(Stdio::from(OwnedFd::from(peer)))
            .stderr(Stdio::null());
        if let Some(ca) = ca {
            cmd.arg("-CAfile").arg(ca).args(["-no-CApath", "-no-CAstore"]);
        }
        let parent_pid = std::process::id();
        // SAFETY: only async-signal-safe syscalls before exec. Check the race with parent exit.
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong, 0, 0, 0) != 0
                    || libc::getppid() as u32 != parent_pid
                {
                    return Err(std::io::Error::from_raw_os_error(libc::ECHILD));
                }
                Ok(())
            });
        }
        let child = cmd.spawn()?;
        drop(cmd);
        Self::upgrade(Wire::Tls(parent), Some(child), authority, target, deadline)
    }

    fn upgrade(stream: Wire, child: Option<Child>, authority: &str, target: &str, deadline: Instant) -> Result<Self> {
        let mut socket = Self { stream, child, deadline, buf: Vec::new() };
        let key = base64(&random::<16>()?);
        let request = format!(
            "GET {target} HTTP/1.1\r\nHost: {authority}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        socket.write(request.as_bytes()).context("send upgrade")?;
        drop(request);
        let head = socket.read_head()?;
        check_upgrade(&head, &key)?;
        Ok(socket)
    }

    pub fn cancel_handle(&self) -> Result<Box<dyn FnOnce() + Send + Sync>> {
        macro_rules! handle {
            ($s:expr) => {{
                let copy = $s.try_clone()?;
                Ok(Box::new(move || {
                    let _ = copy.shutdown(Shutdown::Both);
                }))
            }};
        }
        match &self.stream {
            Wire::Local(s) => handle!(s),
            Wire::Tls(s) => handle!(s),
        }
    }

    pub fn wait(&mut self, until: Instant) -> Result<bool> {
        self.deadline = until + Duration::from_secs(5);
        if !self.buf.is_empty() {
            return Ok(true);
        }
        let fd = match &self.stream {
            Wire::Local(s) => s.as_raw_fd(),
            Wire::Tls(s) => s.as_raw_fd(),
        };
        let mut fds = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let ms = until.saturating_duration_since(Instant::now()).as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: one initialized pollfd, and the stream stays open throughout the call.
        let ready = unsafe { libc::poll(&mut fds, 1, ms) };
        ensure!(ready >= 0, "socket wait failed");
        Ok(ready > 0)
    }

    /// Sends one text message in a single masked frame.
    pub fn send_text(&mut self, text: &str) -> Result<()> {
        ensure!(text.len() <= MAX_FRAME, "frame too large");
        let frame = frame(TEXT, text.as_bytes(), random()?);
        self.write(&frame)
    }

    /// The next whole data message as UTF-8. Pings are answered; a close or the deadline is an error.
    pub fn recv_text(&mut self) -> Result<String> {
        let mut message: Option<Vec<u8>> = None;
        loop {
            let (fin, opcode, payload) = self.read_frame()?;
            match opcode {
                PING => self.write(&frame(PONG, &payload, random()?))?,
                PONG => {}
                CLOSE => bail!("the bots server closed the socket"),
                TEXT | BINARY if message.is_none() => message = Some(payload),
                CONTINUATION if message.is_some() => {
                    let m = message.as_mut().expect("checked");
                    ensure!(m.len() + payload.len() <= MAX_MESSAGE, "message too large");
                    m.extend_from_slice(&payload);
                }
                _ => bail!("unexpected frame opcode {opcode}"),
            }
            if fin && matches!(opcode, TEXT | BINARY | CONTINUATION) {
                let bytes = message.take().expect("data frame started a message");
                return String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("message is not UTF-8"));
            }
        }
    }

    /// Sends a close frame; the connection drops with `self`.
    pub fn close(mut self) {
        if let Ok(mask) = random() {
            let _ = self.write(&frame(CLOSE, &1000u16.to_be_bytes(), mask));
        }
    }

    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        let timeout = Some(remaining(self.deadline)?);
        match &mut self.stream {
            Wire::Local(s) => {
                s.set_write_timeout(timeout)?;
                s.write_all(bytes)?;
            }
            Wire::Tls(s) => {
                s.set_write_timeout(timeout)?;
                s.write_all(bytes)?;
            }
        }
        Ok(())
    }

    /// Reads until `buf` holds at least `n` bytes.
    fn fill(&mut self, n: usize) -> Result<()> {
        let mut chunk = [0u8; 8192];
        while self.buf.len() < n {
            let timeout = Some(remaining(self.deadline)?);
            let got = match &mut self.stream {
                Wire::Local(s) => {
                    s.set_read_timeout(timeout)?;
                    s.read(&mut chunk)?
                }
                Wire::Tls(s) => {
                    s.set_read_timeout(timeout)?;
                    s.read(&mut chunk)?
                }
            };
            ensure!(got > 0, "the bots server closed the connection");
            self.buf.extend_from_slice(&chunk[..got]);
        }
        Ok(())
    }

    fn take(&mut self, n: usize) -> Result<Vec<u8>> {
        self.fill(n)?;
        Ok(self.buf.drain(..n).collect())
    }

    /// The HTTP response head up to its blank line; later bytes stay buffered.
    fn read_head(&mut self) -> Result<String> {
        loop {
            if let Some(end) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                ensure!(end + 4 <= MAX_HEAD, "upgrade reply too large");
                let head = self.buf.drain(..end + 4).collect::<Vec<u8>>();
                return String::from_utf8(head).map_err(|_| anyhow::anyhow!("upgrade reply is not text"));
            }
            ensure!(self.buf.len() < MAX_HEAD, "upgrade reply too large");
            let want = self.buf.len() + 1;
            self.fill(want)?;
        }
    }

    fn read_frame(&mut self) -> Result<(bool, u8, Vec<u8>)> {
        let head = self.take(2)?;
        let (fin, opcode) = (head[0] & 0x80 != 0, head[0] & 0x0F);
        ensure!(head[0] & 0x70 == 0, "frame uses an extension");
        ensure!(head[1] & 0x80 == 0, "server frames must not be masked");
        let len = match head[1] & 0x7F {
            126 => u64::from(u16::from_be_bytes(self.take(2)?.try_into().expect("2 bytes"))),
            127 => u64::from_be_bytes(self.take(8)?.try_into().expect("8 bytes")),
            n => u64::from(n),
        };
        if opcode >= CLOSE {
            ensure!(fin && len <= 125, "malformed control frame");
        }
        ensure!(len <= MAX_FRAME as u64, "frame too large");
        ensure!(
            match head[1] & 0x7f {
                126 => len >= 126,
                127 => len > 65535,
                _ => true,
            },
            "noncanonical frame size"
        );
        Ok((fin, opcode, self.take(len as usize)?))
    }
}

fn remaining(deadline: Instant) -> Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    ensure!(!left.is_zero(), "timed out");
    Ok(left)
}

/// A 101 reply that accepts `key` and adds no extension or subprotocol.
fn check_upgrade(head: &str, key: &str) -> Result<()> {
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap_or_default();
    ensure!(status.starts_with("HTTP/1.1 101 "), "the bots server refused the upgrade");
    let mut accept = None;
    let (mut upgrade, mut connection) = (false, false);
    for line in lines.filter(|l| !l.is_empty()) {
        let (name, value) = line.split_once(':').context("malformed upgrade header")?;
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "upgrade" => upgrade = value.eq_ignore_ascii_case("websocket"),
            "connection" => connection = value.split(',').any(|t| t.trim().eq_ignore_ascii_case("upgrade")),
            "sec-websocket-accept" => accept = Some(value.to_owned()),
            "sec-websocket-extensions" | "sec-websocket-protocol" => bail!("unsupported upgrade header"),
            _ => {}
        }
    }
    ensure!(upgrade && connection, "the upgrade reply is not a WebSocket upgrade");
    ensure!(accept.as_deref() == Some(accept_for(key).as_str()), "the upgrade reply has the wrong accept key");
    Ok(())
}

fn accept_for(key: &str) -> String {
    let mut input = key.as_bytes().to_vec();
    input.extend_from_slice(GUID);
    base64(&sha1(&input))
}

/// One final client frame: masked, with the shortest length form.
fn frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | opcode);
    match payload.len() {
        n @ 0..=125 => out.push(0x80 | n as u8),
        n @ 126..=0xFFFF => {
            out.push(0x80 | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(0x80 | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(&mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    out
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0u8; N];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 0x3F) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// SHA-1, used only for the handshake's accept key as RFC 6455 requires.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 80];
        for (i, word) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes(word.try_into().expect("4 bytes"));
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, x) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn handshake_key_matches_rfc_6455() {
        assert_eq!(accept_for("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        let hex: String = sha1(b"abc").iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn frames_are_masked_with_the_shortest_length() {
        let small = frame(TEXT, b"hi", [1, 2, 3, 4]);
        assert_eq!(small, [0x81, 0x82, 1, 2, 3, 4, b'h' ^ 1, b'i' ^ 2]);
        let mid = frame(TEXT, &[0; 200], [0; 4]);
        assert_eq!(&mid[..4], &[0x81, 0x80 | 126, 0, 200]);
        let big = frame(TEXT, &vec![0; 70_000], [0; 4]);
        assert_eq!(&big[..10], &[0x81, 0x80 | 127, 0, 0, 0, 0, 0, 1, 0x11, 0x70]);
    }

    #[test]
    fn upgrade_reply_must_accept_our_key_without_extensions() {
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        let ok = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                  Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n";
        assert!(check_upgrade(ok, key).is_ok());
        assert!(check_upgrade(&ok.replace("s3pP", "XXXX"), key).is_err());
        assert!(check_upgrade(&ok.replace("101 Switching Protocols", "401 Unauthorized"), key).is_err());
        let deflate = ok.replace("\r\n\r\n", "\r\nSec-WebSocket-Extensions: permessage-deflate\r\n\r\n");
        assert!(check_upgrade(&deflate, key).is_err());
    }

    /// The server side of a frame: unmasked and final.
    pub fn server_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = frame(opcode, payload, [0; 4]);
        out[1] &= 0x7F;
        out.drain(out.len() - payload.len() - 4..out.len() - payload.len());
        out
    }

    pub fn socket_pair(deadline: Instant) -> (Socket, UnixStream) {
        let (stream, peer) = UnixStream::pair().unwrap();
        (Socket { stream: Wire::Tls(stream), child: None, deadline, buf: Vec::new() }, peer)
    }

    /// Reads one masked client frame and returns its opcode and unmasked payload.
    pub fn read_client_frame(s: &mut TcpStream) -> (u8, Vec<u8>) {
        let mut head = [0u8; 2];
        s.read_exact(&mut head).unwrap();
        assert!(head[1] & 0x80 != 0, "client frames must be masked");
        let len = match head[1] & 0x7F {
            126 => {
                let mut b = [0u8; 2];
                s.read_exact(&mut b).unwrap();
                u16::from_be_bytes(b) as usize
            }
            127 => {
                let mut b = [0u8; 8];
                s.read_exact(&mut b).unwrap();
                u64::from_be_bytes(b) as usize
            }
            n => n as usize,
        };
        let mut mask = [0u8; 4];
        s.read_exact(&mut mask).unwrap();
        let mut payload = vec![0u8; len];
        s.read_exact(&mut payload).unwrap();
        payload.iter_mut().enumerate().for_each(|(i, b)| *b ^= mask[i % 4]);
        (head[0] & 0x0F, payload)
    }

    /// Answers one upgrade on `s` and returns the request head.
    pub fn accept_upgrade(s: &mut TcpStream) -> String {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            s.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let head = String::from_utf8(head).unwrap();
        let key = head.lines().find_map(|l| l.strip_prefix("Sec-WebSocket-Key: ")).unwrap().trim().to_owned();
        let reply = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Accept: {}\r\n\r\n",
            accept_for(&key)
        );
        s.write_all(reply.as_bytes()).unwrap();
        head
    }

    #[test]
    fn exchanges_messages_answers_pings_and_reassembles_fragments() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let head = accept_upgrade(&mut s);
            assert!(head.starts_with("GET /ws?x=1 HTTP/1.1\r\n"));
            assert_eq!(read_client_frame(&mut s), (TEXT, b"hello".to_vec()));
            s.write_all(&server_frame(PING, b"p")).unwrap();
            assert_eq!(read_client_frame(&mut s), (PONG, b"p".to_vec()));
            let mut first = server_frame(TEXT, b"wor");
            first[0] &= 0x7F;
            s.write_all(&first).unwrap();
            s.write_all(&server_frame(CONTINUATION, b"ld")).unwrap();
            assert_eq!(read_client_frame(&mut s).0, CLOSE);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut socket = Socket::connect(&addr, "/ws?x=1", deadline).unwrap();
        socket.send_text("hello").unwrap();
        assert_eq!(socket.recv_text().unwrap(), "world");
        socket.close();
        server.join().unwrap();
    }

    #[test]
    fn a_silent_server_times_out() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            accept_upgrade(&mut s);
            std::thread::sleep(Duration::from_millis(600));
        });
        let mut socket = Socket::connect(&addr, "/ws", Instant::now() + Duration::from_millis(300)).unwrap();
        assert!(socket.recv_text().is_err());
        server.join().unwrap();
    }
}

#[cfg(test)]
mod malformed {
    use super::tests::server_frame;
    use super::*;

    fn decode(bytes: &[u8]) -> Result<String> {
        let (s, other) = UnixStream::pair()?;
        drop(other);
        Socket {
            stream: Wire::Tls(s),
            child: None,
            deadline: Instant::now() + Duration::from_secs(1),
            buf: bytes.to_vec(),
        }
        .recv_text()
    }

    #[test]
    fn rejects_truncation_oversize_and_malformed_fragments() {
        let mut bytes = server_frame(TEXT, b"begin");
        bytes[0] &= 0x7f;
        bytes.extend(server_frame(CONTINUATION, &[b'z'; 130]));
        for n in 0..bytes.len() {
            assert!(decode(&bytes[..n]).is_err());
        }
        assert_eq!(decode(&bytes).unwrap().len(), 135);
        for first in 0..=255u8 {
            for length in [0, 1, 125, 126, 127, 128, 255] {
                let mut data = vec![first, length];
                data.extend_from_slice(&u64::MAX.to_be_bytes());
                let result = decode(&data);
                if result.is_ok() {
                    assert!(matches!(first, 0x81 | 0x82) && length == 0);
                }
            }
        }
        let mut huge = server_frame(TEXT, &vec![b'a'; MAX_FRAME]);
        huge[0] &= 0x7f;
        huge.extend(server_frame(CONTINUATION, b"x"));
        assert!(decode(&huge).is_err());
        let mut oversize = vec![0x81, 127];
        oversize.extend_from_slice(&(MAX_FRAME as u64 + 1).to_be_bytes());
        assert!(decode(&oversize).is_err());
        let rejected = check_upgrade("HTTP/1.1 401 hidden-marker\r\n\r\n", "unused").unwrap_err();
        assert!(!format!("{rejected:?}").contains("hidden-marker"));
    }
}
