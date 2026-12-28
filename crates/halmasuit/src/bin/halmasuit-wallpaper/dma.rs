//! Bind v3 deliberately: one roundtrip advertises explicit format/modifier
//! pairs even on newer servers. Format-only and implicit offers don't count.

use std::os::fd::AsFd;

use halmasuit::wallpaper_wire as wire;
use wayland_client::protocol::wl_buffer;
use wayland_client::{Connection, Dispatch, QueueHandle, event_created_child};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1 as params, zwp_linux_dmabuf_v1 as dma,
};

use super::State;

pub type Params = params::ZwpLinuxBufferParamsV1;
pub type Factory = dma::ZwpLinuxDmabufV1;

fn supports(format: u32, hi: u32, lo: u32) -> bool {
    format == wire::FORMAT as u32 && (hi, lo) == (0, 0)
}

impl Dispatch<Factory, ()> for State {
    fn event(
        state: &mut Self,
        factory: &Factory,
        event: dma::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let dma::Event::Modifier {
            format,
            modifier_hi,
            modifier_lo,
        } = event
            && supports(format, modifier_hi, modifier_lo)
        {
            state.dma = Some(factory.clone());
        }
    }
}

pub fn import(
    factory: &Factory,
    fd: &impl AsFd,
    plane: wire::Plane,
    [w, h]: [i32; 2],
    index: usize,
    qh: &QueueHandle<State>,
) -> Params {
    let params = factory.create_params(qh, (index, plane));
    params.add(fd.as_fd(), 0, 0, plane.stride, 0, 0);
    // Async create lets the previous frame remain mapped if import fails.
    params.create(w, h, wire::FORMAT as u32, params::Flags::empty());
    params
}

impl Dispatch<params::ZwpLinuxBufferParamsV1, (usize, wire::Plane)> for State {
    fn event(
        state: &mut Self,
        params: &params::ZwpLinuxBufferParamsV1,
        event: params::Event,
        &(index, plane): &(usize, wire::Plane),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let head = &mut state.heads[index];
        head.importing = None;
        params.destroy();
        match event {
            params::Event::Created { buffer } => {
                head.commit(buffer, Some(plane.lease), plane.still, qh, index);
            }
            params::Event::Failed => {
                head.releases.push(plane.lease);
                head.dma = None;
                head.ready = true;
            }
            _ => {}
        }
    }

    event_created_child!(State, params::ZwpLinuxBufferParamsV1, [
        params::EVT_CREATED_OPCODE => (wl_buffer::WlBuffer, ())
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_linear_xrgb_is_compatible() {
        let xrgb = u32::from_le_bytes(*b"XR24");
        assert!(supports(xrgb, 0, 0));
        assert!(!supports(xrgb, 0x00ff_ffff, u32::MAX));
        assert!(!supports(xrgb, 1, 0));
        assert!(!supports(xrgb, 0, 1));
        assert!(!supports(u32::from_le_bytes(*b"XB24"), 0, 0));
    }

    // Real client queues and fd handoff. The local Wayland peer only
    // supplies events, so neither a server process nor a GPU is required.
    #[test]
    fn asynchronous_import_releases_only_on_failure_or_buffer_release() {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixStream;

        use wayland_client::Proxy;
        use wayland_client::protocol::{wl_compositor, wl_shm};

        for success in [true, false] {
            let (client, mut server) = UnixStream::pair().unwrap();
            let connection = Connection::from_socket(client).unwrap();
            let mut queue = connection.new_event_queue::<State>();
            let qh = queue.handle();
            let registry = connection.display().get_registry(&qh, ());
            let compositor: wl_compositor::WlCompositor = registry.bind(1, 4, &qh, ());
            let shm: wl_shm::WlShm = registry.bind(2, 1, &qh, ());
            let factory = registry.bind(3, 3, &qh, ());
            let (mut host, socket) = UnixStream::pair().unwrap();
            host.set_nonblocking(true).unwrap();
            socket.set_nonblocking(true).unwrap();
            let mut state = State::default();
            let mut head = super::super::Head::new(
                compositor.create_surface(&qh, ()),
                socket,
                [1, 1],
                Some(factory),
            );
            head.ready = true;
            head.advance(&shm, &qh, 0, b"").unwrap();
            let mut request = [0];
            host.read_exact(&mut request).unwrap();
            assert_eq!(request, [wire::DMA]);
            let plane = wire::Plane {
                stride: 4,
                lease: 42,
                still: true,
            };
            wire::send(&host, &plane.encode(), &wire::immutable(&[0; 4]).unwrap()).unwrap();
            head.advance(&shm, &qh, 0, b"").unwrap();
            assert_eq!(head.outstanding.len(), 0);
            assert!(head.check.is_none());
            let id = head.importing.as_ref().unwrap().id().protocol_id();
            state.heads.push(head);
            queue.flush().unwrap();

            let buffer_id: u32 = 0xff00_0000;
            let opcode = if success {
                params::EVT_CREATED_OPCODE
            } else {
                params::EVT_FAILED_OPCODE
            };
            let len = if success { 12 } else { 8 };
            server.write_all(&id.to_ne_bytes()).unwrap();
            server
                .write_all(&((len << 16) | u32::from(opcode)).to_ne_bytes())
                .unwrap();
            if success {
                server.write_all(&buffer_id.to_ne_bytes()).unwrap();
            }
            queue.prepare_read().unwrap().read().unwrap();
            queue.dispatch_pending(&mut state).unwrap();
            if success {
                let head = &mut state.heads[0];
                assert!(head.still);
                assert_eq!(head.outstanding.len(), 1);
                head.advance(&shm, &qh, 0, b"").unwrap();
                assert_eq!(
                    host.read(&mut request).unwrap_err().kind(),
                    std::io::ErrorKind::WouldBlock
                );
                server.write_all(&buffer_id.to_ne_bytes()).unwrap();
                server
                    .write_all(
                        &((8 << 16) | u32::from(wl_buffer::EVT_RELEASE_OPCODE)).to_ne_bytes(),
                    )
                    .unwrap();
                queue.prepare_read().unwrap().read().unwrap();
                queue.dispatch_pending(&mut state).unwrap();
            }
            let head = &mut state.heads[0];
            head.advance(&shm, &qh, 0, b"").unwrap();
            let mut release = [0; 9];
            host.read_exact(&mut release).unwrap();
            assert_eq!(release[0], wire::RELEASE);
            assert_eq!(release[1..], plane.lease.to_le_bytes());
            assert_eq!(head.outstanding.len(), 0);
            if !success {
                host.read_exact(&mut request).unwrap();
                assert_eq!(request, [wire::FRAME]);
                wire::send(&host, &[wire::STATIC], &wire::immutable(&[0; 4]).unwrap()).unwrap();
                head.advance(&shm, &qh, 0, b"").unwrap();
                assert!(head.still);
                assert_eq!(head.outstanding[0].1, None);
            }
        }
    }
}
