//! Each authentication has a broker-issued delivery socket. Only a
//! visible promotion can arm it. A service-created latch is scoped
//! to one presentation and one independently authenticated class.
mod transport;

use std::io;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, OnceLock};

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction, RegistrationToken};

use crate::{HalmasuitState, SessionState, swap_gate};
pub use transport::prepare_delivery;
use transport::{Latch, Offer};

#[derive(Debug)]
struct Providers {
    output: Option<u32>,
    camera: Option<u32>,
}

impl Providers {
    fn from_passwd(passwd: &str) -> Self {
        // A machine can have just one provider. Reject root, the Linux
        // overflow UID, duplicates and aliases outside these two accounts.
        let lookup = |name: &str| {
            let mut entries = passwd
                .lines()
                .filter(|line| line.split(':').next() == Some(name));
            let mut fields = entries.next()?.split(':');
            let raw = fields.nth(2)?;
            if !raw.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let uid = raw.parse::<u32>().ok()?;
            if matches!(uid, 0 | 65_534 | u32::MAX)
                || fields.count() != 4
                || entries.next().is_some()
            {
                return None;
            }
            let aliases = passwd
                .lines()
                .filter(|line| line.split(':').nth(2).and_then(|s| s.parse().ok()) == Some(uid));
            (aliases.count() == 1).then_some(uid)
        };
        Self {
            output: lookup("seat-output"),
            camera: lookup("seat-camera"),
        }
    }
}

#[derive(Default)]
pub struct Playback {
    providers: Arc<OnceLock<Providers>>,
    delivery: Option<(usize, RegistrationToken)>,
    latch: Option<Latch>,
    capture: Option<Latch>,
    covered: bool,
    pub(super) release_vt: bool,
    pub(super) interrupted: Option<usize>,
    opened: Option<usize>,
    pub(super) resume: Option<usize>,
}

impl Playback {
    // Called once on direct rootfs startup or after switch-root. Never
    // consult initrd accounts or NSS, or wait on file I/O in calloop.
    pub(super) fn load_providers(&self) {
        let providers = Arc::clone(&self.providers);
        if let Err(error) = std::thread::Builder::new()
            .name("seat-accounts".into())
            .spawn(move || match std::fs::read_to_string("/etc/passwd") {
                Ok(passwd) => {
                    let _ = providers.set(Providers::from_passwd(&passwd));
                }
                Err(error) => tracing::error!(%error, "cannot load seat provider accounts"),
            })
        {
            tracing::error!(%error, "cannot start seat account lookup");
        }
    }

    pub(super) const fn closing(&self) -> bool {
        (self.delivery.is_none() && self.latch.is_some()) || self.capture_closing()
    }

    pub(super) const fn capture_closing(&self) -> bool {
        self.covered && self.capture.is_some()
    }

    fn cover(&mut self) {
        self.covered = true;
        if let Some(camera) = &self.capture {
            camera.withdraw();
        }
    }

    fn released_capture(&mut self) -> bool {
        if self.capture.as_mut().is_some_and(Latch::cutoff) {
            self.capture = None;
        }
        self.capture.is_none()
    }

    fn withdraw(&mut self) {
        self.cover();
        self.delivery = None;
        if let Some(latch) = &self.latch {
            latch.withdraw();
        }
    }

    fn released(&mut self) -> bool {
        if self.latch.as_mut().is_some_and(Latch::cutoff) {
            self.latch = None;
        }
        self.latch.is_none()
    }

    fn accept(&mut self, channel: &UnixStream) -> io::Result<bool> {
        let offer = Offer::receive(channel)?;
        // Camera teardown on ordinary lock does not revoke playback.
        // Full withdrawal removes delivery for both classes.
        if self.delivery.is_none() {
            return Ok(false);
        }
        let Some(providers) = self.providers.get() else {
            return Ok(false);
        };
        match offer.byte {
            b'C' if !self.covered && self.capture.is_none() => {
                self.capture = offer.present(providers.camera);
                if self.capture.is_some() {
                    tracing::info!("camera presented");
                }
            }
            b'?' => {
                let output = providers.output;
                // Recovery on the same delivery must prove the previous
                // route is gone. An offer itself proves nothing.
                if self.released() {
                    self.latch = offer.present(output);
                    return Ok(self.latch.is_some());
                }
            }
            _ => {}
        }
        Ok(false)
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
    pub(super) const fn media_seat_away(&self) -> bool {
        self.switching.fast_users && (self.vt_released || self.switching.playback.release_vt)
    }

    pub(super) fn present_playback(&mut self) {
        let SessionState::Visible(login) = &self.session else {
            return;
        };
        let playback = &self.switching.playback;
        if playback.closing() || playback.delivery.is_some() || self.switching.lock.sleeping {
            return;
        }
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
                if playback.delivery.is_none_or(|(owner, _)| owner != id) {
                    return Ok(PostAction::Remove);
                }
                if !current || state.shutting_down || state.should_exit {
                    playback.withdraw();
                    return Ok(PostAction::Remove);
                }
                match playback.accept(channel) {
                    Ok(true) => tracing::info!(login = id, "playback presented"),
                    Ok(false) => {}
                    // A rejected packet must not retire the other class.
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock
                                | io::ErrorKind::Interrupted
                                | io::ErrorKind::InvalidData
                        ) => {}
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
    use std::io::{IoSlice, Read, Write};
    use std::os::fd::{AsRawFd, OwnedFd};

    use calloop::timer::{TimeoutAction, Timer};
    use nix::sys::socket::{
        AddressFamily, ControlMessage, MsgFlags, SockFlag, SockType, sendmsg, socketpair,
    };
    use nix::unistd::getuid;

    fn delivery() -> (UnixStream, UnixStream) {
        let (broker, display) = socketpair(
            AddressFamily::Unix,
            SockType::SeqPacket,
            None,
            SockFlag::SOCK_CLOEXEC | SockFlag::SOCK_NONBLOCK,
        )
        .unwrap();
        (broker.into(), prepare_delivery(display).unwrap())
    }

    fn arm(playback: &mut Playback) {
        assert!(!playback.closing());
        let event_loop = calloop::EventLoop::<()>::try_new().unwrap();
        let token = event_loop
            .handle()
            .insert_source(Timer::immediate(), |_, (), ()| TimeoutAction::Drop)
            .unwrap();
        playback.delivery = Some((1, token));
        playback.covered = false;
    }

    fn active() -> Playback {
        let mut playback = Playback::default();
        // One test process exercises both independent latch lifetimes.
        let uid = Some(getuid().as_raw());
        playback
            .providers
            .set(Providers {
                output: uid,
                camera: uid,
            })
            .unwrap();
        arm(&mut playback);
        playback
    }

    fn enqueue(channel: &UnixStream, tag: &[u8]) -> UnixStream {
        let (service, gate) = UnixStream::pair().unwrap();
        halmasuit::wallpaper_wire::send(channel, tag, &gate).unwrap();
        service.set_nonblocking(true).unwrap();
        service
    }

    fn offer(playback: &mut Playback, tag: &[u8]) -> UnixStream {
        let (broker, display) = delivery();
        let mut service = enqueue(&broker, tag);
        assert_eq!(playback.accept(&display).unwrap(), tag == b"?");
        let mut byte = [0];
        service.read_exact(&mut byte).unwrap();
        assert_eq!(byte, *b"+");
        service
    }

    #[test]
    fn ordinary_lock_can_recover_playback_during_camera_cutoff() {
        let mut playback = active();
        let mut camera = offer(&mut playback, b"C");
        let mut first = offer(&mut playback, b"?");
        playback.cover();
        first.write_all(b"-").unwrap();
        let _replacement = offer(&mut playback, b"?");
        assert!(playback.capture_closing());
        camera.write_all(b"-").unwrap();
        assert!(playback.released_capture());
        assert!(playback.latch.is_some());
    }

    #[test]
    fn accounts_are_local_unique_and_independently_optional() {
        let output = "seat-output:x:311:23::/:/bin/false\n";
        let camera = "seat-camera:x:312:23::/:/bin/false\n";
        let providers = Providers::from_passwd(&format!("{camera}{output}"));
        assert_eq!(providers.output, Some(311));
        assert_eq!(providers.camera, Some(312));
        assert_eq!(Providers::from_passwd(output).camera, None);
        for extra in [
            output,
            "other:x:311:11::/:/bin/false",
            "seat-camera:x:311:1::/:/bin/false",
        ] {
            assert_eq!(
                Providers::from_passwd(&format!("{output}{extra}")).output,
                None
            );
        }
        for bad in ["0", "65534", "4294967295", "-1", "+1", "bad"] {
            assert_eq!(
                Providers::from_passwd(&format!("seat-camera:x:{bad}:23::/:/bin/false")).camera,
                None
            );
        }
    }

    #[test]
    fn shared_delivery_does_not_authorize_a_different_class() {
        let uid = getuid().as_raw();
        for (output, camera, tag) in [
            (Some(uid), Some(uid ^ 1), b"C"),
            (Some(uid ^ 1), Some(uid), b"?"),
            (None, None, b"?"),
        ] {
            let mut playback = Playback::default();
            playback
                .providers
                .set(Providers { output, camera })
                .unwrap();
            arm(&mut playback);
            let (broker, display) = delivery();
            let mut wrong = enqueue(&broker, tag);
            assert!(!playback.accept(&display).unwrap());
            assert_eq!(wrong.read(&mut [0]).unwrap(), 0);
            assert!(playback.capture.is_none() && playback.latch.is_none());
        }
    }

    #[test]
    fn malformed_rights_are_closed_without_consuming_the_next_offer() {
        let (broker, display) = delivery();
        let mut playback = active();
        let (mut service, gate) = UnixStream::pair().unwrap();
        service.set_nonblocking(true).unwrap();
        let rights = [gate.as_raw_fd(); 3];
        sendmsg::<()>(
            broker.as_raw_fd(),
            &[IoSlice::new(b"C")],
            &[ControlMessage::ScmRights(&rights)],
            MsgFlags::MSG_DONTWAIT,
            None,
        )
        .unwrap();
        drop(gate);
        let mut oversized = enqueue(&broker, b"?x");
        let mut valid = enqueue(&broker, b"?");
        for owner in [&mut service, &mut oversized] {
            assert_eq!(
                playback.accept(&display).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(owner.read(&mut [0]).unwrap(), 0);
        }
        assert!(playback.accept(&display).unwrap());
        let mut reply = [0];
        valid.read_exact(&mut reply).unwrap();
        assert_eq!(reply, *b"+");
    }

    #[test]
    fn ordinary_lock_waits_for_camera_but_preserves_sound() {
        let mut playback = active();
        let mut sound = offer(&mut playback, b"?");
        let mut camera = offer(&mut playback, b"C");
        let mut byte = [0];
        playback.cover();
        assert!(playback.capture_closing());
        assert!(!playback.released_capture());
        assert_eq!(camera.read(&mut byte).unwrap(), 0);
        assert_eq!(
            sound.read(&mut byte).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        camera.write_all(b"-").unwrap();
        assert!(playback.released_capture());
        assert!(playback.latch.is_some());

        let (broker, display) = delivery();
        let mut late = enqueue(&broker, b"C");
        assert!(!playback.accept(&display).unwrap());
        assert_eq!(late.read(&mut [0]).unwrap(), 0);
        assert!(playback.capture.is_none());
    }

    #[test]
    fn both_classes_must_release_before_handoff() {
        let mut playback = active();
        let mut sound = offer(&mut playback, b"?");
        let mut camera = offer(&mut playback, b"C");
        let (broker, display) = delivery();
        let mut late = enqueue(&broker, b"?");
        playback.withdraw();
        sound.write_all(b"-").unwrap();
        assert!(playback.released());
        assert!(playback.closing());
        assert!(!playback.accept(&display).unwrap());
        assert_eq!(late.read(&mut [0]).unwrap(), 0);
        camera.write_all(b"-").unwrap();
        assert!(playback.released_capture());
        assert!(!playback.closing());
    }

    #[test]
    fn recovery_waits_for_the_original_output_even_on_a_live_delivery() {
        let mut playback = active();
        let (broker, display) = delivery();
        let mut original = enqueue(&broker, b"?");
        assert!(playback.accept(&display).unwrap());
        let mut byte = [0];
        original.read_exact(&mut byte).unwrap();
        let mut premature = enqueue(&broker, b"?");
        assert!(!playback.accept(&display).unwrap());
        assert_eq!(premature.read(&mut byte).unwrap(), 0);
        // On control loss, output retires the route but leaves delivery
        // available for a revalidated recovery offer.
        original.write_all(b"-").unwrap();
        drop(original);
        let mut recovery = enqueue(&broker, b"?");
        assert!(playback.accept(&display).unwrap());
        recovery.read_exact(&mut byte).unwrap();
        assert_eq!(byte, *b"+");
    }

    #[test]
    fn queued_offer_from_a_dead_service_does_not_consume_its_replacement() {
        let (broker, display) = delivery();
        drop(enqueue(&broker, b"?"));
        let mut owner = enqueue(&broker, b"?");
        let mut playback = active();
        assert!(!playback.accept(&display).unwrap());
        assert!(playback.accept(&display).unwrap());
        let mut byte = [0];
        owner.read_exact(&mut byte).unwrap();
        assert_eq!(byte, *b"+");
    }

    #[test]
    fn passing_the_reply_socket_to_another_process_cannot_confirm_cutoff() {
        use std::process::{Command, Stdio};
        let mut playback = active();
        let owner = offer(&mut playback, b"C");
        playback.withdraw();
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::from(OwnedFd::from(owner)))
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"-").unwrap();
        assert!(child.wait().unwrap().success());
        assert!(!playback.released_capture());
        assert!(playback.closing());
    }

    #[test]
    fn malformed_reply_cannot_release_a_later_suffix() {
        let mut playback = active();
        let mut owner = offer(&mut playback, b"?");
        playback.withdraw();
        owner.write_all(b"xx-").unwrap();
        assert!(!playback.released());
        assert!(!playback.released());
        assert!(playback.closing());
    }

    #[test]
    fn eof_or_a_stopped_peer_cannot_confirm_cutoff() {
        let mut playback = active();
        let service = offer(&mut playback, b"?");
        playback.withdraw();
        assert!(!playback.released());
        drop(service); // peer process (this test) is still alive
        assert!(!playback.released());
        assert!(playback.closing());
    }

    #[test]
    fn ack_is_bound_to_one_latch_and_never_replaces_a_withdrawn_frame() {
        let mut playback = active();
        let mut old = offer(&mut playback, b"?");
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

        arm(&mut playback);
        let mut new = offer(&mut playback, b"?");
        playback.withdraw();
        assert!(old.write_all(b"-").is_err());
        assert!(!playback.released());
        new.write_all(b"-").unwrap();
        assert!(playback.released());
    }
}
