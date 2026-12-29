//! A visible login has one gate per capture class. Each client needs a
//! fresh renderer decision before the provider opens the selected device.
mod mic;
mod v4l2;
mod wire;

use crate::{login::Login, ready, watch};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType, sockopt};
use std::fs::{self, Permissions};
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::time::{Duration, Instant};

const FLAGS: SocketFlags = SocketFlags::NONBLOCK.union(SocketFlags::CLOEXEC);
const CHUNK: usize = 30_720;
const _: () = assert!(v4l2::FRAME == 20 * CHUNK);
const _: () = assert!(mic::FRAME == 960);

fn unlink(route: &str) -> io::Result<()> {
    match fs::remove_file(route) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub fn run(listener: impl AsFd, device: &str) -> io::Result<()> {
    Provider::<v4l2::Device<'_>> {
        route: "/run/seat-camera/frames",
        tag: b'V',
        path: device,
        select: v4l2::Device::select,
        capture: |selected, lease, client| {
            let camera = selected.start(|| lease.check())?;
            stream(lease, client, &camera, v4l2::FRAME, |frame, check| {
                camera.read(frame, check)
            })
        },
    }
    .serve(listener)
}

pub fn microphone(listener: impl AsFd, device: &str) -> io::Result<()> {
    Provider::<mic::Device<'_>> {
        route: "/run/seat-mic/pcm",
        tag: b'M',
        path: device,
        select: mic::Device::select,
        capture: |selected, lease, client| {
            let microphone = selected.start(|| lease.check())?;
            stream(lease, client, &microphone, mic::FRAME, |frame, check| {
                microphone.read(frame, check)
            })
        },
    }
    .serve(listener)
}

// Selection pins the node before consent. Only the approved callback can
// consume that selection, and it owns the stream until teardown.
struct Provider<'a, D> {
    route: &'static str,
    tag: u8,
    path: &'a str,
    select: fn(&'a str) -> io::Result<D>,
    capture: fn(D, &Lease<'_>, &OwnedFd) -> io::Result<()>,
}

impl<D> Provider<'_, D> {
    fn serve(&self, listener: impl AsFd) -> io::Result<()> {
        let route = self.route;
        let directory = Path::new(route)
            .parent()
            .ok_or(io::ErrorKind::InvalidInput)?;
        let dir = fs::symlink_metadata(directory)?;
        let owner = nix::unistd::geteuid();
        if owner.is_root()
            || !dir.is_dir()
            || dir.uid() != owner.as_raw()
            || dir.mode() & 0o022 != 0
        {
            return Err(io::Error::other(
                "expected a protected capture runtime directory",
            ));
        }
        if !Path::new(self.path).starts_with("/dev") {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        unlink(route)?;
        loop {
            let broker = net::accept_with(listener.as_fd(), FLAGS)?;
            if sockopt::socket_peercred(&broker).is_ok_and(|peer| peer.uid.is_root())
                && let Err(error) = self.activate(broker)
            {
                eprintln!("{route} retired: {error}");
            }
        }
    }

    fn activate(&self, broker: OwnedFd) -> io::Result<()> {
        if poll(&mut [watch(&broker)], 2000_u16)? == 0 {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let wire::Offer {
            uid,
            delivery,
            leader,
        } = wire::offer(&broker)?;
        let login = Login::new(uid, leader, "seat0")?;
        if uid == 0 || !login.selected() || ready(&broker) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let gate = wire::latch(&delivery, self.tag)?;
        // Playback and the other capture class share this endpoint.
        drop(delivery);

        // Drop the device, client and listener and retire the public route
        // before acknowledging. An unsuccessful ACK requires observable exit.
        let result = self.presented(&login, &broker, &gate);
        drop(login);
        drop(broker);
        if unlink(self.route).is_err() || wire::send(&gate, b"-").is_err() {
            std::process::exit(1);
        }
        result
    }

    fn presented(&self, login: &Login, broker: &OwnedFd, gate: &OwnedFd) -> io::Result<()> {
        let route = self.route;
        let lease = Lease {
            leader: login.as_fd(),
            eligible: &|client| {
                login.selected() && client.is_none_or(|fd| login.accepts(fd.as_fd()))
            },
            broker,
            gate,
            client: None,
            source: None,
        };
        lease.wait(None, Some(Instant::now() + Duration::from_secs(30)))?;
        wire::expect(gate, b"+")?;
        lease.check()?;

        let listener = net::socket_with(AddressFamily::UNIX, SocketType::SEQPACKET, FLAGS, None)?;
        net::bind(&listener, &SocketAddrUnix::new(route)?)?;
        fs::set_permissions(route, Permissions::from_mode(0o666))?;
        net::listen(&listener, 8)?;
        loop {
            let client = lease.accept(&listener)?;
            let selected = match (self.select)(self.path) {
                Ok(selected) => selected,
                Err(error) => {
                    eprintln!("{route} unavailable: {error}");
                    continue;
                }
            };
            lease.request(client, |connected, fd| {
                (self.capture)(selected, connected, fd)
            })?;
            lease.check()?;
        }
    }
}

/// The next expected input is polled separately. Once consumed, any further
/// input, half-close, hangup or error on that channel withdraws the grant.
struct Lease<'a> {
    leader: BorrowedFd<'a>,
    eligible: &'a dyn Fn(Option<&OwnedFd>) -> bool,
    broker: &'a OwnedFd,
    gate: &'a OwnedFd,
    client: Option<&'a OwnedFd>,
    source: Option<BorrowedFd<'a>>,
}

impl Lease<'_> {
    fn watches(&self, awaiting_reply: bool) -> Vec<PollFd<'_>> {
        let mut fds = Vec::with_capacity(6);
        fds.extend([watch(self.broker), watch(&self.leader)]);
        if !awaiting_reply {
            fds.push(watch(self.gate));
        }
        fds.extend(self.client.map(watch));
        // Continue watching for device errors while waiting for socket space.
        if let Some(source) = self.source {
            fds.push(PollFd::new(source, PollFlags::empty()));
        }
        fds
    }

    fn check(&self) -> io::Result<()> {
        if ready(self.gate)
            || !(self.eligible)(self.client)
            || poll(&mut self.watches(false), PollTimeout::ZERO)? != 0
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }

    // None means the next packet on the gate is the expected reply.
    fn wait(&self, target: Option<PollFd<'_>>, deadline: Option<Instant>) -> io::Result<()> {
        let reply = target.is_none();
        let mut fds = self.watches(reply);
        let index = fds.len();
        if let Some(target) = target {
            fds.push(target);
        } else {
            fds.push(watch(self.gate));
        }
        loop {
            let timeout = deadline.map_or(Duration::from_secs(1), |end| {
                end.saturating_duration_since(Instant::now())
                    .min(Duration::from_secs(1))
            });
            if timeout.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let count = poll(
                &mut fds,
                PollTimeout::try_from(timeout).unwrap_or(PollTimeout::ZERO),
            )?;
            if count != 0 && (count != 1 || fds[index].revents() != Some(fds[index].events())) {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            if reply {
                if !(self.eligible)(self.client) {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
            } else {
                self.check()?;
            }
            if count == 0 {
                continue;
            }
            if deadline.is_some_and(|end| Instant::now() >= end) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            return Ok(());
        }
    }

    fn accept(&self, listener: &OwnedFd) -> io::Result<OwnedFd> {
        loop {
            self.wait(Some(watch(listener)), None)?;
            let candidate = match net::accept_with(listener, FLAGS) {
                Ok(fd) => fd,
                Err(rustix::io::Errno::AGAIN | rustix::io::Errno::CONNABORTED) => continue,
                Err(error) => return Err(error.into()),
            };
            if !ready(&candidate) && (self.eligible)(Some(&candidate)) {
                return Ok(candidate);
            }
        }
    }

    fn request(
        &self,
        client: OwnedFd,
        capture: impl FnOnce(&Lease<'_>, &OwnedFd) -> io::Result<()>,
    ) -> io::Result<()> {
        let connected = Lease {
            client: Some(&client),
            ..*self
        };
        // A requester disappearing before we announce it needs no reply.
        if connected.check().is_err() || wire::send(&client, b"request").is_err() || ready(&client)
        {
            return Ok(());
        }
        let challenge = wire::Challenge::issue(self.gate)?;
        let pending = connected.wait(None, None);
        // A matching approval can race client loss. Consume it only if
        // already queued, and never start when either peer withdrew.
        if pending.is_ok() || ready(self.gate) {
            challenge.approve(self.gate)?;
            // A stop, client loss or capture error ends just this request.
            if pending.is_ok()
                && connected.check().is_ok()
                && let Err(error) = capture(&connected, &client)
                && !ready(self.gate)
                && !ready(&client)
            {
                eprintln!("capture failed: {error}");
            }
        }
        drop(client);
        challenge.finish(self.gate)
    }
}

fn stream(
    lease: &Lease<'_>,
    client: &OwnedFd,
    source: &impl AsFd,
    frame_size: usize,
    read: impl Fn(&mut [u8], &dyn Fn() -> io::Result<()>) -> io::Result<bool>,
) -> io::Result<()> {
    let lease = Lease {
        source: Some(source.as_fd()),
        ..*lease
    };
    lease.check()?;
    let mut frame = vec![0; frame_size];
    loop {
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            lease.wait(Some(watch(source)), Some(deadline))?;
            if read(&mut frame, &|| lease.check())? {
                break;
            }
        }

        // Never advance to another packet on EAGAIN. The deadline covers
        // the entire frame, even if a slow reader makes occasional progress.
        let deadline = Instant::now() + Duration::from_millis(250);
        for packet in frame.chunks(CHUNK) {
            loop {
                lease.check()?;
                if Instant::now() >= deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                match wire::send(client, packet) {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        lease.wait(
                            Some(PollFd::new(client.as_fd(), PollFlags::POLLOUT)),
                            Some(deadline),
                        )?;
                    }
                    result => break result?,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use net::{RecvFlags, Shutdown};

    fn pair() -> (OwnedFd, OwnedFd) {
        net::socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, FLAGS, None).unwrap()
    }

    fn lease<'a>(gate: &'a OwnedFd, control: &'a OwnedFd) -> Lease<'a> {
        Lease {
            leader: control.as_fd(),
            eligible: &|_| true,
            broker: control,
            gate,
            client: None,
            source: None,
        }
    }

    fn packet<const N: usize>(socket: &OwnedFd) -> [u8; N] {
        assert_eq!(poll(&mut [watch(socket)], 2000_u16), Ok(1));
        let mut bytes = [0; N];
        let (_, size) = net::recv(socket, &mut bytes[..], RecvFlags::TRUNC).unwrap();
        assert_eq!(size, N);
        bytes
    }

    #[test]
    fn client_loss_and_stop_allow_fresh_requests_on_the_same_gate() {
        let (gate, mut display) = pair();
        let (control, _broker) = pair();
        let lease = lease(&gate, &control);
        for (approve, stop) in [(false, false), (true, true), (true, false)] {
            let (client, reader) = pair();
            let renderer = std::thread::spawn(move || {
                assert_eq!(packet::<7>(&reader), *b"request");
                let mut message = packet::<17>(&display);
                assert_eq!(message[0], b'?');
                if approve {
                    message[0] = b'+';
                    wire::send(&display, &message).unwrap();
                    assert_eq!(packet::<960>(&reader), [7; 960]);
                }
                if stop {
                    message[0] = b'!';
                    wire::send(&display, &message).unwrap();
                } else {
                    net::shutdown(&reader, Shutdown::Write).unwrap();
                }
                message[0] = b'.';
                assert_eq!(packet::<17>(&display), message);
                assert!(ready(&reader), "idle before client close");
                display
            });
            lease
                .request(client, |connected, fd| {
                    assert!(approve);
                    let (source, producer) = pair();
                    wire::send(&producer, &[7; 960])?;
                    stream(connected, fd, &source, mic::FRAME, |frame, check| {
                        frame.copy_from_slice(&packet::<960>(&source));
                        check()?;
                        Ok(true)
                    })
                })
                .unwrap();
            display = renderer.join().unwrap();
            lease.check().unwrap();
        }
    }

    #[test]
    fn pending_withdrawal_needs_no_reply_or_client_disconnect() {
        let (gate, display) = pair();
        let (control, _broker) = pair();
        let (client, reader) = pair();
        let renderer = std::thread::spawn(move || {
            assert_eq!(packet::<17>(&display)[0], b'?');
            net::shutdown(&display, Shutdown::Write).unwrap();
            assert_eq!(packet::<1>(&display), *b"-");
        });
        let result =
            lease(&gate, &control).request(client, |_, _| panic!("started after withdrawal"));
        assert!(result.is_err());
        assert_eq!(packet::<7>(&reader), *b"request");
        assert!(ready(&reader));
        wire::send(&gate, b"-").unwrap();
        renderer.join().unwrap();
    }

    #[test]
    fn continuously_ready_pcm_cannot_starve_withdrawal() {
        let (gate, display) = pair();
        let (control, _broker) = pair();
        let (client, reader) = pair();
        let (source, producer) = pair();
        wire::send(&producer, b"always readable").unwrap();
        let connected = Lease {
            client: Some(&client),
            ..lease(&gate, &control)
        };
        let reads = std::cell::Cell::new(0);
        let result = stream(&connected, &client, &source, mic::FRAME, |frame, _| {
            reads.set(reads.get() + 1);
            assert!(reads.get() <= 2);
            if reads.get() == 2 {
                net::shutdown(&display, Shutdown::Write)?;
            }
            frame.fill(9);
            Ok(true)
        });
        assert!(result.is_err());
        assert_eq!(reads.get(), 2);
        assert_eq!(packet::<960>(&reader), [9; 960]);
        assert!(!ready(&reader));
        assert!(connected.wait(Some(watch(&source)), None).is_err());
        assert!(
            connected
                .wait(Some(PollFd::new(client.as_fd(), PollFlags::POLLOUT)), None)
                .is_err()
        );
    }
}
