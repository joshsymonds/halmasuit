//! Opt-in lab only. A broker-issued delivery socket is scoped to one
//! authentication. A service-created latch is scoped to one presentation.
//! Neither carries an identity. Only visible promotion arms delivery.
use std::io;
use std::net::Shutdown;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction, RegistrationToken};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::socket::{MsgFlags, getsockopt, recv, send, sockopt};

use crate::{HalmasuitState, SessionState, swap_gate};

struct Latch {
    gate: UnixStream,
    service: OwnedFd,
}

impl Latch {
    fn present(gate: UnixStream) -> io::Result<Self> {
        // This socketpair was made by the actual device owner, unlike
        // the PID 1 listener or the broker's delivery socketpair.
        let service = getsockopt(&gate, sockopt::PeerPidfd)?;
        let flags = MsgFlags::MSG_DONTWAIT | MsgFlags::MSG_NOSIGNAL;
        if send(gate.as_raw_fd(), b"+", flags)? != 1 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        Ok(Self { gate, service })
    }

    fn cutoff(&self) -> bool {
        // EOF alone is ambiguous. A live process could close its latch
        // before dropping PCM. Only trust its explicit acknowledgement
        // or kernel notification that the pinned service has exited.
        let mut reply = [0; 2];
        if recv(self.gate.as_raw_fd(), &mut reply, MsgFlags::MSG_DONTWAIT) == Ok(1)
            && reply[0] == b'-'
        {
            return true;
        }
        let mut watch = [PollFd::new(self.service.as_fd(), PollFlags::POLLIN)];
        poll(&mut watch, PollTimeout::ZERO) == Ok(1)
            && watch[0]
                .revents()
                .is_some_and(|f| f.contains(PollFlags::POLLIN))
    }
}

#[derive(Default)]
pub struct Playback {
    delivery: Option<(usize, RegistrationToken)>,
    latch: Option<Latch>,
    capture: Option<Latch>,
    covered: bool,
    opened: Option<usize>,
    pub(super) resume: Option<usize>,
}

impl Playback {
    pub(super) const fn closing(&self) -> bool {
        (self.delivery.is_none() && self.latch.is_some()) || self.capture_closing()
    }

    pub(super) const fn capture_closing(&self) -> bool {
        self.covered && self.capture.is_some()
    }

    fn cover(&mut self) {
        self.covered = true;
        if let Some(camera) = &self.capture {
            let _ = camera.gate.shutdown(Shutdown::Write);
        }
    }

    fn released_capture(&mut self) -> bool {
        if self.capture.as_ref().is_some_and(Latch::cutoff) {
            self.capture = None;
        }
        self.capture.is_none()
    }

    fn withdraw(&mut self) {
        self.cover();
        self.delivery = None;
        if let Some(latch) = &self.latch {
            let _ = latch.gate.shutdown(Shutdown::Write);
        }
    }

    fn released(&mut self) -> bool {
        if self.latch.as_ref().is_some_and(Latch::cutoff) {
            self.latch = None;
        }
        self.latch.is_none()
    }

    fn accept(&mut self, channel: &UnixStream) -> io::Result<bool> {
        // Reuse the checked single-SCM_RIGHTS decoder. The broker made
        // this delivery endpoint nonblocking and close-on-exec.
        let mut byte = [0];
        let gate = halmasuit::wallpaper_wire::receive(channel, &mut byte)?;
        if byte == *b"C" {
            // A late offer after ordinary lock must never arm capture,
            // even when playback still has a live delivery endpoint.
            if !self.covered && self.capture.is_none() {
                self.capture = Latch::present(gate.into()).ok();
                if self.capture.is_some() {
                    tracing::info!("camera presented");
                }
            }
            return Ok(false);
        }
        if byte != *b"?" || !self.released() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // A service can die after enqueueing the fd but before we
        // consume it. Discard only that offer, keeping delivery armed.
        self.latch = Latch::present(gate.into()).ok();
        Ok(self.latch.is_some())
    }

    // Keep key 1 pending, so an unmap during cutoff still withdraws
    // key 2 normally. Never manufacture a frame when cutoff completes.
    pub(super) const fn opened(
        &mut self,
        id: usize,
        gate: &mut swap_gate::SwapGate,
    ) -> swap_gate::SwapAction {
        if self.closing() {
            self.opened = Some(id);
            swap_gate::SwapAction::None
        } else {
            gate.session_opened()
        }
    }
}

impl HalmasuitState {
    pub(super) fn present_playback(&mut self) {
        let SessionState::Visible(login) = &self.session else {
            return;
        };
        let id = login.connection;
        let Some(channel) = self
            .connections
            .get_mut(&id)
            .and_then(|cs| cs.presentation.take())
        else {
            return;
        };
        let source = Generic::new(channel, Interest::READ, Mode::Level);
        let result = self
            .loop_handle
            .insert_source(source, move |_, channel, state| {
                let current = match &state.session {
                    SessionState::Visible(now) => now.connection == id,
                    SessionState::Greeter => {
                        state.switching.lock.owner == Some(id)
                            && state.switching.parked.contains_key(&id)
                    }
                    SessionState::Starting(_) => false,
                };
                let playback = &mut state.switching.playback;
                if !current || state.shutting_down || state.should_exit {
                    playback.withdraw();
                    return Ok(PostAction::Remove);
                }
                match playback.accept(channel) {
                    Ok(true) => tracing::info!(login = id, "playback presented"),
                    Ok(false) => {}
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(_) => {
                        playback.withdraw();
                        return Ok(PostAction::Remove);
                    }
                }
                Ok(PostAction::Continue)
            });
        match result {
            Ok(token) => {
                self.switching.playback.covered = false;
                self.switching.playback.delivery = Some((id, token));
            }
            Err(e) => tracing::error!(error = %e, "cannot watch playback offers"),
        }
    }

    pub(super) fn retire_playback(&mut self, switching_user: bool) {
        let playback = &mut self.switching.playback;
        playback.cover();
        if let Some((owner, token)) = playback.delivery {
            if !switching_user && self.switching.lock.owner == Some(owner) {
                return;
            }
            self.loop_handle.remove(token);
            playback.withdraw();
        }
    }

    pub(super) fn advance_playback(&mut self) {
        let playback = &mut self.switching.playback;
        if !playback.closing() {
            return;
        }
        if playback.capture_closing() && playback.released_capture() {
            tracing::info!("camera cutoff confirmed");
        }
        if playback.delivery.is_some() || !playback.released() || playback.capture_closing() {
            return;
        }
        tracing::info!("playback cutoff confirmed");
        if let Some(attempt) = playback.resume.take() {
            crate::sync_connection(attempt, self);
            return;
        }
        if let Some(id) = playback.opened.take()
            && let SessionState::Starting(login) = &mut self.session
            && login.connection == id
        {
            let action = login.swap.session_opened();
            self.apply_swap_action(action);
        } else if self.switching.lock.owner.is_none()
            && self.session.is_none()
            && self.greeter.is_none()
            && !self.shutting_down
            && !self.should_exit
        {
            self.recover_greeter();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::swap_gate::{SwapAction, SwapGate};
    use std::io::{Read, Write};

    fn offer(playback: &mut Playback) -> UnixStream {
        let (broker, display) = UnixStream::pair().unwrap();
        display.set_nonblocking(true).unwrap();
        let (mut service, gate) = UnixStream::pair().unwrap();
        halmasuit::wallpaper_wire::send(&broker, b"?", &gate).unwrap();
        assert!(playback.accept(&display).unwrap());
        let mut byte = [0];
        service.read_exact(&mut byte).unwrap();
        assert_eq!(byte, *b"+");
        service
    }

    #[test]
    fn ordinary_lock_waits_for_camera_but_preserves_sound() {
        let mut playback = Playback::default();
        let mut sound = offer(&mut playback);
        let (mut camera, gate) = UnixStream::pair().unwrap();
        playback.capture = Some(Latch::present(gate).unwrap());
        let mut byte = [0];
        camera.read_exact(&mut byte).unwrap();
        assert_eq!(byte, *b"+");
        playback.cover();
        assert!(playback.capture_closing());
        assert!(!playback.released_capture());
        assert_eq!(camera.read(&mut byte).unwrap(), 0);
        sound.set_nonblocking(true).unwrap();
        assert_eq!(
            sound.read(&mut byte).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        camera.write_all(b"-").unwrap();
        assert!(playback.released_capture());
        assert!(playback.latch.is_some());
    }

    #[test]
    fn late_camera_offer_during_lock_never_arms_capture() {
        let mut playback = Playback::default();
        playback.cover();
        let (broker, display) = UnixStream::pair().unwrap();
        let (mut owner, gate) = UnixStream::pair().unwrap();
        halmasuit::wallpaper_wire::send(&broker, b"C", &gate).unwrap();
        drop(gate);
        assert!(!playback.accept(&display).unwrap());
        assert_eq!(owner.read(&mut [0]).unwrap(), 0);
        assert!(playback.capture.is_none());
    }

    #[test]
    fn queued_offer_from_a_dead_service_does_not_consume_its_replacement() {
        let (broker, display) = UnixStream::pair().unwrap();
        display.set_nonblocking(true).unwrap();
        let (dead, stale) = UnixStream::pair().unwrap();
        halmasuit::wallpaper_wire::send(&broker, b"?", &stale).unwrap();
        drop(dead);
        let (mut owner, fresh) = UnixStream::pair().unwrap();
        halmasuit::wallpaper_wire::send(&broker, b"?", &fresh).unwrap();
        let mut playback = Playback::default();
        assert!(!playback.accept(&display).unwrap());
        assert!(playback.accept(&display).unwrap());
        let mut byte = [0];
        owner.read_exact(&mut byte).unwrap();
        assert_eq!(byte, *b"+");
    }

    #[test]
    fn death_of_the_pinned_owner_releases_cutoff_without_ack() {
        use smithay::reexports::rustix::process::{Pid, PidfdFlags, pidfd_open};
        use std::process::{Command, Stdio};
        let mut owner = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
        let service = pidfd_open(Pid::from_child(&owner), PidfdFlags::empty()).unwrap();
        let (gate, peer) = UnixStream::pair().unwrap();
        let latch = Latch { gate, service };
        drop(peer);
        assert!(!latch.cutoff());
        drop(owner.stdin.take());
        owner.wait().unwrap();
        assert!(latch.cutoff());
    }

    #[test]
    fn eof_or_a_stopped_peer_cannot_confirm_cutoff() {
        let mut playback = Playback::default();
        let service = offer(&mut playback);
        playback.withdraw();
        assert!(!playback.released());
        drop(service); // peer process (this test) is still alive
        assert!(!playback.released());
        assert!(playback.closing());
    }

    #[test]
    fn ack_is_bound_to_one_latch_and_never_replaces_a_withdrawn_frame() {
        let mut playback = Playback::default();
        let mut old = offer(&mut playback);
        playback.withdraw();
        let mut gate = SwapGate::new();
        assert_eq!(gate.session_first_frame(), SwapAction::None);
        assert_eq!(playback.opened(7, &mut gate), SwapAction::None);
        gate.withdraw_first_frame();
        assert!(!playback.released());
        old.write_all(b"-").unwrap();
        assert!(playback.released());
        assert_eq!(playback.opened.take(), Some(7));
        assert_eq!(gate.session_opened(), SwapAction::None);
        assert_eq!(gate.session_first_frame(), SwapAction::Swap);

        let mut new = offer(&mut playback);
        playback.withdraw();
        assert!(old.write_all(b"-").is_err());
        assert!(!playback.released());
        new.write_all(b"-").unwrap();
        assert!(playback.released());
    }
}
