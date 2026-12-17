// The descriptors go straight through to the parent compositor. Only its release
// event permits Chromium to recycle a buffer, including on the software path.
use super::protocol::request;
use super::*;
use guest::{wl_buffer, wl_shm, wl_shm_pool};
use std::sync::OnceLock;
use wayland_protocols::wp::linux_dmabuf::zv1::{
    client::{zwp_linux_buffer_params_v1 as params, zwp_linux_dmabuf_v1 as dmabuf},
    server::{zwp_linux_buffer_params_v1 as pending, zwp_linux_dmabuf_v1 as inner},
};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle};
pub(super) type Dmabuf = dmabuf::ZwpLinuxDmabufV1;
type Buffer = host::wl_buffer::WlBuffer;
struct Link {
    real: OnceLock<Buffer>,
    dma: bool,
    size: (i32, i32),
}
impl Link {
    fn new(dma: bool, size: (i32, i32)) -> Self {
        Self { real: OnceLock::new(), dma, size }
    }
}
pub(super) fn size(b: &wl_buffer::WlBuffer) -> Option<(i32, i32)> {
    Some(b.data::<Link>()?.size)
}
pub(super) fn dma(b: &wl_buffer::WlBuffer) -> bool {
    b.data::<Link>().is_some_and(|l| l.dma)
}
pub(super) fn outer(b: &wl_buffer::WlBuffer) -> Option<&Buffer> {
    b.data::<Link>()?.real.get()
}
request!(wl_shm::WlShm, (), s, _o, req, _data, init, {
    if let wl_shm::Request::CreatePool { id, fd, size } = req {
        init.init(id, s.shm.create_pool(fd.as_fd(), size, &s.qh, ()));
    }
});
request!(wl_shm_pool::WlShmPool, host::wl_shm_pool::WlShmPool, s, _o, req, pool, init, {
    match req {
        wl_shm_pool::Request::CreateBuffer { id, offset, width, height, stride, format } => {
            trace!("Code pool {}x{}", width, height);
            let format = match format {
                wayland_server::WEnum::Value(wl_shm::Format::Argb8888) => host::wl_shm::Format::Argb8888,
                wayland_server::WEnum::Value(wl_shm::Format::Xrgb8888) => host::wl_shm::Format::Xrgb8888,
                _ => {
                    init.post_error(id, 0u32, "unsupported format");
                    return;
                }
            };
            let buffer = init.init(id, Link::new(false, (width, height)));
            let real = pool.create_buffer(offset, width, height, stride, format, &s.qh, buffer.clone());
            let _ = buffer.data::<Link>().unwrap().real.set(real);
        }
        wl_shm_pool::Request::Resize { size } => pool.resize(size),
        wl_shm_pool::Request::Destroy => pool.destroy(),
        _ => {}
    }
});
request!(wl_buffer::WlBuffer, Link, _s, _o, _req, data, _init, {
    if let Some(b) = data.real.get() {
        b.destroy();
    }
});
#[derive(Default)]
struct PendingBuffer {
    params: OnceLock<Params>,
    size: OnceLock<(i32, i32)>,
}

request!(inner::ZwpLinuxDmabufV1, (), s, _o, req, _d, init, {
    if let inner::Request::CreateParams { params_id } = req {
        let param = init.init(params_id, PendingBuffer::default());
        let real = s.dmabuf.as_ref().unwrap().create_params(&s.qh, param.clone());
        let _ = param.data::<PendingBuffer>().unwrap().params.set(real);
    }
});
request!(pending::ZwpLinuxBufferParamsV1, PendingBuffer, s, _obj, req, params, init, {
    let data = params.params.get().unwrap();
    use pending::Request::*;
    match req {
        Add { fd, plane_idx, offset, stride, modifier_hi, modifier_lo } => {
            data.add(fd.as_fd(), plane_idx, offset, stride, modifier_hi, modifier_lo)
        }
        CreateImmed { buffer_id, width, height, format, flags } => {
            let buffer = init.init(buffer_id, Link::new(true, (width, height)));
            let flags = params::Flags::from_bits_retain(u32::from(flags));
            let real = data.create_immed(width, height, format, flags, &s.qh, buffer.clone());
            let _ = buffer.data::<Link>().unwrap().real.set(real);
        }
        Create { width, height, format, flags } => {
            let _ = params.size.set((width, height));
            data.create(width, height, format, params::Flags::from_bits_retain(u32::from(flags)))
        }
        Destroy => data.destroy(),
        _ => {}
    }
});
delegate_noop!(Bridge: ignore host::wl_shm::WlShm);
delegate_noop!(Bridge: ignore host::wl_shm_pool::WlShmPool);
type Params = params::ZwpLinuxBufferParamsV1;
type InnerParams = pending::ZwpLinuxBufferParamsV1;
type Recipient = OnceLock<wl_buffer::WlBuffer>;
impl wayland_client::Dispatch<Params, InnerParams> for Bridge {
    wayland_client::event_created_child!(Bridge,Params,[0=>(Buffer,Recipient::new())]);
    fn event(
        _: &mut Self,
        _: &Params,
        event: params::Event,
        params: &InnerParams,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            params::Event::Created { buffer } => {
                let Some(client) = params.client() else {
                    buffer.destroy();
                    return;
                };
                let Some(handle) = params.handle().upgrade() else {
                    buffer.destroy();
                    return;
                };
                let Some(&size) = params.data::<PendingBuffer>().and_then(|p| p.size.get()) else {
                    buffer.destroy();
                    return;
                };
                let Ok(inner) =
                    client.create_resource::<wl_buffer::WlBuffer, _, Self>(&handle.into(), 1, Link::new(true, size))
                else {
                    buffer.destroy();
                    return;
                };
                let _ = buffer.data::<Recipient>().unwrap().set(inner.clone());
                let _ = inner.data::<Link>().unwrap().real.set(buffer);
                params.created(&inner);
            }
            params::Event::Failed => {
                trace!("Code DRM compositor refused buffer import");
                params.failed();
            }
            _ => {}
        }
    }
}
impl wayland_client::Dispatch<Buffer, Recipient> for Bridge {
    fn event(
        _: &mut Self,
        _: &Buffer,
        _: host::wl_buffer::Event,
        recipient: &Recipient,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(buffer) = recipient.get().filter(|b| b.is_alive()) {
            buffer.release();
        }
    }
}
impl wayland_client::Dispatch<Dmabuf, ()> for Bridge {
    fn event(s: &mut Self, _: &Dmabuf, event: dmabuf::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let dmabuf::Event::Modifier { format, modifier_hi, modifier_lo } = event {
            s.formats.push((format, modifier_hi, modifier_lo));
        }
    }
}
impl wayland_client::Dispatch<Buffer, wl_buffer::WlBuffer> for Bridge {
    fn event(
        _: &mut Self,
        _: &Buffer,
        _: host::wl_buffer::Event,
        buffer: &wl_buffer::WlBuffer,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if buffer.is_alive() {
            buffer.release();
        }
    }
}

use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_feedback_v1 as feedback;
impl wayland_client::Dispatch<feedback::ZwpLinuxDmabufFeedbackV1, ()> for Bridge {
    fn event(
        s: &mut Self,
        _: &feedback::ZwpLinuxDmabufFeedbackV1,
        event: feedback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let (name, device) = match event {
            feedback::Event::MainDevice { device } => ("main", device),
            feedback::Event::TrancheTargetDevice { device } => ("tranche", device),
            feedback::Event::FormatTable { size, .. } => {
                trace!("Code DRM feedback {} formats", size / 16);
                return;
            }
            _ => return,
        };
        if let Ok(raw) = device.try_into() {
            let dev = libc::dev_t::from_ne_bytes(raw);
            if name == "main" {
                s.main_device = Some(dev);
                crate::code_timing::log(&format!("Compositor main {}:{}", libc::major(dev), libc::minor(dev)));
            }
            trace!("Code DRM {name} device {}:{}", libc::major(dev), libc::minor(dev));
        }
    }
}
