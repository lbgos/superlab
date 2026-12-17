#[macro_use]
mod trace;

mod activity;
mod ai;
mod auth;
mod backups;
mod bots;
mod browser;
mod code_timing;
mod dictation;
mod engine;
mod forge;
mod guest;
mod guest_surface;
mod home;
mod hub;
mod local_models;
mod local_t3;
mod maintenance;
mod markdown;
mod notes;
mod paint;
mod popup;
mod search;
mod settings;
mod shell;
mod storage;
mod ui;
mod update;
mod view;
mod zoom;

use paint::Canvas;
use shell::{Config, Event, Shell};
use softbuffer::{Context, Surface};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use ui::Input;
use winit::{
    application::ApplicationHandler,
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    event::{ElementState, Ime, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::ModifiersState,
    window::{CursorIcon, Window, WindowId},
};
use zoom::Zoom;

enum Wake {
    Shell(Event),
    Vblank(Option<Duration>),
    Redraw,
}

// A compositor may deliver two callbacks close together after a late
// frame. Estimate its live period from elapsed time and actual retraces,
// never from application frame count or an assumed refresh rate.
#[derive(Default)]
struct Retraces(Option<(u64, u64)>);

impl Retraces {
    fn sample(&mut self, msc: u64, ust: u64) -> Option<Duration> {
        let (first, start) = *self.0.get_or_insert((msc, ust));
        if msc < first || ust <= start && msc != first {
            self.0 = None;
            return None;
        }
        let count = msc - first;
        if count < 16 {
            return None;
        }
        self.0 = Some((msc, ust));
        Some(Duration::from_secs_f64((ust - start) as f64 / 1e6 / count as f64))
    }
}

// winit maps VisibilityNotify to Occluded, but X11 sends UnmapNotify
// separately (and can leave focus unchanged). Drain only when scheduling
// animation. Expose on remap requests the next ordinary redraw.
struct Mapping {
    connection: x11rb::rust_connection::RustConnection,
    mapped: bool,
    depth: u8,
    gc: u32,
    patches: PatchBuffer,
    id: u32,
    period: Option<Duration>,
    next: Option<Instant>,
    signal: Option<std::sync::mpsc::Sender<()>>,
    waiting: bool,
    ready: bool,
}

// A failed setup is permanent for this connection. Retrying on the next
// animation tick would allocate another segment and flood the log.
enum PatchBuffer {
    Untried,
    Shared(SharedPatches),
    Plain,
    Wire { max_pixels: usize },
}

// Only small moving patches are placed in this segment. Ordinary page
// draws, large updates and displays without MIT-SHM use the window surface.
struct SharedPatches {
    id: u32,
    ptr: std::ptr::NonNull<u32>,
    busy: bool,
}

impl SharedPatches {
    const BYTES: usize = 4 << 20;

    fn new(conn: &x11rb::rust_connection::RustConnection) -> Result<Self, &'static str> {
        use std::os::fd::AsRawFd;
        use x11rb::{connection::Connection, protocol::shm::ConnectionExt};
        let unavailable = "MIT-SHM unavailable";
        let id = conn.generate_id().map_err(|_| unavailable)?;
        let fd = conn
            .shm_create_segment(id, Self::BYTES as u32, false)
            .map_err(|_| unavailable)?
            .reply()
            .map_err(|_| unavailable)?
            .shm_fd;
        // SAFETY: the server returned a fresh segment of the requested size.
        // Its mapping outlives the fd and is released in Drop.
        let p = unsafe {
            libc::mmap(std::ptr::null_mut(), Self::BYTES, libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), 0)
        };
        if p != libc::MAP_FAILED {
            if let Some(ptr) = std::ptr::NonNull::new(p.cast()) {
                return Ok(Self { id, busy: false, ptr });
            }
            // SAFETY: a successful mapping at address zero cannot back a Rust slice.
            unsafe { libc::munmap(p, Self::BYTES) };
        }
        // Closing the fd alone leaves the server's attachment alive.
        if let Ok(detach) = conn.shm_detach(id) {
            let _ = detach.check();
        }
        Err("MIT-SHM patch mapping failed")
    }
}

impl Drop for SharedPatches {
    fn drop(&mut self) {
        // SAFETY: exactly the mapping created in new. Closing the connection
        // releases the server's own attachment.
        unsafe {
            libc::munmap(self.ptr.as_ptr().cast(), Self::BYTES);
        }
    }
}

fn period(millihertz: Option<u32>) -> Option<Duration> {
    millihertz.filter(|&hz| hz != 0).map(|hz| Duration::from_secs_f64(1000. / f64::from(hz)))
}

impl Mapping {
    fn watch(window: &Window) -> Option<Self> {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use x11rb::protocol::xproto::{ChangeWindowAttributesAux, ConnectionExt, EventMask, MapState};
        let id = match window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Xlib(handle) => handle.window as u32,
            RawWindowHandle::Xcb(handle) => handle.window.get(),
            _ => return None,
        };
        let (connection, _) = x11rb::connect(None).ok()?;
        use x11rb::connection::{Connection, RequestConnection};
        connection.prefetch_extension_information("MIT-SHM").ok()?;
        let depth = connection.get_geometry(id).ok()?.reply().ok()?.depth;
        let gc = connection.generate_id().ok()?;
        connection.create_gc(gc, id, &Default::default()).ok()?.check().ok()?;
        let watch = ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY);
        connection.change_window_attributes(id, &watch).ok()?.check().ok()?;
        let mapped = connection.get_window_attributes(id).ok()?.reply().ok()?.map_state == MapState::VIEWABLE;
        let patches = if connection.extension_information("MIT-SHM").ok()?.is_some() {
            PatchBuffer::Untried
        } else {
            eprintln!("MIT-SHM unavailable, using plain window presents");
            // PutImage has a 24-byte header plus a possible BIG-REQUESTS length word.
            PatchBuffer::Wire { max_pixels: connection.maximum_request_bytes().saturating_sub(28) / 4 }
        };
        Some(Self {
            connection,
            depth,
            gc,
            patches,
            mapped,
            id,
            period: None,
            next: None,
            signal: None,
            waiting: false,
            ready: false,
        })
    }

    // softbuffer sends the entire non-SHM surface in one PutImage, even
    // for damage. A wide display can exceed the server's request limit.
    fn oversized_image(&self, data: &[u32], stride: usize) -> Option<()> {
        use x11rb::{
            connection::Connection,
            protocol::xproto::{ConnectionExt, ImageFormat},
        };
        let PatchBuffer::Wire { max_pixels } = self.patches else { return None };
        if data.len() <= max_pixels || stride > max_pixels {
            return None;
        }
        let rows = max_pixels / stride;
        for (i, strip) in data.chunks(rows * stride).enumerate() {
            // SAFETY: every byte of the borrowed u32 pixels is initialized.
            let bytes = unsafe { std::slice::from_raw_parts(strip.as_ptr().cast(), std::mem::size_of_val(strip)) };
            self.connection
                .put_image(
                    ImageFormat::Z_PIXMAP,
                    self.id,
                    self.gc,
                    stride.try_into().ok()?,
                    (strip.len() / stride).try_into().ok()?,
                    0,
                    (i * rows).try_into().ok()?,
                    0,
                    self.depth,
                    bytes,
                )
                .ok()?
                .ignore_error();
        }
        self.connection.flush().ok()
    }

    // softbuffer 0.4.8 leaves a discarded GetInputFocus cookie in its
    // private XCB error queue for every SHM present. Send small pulse patches
    // on our own connection and release them on the completion event.
    fn patches(&mut self, data: &[u32], stride: usize, damage: &[softbuffer::Rect]) -> Option<()> {
        use x11rb::{
            connection::Connection,
            protocol::{
                shm::ConnectionExt as _,
                xproto::{ImageFormat, ImageOrder},
            },
        };
        let setup = self.connection.setup();
        if !cfg!(target_endian = "little")
            || setup.image_byte_order != ImageOrder::LSB_FIRST
            || !setup.pixmap_formats.iter().any(|f| f.depth == self.depth && f.bits_per_pixel == 32)
            || damage.iter().map(|r| u64::from(r.width.get()) * u64::from(r.height.get())).sum::<u64>()
                > SharedPatches::BYTES as u64 / 4
        {
            return None;
        }
        if matches!(self.patches, PatchBuffer::Untried) {
            self.patches = match SharedPatches::new(&self.connection) {
                Ok(shm) => PatchBuffer::Shared(shm),
                Err(reason) => {
                    eprintln!("{reason}, using plain window presents");
                    PatchBuffer::Plain
                }
            };
        }
        let PatchBuffer::Shared(shm) = &mut self.patches else { return None };
        if shm.busy {
            return None;
        }
        shm.busy = !damage.is_empty();
        let mut offset = 0;
        for (i, r) in damage.iter().enumerate() {
            let w = r.width.get() as usize;
            let start_offset = offset;
            for y in r.y..r.y + r.height.get() {
                let start = y as usize * stride + r.x as usize;
                let row = &data[start..start + w];
                // SAFETY: total length checked above; disjoint writes from
                // softbuffer. The preceding batch has completed before reuse.
                unsafe {
                    std::ptr::copy_nonoverlapping(row.as_ptr(), shm.ptr.as_ptr().add(offset), w);
                }
                offset += w;
            }
            let w = w.try_into().ok()?;
            let h = r.height.get().try_into().ok()?;
            self.connection
                .shm_put_image(
                    self.id,
                    self.gc,
                    w,
                    h,
                    0,
                    0,
                    w,
                    h,
                    r.x.try_into().ok()?,
                    r.y.try_into().ok()?,
                    self.depth,
                    ImageFormat::Z_PIXMAP.into(),
                    i + 1 == damage.len(),
                    shm.id,
                    (start_offset * 4) as u32,
                )
                .ok()?
                .ignore_error();
        }
        // The last SHM completion releases the whole batch. Never wait
        // for the server on the input thread, or overwrite a busy segment.
        self.connection.flush().ok()?;
        Some(())
    }

    // Present follows the output's live media stream counter, including
    // same-monitor mode switches. Request just one completion at a time.
    fn subscribe(id: u32, proxy: winit::event_loop::EventLoopProxy<Wake>) -> Option<std::sync::mpsc::Sender<()>> {
        use x11rb::{
            connection::Connection,
            protocol::{Event as XEvent, present},
        };
        let (conn, _) = x11rb::connect(None).ok()?;
        let eid = conn.generate_id().ok()?;
        present::select_input(&conn, eid, id, present::EventMask::COMPLETE_NOTIFY).ok()?.check().ok()?;
        let (send, recv) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut msc = 0;
            let mut retraces = Retraces::default();
            while recv.recv().is_ok() {
                let mut measured = None;
                let ok = present::notify_msc(&conn, id, 0, msc, 0, 0).is_ok()
                    && conn.flush().is_ok()
                    && loop {
                        match conn.wait_for_event() {
                            Ok(XEvent::PresentCompleteNotify(e)) => {
                                measured = retraces.sample(e.msc, e.ust);
                                msc = e.msc + 1;
                                break true;
                            }
                            Ok(XEvent::Error(_)) | Err(_) => break false,
                            // MappingNotify (keyboard layout) is broadcast to every client.
                            Ok(_) => continue,
                        }
                    };
                if proxy.send_event(Wake::Vblank(measured)).is_err() || !ok {
                    break;
                }
            }
        });
        Some(send)
    }

    fn presented(&mut self, now: Instant) {
        self.ready = false;
        self.next = self.period.map(|period| {
            let last = self.next.filter(|&at| at <= now && now - at < period / 3).unwrap_or(now);
            last + period
        });
    }

    fn clock_available(&self) -> bool {
        self.period.is_some() || self.signal.is_some()
    }

    fn frame(&mut self, now: Instant) -> Option<Instant> {
        if !self.ready
            && let Some(send) = &self.signal
        {
            if self.waiting || send.send(()).is_ok() {
                self.waiting = true;
                // Follow the first retraces directly until the mode is known.
                self.next?;
            } else {
                self.signal = None;
            }
        }
        Some(self.next.unwrap_or(now))
    }

    fn visible(&mut self) -> bool {
        use x11rb::{connection::Connection, protocol::Event};
        while let Ok(Some(event)) = self.connection.poll_for_event() {
            match event {
                Event::ShmCompletion(e) => {
                    if let PatchBuffer::Shared(shm) = &mut self.patches
                        && e.shmseg == shm.id
                    {
                        shm.busy = false;
                    }
                }
                Event::MapNotify(_) => self.mapped = true,
                Event::UnmapNotify(_) => self.mapped = false,
                _ => {}
            }
        }
        self.mapped
    }
}

struct Desktop {
    timings: code_timing::Report,
    #[cfg(feature = "code-bench")]
    bench: Option<shell::bench::Run>,
    proxy: winit::event_loop::EventLoopProxy<Wake>,
    feedback: bool,
    tick: bool,
    pending: bool,
    shell: Shell,
    first_frame: bool,
    corners: guest_surface::hyprland::Corners,
    canvas: Canvas,
    surface: Option<Surface<Arc<Window>, Arc<Window>>>,
    window: Option<Arc<Window>>,
    modifiers: ModifiersState,
    title: &'static str,
    ime: bool,
    zoom: Zoom,
    pointer: Option<PhysicalPosition<f64>>,
    cursor: CursorIcon,
    guest_cursor: Option<CursorIcon>,
}

// Match the rounded physical edges used by the canvas and guest bounds.
// Each physical pixel belongs to the control covering its center.
fn coordinate(pixel: f64, scale: f64) -> i32 {
    ((pixel.floor() + 0.5) / scale).ceil() as i32 - 1
}

impl Desktop {
    fn update_pointer(&mut self, scale: f64) {
        let at = self.pointer.map(|p| (coordinate(p.x, scale), coordinate(p.y, scale)));
        self.shell.cursor = at.unwrap_or((-1, -1));
        self.shell.redraw |= self.canvas.hover(at);
        self.update_cursor(at);
    }

    // Native controls keep their cursor. Over a guest page, the page chooses.
    fn update_cursor(&mut self, at: Option<(i32, i32)>) {
        let (Some(window), Some((x, y))) = (&self.window, at) else { return };
        let icon = if self.shell.on_sidebar_edge() {
            CursorIcon::ColResize
        } else if self.shell.on_sidebar_divider() {
            CursorIcon::RowResize
        } else if self.shell.clickable(x, y) || self.canvas.hot() {
            CursorIcon::Pointer
        } else {
            self.shell.guest_cursor().unwrap_or_default()
        };
        if self.cursor != icon {
            self.cursor = icon;
            window.set_cursor(icon);
            trace!("cursor {}", icon.name());
        }
    }

    fn draw(&mut self) {
        let Some(window) = self.window.clone() else { return };
        let size = window.inner_size();
        let dpi = window.scale_factor();
        let scale = self.zoom.scale(size, dpi);
        if self.canvas.scale != scale as f32 {
            self.update_pointer(scale);
        }
        let Some(surface) = &mut self.surface else {
            return;
        };
        let (Some(w), Some(h)) = (size.width.try_into().ok(), size.height.try_into().ok()) else {
            return;
        };
        if surface.resize(w, h).is_err() {
            return;
        }
        let started = Instant::now();
        self.pending = false;
        self.feedback = false;
        let readout = self.shell.readout_pending() && !self.canvas.motion.sliding();
        let tick = std::mem::take(&mut self.tick)
            && self.shell.window_focused
            && (readout || self.canvas.motion.deadline().is_some())
            && self.canvas.frame.width() == size.width
            && self.canvas.frame.height() == size.height
            && self.canvas.scale == scale as f32;
        if tick {
            self.shell.check_session();
        }
        let tick = tick && !self.shell.redraw;
        let cleared;
        if !tick {
            self.shell.set_zoom_percent(self.zoom.percent(size, dpi), Zoom::limit(size, dpi));
            self.shell.start_frame(&mut self.canvas, size.width, size.height, scale as f32);
            cleared = Instant::now();
            self.shell.draw(&mut self.canvas);
            self.zoom.draw(&mut self.canvas, size, dpi);
            if !self.shell.window_focused {
                self.canvas.motion.clear();
            }
        } else {
            cleared = started;
            if readout {
                self.shell.draw_readout(&mut self.canvas);
            }
        }
        let painted = Instant::now();
        let sliding = self.canvas.motion.sliding();
        let folding = self.canvas.motion.folding();
        let overlay = guest_surface::present(&mut self.canvas, dpi, &window, started).is_some();
        if folding && !self.canvas.motion.folding() {
            self.shell.redraw = true;
        }
        if overlay {
            self.corners.presented(self.shell.square_corners());
        } else {
            let Ok(mut buf) = surface.buffer_mut() else {
                return;
            };
            let age = buf.age();
            let damage = self.canvas.compose(&mut buf, age, tick, started);
            let copied = Instant::now();
            let fallback = self.timings.before_present(&window);
            window.pre_present_notify();
            let presented = guest_surface::opaque_commit(|| {
                let result =
                    if self.shell.mapping.as_ref().and_then(|m| m.oversized_image(&buf, size.width as usize)).is_some()
                    {
                        Ok(())
                    } else if let Some(damage) = damage {
                        if tick
                            && !sliding
                            && self
                                .shell
                                .mapping
                                .as_mut()
                                .and_then(|m| m.patches(&buf, size.width as usize, damage))
                                .is_some()
                        {
                            Ok(())
                        } else {
                            buf.present_with_damage(damage)
                        }
                    } else {
                        buf.present()
                    };
                result.is_ok()
            });
            if !presented {
                return;
            }
            trace!(
                "frame clear {:.2} draw {:.2} copy {:.2} submit {:.2}",
                (cleared - started).as_secs_f64() * 1e3,
                (painted - cleared).as_secs_f64() * 1e3,
                (copied - painted).as_secs_f64() * 1e3,
                copied.elapsed().as_secs_f64() * 1e3
            );
            if let Some(sent) = fallback {
                code_timing::record(sent, code_timing::Frame::Submitted(code_timing::now()), false);
            }
        }
        if let Some(m) = &mut self.shell.mapping {
            if m.signal.is_none() {
                // No Present extension: read the current mode at each
                // presentation. This never wakes a still or hidden window.
                m.period = period(window.current_monitor().and_then(|m| m.refresh_rate_millihertz()));
            }
            m.presented(Instant::now());
        }
        if std::mem::take(&mut self.first_frame) {
            update::startup::presented();
            self.shell.first_frame();
        }
        if tick {
            trace!(
                "present {}x{} {:.2}ms {}",
                size.width,
                size.height,
                started.elapsed().as_secs_f64() * 1e3,
                if readout {
                    "readout"
                } else if sliding {
                    "tween"
                } else {
                    "flow"
                }
            );
            // Build a replacement between presentations. The next frame
            // composites its new rates at the normal animation time.
            if self.shell.map_refresh.is_some() {
                if !self.shell.refresh_rates(&mut self.canvas) {
                    self.shell.start_frame(&mut self.canvas, size.width, size.height, scale as f32);
                    self.shell.draw(&mut self.canvas);
                    self.zoom.draw(&mut self.canvas, size, dpi);
                }
                self.canvas.motion.prepared();
                trace!("prepared {:.2}ms", started.elapsed().as_secs_f64() * 1e3);
            }
            return;
        }
        trace!(
            "{} {}x{} {:.2}ms",
            if overlay { "native overlay" } else { "present" },
            size.width,
            size.height,
            started.elapsed().as_secs_f64() * 1e3
        );
        self.shell.presented(&self.canvas);
    }

    fn sync(&mut self, events: &ActiveEventLoop) {
        if self.shell.quit {
            events.exit();
            return;
        }
        let guest_cursor = self.shell.guest_cursor();
        if self.guest_cursor != guest_cursor {
            self.guest_cursor = guest_cursor;
            let scale = f64::from(self.canvas.scale);
            self.update_cursor(self.pointer.map(|p| (coordinate(p.x, scale), coordinate(p.y, scale))));
        }
        let Some(window) = &self.window else {
            return;
        };
        if let Some(ch) = self.shell.take_zoom() {
            let ok = self.zoom.change(ch, window.inner_size(), window.scale_factor());
            self.shell.zoom_result(ok);
            self.shell.redraw = true;
        }
        if self.ime != self.shell.ime() {
            self.ime = self.shell.ime();
            window.set_ime_allowed(self.ime);
        }
        if self.title != self.shell.title() {
            self.title = self.shell.title();
            window.set_title(&format!("Superlab · {}", self.title));
        }
        if self.shell.map_refresh.is_some() && (!self.shell.window_focused || self.canvas.motion.deadline().is_none()) {
            self.shell.redraw = true;
        }
        // Present a covered first frame for the launch guard. Later frames can
        // wait for Code's warm surface or for the window to become visible.
        if (self.first_frame || (!self.shell.occluded && !self.shell.defer_code_frame()))
            && std::mem::take(&mut self.shell.redraw)
        {
            self.tick = false;
            self.pending = true;
            window.request_redraw();
        }
    }
}

impl ApplicationHandler<Wake> for Desktop {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_visible(!update::startup::probing())
            .with_title("Superlab")
            .with_inner_size(LogicalSize::new(1440, 900))
            .with_min_inner_size(LogicalSize::new(340, 420));
        #[cfg(target_os = "linux")]
        let attrs = {
            let id = if std::env::var("SUPERLAB_DESKTOP_ID").as_deref() == Ok("superlab") {
                "superlab"
            } else {
                "superlab-native"
            };
            let attrs = winit::platform::wayland::WindowAttributesExtWayland::with_name(attrs, id, id);
            winit::platform::x11::WindowAttributesExtX11::with_name(attrs, id, id)
        };
        let window = Arc::new(events.create_window(attrs).expect("Could not open the desktop window"));
        self.canvas.set_system_theme(window.theme());
        let context = Context::new(window.clone()).expect("Desktop rendering unavailable");
        self.surface = Some(Surface::new(&context, window.clone()).expect("Could not create the window surface"));
        self.shell.attach_window(&window);
        guest_surface::register(&window, {
            let proxy = self.proxy.clone();
            Arc::new(move || {
                let _ = proxy.send_event(Wake::Redraw);
            })
        });
        if let Some(m) = &mut self.shell.mapping {
            m.signal = Mapping::subscribe(m.id, self.proxy.clone());
            if m.signal.is_none() {
                m.period = period(window.current_monitor().and_then(|m| m.refresh_rate_millihertz()));
            }
        }
        self.window = Some(window);
        if update::startup::probing() {
            self.draw();
            events.exit();
            return;
        }
        self.sync(events);
    }

    fn user_event(&mut self, events: &ActiveEventLoop, event: Wake) {
        match event {
            Wake::Shell(event) => self.shell.event(event),
            Wake::Vblank(measured) => {
                if let Some(m) = &mut self.shell.mapping {
                    m.ready = true;
                    m.waiting = false;
                    if let Some(period) = measured {
                        m.period = Some(period);
                    }
                }
            }
            Wake::Redraw => self.shell.redraw = true,
        }
        self.sync(events);
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        let now = Instant::now();
        if self.zoom.until.is_some_and(|until| until <= now) {
            self.zoom.until = None;
            self.shell.redraw = true;
        }
        self.feedback |= self.canvas.deadline().is_some();
        let mut deadline =
            self.shell.deadline().into_iter().chain(self.zoom.until).chain(self.timings.tick(now, false)).min();
        // Input already waiting always wins. Wayland's pre_present_notify
        // throttles request_redraw via wl_surface.frame, so needs no timer.
        if !self.pending
            && !self.shell.redraw
            && (self.feedback || self.canvas.motion.deadline().is_some() || self.shell.readout_pending())
            && self.shell.visible()
            && let Some(next) = self.shell.mapping.as_mut().map_or(Some(now), |m| m.frame(now))
            && let Some(window) = &self.window
        {
            if next <= now {
                self.tick = !self.feedback;
                self.pending = true;
                window.request_redraw();
            } else {
                deadline = Some(deadline.map_or(next, |t| t.min(next)));
            }
        }
        #[cfg(feature = "code-bench")]
        let deadline = deadline
            .into_iter()
            .chain(self.bench.as_mut().and_then(|run| run.step(&mut self.shell, self.window.as_ref()?)))
            .min();
        events.set_control_flow(deadline.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
        self.sync(events);
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let scale = f64::from(self.canvas.scale);
        if matches!(
            &event,
            WindowEvent::MouseWheel { .. }
                | WindowEvent::MouseInput { state: ElementState::Pressed, .. }
                | WindowEvent::Ime(Ime::Commit(_))
        ) || matches!(&event, WindowEvent::KeyboardInput {event,..} if event.state.is_pressed())
        {
            // Timestamp dispatch, without recording a key, position or any text.
            self.shell.cancel_restart();
            trace!("input");
            self.shell.redraw |= self.canvas.motion.interrupt();
        }
        match &event {
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::CursorMoved { position, .. } => {
                self.pointer = Some(*position);
                self.update_pointer(scale);
            }
            WindowEvent::CursorLeft { .. } => {
                self.pointer = None;
                self.update_pointer(scale);
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                self.shell.redraw |= self.canvas.press(state.is_pressed());
                if state.is_pressed()
                    && let Some(position) = self.pointer
                {
                    window.set_ime_cursor_area(position, PhysicalSize::new(1., 20. * scale));
                }
            }
            WindowEvent::Focused(true) => {
                self.shell.redraw = true;
            }
            WindowEvent::Focused(false) => {
                self.tick = false;
                self.shell.redraw = true;
                self.modifiers = ModifiersState::empty();
                self.shell.redraw |= self.canvas.press(false);
                self.shell.release_screen();
                self.shell.window_blur();
            }
            WindowEvent::KeyboardInput { is_synthetic: true, .. } => return,
            #[cfg(feature = "code-bench")]
            WindowEvent::KeyboardInput { .. } if shell::bench::live() || shell::bench::browser() => {
                events.exit();
                return;
            }
            WindowEvent::KeyboardInput { event, .. } if self.shell.dictate(event, self.modifiers) => {
                self.sync(events);
                return;
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state.is_pressed()
                    && let Some(ch) = zoom::shortcut(&event.logical_key, event.physical_key, self.modifiers) =>
            {
                self.zoom.change(ch, window.inner_size(), window.scale_factor());
                self.tick = false;
                window.request_redraw();
                return;
            }
            WindowEvent::KeyboardInput { event, .. } if self.shell.prompt_key(event, self.modifiers) => return,
            WindowEvent::KeyboardInput { event, .. }
                if self.shell.popup_key(event, self.modifiers) || self.shell.shortcut(event, self.modifiers) =>
            {
                self.sync(events);
                return;
            }
            _ => {}
        }
        if self.shell.guest_event(&event) {
            self.sync(events);
            return;
        }
        match event {
            WindowEvent::CloseRequested => self.shell.close_requested(),
            WindowEvent::RedrawRequested if self.first_frame || !self.shell.occluded => self.draw(),
            WindowEvent::Occluded(hidden) => self.shell.occlude(hidden),
            WindowEvent::ThemeChanged(theme) => {
                self.tick = false;
                self.canvas.set_system_theme(Some(theme));
                window.request_redraw();
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => window.request_redraw(),
            WindowEvent::CursorMoved { .. } | WindowEvent::CursorLeft { .. } => {
                let (x, y) = self.shell.cursor;
                self.shell.input(Input::Hover(x, y));
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                self.shell.click();
            }
            WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. } => {
                self.shell.release_screen();
                self.shell.release_setting();
            }
            WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Middle, .. } => {
                self.shell.middle_click();
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Back, .. } => {
                self.shell.back()
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y * 66.,
                    MouseScrollDelta::PixelDelta(p) => p.to_logical::<f32>(scale).y,
                };
                self.shell.input(Input::Scroll((-dy).round() as i32));
            }
            WindowEvent::KeyboardInput { event, .. } => self.shell.key(&event, self.modifiers),
            WindowEvent::Ime(Ime::Commit(s)) if self.shell.focused => self.shell.input(Input::Text(s)),
            _ => {}
        }
        self.sync(events);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Executing a pinned /proc/self/fd entry gives the task its fd number as
    // the Linux process name. Keep the desktop and installer process identity.
    if std::env::var_os("SUPERLAB_RESTART").is_some() {
        let _ = std::fs::write("/proc/self/comm", "superlab-native");
    }
    let config = if update::startup::control() {
        Config::read()?
    } else if update::startup::probing() {
        Config { root: "/dev/null".into(), hub: String::new(), code: None, bots: None, stdin: false }
    } else {
        update::recover();
        Config::read()?
    };
    let events = EventLoop::<Wake>::with_user_event().build()?;
    let mut app = Desktop {
        timings: code_timing::Report::new(&config.root),
        first_frame: true,
        corners: Default::default(),
        #[cfg(feature = "code-bench")]
        bench: shell::bench::Run::new(&config),
        proxy: events.create_proxy(),
        feedback: false,
        tick: false,
        pending: false,
        zoom: Zoom::load(&config.root),
        pointer: None,
        cursor: CursorIcon::Default,
        guest_cursor: None,
        shell: Shell::new(config, {
            let proxy = events.create_proxy();
            std::sync::Arc::new(move |event| proxy.send_event(Wake::Shell(event)).is_ok())
        }),
        canvas: Canvas::new(),
        surface: None,
        window: None,
        modifiers: ModifiersState::empty(),
        title: "",
        ime: false,
    };
    events.run_app(&mut app)?;
    app.timings.tick(Instant::now(), true);
    #[cfg(feature = "code-bench")]
    if app.bench.is_some() {
        return Ok(());
    }
    // The event loop can call sync several times while exiting. Move the
    // last good models into the file only once, after final event delivery.
    if let Some(launch) = app.shell.take_restart() {
        // Give Chromium time to flush and unlock the profiles before reopening them.
        drop(app);
        return Err(launch.exec().into());
    }
    if app.shell.quit {
        app.shell.save_on_quit();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_output_switches_rate_without_geometry_events() {
        let mut retraces = Retraces::default();
        assert_eq!(retraces.sample(100, 1000), None);
        assert_eq!(retraces.sample(116, 161000), Some(Duration::from_millis(10)));
        assert_eq!(retraces.sample(136, 411000), Some(Duration::from_micros(12500)));
        assert_eq!(retraces.sample(168, 611000), Some(Duration::from_micros(6250)));
    }

    #[test]
    fn frame_period_tracks_the_current_output() {
        for hz in [60_000, 100_000, 144_000, 59_940, 240_000] {
            let seconds = period(Some(hz)).unwrap().as_secs_f64();
            assert!((seconds - 1000. / f64::from(hz)).abs() < 1e-9);
        }
        assert_eq!(period(None), None);
        assert_eq!(period(Some(0)), None);
    }

    #[test]
    fn fractional_control_edges_match_rounded_pixels() {
        for scale in [1.375, 1.5, 1.375 * 1.75] {
            for x in 1..500 {
                let edge = (f64::from(x) * scale).round();
                assert_eq!(coordinate(edge, scale), x);
                assert_eq!(coordinate(edge - 1., scale), x - 1);
            }
        }
    }
}
