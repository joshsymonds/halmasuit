//! Each authentication has a broker-issued delivery socket. Only a
//! visible promotion can arm it. A service-created latch is scoped
//! to one presentation and one independently authenticated class.
mod capture;
mod transport;

use std::io;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, OnceLock};

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};

use crate::{HalmasuitState, SessionState, swap_gate};
use capture::Capture;
pub use transport::prepare_delivery;
use transport::{Latch, Offer};

#[derive(Debug)]
struct Providers {
    output: Option<u32>,
    camera: Option<u32>,
    microphone: Option<u32>,
}

impl Providers {
    fn from_passwd(passwd: &str) -> Self {
        // A machine can have just one provider. Reject root, the Linux
        // overflow UID, duplicates and aliases of any provider account.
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
            microphone: lookup("seat-mic"),
        }
    }
}

#[derive(Default)]
pub struct Playback {
    providers: Arc<OnceLock<Providers>>,
    delivery: Option<(usize, RegistrationToken)>,
    latch: Option<Latch>,
    lab_camera: Capture,
    camera: Capture,
    microphone: Capture,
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
        self.covered && (self.lab_camera.held() || self.camera.held() || self.microphone.held())
    }

    fn cover(&mut self) {
        self.covered = true;
        self.camera.withdraw();
        self.microphone.withdraw();
        self.lab_camera.withdraw();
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

    pub(super) const fn indicators(&self) -> [&'static str; 2] {
        [self.camera.status(false), self.microphone.status(true)]
    }

    fn chord(&mut self, microphone: bool) {
        if !self.covered && self.delivery.is_some() {
            if microphone {
                self.microphone.chord();
            } else {
                self.camera.chord();
            }
        }
    }

    fn accept(
        &mut self,
        channel: &UnixStream,
        handle: &LoopHandle<'static, HalmasuitState>,
        visible: bool,
    ) -> io::Result<bool> {
        let offer = Offer::receive(channel)?;
        // Capture teardown on ordinary lock does not revoke playback.
        // Full withdrawal removes delivery for all classes.
        if self.delivery.is_none() {
            return Ok(false);
        }
        let Some(providers) = self.providers.get() else {
            return Ok(false);
        };
        match offer.byte {
            b'V' if visible && !self.covered => {
                self.camera.present(offer, providers.camera, handle);
            }
            b'M' if visible && !self.covered => {
                self.microphone.present(offer, providers.microphone, handle);
            }
            b'C' if !self.covered => {
                if self.lab_camera.present(offer, providers.camera, handle) {
                    tracing::info!("camera presented");
                }
            }
            b'?' => {
                let output = providers.output;
                // Recovery on the same delivery must prove the previous
                // route is gone. An offer itself proves nothing.
                if self.released() {
                    self.latch = offer.present(output, handle);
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

    fn capture_visible(&self) -> bool {
        let playback = &self.switching.playback;
        self.switching.fast_users
            && !self.in_initramfs
            && !self.shutting_down
            && !self.should_exit
            && !self.media_seat_away()
            && !self.switching.lock.sleeping
            && self.switching.lock.owner.is_none()
            && !self.switching.lock.pending()
            && !playback.covered
            && playback.resume.is_none()
            && playback.opened.is_none()
            && matches!(&self.session, SessionState::Visible(login)
                if login.swap.swapped() && playback.delivery.is_some_and(|(owner, _)| owner == login.connection))
            && self
                .foreground_toplevel
                .as_ref()
                .is_some_and(crate::switching::mapped)
    }

    pub(super) fn capture_chord(&mut self, microphone: bool) {
        if self.capture_visible() {
            let before = self.switching.playback.indicators();
            self.switching.playback.chord(microphone);
            self.refresh_capture(before);
        }
    }

    pub(super) fn capture_status(&self) -> String {
        let [camera, microphone] = self.switching.playback.indicators();
        match (camera, microphone) {
            ("", single) | (single, "") => single.to_owned(),
            _ => format!("{camera}\n{microphone}"),
        }
    }

    fn refresh_capture(&mut self, before: [&str; 2]) {
        if before != self.switching.playback.indicators() {
            self.update_capture_indicator();
        }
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
                let visible = state.capture_visible();
                let playback = &mut state.switching.playback;
                if playback.delivery.is_none_or(|(owner, _)| owner != id) {
                    return Ok(PostAction::Remove);
                }
                if !current || state.shutting_down || state.should_exit {
                    state.withdraw_delivery();
                    return Ok(PostAction::Remove);
                }
                match playback.accept(channel, &state.loop_handle, visible) {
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
                        state.withdraw_delivery();
                        return Ok(PostAction::Remove);
                    }
                }
                Ok(PostAction::Continue)
            });
        match result {
            Ok(token) => {
                let playback = &mut self.switching.playback;
                playback.covered = false;
                playback.lab_camera = Capture::default();
                playback.camera = Capture::default();
                playback.microphone = Capture::default();
                playback.delivery = Some((id, token));
            }
            Err(e) => tracing::error!(error = %e, "cannot watch playback offers"),
        }
    }

    fn withdraw_delivery(&mut self) {
        let before = self.switching.playback.indicators();
        self.switching.playback.withdraw();
        self.refresh_capture(before);
    }

    pub(super) fn retire_playback(&mut self, switching_user: bool) {
        let playback = &mut self.switching.playback;
        if let Some((owner, token)) = playback.delivery
            && (switching_user || self.switching.lock.owner != Some(owner))
        {
            self.loop_handle.remove(token);
            self.withdraw_delivery();
        } else {
            let before = playback.indicators();
            playback.cover();
            self.refresh_capture(before);
        }
    }

    pub(super) fn advance_playback(&mut self) {
        let playback = &self.switching.playback;
        let before = playback.indicators();
        let closing = playback.closing();
        let hidden = !playback.covered
            && (playback.camera.held() || playback.microphone.held())
            && !self.capture_visible();
        let playback = &mut self.switching.playback;
        if hidden {
            playback.camera.withdraw();
            playback.microphone.withdraw();
        }
        playback.camera.advance();
        playback.microphone.advance();
        let lab_held = playback.lab_camera.held();
        playback.lab_camera.advance();
        if lab_held && !playback.lab_camera.held() {
            tracing::info!("camera cutoff confirmed");
        }
        if playback.latch.as_ref().is_some_and(Latch::ready) {
            playback.released();
        }
        self.refresh_capture(before);
        let playback = &mut self.switching.playback;
        if !closing || playback.delivery.is_some() || playback.closing() {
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

    fn seqpacket() -> (OwnedFd, OwnedFd) {
        socketpair(
            AddressFamily::Unix,
            SockType::SeqPacket,
            None,
            SockFlag::SOCK_CLOEXEC | SockFlag::SOCK_NONBLOCK,
        )
        .unwrap()
    }

    fn delivery() -> (UnixStream, UnixStream) {
        let (broker, display) = seqpacket();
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
        // One test process exercises all independent latch lifetimes.
        let uid = Some(getuid().as_raw());
        playback
            .providers
            .set(Providers {
                output: uid,
                camera: uid,
                microphone: uid,
            })
            .unwrap();
        arm(&mut playback);
        playback
    }

    fn accept(playback: &mut Playback, display: &UnixStream) -> io::Result<bool> {
        let events = calloop::EventLoop::try_new().unwrap();
        playback.accept(display, &events.handle(), true)
    }

    fn enqueue(channel: &UnixStream, tag: &[u8]) -> UnixStream {
        let (service, gate) = if matches!(tag, b"V" | b"M") {
            let (peer, fd) = seqpacket();
            (UnixStream::from(peer), UnixStream::from(fd))
        } else {
            UnixStream::pair().unwrap()
        };
        halmasuit::wallpaper_wire::send(channel, tag, &gate).unwrap();
        service.set_nonblocking(true).unwrap();
        service
    }

    fn offer(playback: &mut Playback, tag: &[u8]) -> UnixStream {
        let (broker, display) = delivery();
        let service = enqueue(&broker, tag);
        assert_eq!(accept(playback, &display).unwrap(), tag == b"?");
        expect_packet(&service, b"+");
        service
    }

    const fn packet(command: u8, nonce: u8) -> [u8; 17] {
        let mut data = [nonce; 17];
        data[0] = command;
        data
    }

    fn expect_packet(mut gate: &UnixStream, expected: &[u8]) {
        let mut data = [0; 18];
        let n = gate.read(&mut data).unwrap();
        assert_eq!(&data[..n], expected);
    }

    fn expect_quiet(mut gate: &UnixStream) {
        assert_eq!(
            gate.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn chords_are_per_class_and_each_request_needs_new_consent() {
        let mut playback = active();
        let mut camera = offer(&mut playback, b"V");
        let mut mic = offer(&mut playback, b"M");
        playback.chord(false);
        expect_quiet(&camera);
        camera.write_all(&packet(b'?', 1)).unwrap();
        mic.write_all(&packet(b'?', 2)).unwrap();
        playback.camera.receive();
        playback.microphone.receive();
        let [video, audio] = playback.indicators();
        assert!(video.contains("Camera pending") && video.contains("Ctrl+Alt+Shift+C to approve"));
        assert!(
            audio.contains("Microphone pending") && audio.contains("Ctrl+Alt+Shift+M to approve")
        );
        playback.chord(false);
        expect_packet(&camera, &packet(b'+', 1));
        expect_quiet(&mic);
        assert!(playback.indicators()[0].contains("Ctrl+Alt+Shift+C to stop"));
        assert_eq!(playback.indicators()[1], audio);
        playback.chord(true);
        expect_packet(&mic, &packet(b'+', 2));
        let active_mic = playback.indicators()[1];
        assert!(
            active_mic.contains("Microphone active")
                && active_mic.contains("Ctrl+Alt+Shift+M to stop")
        );
        playback.chord(false);
        expect_packet(&camera, &packet(b'!', 1));
        playback.chord(false);
        expect_quiet(&camera);
        camera.write_all(&packet(b'.', 1)).unwrap();
        playback.camera.receive();
        assert_eq!(playback.indicators(), ["", active_mic]);
        camera.write_all(&packet(b'?', 1)).unwrap();
        playback.camera.receive();
        playback.chord(false);
        expect_quiet(&camera);
        camera.write_all(&packet(b'?', 3)).unwrap();
        playback.camera.receive();
        assert_eq!(playback.indicators(), [video, active_mic]);
        expect_quiet(&camera);
        for stale in [packet(b'.', 1), packet(b'?', 4)] {
            camera.write_all(&stale).unwrap();
            playback.camera.receive();
            assert_eq!(playback.indicators(), [video, active_mic]);
        }
        playback.chord(false);
        expect_packet(&camera, &packet(b'+', 3));
        playback.chord(true);
        expect_packet(&mic, &packet(b'!', 2));
    }

    #[test]
    fn queued_cancellation_and_cover_prevent_grants() {
        let mut playback = active();
        let mut camera = offer(&mut playback, b"V");
        let mut mic = offer(&mut playback, b"M");
        camera.write_all(&packet(b'?', 1)).unwrap();
        playback.camera.receive();
        camera.write_all(&packet(b'.', 1)).unwrap();
        playback.chord(false);
        expect_quiet(&camera);
        playback.camera.receive();
        assert_eq!(playback.indicators(), ["", ""]);
        mic.write_all(&packet(b'?', 2)).unwrap();
        playback.microphone.receive();
        camera.write_all(&packet(b'?', 3)).unwrap();
        playback.cover();
        playback.camera.receive();
        assert_eq!(playback.indicators(), ["", ""]);
        playback.chord(false);
        playback.chord(true);
        expect_packet(&camera, b"");
        expect_packet(&mic, b"");
        assert!(playback.capture_closing());
    }

    #[test]
    fn idle_and_stale_packets_cannot_release_any_of_three_capture_gates() {
        let mut playback = active();
        let mut sound = offer(&mut playback, b"?");
        let mut lab = offer(&mut playback, b"C");
        let mut camera = offer(&mut playback, b"V");
        let mut mic = offer(&mut playback, b"M");
        mic.write_all(&packet(b'?', 2)).unwrap();
        playback.microphone.receive();
        playback.chord(true);
        expect_packet(&mic, &packet(b'+', 2));
        mic.write_all(&packet(b'.', 1)).unwrap();
        playback.microphone.receive();
        assert!(playback.indicators()[1].contains("active"));
        playback.cover();
        assert_eq!(playback.indicators(), ["", ""]);
        expect_quiet(&sound);
        for service in [&camera, &mic, &lab] {
            expect_packet(service, b"");
        }
        mic.write_all(&packet(b'.', 2)).unwrap();
        playback.microphone.receive();
        assert!(playback.microphone.held());
        camera.write_all(b"-").unwrap();
        playback.camera.receive();
        assert!(playback.capture_closing());
        playback.withdraw();
        sound.write_all(b"-").unwrap();
        assert!(playback.released());
        mic.write_all(b"-").unwrap();
        playback.microphone.receive();
        assert!(playback.closing());
        lab.write_all(b"-").unwrap();
        playback.lab_camera.receive();
        assert!(!playback.lab_camera.held());
        assert!(!playback.closing());
    }

    #[test]
    fn native_gate_requires_visible_unique_seqpacket_offer() {
        let mut playback = active();
        let events = calloop::EventLoop::try_new().unwrap();
        let (broker, display) = delivery();
        let hidden = enqueue(&broker, b"V");
        assert!(!playback.accept(&display, &events.handle(), false).unwrap());
        expect_packet(&hidden, b"");
        let (stream, wrong) = UnixStream::pair().unwrap();
        halmasuit::wallpaper_wire::send(&broker, b"V", &wrong).unwrap();
        drop(wrong);
        assert!(!accept(&mut playback, &display).unwrap());
        stream.set_nonblocking(true).unwrap();
        expect_packet(&stream, b"");
        let mut camera = offer(&mut playback, b"V");
        for _ in 0..2 {
            let duplicate = enqueue(&broker, b"V");
            assert!(!accept(&mut playback, &display).unwrap());
            expect_packet(&duplicate, b"");
            if playback.camera.held() {
                camera.write_all(b"-").unwrap();
                playback.camera.receive();
            }
        }
        assert!(!playback.camera.held());
    }

    fn delegated_send(gate: UnixStream, data: &[u8]) {
        use std::process::{Command, Stdio};
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::from(OwnedFd::from(gate)))
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(data).unwrap();
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn malformed_or_delegated_native_packets_do_not_authorize_or_ack() {
        let mut playback = active();
        let mut camera = offer(&mut playback, b"V");
        for malformed in [&b"?"[..], &packet(b'?', 3)[..16], &[b'?'; 18]] {
            camera.write_all(malformed).unwrap();
            playback.camera.receive();
            assert_eq!(playback.indicators(), ["", ""]);
        }
        delegated_send(camera.try_clone().unwrap(), &packet(b'?', 1));
        playback.camera.receive();
        assert_eq!(playback.indicators(), ["", ""]);
        playback.withdraw();
        for malformed in [&b"--"[..], &packet(b'-', 3), &[b'-'; 18]] {
            camera.write_all(malformed).unwrap();
            playback.camera.receive();
            assert!(playback.closing());
        }
        halmasuit::wallpaper_wire::send(&camera, b"-", &camera).unwrap();
        playback.camera.receive();
        assert!(playback.closing());
        delegated_send(camera, b"-");
        playback.camera.receive();
        assert!(playback.closing());
        playback.camera.receive(); // EOF after the delegated sender exits.
        assert!(playback.closing());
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
        playback.lab_camera.receive();
        assert!(!playback.lab_camera.held());
        assert!(playback.latch.is_some());
    }

    #[test]
    fn accounts_are_local_unique_and_independently_optional() {
        let output = "seat-output:x:311:23::/:/bin/false\n";
        let camera = "seat-camera:x:312:23::/:/bin/false\n";
        let mic = "seat-mic:x:313:23::/:/bin/false\n";
        let providers = Providers::from_passwd(&format!("{camera}{output}{mic}"));
        assert_eq!(providers.microphone, Some(313));
        assert_eq!(
            Providers::from_passwd(&format!("{mic}{mic}")).microphone,
            None
        );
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
            (Some(uid), Some(uid ^ 1), b"V"),
            (Some(uid), Some(uid), b"M"),
            (Some(uid ^ 1), Some(uid), b"?"),
            (None, None, b"?"),
        ] {
            let mut playback = Playback::default();
            playback
                .providers
                .set(Providers {
                    output,
                    camera,
                    microphone: None,
                })
                .unwrap();
            arm(&mut playback);
            let (broker, display) = delivery();
            let mut wrong = enqueue(&broker, tag);
            assert!(!accept(&mut playback, &display).unwrap());
            assert_eq!(wrong.read(&mut [0]).unwrap(), 0);
            assert!(!playback.lab_camera.held() && playback.latch.is_none());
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
                accept(&mut playback, &display).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(owner.read(&mut [0]).unwrap(), 0);
        }
        assert!(accept(&mut playback, &display).unwrap());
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
        playback.lab_camera.receive();
        assert!(playback.lab_camera.held());
        assert_eq!(camera.read(&mut byte).unwrap(), 0);
        assert_eq!(
            sound.read(&mut byte).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        camera.write_all(b"-").unwrap();
        playback.lab_camera.receive();
        assert!(!playback.lab_camera.held());
        assert!(playback.latch.is_some());

        let (broker, display) = delivery();
        let mut late = enqueue(&broker, b"C");
        assert!(!accept(&mut playback, &display).unwrap());
        assert_eq!(late.read(&mut [0]).unwrap(), 0);
        assert!(!playback.lab_camera.held());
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
        assert!(!accept(&mut playback, &display).unwrap());
        assert_eq!(late.read(&mut [0]).unwrap(), 0);
        camera.write_all(b"-").unwrap();
        playback.lab_camera.receive();
        assert!(!playback.lab_camera.held());
        assert!(!playback.closing());
    }

    #[test]
    fn recovery_waits_for_the_original_output_even_on_a_live_delivery() {
        let mut playback = active();
        let (broker, display) = delivery();
        let mut original = enqueue(&broker, b"?");
        assert!(accept(&mut playback, &display).unwrap());
        let mut byte = [0];
        original.read_exact(&mut byte).unwrap();
        let mut premature = enqueue(&broker, b"?");
        assert!(!accept(&mut playback, &display).unwrap());
        assert_eq!(premature.read(&mut byte).unwrap(), 0);
        // On control loss, output retires the route but leaves delivery
        // available for a revalidated recovery offer.
        original.write_all(b"-").unwrap();
        drop(original);
        let mut recovery = enqueue(&broker, b"?");
        assert!(accept(&mut playback, &display).unwrap());
        recovery.read_exact(&mut byte).unwrap();
        assert_eq!(byte, *b"+");
    }

    #[test]
    fn queued_offer_from_a_dead_service_does_not_consume_its_replacement() {
        let (broker, display) = delivery();
        drop(enqueue(&broker, b"?"));
        let mut owner = enqueue(&broker, b"?");
        let mut playback = active();
        assert!(!accept(&mut playback, &display).unwrap());
        assert!(accept(&mut playback, &display).unwrap());
        let mut byte = [0];
        owner.read_exact(&mut byte).unwrap();
        assert_eq!(byte, *b"+");
    }

    #[test]
    fn passing_the_reply_socket_to_another_process_cannot_confirm_cutoff() {
        let mut playback = active();
        let owner = offer(&mut playback, b"C");
        playback.withdraw();
        delegated_send(owner, b"-");
        playback.lab_camera.receive();
        assert!(playback.lab_camera.held());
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
