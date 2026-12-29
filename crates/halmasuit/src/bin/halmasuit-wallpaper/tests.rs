use super::*;
use wayland_client::Proxy;

// Read the callback id chosen by the real Wayland client. Keep the
// callback outstanding on one head while granting the other a frame.
fn callback(server: &mut UnixStream, surface: &wl_surface::WlSurface) -> u32 {
    loop {
        let mut header = [0; 8];
        server.read_exact(&mut header).unwrap();
        let id = u32::from_ne_bytes(header[..4].try_into().unwrap());
        let message = u32::from_ne_bytes(header[4..].try_into().unwrap());
        let mut args = vec![0; usize::try_from(message >> 16).unwrap() - 8];
        server.read_exact(&mut args).unwrap();
        if id == surface.id().protocol_id()
            && message & 0xffff == u32::from(wl_surface::REQ_FRAME_OPCODE)
        {
            return u32::from_ne_bytes(args.try_into().unwrap());
        }
    }
}

struct Desktop {
    state: State,
    queue: wayland_client::EventQueue<State>,
    shm: wl_shm::WlShm,
    server: UnixStream,
    hosts: Vec<UnixStream>,
    callbacks: [u32; 2],
}

fn desktop(kind: u8) -> Desktop {
    let (client, mut server) = UnixStream::pair().unwrap();
    server.set_nonblocking(true).unwrap();
    let connection = Connection::from_socket(client).unwrap();
    let queue = connection.new_event_queue::<State>();
    let qh = queue.handle();
    let registry = connection.display().get_registry(&qh, ());
    let compositor: wl_compositor::WlCompositor = registry.bind(1, 4, &qh, ());
    let shm: wl_shm::WlShm = registry.bind(2, 1, &qh, ());
    let mut state = State::default();
    let mut hosts = Vec::new();
    let image = wire::immutable(&[0; 4]).unwrap();
    for index in 0..2 {
        let (mut host, socket) = UnixStream::pair().unwrap();
        host.set_nonblocking(true).unwrap();
        socket.set_nonblocking(true).unwrap();
        let placement = Placement {
            compositor: compositor.clone(),
            shell: registry.bind(3, 1, &qh, ()),
            output: registry.bind(4, 1, &qh, index),
            left: 0,
            size: [1, 1],
            mirror: index == 0,
        };
        let background = placement.create(&qh, index, placement.mirror);
        let mut head = Head::new(placement, background, socket, None);
        head.ready = true;
        head.advance(&shm, &qh, index, b"").unwrap();
        let mut byte = [0];
        host.read_exact(&mut byte).unwrap();
        assert_eq!(byte, [FRAME]);
        wire::send(&host, &[kind], &image).unwrap();
        head.advance(&shm, &qh, index, b"").unwrap();
        state.heads.push(head);
        hosts.push(host);
    }
    queue.flush().unwrap();
    let callbacks = [0, 1].map(|i| callback(&mut server, &state.heads[i].background.surface));
    Desktop {
        state,
        queue,
        shm,
        server,
        hosts,
        callbacks,
    }
}

fn grant(desktop: &mut Desktop, index: usize) {
    let done = [
        desktop.callbacks[index],
        (12 << 16) | u32::from(wl_callback::EVT_DONE_OPCODE),
        123,
    ];
    desktop
        .server
        .write_all(done.map(u32::to_ne_bytes).as_flattened())
        .unwrap();
    desktop.queue.prepare_read().unwrap().read().unwrap();
    desktop.queue.dispatch_pending(&mut desktop.state).unwrap();
}

#[test]
fn still_discovery_cannot_keep_a_covered_head_awake() {
    let mut desktop = desktop(wire::STATIC);
    let qh = desktop.queue.handle();
    let now = Instant::now();
    assert_eq!(desktop.state.timeout(now), PollTimeout::NONE);
    grant(&mut desktop, 1);
    assert_eq!(desktop.state.timeout(now), PollTimeout::ZERO);
    desktop.state.heads[1]
        .advance(&desktop.shm, &qh, 1, b"")
        .unwrap();
    assert_eq!(
        desktop.state.timeout(now + Duration::from_secs(2)),
        PollTimeout::NONE
    );
    // No extra attach or host pull. Only a fresh callback is requested.
    assert_eq!(desktop.state.heads[1].outstanding.len(), 1);
    assert_eq!(
        desktop.hosts[1].read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    desktop.queue.flush().unwrap();
    desktop.callbacks[1] = callback(
        &mut desktop.server,
        &desktop.state.heads[1].background.surface,
    );
    grant(&mut desktop, 1);
    let deadline = desktop.state.heads[1].check.unwrap();
    assert_eq!(
        desktop
            .state
            .timeout(deadline.checked_sub(Duration::from_nanos(1)).unwrap()),
        PollTimeout::from(1_u8)
    );
}

#[test]
fn revealing_a_producer_still_requires_the_host_visibility_reply() {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixListener};

    let mut desktop = desktop(wire::STATIC);
    let qh = desktop.queue.handle();
    let name = format!("wallpaper-visible-{}", std::process::id());
    let listener =
        UnixListener::bind_addr(&SocketAddr::from_abstract_name(&name).unwrap()).unwrap();
    desktop.state.heads[0].provider =
        Some(provider::Source::connect(name.as_bytes(), [1, 1]).unwrap());
    let (source, _) = listener.accept().unwrap();
    wire::send(&source, &[wire::STATIC], &wire::immutable(&[1; 4]).unwrap()).unwrap();
    grant(&mut desktop, 0);
    let head = &mut desktop.state.heads[0];
    let mut request = [0];
    head.advance(&desktop.shm, &qh, 0, name.as_bytes()).unwrap();
    desktop.hosts[0].read_exact(&mut request).unwrap();
    assert_eq!(request, [VISIBLE]);
    head.advance(&desktop.shm, &qh, 0, name.as_bytes()).unwrap();
    assert!(head.replacement.is_none());
    assert!(!head.provider.as_ref().unwrap().mapped);
    desktop.hosts[0].write_all(&[VISIBLE]).unwrap();
    head.advance(&desktop.shm, &qh, 0, name.as_bytes()).unwrap();
    assert!(head.provider.as_ref().unwrap().mapped);
    assert!(head.replacement.is_some());
    assert!(
        head.background.mirror,
        "retain the old layer until configure"
    );
}

#[test]
fn covered_subscriber_sleeps_through_sibling_pulls_and_resumes_once() {
    let mut desktop = desktop(FRAME);
    let qh = desktop.queue.handle();
    let now = Instant::now();
    assert_eq!(desktop.state.timeout(now), PollTimeout::NONE);
    for index in [1, 0] {
        grant(&mut desktop, index);
        let Desktop {
            state, hosts, shm, ..
        } = &mut desktop;
        for _ in 0..60 {
            for (i, head) in state.heads.iter_mut().enumerate() {
                head.advance(shm, &qh, i, b"").unwrap();
            }
            assert_eq!(
                state.timeout(now + Duration::from_secs(60)),
                PollTimeout::NONE
            );
        }
        let mut byte = [0];
        hosts[index].read_exact(&mut byte).unwrap();
        assert_eq!(byte, [FRAME]);
        for host in hosts {
            assert_eq!(
                host.read(&mut byte).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
        }
    }
}
