//! A toolbar action belongs to its Space and its opening tab. The page remains
//! visible underneath, but only the popup can receive input until dismissal.
use super::{Area, Bounds, Host, Page};
use crate::{
    engine::{Command, Event, ExtensionRequest, Frame},
    paint::Canvas,
    ui::Effect,
};
use tiny_skia::Pixmap;

pub(super) struct Popup {
    id: u64,
    frame: Option<Frame>,
    bounds: Option<Bounds>,
}

impl Host {
    pub(super) fn extension(&mut self, space: String, request: ExtensionRequest, native_input: bool) {
        if self.page != Some(Page::Browser) || space != self.browser.active_space() {
            return;
        }
        match request {
            ExtensionRequest::Refresh => self.engine.extensions(&space, request),
            _ if !native_input => {}
            ExtensionRequest::Action { tab, extension, .. } => {
                // The manager can hide the viewport. Wait for the owning tab to
                // be shown before asking Chromium to run its toolbar action.
                if self.browser.active_tab() == Some(tab) {
                    self.pending_action = Some((space, tab, extension));
                }
            }
            _ => self.engine.extensions(&space, request),
        }
    }

    pub(super) fn draw_popup(&mut self, c: &mut Canvas) {
        let action = self.pending_action.take();
        let Some((owner, viewport)) = self.visible else { return };
        if let Some((space, tab, extension)) = action
            && self.window_focused
            && self.page == Some(Page::Browser)
            && self.browser.active_space() == space
            && self.browser.active_tab() == Some(tab)
            && self.guests.get(&tab).is_some_and(|guest| guest.id == owner)
        {
            self.close_popup();
            self.invalidate_input();
            self.blur();
            self.next_id += 1;
            let id = self.next_id;
            self.popup = Some(Popup { id, frame: None, bounds: None });
            self.engine.extensions(&space, ExtensionRequest::Action { tab: owner, extension, popup: id });
        }
        let Some(popup) = &mut self.popup else { return };
        let Some(frame) = &popup.frame else { return };
        let bounds = popup_bounds(viewport, &frame.pixels);
        popup.bounds = Some(bounds);
        // Only the surround uses logical units. The same physical bounds drive
        // input and the unscaled, top-left crop of the Chromium frame.
        let logical = |px: i32| (px as f64 / bounds.scale).round() as i32;
        let x = (logical(bounds.x) - PAD).max(logical(viewport.x) + 4);
        let y = (logical(bounds.y) - PAD).max(logical(viewport.y) + 2);
        let w = logical(bounds.x + bounds.width as i32) + PAD - x;
        let h = logical(bounds.y + bounds.height as i32) + PAD - y;
        crate::popup::menu(c, Area { x, y, w, h });
        super::paint(c, frame, bounds);
    }

    pub(super) fn close_popup(&mut self) {
        if let Some(popup) = self.popup.take() {
            self.cursors.remove(&popup.id);
            self.engine.send(popup.id, Command::Close);
            self.pointer.reset();
            self.focus(true);
        }
    }

    pub(super) fn input_surface(&self) -> Option<(u64, Bounds)> {
        match &self.popup {
            Some(popup) => Some((popup.id, popup.bounds?)),
            None => self.visible,
        }
    }

    pub(super) fn popup_event(&mut self, id: u64, event: Event, effects: &mut Vec<Effect>) -> bool {
        match event {
            Event::Frame(frame) => {
                let popup = self.popup.as_mut().unwrap();
                if popup.frame.is_none() {
                    self.engine.send(id, Command::Focus(true));
                }
                popup.frame = Some(frame);
            }
            Event::Closed | Event::Error(_) => self.close_popup(),
            Event::Copy(text) => self.copy(id, text, effects),
            Event::Marked(mark, focus) => {
                if self.dictation.0 == mark {
                    self.marked = Some((mark, focus));
                }
            }
            Event::Dictated(typed) => self.dictation.1 = Some(typed),
            Event::Cursor(icon) => {
                self.cursors.insert(id, icon);
            }
            _ => return false,
        }
        true
    }

    pub(super) fn popup_id(&self) -> Option<u64> {
        self.popup.as_ref().map(|popup| popup.id)
    }
}

const PAD: i32 = 4;

fn popup_bounds(viewport: Bounds, frame: &Pixmap) -> Bounds {
    let width = frame.width().min(viewport.width);
    let height = frame.height().min(viewport.height);
    let inset = |gap: i32| (viewport.scale * (gap + PAD) as f64).round() as u32;
    let right = (viewport.width - width).saturating_sub(inset(8));
    let top = (viewport.height - height).min(inset(4));
    Bounds { x: viewport.x + right as i32, y: viewport.y + top as i32, width, height, scale: viewport.scale }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::event::{DeviceId, ElementState, MouseButton, WindowEvent};

    #[test]
    fn popup_owns_input_and_clipboard_until_dismissed() {
        let mut host = Host::new(std::env::temp_dir(), || {});
        host.page = Some(Page::Browser);
        let viewport = Bounds { x: 50, y: 40, width: 600, height: 400, scale: 1.5 };
        host.visible = Some((1, viewport));
        let mut pixels = Pixmap::new(200, 150).unwrap();
        pixels.fill(tiny_skia::Color::from_rgba8(255, 0, 255, 255));
        host.popup = Some(Popup { id: 2, frame: Some(Frame { pixels, scale: 1.5 }), bounds: None });
        let mut canvas = Canvas::new();
        canvas.start(700, 500, 1.5);
        host.draw_popup(&mut canvas);
        let (id, bounds) = host.input_surface().unwrap();
        assert_eq!((id, bounds.x, bounds.y, bounds.width, bounds.height), (2, 432, 52, 200, 150));
        let pixel = |x, y| canvas.frame.pixel(x, y).unwrap();
        assert_eq!(pixel(432, 52).red(), 255);
        assert_eq!(pixel(631, 201), pixel(432, 52));
        assert_ne!(pixel(431, 52), pixel(432, 52));
        assert_ne!(pixel(632, 201), pixel(432, 52));
        let clipped = popup_bounds(viewport, &Pixmap::new(701, 900).unwrap());
        assert_eq!((clipped.width, clipped.height), (600, 400));
        let target = host.paste_target().unwrap();
        let mut effects = vec![];
        host.copy(1, "underlying".into(), &mut effects);
        host.copy(2, "popup".into(), &mut effects);
        assert!(matches!(&effects[..], [Effect::Copy(text)] if text == "popup"));
        let device_id = DeviceId::dummy();
        host.window_event(&WindowEvent::CursorMoved { device_id, position: (431., 52.).into() });
        assert!(host.window_event(&WindowEvent::MouseInput {
            device_id,
            state: ElementState::Pressed,
            button: MouseButton::Middle,
        }));
        assert!(host.popup.is_none());
        assert!(host.window_event(&WindowEvent::MouseInput {
            device_id,
            state: ElementState::Released,
            button: MouseButton::Middle,
        }));
        assert_ne!(host.paste_target().unwrap(), target);
        assert_eq!(host.input_surface().unwrap().0, 1);
    }
}
