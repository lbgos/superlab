use super::protocol::{outer, request};
use super::*;
use guest::{wl_pointer, wl_surface};
use wayland_protocols::xdg::shell::server::{xdg_popup, xdg_positioner, xdg_surface};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle};

pub(super) enum Input {
    Size(u64, i32, i32, u32),
    Focus(u64, bool),
    Visible(u64, bool),
    DialogKey(u32, bool),
    Scroll(f64, f64),
    Pointer(u64, f64, f64, Option<(u8, bool)>, Option<ButtonCopy>),
    CancelButtonCopy,
}

#[derive(Default, Clone, Copy, Debug)]
pub(super) struct Position {
    size: (i32, i32),
    anchor: (i32, i32, i32, i32),
    offset: (i32, i32),
    anchor_edge: u32,
    gravity: u32,
    flip_y: bool,
}

request!(xdg_positioner::XdgPositioner, Mutex<Position>, _s, _o, req, d, _init, {
    let mut p = d.lock().unwrap();
    use xdg_positioner::Request::*;
    match req {
        SetSize { width, height } => p.size = (width, height),
        SetAnchorRect { x, y, width, height } => p.anchor = (x, y, width, height),
        SetOffset { x, y } => p.offset = (x, y),
        SetAnchor { anchor } => p.anchor_edge = anchor.into(),
        SetGravity { gravity } => p.gravity = gravity.into(),
        SetConstraintAdjustment { constraint_adjustment } => {
            p.flip_y = u32::from(constraint_adjustment) & xdg_positioner::ConstraintAdjustment::FlipY.bits() != 0;
        }
        _ => {}
    }
});

pub(super) struct Popup {
    owner: u64,
    token: xdg_popup::XdgPopup,
    pub(super) surface: wl_surface::WlSurface,
    layer: Layer,
    bounds: (i32, i32, i32, i32),
    shadow: (i32, i32),
    zoom: f64,
    explicit: bool,
}

fn app_zoom(scale: u32, dpi: f64) -> f64 {
    f64::from(scale) / (120. * dpi)
}

// Chromium's popup destination stays in DIPs; the parent surface is in host
// logical coordinates zoomed by the app canvas scale. Map the configure point
// through that zoom and step back by the unscaled shadow margin.
fn popup_position(bounds: (i32, i32), shadow: (i32, i32), zoom: f64) -> (i32, i32) {
    let dip = |n: i32| (f64::from(n) * zoom).round() as i32;
    (dip(bounds.0) - shadow.0, dip(bounds.1) - shadow.1)
}

fn popup_destination(width: i32, height: i32) -> Option<(i32, i32)> {
    (width > 0 && height > 0).then_some((width, height))
}

impl Popup {
    // xdg_popup.configure locates the menu. The actual surface starts
    // before that point because Chromium includes shadows in the buffer.
    pub(super) fn geometry(&mut self, x: i32, y: i32, width: i32, height: i32) {
        self.shadow = (x, y);
        self.bounds.2 = width;
        self.bounds.3 = height;
        let (left, top) = popup_position((self.bounds.0, self.bounds.1), (x, y), self.zoom);
        self.layer.role.set_position(left, top);
        self.layer.parent.commit();
    }

    fn origin(&self) -> (i32, i32) {
        (self.bounds.0 - self.shadow.0, self.bounds.1 - self.shadow.1)
    }

    pub(super) fn destination(&self, width: i32, height: i32) {
        if let Some((width, height)) = popup_destination(width, height) {
            self.layer.viewport.set_destination(width, height);
        }
    }

    pub(super) fn explicit_destination(&mut self, width: i32, height: i32) {
        self.explicit = true;
        self.destination(width, height);
    }

    pub(super) fn attached(&self, width: i32, height: i32) {
        if !self.explicit {
            // At a popup surface scale of 1 Chromium can omit the viewport entirely.
            self.destination(width, height);
        }
    }
}

request!(xdg_popup::XdgPopup, (), state, obj, req, _d, _init, {
    if let xdg_popup::Request::Destroy = req
        && let Some(i) = state.popups.iter().position(|p| p.token == *obj)
    {
        let popup = state.popups.remove(i);
        popup.layer.role.destroy();
    }
});

impl Bridge {
    pub(super) fn popup(
        &mut self,
        token: xdg_popup::XdgPopup,
        surface: &wl_surface::WlSurface,
        xdg: &xdg_surface::XdgSurface,
        p: Position,
    ) {
        let Some(root) = self.focus.and_then(|id| self.index(id)).map(|i| &self.roots[i]) else {
            token.popup_done();
            return;
        };
        let (width, height) = p.size;
        let (ax, ay, aw, ah) = p.anchor;
        let edge = |edge: u32, w: i32, h: i32| {
            let x = match edge {
                3 | 5 | 6 => 0,
                4 | 7 | 8 => w,
                _ => w / 2,
            };
            let y = match edge {
                1 | 5 | 7 => 0,
                2 | 6 | 8 => h,
                _ => h / 2,
            };
            (x, y)
        };
        let (cx, cy) = edge(p.anchor_edge, aw, ah);
        let (gx, gy) = edge(p.gravity, width, height);
        let x = (ax + cx + p.offset.0 + gx - width).clamp(0, (root.size.0 - width).max(0));
        let y = ay + cy + p.offset.1 + gy - height;
        let flipped = ay + ah - cy - p.offset.1 - gy;
        let max_y = (root.size.1 - height).max(0);
        let y = if p.flip_y && !(0..=max_y).contains(&y) && (0..=max_y).contains(&flipped) {
            flipped
        } else {
            y.clamp(0, max_y)
        };
        trace!("Code popup {:?} at {x},{y}", p);
        let parent = outer(&root.window);
        let role = self.sub.get_subsurface(outer(surface), parent, &self.qh, ());
        let viewport = super::protocol::viewport(surface).clone();
        let zoom = app_zoom(self.scale, root.view.lock().unwrap().dpi);
        role.set_desync();
        token.configure(x, y, width, height);
        self.serial += 1;
        xdg.configure(self.serial);
        let mut popup = Popup {
            owner: self.focus.unwrap(),
            token,
            surface: surface.clone(),
            layer: Layer { overlay: None, role, viewport, parent: parent.clone() },
            bounds: (x, y, width, height),
            shadow: (0, 0),
            zoom,
            explicit: false,
        };
        popup.geometry(0, 0, width, height);
        popup.destination(width, height);
        self.popups.push(popup);
    }

    pub(super) fn input(&mut self, event: Input) {
        self.serial = self.serial.wrapping_add(1);
        match event {
            Input::Visible(id, visible) => {
                if let Some(i) = self.index(id) {
                    let target = visible.then_some(id);
                    let changed = {
                        let mut view = self.roots[i].view.lock().unwrap();
                        let changed = view.target != target;
                        view.target = target;
                        changed
                    };
                    self.window.request_redraw();
                    if changed {
                        wake();
                    }
                }
            }
            Input::Size(id, w, h, scale) => {
                let i = self.index(id);
                if self.scale != scale || i.is_some_and(|i| self.roots[i].size != (w, h)) {
                    for popup in &self.popups {
                        if self.code || popup.owner == id {
                            popup.token.popup_done();
                        }
                    }
                }
                if self.size != (w, h) || self.scale != scale {
                    self.size = (w, h);
                    self.scale = scale;
                    self.output_info();
                    self.scales.retain(Resource::is_alive);
                    for s in &self.scales {
                        s.preferred_scale(scale);
                    }
                }
                if let Some(i) = i
                    && self.roots[i].size != (w, h)
                {
                    self.roots[i].size = (w, h);
                    self.configure(i);
                }
            }
            Input::CancelButtonCopy => self.button_copy = None,
            Input::Focus(id, active) if active != (self.focus == Some(id)) => {
                self.button_copy = None;
                self.focus = active.then_some(id);
                if let Some(i) = self.index(id) {
                    self.configure(i);
                    if let Some(kbd) = &self.keyboard {
                        if active {
                            kbd.enter(self.serial, &self.roots[i].window, vec![]);
                        } else {
                            kbd.leave(self.serial, &self.roots[i].window);
                        }
                    }
                }
                if !active {
                    if let Some(drag) = self.drag.take() {
                        drag.cancel();
                    }
                    for p in &self.popups {
                        p.token.popup_done();
                    }
                }
            }
            Input::DialogKey(code, shift) if self.focus.is_some() => {
                let Some(keyboard) = &self.keyboard else { return };
                use guest::wl_keyboard::KeyState::*;
                // A dismissal can restore page focus before the release.
                // Keep each keystroke wholly inside the private seat.
                if shift {
                    keyboard.modifiers(self.serial, 1, 0, 0, 0);
                }
                keyboard.key(self.serial, millis(), code, Pressed);
                keyboard.key(self.serial, millis(), code, Released);
                if shift {
                    keyboard.modifiers(self.serial, 0, 0, 0, 0);
                }
            }
            Input::Scroll(dx, dy) => {
                let Some(pointer) = &self.pointer else { return };
                let time = millis();
                let axes = [(wl_pointer::Axis::HorizontalScroll, dx), (wl_pointer::Axis::VerticalScroll, dy)];
                let discrete = dx % 48. == 0. && dy % 48. == 0.;
                if pointer.version() >= 5 {
                    pointer.axis_source(if discrete {
                        wl_pointer::AxisSource::Wheel
                    } else {
                        wl_pointer::AxisSource::Finger
                    });
                }
                for (axis, delta) in axes {
                    if delta == 0. {
                        continue;
                    }
                    if discrete && pointer.version() >= 5 {
                        pointer.axis_discrete(axis, (delta / 48.) as i32);
                    }
                    pointer.axis(time, axis, if discrete { delta * 10. / 48. } else { delta });
                }
                if pointer.version() >= 5 {
                    pointer.frame();
                }
            }
            Input::Pointer(id, mut x, mut y, button, copy) => {
                let Some(i) = self.index(id) else { return };
                let root = &self.roots[i];
                let Some(pointer) = &self.pointer else { return };
                x *= 120. / self.scale as f64;
                y *= 120. / self.scale as f64;
                self.at = (x, y);
                if let Some(drag) = &self.drag {
                    drag.motion(millis(), x, y);
                    if button == Some((0, false)) {
                        self.drag.take().unwrap().finish(root.size, self.at);
                    }
                    return;
                }
                let mut target = &root.window;
                if let Some(p) = self.popups.last().filter(|p| self.code || p.owner == id) {
                    let (a, b, w, h) = p.bounds;
                    if (a..a + w).contains(&(x as i32)) && (b..b + h).contains(&(y as i32)) {
                        target = &p.surface;
                        let (left, top) = p.origin();
                        x -= f64::from(left);
                        y -= f64::from(top);
                    } else if matches!(button, Some((_, true))) {
                        p.token.popup_done();
                        return;
                    }
                } else if let Some((child, (a, b))) = self
                    .children
                    .iter()
                    .rev()
                    .filter(|c| c.parent == root.window)
                    .find_map(|c| c.local(x, y).map(|v| (c, v)))
                {
                    target = &child.surface;
                    (x, y) = (a, b);
                }
                if self.over.as_ref() != Some(target) {
                    if let Some(old) = self.over.take().filter(|o| o.is_alive()) {
                        pointer.leave(self.serial, &old);
                    }
                    pointer.enter(self.serial, target, x, y);
                    self.over = Some(target.clone());
                }
                let time = millis();
                pointer.motion(time, x, y);
                if let Some((b, down)) = button {
                    use wl_pointer::ButtonState::*;
                    if down {
                        self.button_copy = copy.map(|send| (self.serial, std::time::Instant::now(), send));
                    }
                    let button = match b {
                        0 => 272,
                        1 => 274,
                        2 => 273,
                        _ => return,
                    };
                    pointer.button(self.serial, time, button, if down { Pressed } else { Released });
                }
                if pointer.version() >= 5 {
                    pointer.frame();
                }
            }
            _ => {}
        }
    }
}

fn millis() -> u32 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    (ts.tv_sec * 1000 + ts.tv_nsec / 1_000_000) as u32
}

pub(super) fn dialog_keymap(keyboard: &guest::wl_keyboard::WlKeyboard) -> io::Result<()> {
    use std::os::fd::FromRawFd;
    // The ordinary page receives text over CDP. Only native browser dialogs
    // need the private seat to translate keystrokes into characters.
    let map = cr#"xkb_keymap {
        xkb_keycodes { include "evdev+aliases(qwerty)" };
        xkb_types { include "complete" };
        xkb_compatibility { include "complete" };
        xkb_symbols { include "pc+us" };
    };"#
    .to_bytes_with_nul();
    // SAFETY: memfd_create returns a new descriptor owned by this File.
    let fd = unsafe { libc::memfd_create(c"superlab-keymap".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    file.write_all(map)?;
    keyboard.keymap(guest::wl_keyboard::KeymapFormat::XkbV1, file.as_fd(), map.len() as u32);
    Ok(())
}

impl Session {
    pub fn dialog_key(&self, key: &str, shift: bool) {
        if let Some((code, shifted)) = dialog_code(key) {
            self.command(Input::DialogKey(code, shifted || key == "Tab" && shift));
        }
    }
}

// A private US keymap gives Chromium predictable evdev codes. Translate
// the logical character so PINs follow the host layout.
// Never pass browser accelerators or function keys through this path.
fn dialog_code(key: &str) -> Option<(u32, bool)> {
    let code = match key {
        "Escape" => 1,
        "Backspace" => 14,
        "Tab" => 15,
        "Enter" => 28,
        " " => 57,
        "ArrowLeft" => 105,
        "ArrowRight" => 106,
        "ArrowUp" => 103,
        "ArrowDown" => 108,
        "Delete" => 111,
        "Home" => 102,
        "End" => 107,
        _ if key.len() == 1 => {
            for (start, plain, shifted) in [
                (2, "1234567890-=", "!@#$%^&*()_+"),
                (16, "qwertyuiop[]", "QWERTYUIOP{}"),
                (30, "asdfghjkl;'`", "ASDFGHJKL:\"~"),
                (43, "\\zxcvbnm,./", "|ZXCVBNM<>?"),
            ] {
                if let Some(i) = plain.find(key) {
                    return Some((start + i as u32, false));
                }
                if let Some(i) = shifted.find(key) {
                    return Some((start + i as u32, true));
                }
            }
            return None;
        }
        _ => return None,
    };
    Some((code, false))
}

#[test]
fn popups_keep_stock_physical_size_and_stay_at_the_zoomed_pointer() {
    // Chromium renders popup buffers at output scale dpi * zoom. The host
    // presents the full surface in DIPs, so its physical width stays dpi * DIP
    // at every zoom while the configure position follows the zoomed pointer.
    for dpi in [1.0_f64, 4.0 / 3.0, 1.6] {
        for zoom in [1.0_f64, 1.5] {
            let output = app_zoom((dpi * zoom * 120.).round() as u32, dpi);
            assert!((output - zoom).abs() < 1e-6, "{} {} {output}", dpi, zoom);
            let (dip, dip_height) = (378, 450);
            let buffer = (f64::from(dip) * dpi * output).round() as i32;
            let (width, height) = popup_destination(dip, dip_height).unwrap();
            assert_eq!((width, height), (dip, dip_height));
            let physical = (f64::from(width) * dpi).round() as i32;
            assert_eq!(physical, (f64::from(dip) * dpi).round() as i32);
            assert_eq!(buffer, (f64::from(dip) * dpi * zoom).round() as i32);
        }
    }
    let bounds = (994, 109);
    let shadow = (24, 12);
    assert_eq!(popup_position(bounds, shadow, 1.0), (970, 97));
    let (left, top) = popup_position(bounds, shadow, 1.5);
    assert_eq!((left + shadow.0, top + shadow.1), (1491, 164));
    assert_eq!(popup_destination(0, 10), None);
}

#[test]
fn browser_dialog_keys_cover_printable_ascii_without_accelerators() {
    let keys: std::collections::HashSet<_> = (' '..='~').map(|c| dialog_code(&c.to_string()).unwrap()).collect();
    assert_eq!(keys.len(), 95);
    assert_eq!(dialog_code("1"), Some((2, false)));
    assert_eq!(dialog_code("!"), Some((2, true)));
    assert_eq!(dialog_code("Escape"), Some((1, false)));
    assert_eq!(dialog_code("F11"), None);
    assert_eq!(dialog_code("Control"), None);
}
