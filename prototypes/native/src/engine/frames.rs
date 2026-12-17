//! Screencast frames decode off the profile's actor thread, so input and request decisions never
//! wait for a PNG. Only the newest pending frame of a page is decoded; frames it replaced are dropped.
use super::{Event, Frame, Id, Output};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    collections::HashMap,
    sync::{Arc, Condvar, Mutex, atomic::AtomicU64},
    time::Instant,
};
use tiny_skia::Pixmap;

const RENDER: &str = "Cannot render the browser frame.";

pub(super) struct Job {
    pub data: String,
    pub scale: f64,
    /// The page's document count when Chromium sent the frame, and the live count.
    pub document: u64,
    pub current: Arc<AtomicU64>,
}

/// Width and height of a base64 PNG, from its header alone.
pub(super) fn size(data: &str) -> Option<(u32, u32)> {
    let mut header = [0; 24];
    STANDARD.decode_slice(data.as_bytes().get(..32)?, &mut header).ok()?;
    let side = |at: usize| u32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
    header.starts_with(b"\x89PNG\r\n\x1a\n").then(|| (side(16), side(20)))
}

#[derive(Default)]
pub(super) struct Frames {
    jobs: Mutex<(HashMap<Id, Job>, bool)>,
    ready: Condvar,
}

impl Frames {
    pub(super) fn push(&self, id: Id, job: Job) {
        self.jobs.lock().unwrap().0.insert(id, job);
        self.ready.notify_one();
    }

    pub(super) fn stop(&self) {
        self.jobs.lock().unwrap().1 = true;
        self.ready.notify_all();
    }

    pub(super) fn run(&self, out: &Output) {
        loop {
            let (id, job) = {
                let mut jobs = self.jobs.lock().unwrap();
                loop {
                    if jobs.1 {
                        return;
                    }
                    if let Some(&id) = jobs.0.keys().next() {
                        break (id, jobs.0.remove(&id).unwrap());
                    }
                    jobs = self.ready.wait(jobs).unwrap();
                }
            };
            let started = Instant::now();
            match STANDARD.decode(job.data).ok().and_then(|bytes| Pixmap::decode_png(&bytes).ok()) {
                Some(pixels) => {
                    let decode = started.elapsed().as_secs_f64() * 1e3;
                    trace!("frame {id} {}x{} decode {decode:.2}ms", pixels.width(), pixels.height());
                    out.frame(id, Frame { pixels, scale: job.scale }, job.document, &job.current);
                }
                None => out.send(id, Event::Error(RENDER.into())),
            }
        }
    }
}

#[test]
fn a_frame_reports_its_size_before_it_is_decoded() {
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend(1216u32.to_be_bytes());
    png.extend(800u32.to_be_bytes());
    png.extend([8, 2, 0, 0, 0]);
    assert_eq!(size(&STANDARD.encode(&png)), Some((1216, 800)));
    assert_eq!(size(&STANDARD.encode(&png[..20])), None);
    assert_eq!(size(&STANDARD.encode(b"GIF89a-not-a-png-header-at-all")), None);
}
