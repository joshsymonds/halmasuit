//! One broker offer, one visible login, one requester and one independent
//! root approval. No capture state survives the end of this presentation.
mod v4l2;
mod wire;

use crate::{login::Login, ready, watch};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType, sockopt};
use std::fs::{self, File, Permissions};
use std::io::{self, Read};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

const ROUTE: &str = "/run/seat-camera/frames";
const FLAGS: SocketFlags = SocketFlags::NONBLOCK.union(SocketFlags::CLOEXEC);
const CHUNK: usize = 30_720;
const _: () = assert!(v4l2::FRAME == 20 * CHUNK);

fn unlink() -> io::Result<()> {
    match fs::remove_file(ROUTE) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub fn run(listener: impl AsFd, device: &str) -> io::Result<()> {
    let dir = fs::symlink_metadata("/run/seat-camera")?;
    let owner = nix::unistd::geteuid();
    if owner.is_root() || !dir.is_dir() || dir.uid() != owner.as_raw() || dir.mode() & 0o022 != 0 {
        return Err(io::Error::other(
            "expected a protected seat-camera runtime directory",
        ));
    }
    if !Path::new(device).starts_with("/dev") {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    unlink()?;
    loop {
        let broker = net::accept_with(listener.as_fd(), FLAGS)?;
        if sockopt::socket_peercred(&broker).is_ok_and(|peer| peer.uid.is_root())
            && let Err(error) = activate(&broker, device)
        {
            eprintln!("camera retired: {error}");
        }
    }
}

fn activate(broker: &OwnedFd, device: &str) -> io::Result<()> {
    if poll(&mut [watch(broker)], 2000_u16)? == 0 {
        return Err(io::ErrorKind::TimedOut.into());
    }
    let wire::Offer {
        uid,
        delivery,
        leader,
    } = wire::offer(broker)?;
    let login = Login::new(uid, leader, "seat0")?;
    if !login.selected() || ready(broker) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let gate = wire::latch(&delivery)?;
    // Playback shares this endpoint. Never shut it down on camera retirement.
    drop(delivery);

    // Even error paths unwind the entire capture scope (including STREAMOFF,
    // munmap, close and both peers) before the renderer can observe cutoff.
    let result = presented(&login, uid, broker, &gate, device);
    let cleanup = unlink();
    if let Err(error) = wire::send(&gate, b"-")
        && !matches!(
            error.kind(),
            io::ErrorKind::BrokenPipe
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::NotConnected
        )
    {
        // A live renderer cannot treat EOF as an acknowledgement. Ensure
        // it can observe our exit if the single-byte send itself failed.
        std::process::exit(1);
    }
    cleanup?;
    result
}

/// The next expected input is polled separately. Once consumed, any further
/// input, half-close, hangup or error on that channel withdraws the grant.
struct Lease<'a> {
    login: &'a Login,
    broker: &'a OwnedFd,
    gate: Option<&'a UnixStream>,
    client: Option<&'a OwnedFd>,
    approval: Option<&'a OwnedFd>,
    camera: Option<&'a v4l2::Camera>,
}

impl Lease<'_> {
    fn watches(&self) -> Vec<PollFd<'_>> {
        let mut fds = Vec::with_capacity(7);
        fds.extend([watch(self.broker), watch(self.login)]);
        fds.extend(self.gate.map(watch));
        fds.extend(self.client.map(watch));
        fds.extend(self.approval.map(watch));
        // Continue watching for device errors while waiting for socket space.
        if let Some(camera) = self.camera {
            fds.push(PollFd::new(camera.as_fd(), PollFlags::empty()));
        }
        fds
    }

    fn check(&self) -> io::Result<()> {
        if self
            .client
            .is_some_and(|fd| !self.login.accepts(fd.as_fd()))
            || !self.login.selected()
            || poll(&mut self.watches(), PollTimeout::ZERO)? != 0
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }

    fn wait(&self, target: PollFd<'_>, deadline: Option<Instant>) -> io::Result<()> {
        let mut fds = self.watches();
        let index = fds.len();
        fds.push(target);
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
            self.check()?;
            if count == 0 {
                continue;
            }
            if deadline.is_some_and(|end| Instant::now() >= end) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            return Ok(());
        }
    }

    fn accept(&self, listener: &OwnedFd, root: bool) -> io::Result<OwnedFd> {
        loop {
            self.wait(watch(listener), None)?;
            let candidate = match net::accept_with(listener, FLAGS) {
                Ok(fd) => fd,
                Err(rustix::io::Errno::AGAIN | rustix::io::Errno::CONNABORTED) => continue,
                Err(error) => return Err(error.into()),
            };
            let Ok(peer) = sockopt::socket_peercred(&candidate) else {
                continue;
            };
            if peer.uid.is_root() == root
                && (root || self.login.accepts(candidate.as_fd()))
                && !ready(&candidate)
            {
                return Ok(candidate);
            }
        }
    }
}

fn presented(
    login: &Login,
    uid: u32,
    broker: &OwnedFd,
    gate: &UnixStream,
    device: &str,
) -> io::Result<()> {
    let mut lease = Lease {
        login,
        broker,
        gate: None,
        client: None,
        approval: None,
        camera: None,
    };
    lease.wait(watch(gate), Some(Instant::now() + Duration::from_secs(30)))?;
    wire::expect(gate, b"+")?;
    lease.gate = Some(gate);
    lease.check()?;

    let listener = net::socket_with(AddressFamily::UNIX, SocketType::SEQPACKET, FLAGS, None)?;
    net::bind(&listener, &SocketAddrUnix::new(ROUTE)?)?;
    fs::set_permissions(ROUTE, Permissions::from_mode(0o666))?;
    net::listen(&listener, 8)?;
    let client = lease.accept(&listener, false)?;
    lease.client = Some(&client);
    let device = v4l2::Device::select(device)?;
    lease.check()?;
    wire::send(&client, b"request")?;

    let approval = lease.accept(&listener, true)?;
    drop(listener);
    let mut challenge = [0; 20];
    challenge[..4].copy_from_slice(&uid.to_ne_bytes());
    File::open("/dev/urandom")?.read_exact(&mut challenge[4..])?;
    lease.check()?;
    wire::send(&approval, &challenge)?;
    lease.wait(
        watch(&approval),
        Some(Instant::now() + Duration::from_secs(2)),
    )?;
    wire::expect(&approval, &challenge[4..])?;
    lease.approval = Some(&approval);
    lease.check()?;
    stream(&lease, &client, device)
}

fn stream(lease: &Lease<'_>, client: &OwnedFd, device: v4l2::Device<'_>) -> io::Result<()> {
    let camera = device.start(|| lease.check())?;
    let lease = Lease {
        camera: Some(&camera),
        ..*lease
    };
    lease.check()?;
    let mut frame = vec![0; v4l2::FRAME];
    loop {
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            lease.wait(watch(&camera), Some(deadline))?;
            if camera.read(&mut frame, || lease.check())? {
                break;
            }
        }

        // Never advance to another packet on EAGAIN. The deadline covers
        // the entire frame, even if a slow reader makes occasional progress.
        let deadline = Instant::now() + Duration::from_millis(250);
        for packet in frame.as_chunks::<CHUNK>().0 {
            loop {
                lease.check()?;
                if Instant::now() >= deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                match wire::send(client, packet) {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        lease.wait(
                            PollFd::new(client.as_fd(), PollFlags::POLLOUT),
                            Some(deadline),
                        )?;
                    }
                    result => break result?,
                }
            }
        }
    }
}
