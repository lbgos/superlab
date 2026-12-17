//! One private Wayland connection per Chromium profile. The host owns the xdg role and all
//! input. Chromium supplies buffers and receives the compositor's frame clock.
use std::{
    env,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::net::UnixStream,
    },
    sync::{Arc, Mutex, Weak},
    thread,
};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol as host,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};
use wayland_server::{Display, Resource, protocol as guest};
use winit::{
    raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle},
    window::Window,
};

mod buffers;
mod device;
mod drag;
pub mod hyprland;
mod protocol;
mod seat;
mod toolkit;
use seat::Input;

pub type ButtonCopy = Box<dyn FnOnce(Vec<crate::ui::ClipboardData>) + Send>;

static WINDOW: Mutex<Weak<Window>> = Mutex::new(Weak::new());
static WAKE: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);
// A warm Code page and several Spaces can all be alive. Only the targets
// selected by this native draw are allowed above the opaque host.
type View = Arc<Mutex<Layout>>;
static VIEWS: Mutex<Vec<Weak<Mutex<Layout>>>> = Mutex::new(Vec::new());

fn view_for(id: u64) -> Option<View> {
    VIEWS.lock().unwrap().iter().filter_map(Weak::upgrade).find(|v| {
        let layout = v.lock().unwrap();
        layout.target == Some(id) && layout.layer.is_some()
    })
}

pub fn register(window: &Arc<Window>, wake: Arc<dyn Fn() + Send + Sync>) {
    *WINDOW.lock().unwrap() = Arc::downgrade(window);
    *WAKE.lock().unwrap() = Some(wake);
}

pub(crate) fn wake() {
    let wake = WAKE.lock().unwrap().clone();
    if let Some(wake) = wake {
        wake();
    }
}

// While visible, Chromium is above the parent. Hyprland can present a
// below-parent surface without drawing any of its pixels. Synchronized
// siblings carry native menus, prompts and the rail on top.
// A hide command clears the input target before the outgoing frame has
// finished fading. Retain only a weak reference to its presentation layer.
#[derive(Clone)]
pub struct Target {
    view: Weak<Mutex<Layout>>,
    rect: [i32; 4],
}

pub fn target(id: u64, rect: [i32; 4]) -> Option<Target> {
    Some(Target { view: Arc::downgrade(&view_for(id)?), rect })
}

// Lower other profiles in the very same parent commit that changes tabs.
// The first commit latches their position before they warm up independently.
fn lower_others(active: &[&View]) -> Vec<host::wl_subsurface::WlSubsurface> {
    VIEWS
        .lock()
        .unwrap()
        .iter()
        .filter_map(Weak::upgrade)
        .filter(|v| !active.iter().any(|shown| Arc::ptr_eq(shown, v)))
        .filter_map(|v| {
            let layout = v.lock().unwrap();
            let l = layout.layer.as_ref()?;
            l.role.place_below(&l.parent);
            if let Some(overlays) = &l.overlay {
                for top in overlays {
                    top.hide();
                }
            }
            Some(l.role.clone())
        })
        .collect()
}

fn latch(roles: Vec<host::wl_subsurface::WlSubsurface>) {
    for role in roles {
        if role.is_alive() {
            role.set_desync();
        }
    }
}

pub fn opaque_commit(commit: impl FnOnce() -> bool) -> bool {
    let roles = lower_others(&[]);
    let ok = commit();
    if ok {
        latch(roles);
    }
    ok
}

pub fn present(c: &mut crate::paint::Canvas, dpi: f64, window: &Window, now: std::time::Instant) -> Option<()> {
    use std::os::fd::FromRawFd;

    // softbuffer always uses XRGB. Only shell changes over Code need ARGB.
    let width = c.frame.width() as i32;
    let height = c.frame.height() as i32;
    let len = i32::try_from(c.frame.data().len()).ok()?;
    let overlay = c.overlay_frame(now)?;
    let [x, y, w, h] = overlay.guest.rect;
    let fd = unsafe { libc::memfd_create(c"superlab-shell".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    // The fd is owned here; the compositor takes its own reference to the
    // completed file. No Chromium buffer is ever mapped by this process.
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    file.set_len(len as u64).ok()?;
    // SAFETY: this new, private shell file is exactly len bytes. No other
    // mapping or compositor reference exists until the writes are complete.
    let ptr = unsafe {
        libc::mmap(std::ptr::null_mut(), len as usize, libc::PROT_WRITE | libc::PROT_READ, libc::MAP_SHARED, fd, 0)
    };
    if ptr == libc::MAP_FAILED {
        return None;
    }
    let rail = x.clamp(0, width);
    let header = if overlay.companion.is_some() { height } else { y.clamp(0, height) };
    let header = overlay.write(
        unsafe { std::slice::from_raw_parts_mut(ptr.cast(), len as usize) },
        width as usize * 4,
        rail as usize * 4,
        header as usize,
    ) as i32;
    unsafe { libc::munmap(ptr, len as usize) };
    // The proxy also needs the layout on buffer attach. Prepare the full
    // shell image before locking it, then resolve the current layer and
    // update its position and stacking in the same parent commit.
    let view = overlay.guest.view.upgrade()?;
    let companion = overlay.companion.and_then(|other| Some((other.view.upgrade()?, other.rect)));
    let dip = |n: i32| (f64::from(n) / dpi).round() as i32;
    let others = if let Some((second, rect)) = &companion {
        let mut roles = lower_others(&[&view, second]);
        let mut layout = second.lock().unwrap();
        layout.position(dpi, *rect)?;
        let layer = layout.layer.as_ref()?;
        if let Some(tops) = &layer.overlay {
            for top in tops {
                top.hide();
            }
        }
        roles.push(layer.role.clone());
        roles
    } else {
        lower_others(&[&view])
    };
    let layout = &mut *view.lock().unwrap();
    layout.position(dpi, [x, y, w, h])?;
    let l = layout.layer.as_ref()?;
    let pool = layout.shm.create_pool(file.as_fd(), len, &layout.qh, ());
    let buffer = pool.create_buffer(0, width, height, width * 4, host::wl_shm::Format::Xrgb8888, &layout.qh, ());
    l.role.place_above(&l.parent);
    if companion.is_some() {
        // The second guest stacks between the host and the focused guest.
        // One ARGB overlay spans both, including the native divider.
        others.last()?.place_above(&l.parent);
    }
    if let Some(overlays) = &l.overlay {
        // The header and rail don't overlap. Keep both above even an
        // oversized Chromium child, with independent buffer releases.
        for (top, (start, end, span)) in overlays.iter().zip([(0, header, width), (header, height, rail)]) {
            let dest = (dip(span), dip(end) - dip(start));
            if dest.0 == 0 || dest.1 == 0 {
                top.hide();
                continue;
            }
            top.role.place_above(&top.guest);
            top.role.set_position(0, dip(start));
            top.viewport.set_destination(dest.0, dest.1);
            let stride = width * 4;
            let front = pool.create_buffer(
                start * stride,
                span,
                end - start,
                stride,
                host::wl_shm::Format::Argb8888,
                &layout.qh,
                (),
            );
            top.surface.attach(Some(&front), 0, 0);
            top.surface.damage_buffer(0, 0, span, end - start);
            top.surface.commit();
            front.destroy();
        }
    }
    pool.destroy();
    l.parent.set_opaque_region(None);
    l.parent.attach(Some(&buffer), 0, 0);
    l.parent.damage_buffer(0, 0, width, height);
    window.pre_present_notify();
    l.parent.commit();
    // Latch position and stacking before allowing independent guest commits.
    l.role.set_desync();
    latch(others);
    buffer.destroy();
    Some(())
}

fn host_surface(window: &Arc<Window>) -> Result<(Connection, host::wl_surface::WlSurface), String> {
    let RawDisplayHandle::Wayland(display) =
        window.display_handle().map_err(|e| format!("display handle: {e:?}"))?.as_raw()
    else {
        return Err("not a Wayland window".into());
    };
    let RawWindowHandle::Wayland(surface) =
        window.window_handle().map_err(|e| format!("window handle: {e:?}"))?.as_raw()
    else {
        return Err("not a Wayland window".into());
    };
    // Keep the owning Window alive through all dispatch and proxy destruction.
    let conn = Connection::from_backend(unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) });
    let id = unsafe { ObjectId::from_ptr(host::wl_surface::WlSurface::interface(), surface.surface.as_ptr().cast()) }
        .map_err(|e| format!("host wl_surface id: {e:?}"))?;
    let parent =
        host::wl_surface::WlSurface::from_id(&conn, id).map_err(|e| format!("host wl_surface proxy: {e:?}"))?;
    Ok((conn, parent))
}

pub use protocol::ParentClock;

struct Overlay {
    guest: host::wl_surface::WlSurface,
    surface: host::wl_surface::WlSurface,
    viewport: WpViewport,
    role: host::wl_subsurface::WlSubsurface,
}

impl Overlay {
    fn hide(&self) {
        self.surface.attach(None, 0, 0);
        self.surface.commit();
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.role.destroy();
        self.viewport.destroy();
        self.surface.destroy();
    }
}

struct Layer {
    overlay: Option<[Overlay; 2]>,
    role: host::wl_subsurface::WlSubsurface,
    viewport: WpViewport,
    parent: host::wl_surface::WlSurface,
}

#[derive(Clone, Copy)]
struct Destination {
    logical: (i32, i32),
    pixels: (i32, i32),
}

struct Layout {
    layer: Option<Layer>,
    shm: host::wl_shm::WlShm,
    qh: QueueHandle<Bridge>,
    dpi: f64,
    destination: Option<Destination>,
    applied: Option<Destination>,
    target: Option<u64>,
    first_buffer_by: Option<std::time::Instant>,
    attached: bool,
}

impl Layout {
    fn position(&mut self, dpi: f64, [x, y, w, h]: [i32; 4]) -> Option<()> {
        let layer = self.layer.as_ref()?;
        let dip = |n: i32| (f64::from(n) / dpi).round() as i32;
        let width = (dip(x + w) - dip(x)).max(1);
        let height = (dip(y + h) - dip(y)).max(1);
        self.dpi = dpi;
        self.destination = Some(Destination { logical: (width, height), pixels: (w, h) });
        layer.role.set_position(dip(x), dip(y));
        Some(())
    }
}

// A page can create additional windows without telling CDP first. Match an
// unowned xdg_toplevel only by a one-time random title on our initial blank
// document. No visited page chooses which native surface receives its input.
struct Pending {
    marker: String,
    id: u64,
    ready: std::sync::mpsc::Sender<()>,
}

pub struct Session {
    pending: Arc<Mutex<Option<Pending>>>,
    code: bool,
    toolkit: Arc<toolkit::Socket>,
    tx: UnixStream,
    commands: std::sync::mpsc::Sender<Input>,
    view: Arc<Mutex<Layout>>,
    window: Arc<Window>,
    thread: Option<thread::JoinHandle<()>>,
    pub software: bool,
    pub node: Option<device::Node>,
}

// Ask Chromium for enough whole logical units to cover every device pixel
// after fractional-scale rounding. The viewport trims the rounding excess.
fn logical_extent(pixels: u32, scale: u32) -> i32 {
    (pixels * 120 - 60).div_ceil(scale).max(1) as i32
}

impl Session {
    pub fn open(force_shm: bool, code: bool) -> Result<(Self, UnixStream), String> {
        let window = WINDOW.lock().unwrap().upgrade().ok_or("no registered window")?;
        let software =
            force_shm || env::var_os("LAB_RUN").is_some() && env::var_os("SUPERLAB_WAYLAND_TEST_SHM").is_some();
        // Opening an arbitrary render node can wake a sleeping discrete GPU.
        // main_node checks access after we know which device the compositor uses.
        if !software
            && !std::fs::read_dir("/dev/dri")
                .map_err(|e| format!("render nodes: {e}"))?
                .flatten()
                .any(|e| e.file_name().as_encoded_bytes().starts_with(b"renderD"))
        {
            return Err("no DRM render node".into());
        }
        let (conn, parent) = host_surface(&window)?;
        let (globals, mut queue) = registry_queue_init::<Bridge>(&conn).map_err(|e| format!("registry: {e:?}"))?;
        let qh = queue.handle();
        if crate::trace::on() {
            let summary = globals.contents().with_list(|globals| {
                globals.iter().map(|g| format!("{}:v{}", g.interface, g.version)).collect::<Vec<_>>()
            });
            trace!("Code Wayland globals {}", summary.join(" "));
        }
        let shm: host::wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).map_err(|e| format!("wl_shm: {e}"))?;
        let view = Arc::new(Mutex::new(Layout {
            layer: None,
            shm: shm.clone(),
            qh: qh.clone(),
            dpi: window.scale_factor(),
            destination: None,
            applied: None,
            target: None,
            first_buffer_by: None,
            attached: false,
        }));
        let (commands, events) = std::sync::mpsc::channel();
        let dpi = window.scale_factor();
        let size = window.inner_size().to_logical::<i32>(dpi);
        let pending = Arc::new(Mutex::new(None));
        let mut bridge = Bridge {
            pending: pending.clone(),
            code,
            compositor: globals.bind(&qh, 4..=4, ()).map_err(|e| format!("wl_compositor v4: {e}"))?,
            sub: globals.bind(&qh, 1..=1, ()).map_err(|e| format!("wl_subcompositor v1: {e}"))?,
            viewporter: globals.bind(&qh, 1..=1, ()).map_err(|e| format!("wp_viewporter v1: {e}"))?,
            shm,
            dmabuf: if software {
                None
            } else {
                Some(globals.bind(&qh, 3..=3, ()).map_err(|e| format!("zwp_linux_dmabuf_v1 v3: {e}"))?)
            },
            formats: Vec::new(),
            main_device: None,
            clock: globals.bind(&qh, 1..=1, ()).ok(),
            clock_id: 1,
            nominal: None,
            forwarding: Default::default(),
            parent,
            window: window.clone(),
            view: view.clone(),
            qh,
            size: ((size.width - 44).max(1), size.height.max(1)),
            scale: (dpi * 120.).round() as u32,
            scales: vec![],
            serial: 0,
            roots: vec![],
            logical: None,
            output: None,
            keyboard: None,
            focus: None,
            pointer: None,
            over: None,
            popups: Vec::new(),
            children: Vec::new(),
            drag: None,
            button_copy: None,
            at: (0., 0.),
            events,
        };
        let devices = if !software {
            globals.bind::<buffers::Dmabuf, _, _>(&bridge.qh, 4..=4, ()).ok().map(|d| {
                let feedback = d.get_default_feedback(&bridge.qh, ());
                (d, feedback)
            })
        } else {
            None
        };
        queue.roundtrip(&mut bridge).map_err(|e| format!("Wayland roundtrip: {e:?}"))?;
        if let Some((d, feedback)) = devices {
            feedback.destroy();
            d.destroy();
        }
        if !software {
            trace!("Code Wayland dmabuf v3 {} modifiers", bridge.formats.len());
            if crate::trace::on() {
                for (format, hi, lo) in &bridge.formats {
                    trace!(
                        "Code DRM format {} modifier {hi:08x}{lo:08x}",
                        String::from_utf8_lossy(&format.to_le_bytes())
                    );
                }
            }
        }
        if !software && bridge.formats.is_empty() {
            return Err("zwp_linux_dmabuf_v1 v3 advertised no modifiers".into());
        }
        let node = if software { None } else { device::main_node(bridge.main_device) };
        if !software && node.is_none() {
            crate::code_timing::log("No unambiguous compositor render node, using shared memory");
            if let Some(d) = bridge.dmabuf.take() {
                d.destroy();
            }
        }
        let software = node.is_none();
        let server = Display::new().map_err(|e| format!("server: {e:?}"))?;
        bridge.advertise(&server.handle());
        let (socket, peer) = UnixStream::pair().map_err(|e| format!("socketpair: {e:?}"))?;
        server.handle().insert_client(socket, Arc::new(())).map_err(|e| format!("private client: {e:?}"))?;
        let (tx, rx) = UnixStream::pair().map_err(|e| format!("wakeup pair: {e:?}"))?;
        tx.set_nonblocking(true).map_err(|e| format!("wakeup fd: {e:?}"))?;
        let toolkit = Arc::new(toolkit::Socket::new().map_err(|e| format!("toolkit socket: {e}"))?);
        let listener = toolkit.clone();
        let thread = thread::Builder::new()
            .name("code-wayland".into())
            .spawn(move || {
                if let Err(err) = bridge.run(server, queue, rx, listener) {
                    trace!("Code Wayland stopped {err}");
                }
                bridge.roots.clear();
                bridge.window.request_redraw();
            })
            .map_err(|e| format!("bridge thread: {e:?}"))?;
        let mut views = VIEWS.lock().unwrap();
        views.retain(|v| v.strong_count() != 0);
        views.push(Arc::downgrade(&view));
        Ok((Self { pending, code, toolkit, window, tx, commands, thread: Some(thread), software, node, view }, peer))
    }

    pub fn toolkit_display(&self) -> &std::path::Path {
        &self.toolkit.path
    }
    pub fn started(&self, pid: u32) {
        self.toolkit.authorize(pid);
        let _ = (&self.tx).write(&[1]);
    }

    fn command(&self, event: Input) {
        if self.commands.send(event).is_ok() {
            let _ = (&self.tx).write(&[1]);
        }
    }
    pub fn deadline(&self) -> Option<std::time::Instant> {
        self.view.lock().unwrap().first_buffer_by
    }
    pub fn reserve(&self, id: u64) -> Option<(String, std::sync::mpsc::Receiver<()>)> {
        let mut random = [0; 16];
        std::fs::File::open("/dev/urandom").ok()?.read_exact(&mut random).ok()?;
        let marker = format!("superlab-{:032x}", u128::from_le_bytes(random));
        let (ready, rx) = std::sync::mpsc::channel();
        *self.pending.lock().unwrap() = Some(Pending { marker: marker.clone(), id, ready });
        Some((marker, rx))
    }

    pub fn resize(&self, id: u64, width: u32, height: u32, scale: f64) {
        let mut view = self.view.lock().unwrap();
        if !view.attached && view.first_buffer_by.is_none() {
            view.first_buffer_by = Some(std::time::Instant::now() + std::time::Duration::from_secs(4));
        }
        drop(view);
        let scale = (scale * 120.).round() as u32;
        self.command(Input::Size(id, logical_extent(width, scale), logical_extent(height, scale), scale));
    }
    pub fn focus(&self, id: u64, active: bool) {
        self.command(Input::Focus(id, active));
    }
    pub fn scroll(&self, dx: f64, dy: f64) {
        self.command(Input::Scroll(dx, dy));
    }
    pub fn pointer(&self, id: u64, x: f64, y: f64, button: Option<(u8, bool)>, copy: Option<ButtonCopy>) {
        self.command(Input::Pointer(id, x, y, button, copy));
    }
    pub fn cancel_button_copy(&self) {
        self.command(Input::CancelButtonCopy);
    }
    pub fn visible(&self, id: u64, visible: bool) {
        if !self.code {
            self.command(Input::Visible(id, visible));
            return;
        }
        let mut v = self.view.lock().unwrap();
        if visible {
            v.target = Some(id);
        } else if v.target == Some(id) {
            v.target = None;
        } else {
            return;
        }
        drop(v);
        self.window.request_redraw();
        wake();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.tx.shutdown(std::net::Shutdown::Both);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Bridge {
    code: bool,
    window: Arc<Window>,
    view: Arc<Mutex<Layout>>,
    parent: host::wl_surface::WlSurface,
    compositor: host::wl_compositor::WlCompositor,
    sub: host::wl_subcompositor::WlSubcompositor,
    viewporter: WpViewporter,
    shm: host::wl_shm::WlShm,
    dmabuf: Option<buffers::Dmabuf>,
    formats: Vec<(u32, u32, u32)>,
    main_device: Option<libc::dev_t>,
    clock: Option<protocol::Clock>,
    clock_id: u32,
    nominal: Option<u32>,
    forwarding: crate::code_timing::Forwarding,
    qh: QueueHandle<Self>,
    size: (i32, i32),
    serial: u32,
    scale: u32,
    scales: Vec<protocol::Scale>,
    roots: Vec<protocol::Root>,
    pending: Arc<Mutex<Option<Pending>>>,
    output: Option<guest::wl_output::WlOutput>,
    logical: Option<protocol::Logical>,
    keyboard: Option<guest::wl_keyboard::WlKeyboard>,
    pointer: Option<guest::wl_pointer::WlPointer>,
    over: Option<guest::wl_surface::WlSurface>,
    focus: Option<u64>,
    popups: Vec<seat::Popup>,
    children: Vec<protocol::Child>,
    drag: Option<drag::Drag>,
    button_copy: Option<(u32, std::time::Instant, ButtonCopy)>,
    at: (f64, f64),
    events: std::sync::mpsc::Receiver<Input>,
}

impl Bridge {
    fn overlay(&self, guest: &host::wl_surface::WlSurface) -> Overlay {
        let surface = self.compositor.create_surface(&self.qh, ());
        let empty = self.compositor.create_region(&self.qh, ());
        surface.set_input_region(Some(&empty));
        empty.destroy();
        let role = self.sub.get_subsurface(&surface, &self.parent, &self.qh, ());
        let viewport = self.viewporter.get_viewport(&surface, &self.qh, ());
        Overlay { surface, role, viewport, guest: guest.clone() }
    }

    fn run(
        &mut self,
        mut server: Display<Self>,
        mut queue: wayland_client::EventQueue<Self>,
        mut rx: UnixStream,
        toolkit: Arc<toolkit::Socket>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        loop {
            queue.dispatch_pending(self)?;
            server.dispatch_clients(self)?;
            server.flush_clients()?;
            let guest = self.forwarding.callback.map(|_| crate::code_timing::now());
            queue.flush()?;
            self.forwarding.flushed(guest);
            let Some(read) = queue.prepare_read() else { continue };
            let poll = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            let mut fds = [
                poll(read.connection_fd().as_raw_fd()),
                poll(server.as_fd().as_raw_fd()),
                poll(rx.as_raw_fd()),
                poll(toolkit.fd()),
            ];
            // All descriptors are borrowed for this poll.
            if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) } < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err.into());
            }
            if fds[0].revents != 0 {
                match read.read() {
                    Err(wayland_backend::client::WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => (),
                    result => {
                        result?;
                    }
                }
            } else {
                drop(read);
            }
            if fds[3].revents != 0 {
                toolkit.accept(&mut server)?;
            }
            if fds[2].revents != 0 {
                if rx.read(&mut [0; 128])? == 0 {
                    return Ok(());
                }
                while let Ok(event) = self.events.try_recv() {
                    self.input(event);
                }
            }
        }
    }
}

impl Dispatch<host::wl_registry::WlRegistry, GlobalListContents> for Bridge {
    fn event(
        _: &mut Self,
        _: &host::wl_registry::WlRegistry,
        _: host::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(Bridge: ignore host::wl_compositor::WlCompositor);
delegate_noop!(Bridge: ignore host::wl_subcompositor::WlSubcompositor);
delegate_noop!(Bridge: ignore host::wl_subsurface::WlSubsurface);
delegate_noop!(Bridge: ignore host::wl_surface::WlSurface);
delegate_noop!(Bridge: ignore host::wl_region::WlRegion);
delegate_noop!(Bridge: ignore WpViewport);
delegate_noop!(Bridge: ignore host::wl_buffer::WlBuffer);
delegate_noop!(Bridge: ignore WpViewporter);

impl Dispatch<host::wl_callback::WlCallback, guest::wl_callback::WlCallback> for Bridge {
    fn event(
        s: &mut Self,
        _: &host::wl_callback::WlCallback,
        event: host::wl_callback::Event,
        callback: &guest::wl_callback::WlCallback,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let host::wl_callback::Event::Done { callback_data } = event {
            // wl_callback.done has an unspecified clock epoch. Timestamp
            // local receipt instead of subtracting its millisecond payload.
            if s.code {
                s.forwarding.callback.get_or_insert_with(crate::code_timing::now);
            }
            callback.done(callback_data);
        }
    }
}
