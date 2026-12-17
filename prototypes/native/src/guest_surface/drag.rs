// Drag-and-drop stays inside the private display. A focused copy click can send
// text or images out, but the browser never receives desktop clipboard offers.
use super::{protocol::request, *};
use guest::{
    wl_data_device as device, wl_data_device_manager::DndAction, wl_data_offer as offer, wl_data_source as source,
};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle};

pub(super) struct Source {
    types: Vec<String>,
    actions: DndAction,
}
impl Default for Source {
    fn default() -> Self {
        Self { types: Vec::new(), actions: DndAction::Copy }
    }
}
pub(super) struct Drag {
    device: device::WlDataDevice,
    source: source::WlDataSource,
}
impl Drag {
    pub(super) fn motion(&self, time: u32, x: f64, y: f64) {
        self.device.motion(time, x, y);
    }
    pub(super) fn cancel(self) {
        self.device.leave();
        self.source.cancelled();
    }
    pub(super) fn finish(self, (w, h): (i32, i32), (x, y): (f64, f64)) {
        if !(0.0..w as f64).contains(&x) || !(0.0..h as f64).contains(&y) {
            return self.cancel();
        }
        self.device.drop();
        self.device.leave();
        if self.source.version() >= 3 {
            self.source.dnd_drop_performed();
        }
    }
}
request!(source::WlDataSource, Mutex<Source>, _s, _obj, req, data, _init, {
    match req {
        source::Request::Offer { mime_type } => data.lock().unwrap().types.push(mime_type),
        source::Request::SetActions { dnd_actions } => {
            data.lock().unwrap().actions = DndAction::from_bits_retain(dnd_actions.into())
        }
        _ => {}
    }
});
fn selection_mimes(types: &[String]) -> Vec<String> {
    let plain = types
        .iter()
        .find(|m| m.eq_ignore_ascii_case("text/plain;charset=utf-8") || m.eq_ignore_ascii_case("text/plain"));
    let Some(image) = types.iter().find(|m| m.eq_ignore_ascii_case("image/png")) else {
        // Preserve the single plain-text offer used by text copy buttons.
        return plain.cloned().into_iter().collect();
    };
    let mut mimes = vec![image.clone()];
    if let Some(html) = types.iter().find(|m| m.eq_ignore_ascii_case("text/html")) {
        mimes.push(html.clone());
    }
    if let Some(plain) = plain {
        mimes.push(plain.clone());
    }
    mimes
}

request!(device::WlDataDevice, (), s, device, req, _d, _init, {
    if let device::Request::SetSelection { source: Some(source), serial } = req {
        // Chromium uses the pointer press serial even when writeText finishes
        // after release. Accept one offer for that click while a guest has focus.
        if s.focus.is_some()
            && let Some((press, at, send)) = s.button_copy.take()
            && serial == press
            && at.elapsed() < std::time::Duration::from_secs(2)
        {
            let types = source.data::<Mutex<Source>>().unwrap().lock().unwrap().types.clone();
            let mut data = Vec::new();
            for mime in selection_mimes(&types) {
                if let Ok((reader, writer)) = io::pipe() {
                    source.send(mime.clone(), writer.as_fd());
                    data.push(crate::ui::ClipboardData { mime, pipe: reader });
                }
            }
            if !data.is_empty() {
                send(data);
            }
        }
        return;
    }
    if let device::Request::StartDrag { source: Some(source), origin, .. } = req {
        let Some(client) = device.client() else { return };
        let Some(handle) = device.handle().upgrade() else { return };
        let Ok(offer) =
            client.create_resource::<offer::WlDataOffer, _, Self>(&handle.into(), device.version(), source.clone())
        else {
            source.cancelled();
            return;
        };
        let data = source.data::<Mutex<Source>>().unwrap().lock().unwrap();
        device.data_offer(&offer);
        for mime in &data.types {
            offer.offer(mime.clone());
        }
        if offer.version() >= 3 {
            offer.source_actions(data.actions);
        }
        drop(data);
        s.serial = s.serial.wrapping_add(1);
        device.enter(s.serial, &origin, s.at.0, s.at.1, Some(&offer));
        s.drag = Some(Drag { device: device.clone(), source });
    }
});
request!(offer::WlDataOffer, source::WlDataSource, _s, offer, req, source, _init, {
    if !source.is_alive() {
        return;
    }
    match req {
        offer::Request::Receive { mime_type, fd } => source.send(mime_type, fd.as_fd()),
        offer::Request::Accept { mime_type, .. } => source.target(mime_type),
        offer::Request::Finish if source.version() >= 3 => source.dnd_finished(),
        offer::Request::SetActions { dnd_actions, preferred_action } => {
            let allowed = source.data::<Mutex<Source>>().unwrap().lock().unwrap().actions
                & DndAction::from_bits_retain(dnd_actions.into());
            let action = [DndAction::from_bits_retain(preferred_action.into()), DndAction::Copy, DndAction::Move]
                .into_iter()
                .find(|a| !a.is_empty() && allowed.contains(*a))
                .unwrap_or_else(DndAction::empty);
            offer.action(action);
            if source.version() >= 3 {
                source.action(action);
            }
        }
        _ => {}
    }
});

#[cfg(test)]
mod tests {
    use super::selection_mimes;

    fn types(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn forwards_image_and_document_types_without_text_aliases_duplicated() {
        assert_eq!(
            selection_mimes(&types(&["text/plain;charset=utf-8", "text/html", "image/png", "text/plain",])),
            types(&["image/png", "text/html", "text/plain;charset=utf-8"])
        );
        assert_eq!(selection_mimes(&types(&["text/plain", "image/png"])), types(&["image/png", "text/plain"]));
        assert_eq!(selection_mimes(&types(&["text/plain"])), types(&["text/plain"]));
        assert_eq!(selection_mimes(&types(&["text/html", "text/plain"])), types(&["text/plain"]));
        assert!(selection_mimes(&types(&["text/uri-list", "application/octet-stream"])).is_empty());
    }
}
