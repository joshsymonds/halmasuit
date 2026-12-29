//! Concurrent logins only. Write-only broker control. Retain the leader and the *delivery*
//! endpoint for each attached login, never a presentation or cutoff latch.
use std::io::IoSlice;
use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::socket::{
    AddressFamily, ControlMessage, MsgFlags, SockFlag, SockType, UnixAddr, connect, sendmsg,
    socket, socketpair,
};

use super::{Active, Opened, RelayPhase, tracing_log};

const FLAGS: SockFlag = SockFlag::SOCK_CLOEXEC.union(SockFlag::SOCK_NONBLOCK);

fn disconnected(fd: &OwnedFd) -> bool {
    // HUP/ERR only. Neither peer can feed data to a privileged parser.
    let mut watch = [PollFd::new(fd.as_fd(), PollFlags::empty())];
    poll(&mut watch, PollTimeout::ZERO).is_ok_and(|n| n > 0)
}

#[derive(Default)]
pub(super) struct Playback {
    control: Option<OwnedFd>,
    retry: Option<Instant>,
    serial: u64,
}

impl Playback {
    fn connect(path: &str) -> nix::Result<OwnedFd> {
        let fd = socket(AddressFamily::Unix, SockType::SeqPacket, FLAGS, None)?;
        connect(fd.as_raw_fd(), &UnixAddr::new(path)?)?;
        if !matches!(super::peer_uid(&fd), Ok(0)) {
            return Err(nix::errno::Errno::EACCES);
        }
        Ok(fd)
    }

    // The broker already wakes at least once a second for its idle check.
    // The timer only retries delivery. It never releases a switch barrier.
    pub(super) fn reconcile(&mut self, opened: &mut [Opened]) {
        if self.reconnect_due(Instant::now())
            && let Ok(fd) = Self::connect("/run/seat-playback.sock")
        {
            self.attach(fd, opened);
        }
    }

    fn reconnect_due(&mut self, now: Instant) -> bool {
        if self.control.as_ref().is_some_and(disconnected) {
            self.control = None;
            tracing_log("lab playback disconnected");
        }
        if self.control.is_some() || self.retry.is_some_and(|at| now < at) {
            return false;
        }
        self.retry = Some(now + Duration::from_secs(1));
        true
    }

    pub(super) fn attach(&mut self, fd: OwnedFd, opened: &mut [Opened]) {
        self.control = Some(fd);
        tracing_log("lab playback connected");
        for login in opened {
            let active = &mut login.active;
            if active.compositor.is_none() {
                continue;
            }
            let grant = &mut active.relay.grant;
            grant.delivery.retain(|fd| !disconnected(fd));
            if let Some(leader) = &grant.leader {
                for endpoint in &grant.delivery {
                    self.offer("recover", active.id, login.uid, endpoint, leader);
                }
            }
        }
    }

    fn send(&mut self, record: &str, rights: &[RawFd]) {
        let Some(fd) = &self.control else { return };
        let control = ControlMessage::ScmRights(rights);
        let messages = if rights.is_empty() {
            &[][..]
        } else {
            std::slice::from_ref(&control)
        };
        let result = sendmsg::<()>(
            fd.as_raw_fd(),
            &[IoSlice::new(record.as_bytes())],
            messages,
            MsgFlags::MSG_DONTWAIT | MsgFlags::MSG_NOSIGNAL,
            None,
        );
        if result != Ok(record.len()) {
            tracing_log("lab playback control lost");
            self.control = None;
        }
    }

    pub(super) fn begin(&mut self, enabled: bool) -> Grant {
        if enabled {
            self.send("begin", &[]);
        }
        Grant {
            enabled,
            ..Grant::DISABLED
        }
    }

    pub(super) fn end(&mut self, id: u64) {
        self.send(&format!("end {id}"), &[]);
    }

    fn offer(&mut self, op: &str, id: u64, uid: u32, endpoint: &OwnedFd, leader: &OwnedFd) {
        self.serial += 1;
        self.send(
            &format!("{op} {} {id} {uid}", self.serial),
            &[endpoint.as_raw_fd(), leader.as_raw_fd()],
        );
    }

    // One write-only route per configured capture class. No receive path,
    // recovery replay or hardware access. The provider can offer a
    // latch to this presentation, but still needs separate consent.
    fn capture(path: &str, uid: u32, delivery: &OwnedFd, leader: &OwnedFd) -> Option<OwnedFd> {
        let socket = Self::connect(path).ok()?;
        let rights = [delivery.as_raw_fd(), leader.as_raw_fd()];
        let sent = sendmsg::<()>(
            socket.as_raw_fd(),
            &[IoSlice::new(&uid.to_ne_bytes())],
            &[ControlMessage::ScmRights(&rights)],
            MsgFlags::MSG_DONTWAIT | MsgFlags::MSG_NOSIGNAL,
            None,
        );
        (sent == Ok(4)).then_some(socket)
    }

    // Only validated SessionOpened or fresh AuthOk for that attached
    // login. No identity or activation number supplied by the renderer.
    pub(super) fn publish(&mut self, active: &mut Active, opened: &mut [Opened]) {
        let Some(uid) = active.relay.authenticated_uid else {
            return;
        };
        let original = match active.relay.phase {
            RelayPhase::AwaitGreeterStartSession => {
                // A new login must wait for its own SessionOpened.
                let Some(login) = opened.iter_mut().find(|s| s.uid == uid) else {
                    return;
                };
                if login.active.compositor.is_none() {
                    return;
                }
                Some(&mut login.active)
            }
            RelayPhase::SessionRunning => None,
            _ => return,
        };
        let Some(endpoint) = active.relay.grant.pending.take() else {
            return;
        };
        let login = original.unwrap_or(active);
        let grant = &mut login.relay.grant;
        let Some(leader) = &grant.leader else { return };
        // Ordinary lock can retain a presented activation during one new
        // attempt. Bound even a renderer that never closes cancelled fds.
        grant.delivery.retain(|fd| !disconnected(fd));
        if grant.delivery.len() < 2 {
            grant.capture = ["/run/seat-camera.sock", "/run/seat-mic.sock"]
                .map(|path| Self::capture(path, uid, &endpoint, leader));
            self.offer("offer", login.id, uid, &endpoint, leader);
            grant.delivery.push(endpoint);
        }
    }
}

#[derive(Debug)]
pub(super) struct Grant {
    pub(super) enabled: bool,
    pending: Option<OwnedFd>,
    pub(super) leader: Option<OwnedFd>,
    delivery: Vec<OwnedFd>,
    // Closing the attached login or replacing the activation also
    // retires both capture channels. Never retain a capture latch.
    capture: [Option<OwnedFd>; 2],
}

impl Grant {
    pub(super) const DISABLED: Self = Self {
        enabled: false,
        pending: None,
        leader: None,
        delivery: Vec::new(),
        capture: [None, None],
    };

    pub(super) fn prepare(&mut self) -> Option<OwnedFd> {
        if !self.enabled {
            return None;
        }
        let (endpoint, display) =
            socketpair(AddressFamily::Unix, SockType::SeqPacket, None, FLAGS).ok()?;
        // Providers may send a latch before the unprivileged renderer
        // receives Success. Ask the kernel for sender credentials now.
        nix::sys::socket::setsockopt(&display, nix::sys::socket::sockopt::PassCred, &true).ok()?;
        self.pending = Some(endpoint);
        Some(display)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_hangup_retries_but_a_live_peer_never_times_out() {
        let mut playback = Playback::default();
        let now = Instant::now();
        assert!(playback.reconnect_due(now));
        let (tx, rx) = socketpair(AddressFamily::Unix, SockType::SeqPacket, None, FLAGS).unwrap();
        playback.attach(tx, &mut []);
        let later = now + Duration::from_secs(30);
        assert!(!playback.reconnect_due(later));
        drop(rx);
        assert!(playback.reconnect_due(later));
        assert!(!playback.reconnect_due(later));
        let display = playback.begin(true).prepare().unwrap();
        assert!(
            nix::sys::socket::getsockopt(&display, nix::sys::socket::sockopt::PassCred).unwrap()
        );
        assert!(playback.begin(false).prepare().is_none());
    }
}
