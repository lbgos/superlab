use super::*;
use crate::code_timing::{self, Frame};
use wayland_protocols::wp::{
    fractional_scale::v1::server::{wp_fractional_scale_manager_v1 as manager, wp_fractional_scale_v1},
    viewporter::server::{wp_viewport, wp_viewporter},
};
pub(super) type Scale = wp_fractional_scale_v1::WpFractionalScaleV1;
use guest::{
    wl_compositor, wl_data_device_manager, wl_keyboard, wl_output, wl_pointer, wl_region, wl_seat, wl_shm,
    wl_subcompositor, wl_subsurface, wl_surface,
};
use wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1;
use wayland_protocols::xdg::shell::server::{xdg_surface, xdg_toplevel, xdg_wm_base};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New};

macro_rules! global {
    ($ty:ty,$state:ident,$obj:ident,$block:block) => {
        impl GlobalDispatch<$ty, ()> for Bridge {
            fn can_view(client: Client, _: &()) -> bool {
                client.get_data::<toolkit::Theme>().is_none()
                    || matches!(<$ty>::interface().name, "wl_compositor" | "wl_shm" | "xdg_wm_base")
            }
            fn bind(
                $state: &mut Self,
                _: &DisplayHandle,
                _: &Client,
                resource: New<$ty>,
                _: &(),
                init: &mut DataInit<'_, Self>,
            ) {
                let $obj = init.init(resource, ());
                $block
            }
        }
    };
}
macro_rules! request {
    ($ty:ty,$data:ty,$s:ident,$obj:ident,$req:ident,$d:ident,$init:ident,$block:block) => {
        impl Dispatch<$ty,$data> for Bridge {
            fn request($s:&mut Self,_:&Client,$obj:&$ty,$req:<$ty as Resource>::Request,$d:&$data,_:&DisplayHandle,$init:&mut DataInit<'_,Self>) $block
        }
    }
}
pub(super) use request;
macro_rules! ignore {
    ($($ty:ty),*) => {$(request!($ty,(),_s,_obj,_req,_d,_init,{});)*}
}

pub(super) struct Root {
    pub(super) id: Option<u64>,
    pub(super) size: (i32, i32),
    pub(super) view: View,
    pub(super) window: wl_surface::WlSurface,
    destination: Option<(i32, i32)>,
    damage: Vec<[i32; 4]>,
    crop: Crop,
    surface: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
}

// wl_surface.damage is in the guest's destination coordinates. The shell
// replaces that destination, so map both edges outwards, including at zoom
// levels where the two panes round to slightly different widths.
fn damage_span(start: i32, length: i32, guest: i32, host: i32) -> (i32, i32) {
    if length <= 0 {
        return (0, 0);
    }
    let scaled = |n: i32| i64::from(n.clamp(0, guest)) * i64::from(host);
    let left = scaled(start) / i64::from(guest);
    let right = (scaled(start.saturating_add(length)) + i64::from(guest) - 1) / i64::from(guest);
    (left as i32, (right - left) as i32)
}

#[test]
fn destinations_only_apply_to_matching_buffers_including_fractional_padding() {
    let dest = |pixels: (i32, i32)| Destination { logical: (pixels.0, pixels.1), pixels };
    assert!(destination_fits(dest((1260, 864)), Some((1260, 864)), 120));
    assert!(!destination_fits(dest((1260, 864)), Some((1396, 864)), 120));
    assert!(!destination_fits(dest((1396, 864)), Some((1260, 864)), 120));
    assert!(destination_fits(dest((2908, 1363)), Some((2910, 1363)), 280));
    assert!(!destination_fits(dest((2908, 1363)), Some((2911, 1363)), 280));
    assert!(!destination_fits(dest((1260, 864)), None, 120));
}

#[test]
fn damage_covers_the_zoomed_viewport_and_rounds_partial_updates_outward() {
    // 3440x1440 at 4/3 desktop scale, 150% shell zoom, expanded rail.
    assert_eq!(damage_span(0, 1500, 1500, 2250), (0, 2250));
    assert_eq!(damage_span(0, 684, 684, 1026), (0, 1026));
    assert_eq!(damage_span(1499, 1, 1500, 2250), (2248, 2));
    assert_eq!(damage_span(101, 2, 1500, 2250), (151, 4));
    assert_eq!(damage_span(1499, i32::MAX, 1500, 1200), (1199, 1));
}

#[derive(Default)]
struct Crop {
    buffer: Option<(i32, i32)>,
    source: Option<[f64; 4]>,
    applied: Option<[f64; 4]>,
    transformed: bool,
    scaled: bool,
}

impl Crop {
    fn source_for(&self, pixels: (i32, i32), scale: u32) -> Option<[f64; 4]> {
        let (w, h) = self.buffer?;
        let [x, y, width, height] = self.source.unwrap_or([0., 0., w.into(), h.into()]);
        let (pw, ph) = (f64::from(pixels.0), f64::from(pixels.1));
        // Only remove the sub-unit excess from a full-resolution frame.
        // Preserve Chromium's own crop for transformed and in-flight frames.
        let unit = f64::from(scale) / 120.;
        if !self.transformed
            && !self.scaled
            && x == 0.
            && y == 0.
            && (0.0..unit).contains(&(width - pw))
            && (0.0..unit).contains(&(height - ph))
        {
            return (pixels != (w, h)).then_some([0., 0., pw, ph]);
        }
        self.source
    }

    fn apply(&mut self, viewport: &WpViewport, dest: Option<Destination>, scale: u32) {
        let source = dest.map_or(self.source, |d| self.source_for(d.pixels, scale));
        if source != self.applied {
            let [x, y, w, h] = source.unwrap_or([-1.; 4]);
            viewport.set_source(x, y, w, h);
            self.applied = source;
        }
    }
}

#[test]
fn zoom_uses_whole_device_pixels_without_exposing_padding_or_stretching_text() {
    assert_eq!(logical_extent(3128, 160), 2346);
    assert_eq!(logical_extent(1363, 144), 1136);
    assert_eq!(logical_extent(2908, 280), 1247);
    let crop = Crop { buffer: Some((2910, 1363)), ..Default::default() };
    assert_eq!(crop.source_for((2908, 1363), 280), Some([0., 0., 2908., 1363.]));
    let padded = Crop { source: Some([0., 0., 2907., 1363.]), ..crop };
    assert_eq!(padded.source_for((2908, 1363), 280), padded.source);
    assert_eq!(padded.source_for((1400, 1363), 280), padded.source);
}

fn destination_fits(dest: Destination, buffer: Option<(i32, i32)>, scale: u32) -> bool {
    let unit = f64::from(scale) / 120.;
    let Some((bw, bh)) = buffer else { return false };
    let edge = |buffer: i32, target: i32| buffer >= target && f64::from(buffer - target) < unit;
    edge(bw, dest.pixels.0) && edge(bh, dest.pixels.1)
}

impl Root {
    fn commit(&mut self, scale: u32) {
        let surface = outer(&self.window);
        // Both viewport and damage are pending until commit. A shell resize
        // can also change the destination between the two guest requests.
        // Apply a destination only to a buffer that has the matching pixel
        // size, so Chromium's in-flight old buffer is never stretched.
        let mut layout = self.view.lock().unwrap();
        let target = layout.destination;
        let applied = if target.is_some_and(|dest| destination_fits(dest, self.crop.buffer, scale)) {
            target
        } else {
            layout.applied.filter(|dest| destination_fits(*dest, self.crop.buffer, scale))
        };
        layout.applied = applied;
        self.crop.apply(viewport(&self.window), applied, scale);
        if let Some(dest) = applied {
            viewport(&self.window).set_destination(dest.logical.0, dest.logical.1);
        }
        if let (Some((gw, gh)), Some(dest)) = (self.destination, applied) {
            let (hw, hh) = dest.logical;
            for [x, y, w, h] in self.damage.drain(..) {
                let (x, w) = damage_span(x, w, gw, hw);
                let (y, h) = damage_span(y, h, gh, hh);
                if w > 0 && h > 0 {
                    surface.damage(x, y, w, h);
                }
            }
        } else if !self.damage.is_empty() {
            // Initial frames may precede the first host layout.
            self.damage.clear();
            surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        }
        surface.commit();
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        if let Some(layer) = self.view.lock().unwrap().layer.take() {
            layer.role.destroy();
        }
    }
}

impl Bridge {
    pub(super) fn index(&self, id: u64) -> Option<usize> {
        self.roots.iter().position(|r| self.code || r.id == Some(id))
    }

    fn map_root(&self, i: usize) {
        let root = &self.roots[i];
        let surface = outer(&root.window);
        let role = self.sub.get_subsurface(surface, &self.parent, &self.qh, ());
        role.place_below(&self.parent);
        root.view.lock().unwrap().layer = Some(Layer {
            overlay: Some(std::array::from_fn(|_| self.overlay(surface))),
            role,
            viewport: viewport(&root.window).clone(),
            parent: self.parent.clone(),
        });
        if !self.code {
            let mut views = VIEWS.lock().unwrap();
            views.retain(|v| v.strong_count() != 0);
            views.push(Arc::downgrade(&root.view));
        }
        self.window.request_redraw();
        wake();
    }

    pub(super) fn advertise(&self, dh: &DisplayHandle) {
        dh.create_global::<Self, outputs::ZxdgOutputManagerV1, _>(3, ());
        if self.clock.is_some() {
            dh.create_global::<Self, inner_clock::WpPresentation, _>(1, ());
        }
        dh.create_global::<Self, manager::WpFractionalScaleManagerV1, _>(1, ());
        dh.create_global::<Self, wp_viewporter::WpViewporter, _>(1, ());
        dh.create_global::<Self, wl_compositor::WlCompositor, _>(4, ());
        dh.create_global::<Self, wl_subcompositor::WlSubcompositor, _>(1, ());
        dh.create_global::<Self, wl_shm::WlShm, _>(1, ());
        dh.create_global::<Self, wl_output::WlOutput, _>(4, ());
        dh.create_global::<Self, wl_seat::WlSeat, _>(5, ());
        dh.create_global::<Self, wl_data_device_manager::WlDataDeviceManager, _>(3, ());
        dh.create_global::<Self, xdg_wm_base::XdgWmBase, _>(3, ());
        if self.dmabuf.is_some() {
            dh.create_global::<Self, ZwpLinuxDmabufV1, _>(3, ());
        }
    }
    pub(super) fn configure(&mut self, i: usize) {
        let root = &self.roots[i];
        self.serial = self.serial.wrapping_add(1);
        // Opener-owned windows are captured by CDP. Preserve their normal
        // window geometry until we have matched a real Direct tab.
        let mut states = Vec::new();
        if self.code || root.id.is_some() {
            states.push(xdg_toplevel::State::Fullscreen as u32);
        }
        if self.focus.is_some_and(|id| self.code || root.id == Some(id)) {
            states.push(xdg_toplevel::State::Activated as u32);
        }
        root.toplevel.configure(root.size.0, root.size.1, states.into_iter().flat_map(u32::to_ne_bytes).collect());
        root.surface.configure(self.serial);
        trace!("Guest configure {:?} {}x{}", root.id, root.size.0, root.size.1);
    }
}

global!(manager::WpFractionalScaleManagerV1, _s, _o, {});
global!(wp_viewporter::WpViewporter, _s, _o, {});
request!(manager::WpFractionalScaleManagerV1, (), s, _o, req, _d, init, {
    if let manager::Request::GetFractionalScale { id, .. } = req {
        let obj = init.init(id, ());
        obj.preferred_scale(s.scale);
        s.scales.push(obj);
    }
});
request!(wp_viewporter::WpViewporter, (), _s, _o, req, _d, init, {
    if let wp_viewporter::Request::GetViewport { id, surface } = req {
        init.init(id, surface);
    }
});
ignore!(Scale);
request!(wp_viewport::WpViewport, wl_surface::WlSurface, s, _o, req, inner, _init, {
    let view = viewport(inner);
    // Chromium can crop padding in the same commit that changes the
    // destination. Keep both until we have the matching root buffer.
    if let wp_viewport::Request::SetSource { x, y, width, height } = req {
        if let Some(root) = s.roots.iter_mut().find(|r| r.window == *inner) {
            root.crop.source = (width > 0.).then_some([x, y, width, height]);
        } else {
            view.set_source(x, y, width, height);
        }
    } else if let wp_viewport::Request::SetDestination { width, height } = req {
        if let Some(root) = s.roots.iter_mut().find(|r| r.window == *inner) {
            root.destination = (width > 0 && height > 0).then_some((width, height));
            return;
        }
        if let Some(popup) = s.popups.iter_mut().find(|p| p.surface == *inner) {
            popup.explicit_destination(width, height);
            return;
        }
        view.set_destination(width, height);
        let hit = &mut *inner.data::<Surface>().unwrap().hit.lock().unwrap();
        hit.size = (width, height);
    }
});
global!(wl_compositor::WlCompositor, _s, _o, {});
global!(wl_subcompositor::WlSubcompositor, _s, _o, {});
global!(xdg_wm_base::XdgWmBase, _s, _o, {});
global!(wl_data_device_manager::WlDataDeviceManager, _s, _o, {});
global!(wl_shm::WlShm, _s, shm, {
    shm.format(wl_shm::Format::Argb8888);
    shm.format(wl_shm::Format::Xrgb8888);
});
global!(ZwpLinuxDmabufV1, s, dmabuf, {
    for &(format, hi, lo) in &s.formats {
        if dmabuf.version() >= 3 { dmabuf.modifier(format, hi, lo) } else { dmabuf.format(format) }
    }
});
global!(wl_output::WlOutput, s, o, {
    o.geometry(
        0,
        0,
        0,
        0,
        wl_output::Subpixel::Unknown,
        "Superlab".into(),
        "Code".into(),
        wl_output::Transform::Normal,
    );
    s.output = Some(o);
    s.output_info();
});
impl Bridge {
    pub(super) fn output_info(&mut self) {
        let s = self;
        let Some(o) = &s.output else { return };
        let hz = s.window.current_monitor().and_then(|m| m.refresh_rate_millihertz());
        s.nominal = crate::period(hz).and_then(|t| t.as_nanos().try_into().ok());
        let hz = hz.unwrap_or(60000);
        let px = |n: i32| (n as f64 * s.scale as f64 / 120.).ceil() as i32;
        o.mode(wl_output::Mode::Current | wl_output::Mode::Preferred, px(s.size.0), px(s.size.1), hz as i32);
        if o.version() >= 4 {
            o.name("Code".into());
            o.description("Code".into());
        }
        if let Some(info) = &s.logical {
            info.logical_size(s.size.0, s.size.1);
            if info.version() < 3 {
                info.done();
            }
        }
        if o.version() >= 2 {
            o.scale(s.scale.div_ceil(120) as i32);
            o.done();
        }
    }
}
global!(wl_seat::WlSeat, _s, seat, {
    if seat.version() >= 2 {
        seat.name("Code".into());
    }
    seat.capabilities(wl_seat::Capability::Keyboard | wl_seat::Capability::Pointer);
});
ignore!(wl_output::WlOutput, wl_pointer::WlPointer);
struct Region {
    proxy: host::wl_region::WlRegion,
    non_empty: Mutex<bool>,
}
impl Drop for Region {
    fn drop(&mut self) {
        self.proxy.destroy();
    }
}
request!(wl_region::WlRegion, Region, _s, _o, req, region, _init, {
    match req {
        wl_region::Request::Add { x, y, width, height } => {
            *region.non_empty.lock().unwrap() |= width > 0 && height > 0;
            region.proxy.add(x, y, width, height);
        }
        wl_region::Request::Subtract { x, y, width, height } => region.proxy.subtract(x, y, width, height),
        _ => {}
    }
});
ignore!(wl_keyboard::WlKeyboard);
request!(wl_seat::WlSeat, (), s, _seat, req, _d, init, {
    if let wl_seat::Request::GetPointer { id } = req {
        s.pointer = Some(init.init(id, ()));
    } else if let wl_seat::Request::GetKeyboard { id } = req {
        let keyboard = init.init(id, ());
        if s.code || seat::dialog_keymap(&keyboard).is_err() {
            let empty = std::fs::File::open("/dev/null").unwrap();
            keyboard.keymap(wl_keyboard::KeymapFormat::NoKeymap, empty.as_fd(), 0);
        }
        if keyboard.version() >= 4 {
            keyboard.repeat_info(0, 0);
        }
        s.keyboard = Some(keyboard);
    }
});
request!(wl_data_device_manager::WlDataDeviceManager, (), _s, _o, req, _d, init, {
    match req {
        wl_data_device_manager::Request::CreateDataSource { id } => {
            init.init(id, Mutex::new(drag::Source::default()));
        }
        wl_data_device_manager::Request::GetDataDevice { id, .. } => {
            init.init(id, ());
        }
        _ => {}
    }
});
// Chromium uses ordinary subsurfaces for bubbles, e.g. permission requests.
// Only interactive children participate in the guest pointer hit test.
#[derive(Default)]
struct Hit {
    size: (i32, i32),
    transparent: bool,
    mapped: bool,
}
pub(super) struct Child {
    pub(super) parent: wl_surface::WlSurface,
    pub(super) surface: wl_surface::WlSurface,
    role: host::wl_subsurface::WlSubsurface,
    at: (i32, i32),
}
impl Child {
    pub(super) fn local(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let hit = self.surface.data::<Surface>()?.hit.lock().unwrap();
        let (x, y) = (x - self.at.0 as f64, y - self.at.1 as f64);
        (!hit.transparent
            && hit.mapped
            && (0.0..hit.size.0 as f64).contains(&x)
            && (0.0..hit.size.1 as f64).contains(&y))
        .then_some((x, y))
    }
}
struct Surface {
    hit: Mutex<Hit>,
    entered: std::sync::atomic::AtomicBool,
    proxy: host::wl_surface::WlSurface,
    viewport: WpViewport,
}
impl Drop for Surface {
    fn drop(&mut self) {
        if self.proxy.is_alive() {
            self.viewport.destroy();
            self.proxy.destroy();
        }
    }
}
pub(super) fn outer(surface: &wl_surface::WlSurface) -> &host::wl_surface::WlSurface {
    &surface.data::<Surface>().unwrap().proxy
}
pub(super) fn viewport(surface: &wl_surface::WlSurface) -> &WpViewport {
    &surface.data::<Surface>().unwrap().viewport
}
request!(wl_compositor::WlCompositor, (), s, _o, req, _d, init, {
    match req {
        wl_compositor::Request::CreateSurface { id } => {
            let surface = s.compositor.create_surface(&s.qh, ());
            let empty = s.compositor.create_region(&s.qh, ());
            surface.set_input_region(Some(&empty));
            empty.destroy();
            let viewport = s.viewporter.get_viewport(&surface, &s.qh, ());
            init.init(
                id,
                Surface {
                    hit: Mutex::default(),
                    proxy: surface,
                    viewport,
                    entered: std::sync::atomic::AtomicBool::new(false),
                },
            );
        }
        wl_compositor::Request::CreateRegion { id } => {
            init.init(id, Region { proxy: s.compositor.create_region(&s.qh, ()), non_empty: Mutex::new(false) });
        }
        _ => {}
    }
});
request!(wl_surface::WlSurface, Surface, s, _o, req, raw, init, {
    let surf = &raw.proxy;
    use wl_surface::Request::*;
    match req {
        // Without Chromium's opaque region the compositor must also paint
        // the parent underneath each damaged ARGB video frame.
        SetOpaqueRegion { region } => {
            surf.set_opaque_region(region.as_ref().map(|r| &r.data::<Region>().unwrap().proxy));
        }
        SetInputRegion { region } => {
            raw.hit.lock().unwrap().transparent =
                region.is_some_and(|r| !*r.data::<Region>().unwrap().non_empty.lock().unwrap());
        }
        Attach { buffer, x, y } => {
            raw.hit.lock().unwrap().mapped = buffer.is_some();
            let size = buffer.as_ref().and_then(buffers::size);
            if let Some(root) = s.roots.iter_mut().find(|r| r.window == *_o) {
                root.crop.buffer = size;
            } else if let Some(popup) = s.popups.iter().find(|p| p.surface == *_o)
                && let Some((w, h)) = size
            {
                popup.attached(w, h);
            }
            // A working GPU feature flag alone does not prove Chromium is
            // exporting a GPU buffer. Confirm a real attachment, not a cursor.
            if let Some(b) = &buffer {
                let dma = buffers::dma(b);
                let page_surface =
                    s.roots.iter().any(|r| r.window == *_o) || s.children.iter().any(|c| c.surface == *_o);
                if page_surface && (dma || s.dmabuf.is_none()) {
                    if s.code {
                        s.forwarding.attach.get_or_insert_with(code_timing::now);
                    }
                    let mut view = s.view.lock().unwrap();
                    if !view.attached {
                        crate::code_timing::log(&format!(
                            "{} attached {}",
                            if s.code { "Code" } else { "Browser" },
                            if dma { "DMA-BUF" } else { "shm" }
                        ));
                        trace!("Code attached {}", if dma { "DMA-BUF" } else { "shm" });
                        view.attached = true;
                        view.first_buffer_by = None;
                    }
                }
            }
            let real = buffer.as_ref().and_then(buffers::outer);
            surf.attach(real, x, y);
        }
        Commit => {
            #[cfg(feature = "code-bench")]
            let track = s.code || crate::shell::bench::browser();
            #[cfg(not(feature = "code-bench"))]
            let track = s.code;
            let root = s.roots.iter_mut().find(|r| r.window == *_o);
            if track && root.is_some() {
                let sent = code_timing::now();
                if s.code {
                    s.forwarding.commit.get_or_insert(sent);
                }
                if let Some(clock) = &s.clock {
                    clock.feedback(surf, &s.qh, sent);
                } else if s.code {
                    code_timing::record(sent, code_timing::Frame::Submitted(sent), true);
                }
            }
            if let Some(root) = root {
                root.commit(s.scale);
            } else {
                surf.commit();
            }
            if !raw.entered.swap(true, std::sync::atomic::Ordering::Relaxed)
                && let Some(output) = &s.output
                && _o.client() == output.client()
            {
                _o.enter(output);
            }
        }
        Frame { callback } => {
            surf.frame(&s.qh, init.init(callback, ()));
        }
        SetBufferScale { scale } => {
            if let Some(root) = s.roots.iter_mut().find(|r| r.window == *_o) {
                root.crop.scaled = scale != 1;
            }
            surf.set_buffer_scale(scale);
        }
        SetBufferTransform { transform } => {
            if let Ok(transform) = host::wl_output::Transform::try_from(u32::from(transform)) {
                if let Some(root) = s.roots.iter_mut().find(|r| r.window == *_o) {
                    root.crop.transformed = transform != host::wl_output::Transform::Normal;
                }
                surf.set_buffer_transform(transform);
            }
        }
        Damage { x, y, width, height } => {
            if let Some(root) = s.roots.iter_mut().find(|r| r.window == *_o) {
                root.damage.push([x, y, width, height]);
            } else if s.popups.iter().any(|p| p.surface == *_o) {
                surf.damage_buffer(0, 0, i32::MAX, i32::MAX);
            } else {
                surf.damage(x, y, width, height);
            }
        }
        DamageBuffer { x, y, width, height } => surf.damage_buffer(x, y, width, height),
        Destroy => {
            raw.viewport.destroy();
            surf.destroy();
        }
        _ => {}
    }
});
ignore!(guest::wl_callback::WlCallback);
request!(wl_subcompositor::WlSubcompositor, (), s, _o, req, _d, init, {
    if let wl_subcompositor::Request::GetSubsurface { id, surface, parent } = req {
        let sub = s.sub.get_subsurface(outer(&surface), outer(&parent), &s.qh, ());
        if s.roots.iter().any(|r| r.window == parent) {
            // Chromium creates its non-interactive fullscreen hint on the
            // initial blank Code window before the first host presentation.
            // Keep startup chrome behind the page. --kiosk also disables
            // context menus. Later children and interactive dialogs stay above.
            if s.code
                && surface.data::<Surface>().unwrap().hit.lock().unwrap().transparent
                && s.view.lock().unwrap().destination.is_none()
            {
                sub.place_below(outer(&parent));
            }
            s.children.push(Child { parent, surface, role: sub.clone(), at: (0, 0) });
        }
        init.init(id, sub);
    }
});
request!(wl_subsurface::WlSubsurface, host::wl_subsurface::WlSubsurface, s, _o, req, sub, _init, {
    use wl_subsurface::Request::*;
    match req {
        SetDesync => sub.set_desync(),
        SetSync => sub.set_sync(),
        SetPosition { x, y } => {
            if let Some(child) = s.children.iter_mut().find(|c| c.role == *sub) {
                child.at = (x, y);
                trace!("Code child at {x},{y}");
            }
            sub.set_position(x, y);
        }
        PlaceBelow { sibling } => sub.place_below(outer(&sibling)),
        PlaceAbove { sibling } => sub.place_above(outer(&sibling)),
        Destroy => {
            s.children.retain(|c| c.role != *sub);
            sub.destroy();
        }
        _ => {}
    }
});
request!(xdg_wm_base::XdgWmBase, (), _s, _o, req, _d, init, {
    match req {
        xdg_wm_base::Request::CreatePositioner { id } => {
            init.init(id, Mutex::new(seat::Position::default()));
        }
        xdg_wm_base::Request::GetXdgSurface { id, surface } => {
            init.init(id, surface);
        }
        _ => {}
    }
});
request!(xdg_surface::XdgSurface, wl_surface::WlSurface, s, obj, req, inner, init, {
    let toolkit = inner.client().is_some_and(|c| c.get_data::<toolkit::Theme>().is_some());
    match req {
        xdg_surface::Request::GetToplevel { id } => {
            let toplevel = init.init(id, ());
            if toolkit || (s.code && !s.roots.is_empty()) {
                toplevel.close();
                return;
            }
            let view = if s.code {
                s.view.clone()
            } else {
                Arc::new(Mutex::new(Layout {
                    layer: None,
                    shm: s.shm.clone(),
                    qh: s.qh.clone(),
                    dpi: s.window.scale_factor(),
                    destination: None,
                    applied: None,
                    target: None,
                    first_buffer_by: None,
                    attached: false,
                }))
            };
            let i = s.roots.len();
            s.roots.push(Root {
                id: None,
                view,
                size: s.size,
                window: inner.clone(),
                destination: None,
                damage: Vec::new(),
                crop: Crop::default(),
                surface: obj.clone(),
                toplevel,
            });
            if s.code {
                s.map_root(i);
            }
            s.configure(i);
            if s.code
                && s.focus.is_some()
                && let Some(kbd) = &s.keyboard
            {
                s.serial += 1;
                kbd.enter(s.serial, inner, vec![]);
            }
        }
        xdg_surface::Request::SetWindowGeometry { x, y, width, height } => {
            if let Some(popup) = s.popups.iter_mut().find(|p| p.surface == *inner) {
                popup.geometry(x, y, width, height);
            }
        }
        xdg_surface::Request::GetPopup { id, positioner, parent } => {
            let popup = init.init(id, ());
            // An opener, a background pane or an unbound window must never
            // put its popup on another tab's native layer.
            if toolkit
                || (!s.code
                    && !s
                        .roots
                        .iter()
                        .any(|r| r.id.is_some() && r.id == s.focus && Some(&r.surface) == parent.as_ref()))
            {
                popup.popup_done();
                return;
            }
            let position = *positioner.data::<Mutex<seat::Position>>().unwrap().lock().unwrap();
            s.popup(popup, inner, obj, position);
        }
        _ => {}
    }
});
request!(xdg_toplevel::XdgToplevel, (), s, obj, req, _d, _init, {
    let Some(i) = s.roots.iter().position(|r| r.toplevel == *obj) else { return };
    match req {
        xdg_toplevel::Request::SetTitle { title } if !s.code && s.roots[i].id.is_none() => {
            let pending = s.pending.lock().unwrap().take_if(|p| title.contains(&p.marker));
            if let Some(p) = pending {
                for root in &mut s.roots {
                    if root.id == Some(p.id) {
                        root.id = None;
                        root.view.lock().unwrap().target = None;
                    }
                }
                s.roots[i].id = Some(p.id);
                s.map_root(i);
                s.configure(i);
                trace!("Browser bound Wayland window {}", p.id);
                let _ = p.ready.send(());
            }
        }
        // Embedded windows own exactly their pane, including during session
        // restore. Opener-owned windows keep Chromium's normal geometry.
        xdg_toplevel::Request::UnsetFullscreen if s.code || s.roots[i].id.is_some() => s.configure(i),
        xdg_toplevel::Request::Destroy => {
            let root = s.roots.remove(i);
            s.children.retain(|c| c.parent != root.window);
            if !s.code && s.focus == root.id {
                s.focus = None;
            }
        }
        _ => {}
    }
});

use wayland_protocols::wp::presentation_time::{
    client::{wp_presentation as clock, wp_presentation_feedback as report},
    server::{wp_presentation as inner_clock, wp_presentation_feedback as inner_report},
};

pub(super) type Clock = clock::WpPresentation;
type Feedback = inner_report::WpPresentationFeedback;
global!(inner_clock::WpPresentation, s, clock, {
    clock.clock_id(s.clock_id);
});
request!(inner_clock::WpPresentation, (), s, _obj, req, _d, init, {
    if let inner_clock::Request::Feedback { surface, callback } = req {
        let report = init.init(callback, ());
        s.clock.as_ref().unwrap().feedback(outer(&surface), &s.qh, report);
    }
});
ignore!(Feedback);
impl wayland_client::Dispatch<Clock, ()> for Bridge {
    fn event(s: &mut Self, _: &Clock, event: clock::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let clock::Event::ClockId { clk_id } = event {
            trace!("Code presentation clock {clk_id}");
            s.clock_id = clk_id;
        }
    }
}
impl wayland_client::Dispatch<report::WpPresentationFeedback, Feedback> for Bridge {
    fn event(
        s: &mut Self,
        _: &report::WpPresentationFeedback,
        event: report::Event,
        callback: &Feedback,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            report::Event::Presented { tv_sec_hi, tv_sec_lo, tv_nsec, refresh, seq_hi, seq_lo, flags } => {
                callback.presented(
                    tv_sec_hi,
                    tv_sec_lo,
                    tv_nsec,
                    refresh,
                    seq_hi,
                    seq_lo,
                    inner_report::Kind::from_bits_retain(u32::from(flags)),
                );
                trace!("Code presented {seq_lo} {refresh}");
            }
            report::Event::Discarded => callback.discarded(),
            report::Event::SyncOutput { .. } => {
                if let Some(output) = &s.output {
                    callback.sync_output(output);
                }
            }
            _ => {}
        }
    }
}

use wayland_protocols::xdg::xdg_output::zv1::server::{zxdg_output_manager_v1 as outputs, zxdg_output_v1 as output};
pub(super) type Logical = output::ZxdgOutputV1;
global!(outputs::ZxdgOutputManagerV1, _s, _o, {});
request!(outputs::ZxdgOutputManagerV1, (), s, _o, req, _d, init, {
    if let outputs::Request::GetXdgOutput { id, output } = req {
        let info = init.init(id, ());
        info.logical_position(0, 0);
        info.logical_size(s.size.0, s.size.1);
        if info.version() >= 2 {
            info.name("Code".into());
            info.description("Code".into());
        }
        if info.version() < 3 {
            info.done();
        }
        s.logical = Some(info);
        if output.version() >= 2 {
            output.done();
        }
    }
});
ignore!(output::ZxdgOutputV1);

impl wayland_client::Dispatch<report::WpPresentationFeedback, i64> for Bridge {
    fn event(
        s: &mut Self,
        _: &report::WpPresentationFeedback,
        event: report::Event,
        sent: &i64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        record_feedback(event, *sent, s.clock_id, true, s.code, s.nominal);
    }
}

// For a Wayland screencast it is the host window commit that reaches the
// display. Winit already reads the connection, so only drain pending events.
pub struct ParentClock {
    queue: wayland_client::EventQueue<ClockId>,
    clock: Clock,
    id: ClockId,
    surface: host::wl_surface::WlSurface,
    _window: Arc<Window>,
}
struct ClockId(u32);
impl ParentClock {
    pub fn new(window: &Arc<Window>) -> Option<Self> {
        let (conn, surface) = host_surface(window).ok()?;
        let (globals, queue) = registry_queue_init::<ClockId>(&conn).ok()?;
        let clock = globals.bind(&queue.handle(), 1..=1, ()).ok()?;
        Some(Self { queue, clock, id: ClockId(libc::CLOCK_MONOTONIC as u32), surface, _window: window.clone() })
    }
    pub fn request(&self, sent: i64) {
        self.clock.feedback(&self.surface, &self.queue.handle(), sent);
    }
    pub fn drain(&mut self) {
        let _ = self.queue.dispatch_pending(&mut self.id);
    }
}
impl Drop for ParentClock {
    fn drop(&mut self) {
        self.clock.destroy();
    }
}
impl wayland_client::Dispatch<host::wl_registry::WlRegistry, GlobalListContents> for ClockId {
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
impl wayland_client::Dispatch<Clock, ()> for ClockId {
    fn event(s: &mut Self, _: &Clock, event: clock::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let clock::Event::ClockId { clk_id } = event {
            s.0 = clk_id;
        }
    }
}
impl wayland_client::Dispatch<report::WpPresentationFeedback, i64> for ClockId {
    fn event(
        s: &mut Self,
        _: &report::WpPresentationFeedback,
        event: report::Event,
        sent: &i64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        record_feedback(event, *sent, s.0, false, true, None);
    }
}

fn record_feedback(event: report::Event, sent: i64, clock_id: u32, direct: bool, code: bool, nominal: Option<u32>) {
    match event {
        report::Event::Presented { tv_sec_hi, tv_sec_lo, tv_nsec, refresh, .. } => {
            let ns = ((i64::from(tv_sec_hi) << 32) | i64::from(tv_sec_lo)) * 1_000_000_000 + i64::from(tv_nsec);
            let offset = if clock_id == libc::CLOCK_MONOTONIC as u32 {
                0
            } else {
                crate::code_timing::now() - crate::code_timing::stamp(clock_id)
            };
            if code {
                code_timing::record(sent, Frame::Presented { at: ns + offset, refresh, nominal }, direct);
            }
            #[cfg(feature = "code-bench")]
            if !direct && crate::shell::bench::browser() {
                eprintln!("BENCH parent {sent} {}", ns + offset);
            }
            #[cfg(feature = "code-bench")]
            if direct
                && crate::shell::bench::report_guest(code)
                && let report::Event::Presented { refresh, seq_hi, seq_lo, flags, .. } = event
            {
                let seq = (u64::from(seq_hi) << 32) | u64::from(seq_lo);
                eprintln!("BENCH presented {sent} {ns} {refresh} {seq} {}", u32::from(flags));
            }
        }
        report::Event::Discarded => record_discard(sent, direct, code),
        _ => {}
    }
}

fn record_discard(sent: i64, direct: bool, code: bool) {
    if code {
        code_timing::record(sent, Frame::Discarded, direct);
    }
    #[cfg(feature = "code-bench")]
    if direct && crate::shell::bench::report_guest(code) {
        eprintln!("BENCH discarded {sent}");
    }
}
