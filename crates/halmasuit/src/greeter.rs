//! One socket-activated supervisor per greeter. The calloop source owns
//! the only renderer endpoint. Removing it releases the service lease,
//! even if the supervisor hasn't reported its child's PID yet.

use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use halmasuit_introspect::{Event, Foreground, emit};
use nix::sys::socket::{AddressFamily, SockFlag, SockType, UnixAddr, connect, socket};

use crate::HalmasuitState;

const RETRY_INTERVAL: Duration = Duration::from_millis(250);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(90);
const SOCKET: &str = "/run/halmasuit-greeter.sock";

fn connect_supervisor(path: &Path) -> io::Result<UnixStream> {
    let fd = socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::SOCK_NONBLOCK | SockFlag::SOCK_CLOEXEC,
        None,
    )?;
    connect(fd.as_raw_fd(), &UnixAddr::new(path)?)?;
    Ok(fd.into())
}

pub struct GreeterHandle {
    token: RegistrationToken,
    reply: Reply,
    // A greeter may exit on greetd success even if the session dies
    // before painting. Its supervisor EOF can trail the session exit.
    recover_on_exit: bool,
}

impl GreeterHandle {
    fn new(token: RegistrationToken) -> Self {
        Self {
            token,
            reply: Reply::default(),
            recover_on_exit: false,
        }
    }

    /// This removes either the pending activation timer or the source
    /// owning the socket. Only an announced greeter has a PID to report.
    fn release<D>(self, loop_handle: &LoopHandle<'_, D>) -> Option<Event> {
        loop_handle.remove(self.token);
        self.reply.pid().map(|pid| Event::GreeterTerminated { pid })
    }
}

#[derive(Default)]
struct Reply {
    bytes: [u8; 4],
    used: usize,
}

impl Reply {
    fn pid(&self) -> Option<u32> {
        let pid = i32::from_le_bytes(self.bytes);
        (self.used == self.bytes.len() && pid > 0).then_some(pid.cast_unsigned())
    }

    /// A stream may split the announcement at any byte. After it, keep
    /// watching for EOF on child exit. Never read into an empty slice.
    fn read(&mut self, mut stream: &UnixStream) -> io::Result<Update> {
        if let Some(pid) = self.pid() {
            return match stream.read(&mut [0])? {
                0 => Ok(Update::Exited(pid)),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected data after greeter PID",
                )),
            };
        }
        let n = stream.read(&mut self.bytes[self.used..])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.used += n;
        if self.used < self.bytes.len() {
            return Ok(Update::Pending);
        }
        self.pid()
            .map(Update::Spawned)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid greeter PID"))
    }

    fn dispatch(
        &mut self,
        stream: &UnixStream,
        session_started: bool,
    ) -> (PostAction, Option<Event>) {
        match self.read(stream) {
            Ok(Update::Pending) => (PostAction::Continue, None),
            Ok(Update::Spawned(pid)) => (PostAction::Continue, Some(Event::GreeterSpawned { pid })),
            Ok(Update::Exited(pid)) if !session_started => {
                tracing::warn!(greeter_pid = pid, "greeter exited before authentication");
                (PostAction::Remove, Some(Event::GreeterDiedPreAuth { pid }))
            }
            Ok(Update::Exited(pid)) => {
                tracing::debug!(greeter_pid = pid, "greeter exited after authentication");
                (PostAction::Remove, None)
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) =>
            {
                (PostAction::Continue, None)
            }
            Err(e) => {
                tracing::error!(error = %e, "greeter supervisor socket failed");
                (PostAction::Remove, None)
            }
        }
    }
}

enum Update {
    Pending,
    Spawned(u32),
    Exited(u32),
}

impl HalmasuitState {
    pub(super) fn spawn_greeter(&mut self, announce_foreground: bool) -> io::Result<()> {
        #[cfg(feature = "seat-lab")]
        if self.switching.playback.closing() {
            return Ok(());
        }
        // The optional command is only an enable switch here. The
        // supervisor reads its own configured program and environment.
        if std::env::var_os("HALMASUIT_GREETER_COMMAND").is_none_or(|s| s.is_empty()) {
            return Ok(());
        }
        if self.greeter.is_some() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }

        // The initrd renderer can reach rootfs before PID 1 has bound
        // the socket. Retry only failed connects, never a live lease.
        let start = Instant::now();
        let deadline = start + CONNECT_TIMEOUT;
        // Initial scanout may still be displaying the firmware image.
        // Bound this cosmetic wait independently of the supervisor retry.
        let reveal_deadline = start
            + Duration::from_millis(u64::from(crate::wallpaper::dissolve::DISSOLVE_MS))
            + RETRY_INTERVAL;
        let token = self
            .loop_handle
            .insert_source(Timer::immediate(), move |_, (), state| {
                if state.shutting_down || state.should_exit {
                    state.greeter = None;
                    return TimeoutAction::Drop;
                }
                if state.drm_backend.as_mut().is_some_and(|backend| {
                    backend.wait_for_boot_reveal(Instant::now() >= reveal_deadline)
                }) {
                    return TimeoutAction::ToDuration(Duration::from_millis(16));
                }
                match connect_supervisor(Path::new(SOCKET)) {
                    Ok(stream) => {
                        if let Err(e) = state.watch_greeter(stream, announce_foreground) {
                            state.greeter = None;
                            tracing::error!(error = %e, "could not watch greeter supervisor");
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::NotFound
                                | io::ErrorKind::ConnectionRefused
                                | io::ErrorKind::WouldBlock
                                | io::ErrorKind::Interrupted
                        ) && Instant::now() < deadline =>
                    {
                        return TimeoutAction::ToDuration(RETRY_INTERVAL);
                    }
                    Err(e) => {
                        state.greeter = None;
                        tracing::error!(error = %e, "could not connect to greeter supervisor");
                    }
                }
                TimeoutAction::Drop
            })
            .map_err(|e| io::Error::other(e.error))?;
        self.greeter = Some(GreeterHandle::new(token));
        Ok(())
    }

    fn watch_greeter(&mut self, stream: UnixStream, announce_foreground: bool) -> io::Result<()> {
        if self.switching.lock.enabled {
            // One bounded UI hint on the authenticated lease. Neither the
            // username nor the greeter's selection authorizes a resume.
            let user = self
                .switching
                .lock
                .owner
                .and_then(|id| self.switching.parked.get(&id))
                .map_or("", |login| login.username.as_str());
            let len = u8::try_from(user.len()).map_err(|_| io::ErrorKind::InvalidData)?;
            let mut hint = vec![len];
            hint.extend_from_slice(user.as_bytes());
            (&stream).write_all(&hint)?;
        }
        let token = self
            .loop_handle
            .insert_source(
                Generic::new(stream, Interest::READ, Mode::Level),
                move |_, stream, state| {
                    let Some(handle) = state.greeter.as_mut() else {
                        return Ok(PostAction::Remove);
                    };
                    if state.shutting_down || state.should_exit {
                        state.greeter = None;
                        return Ok(PostAction::Remove);
                    }
                    let recover = handle.recover_on_exit && state.session.is_none();
                    let (action, event) = handle
                        .reply
                        .dispatch(stream, state.session.is_some() || handle.recover_on_exit);
                    if let Some(event) = event {
                        emit(&event);
                        if matches!(event, Event::GreeterSpawned { .. }) {
                            if announce_foreground {
                                emit(&Event::ForegroundChanged {
                                    to: Foreground::Greeter,
                                });
                            }
                            let _ = state.greeter_swap.greeter_spawned();
                        }
                    }
                    if action == PostAction::Remove {
                        state.greeter = None;
                        if recover {
                            state.recover_greeter();
                        }
                    }
                    Ok(action)
                },
            )
            .map_err(|e| io::Error::other(e.error))?;
        self.greeter = Some(GreeterHandle::new(token));
        Ok(())
    }

    /// The seat never left the greeter. Preserve a live lease, or
    /// request one replacement without announcing another transition.
    pub(super) fn recover_greeter(&mut self) {
        if let Some(handle) = &mut self.greeter {
            handle.recover_on_exit = true;
            return;
        }
        if let Err(e) = self.spawn_greeter(false) {
            tracing::error!(error = %e, "could not request a greeter after failed login");
        } else if self.greeter.is_some() {
            self.greeter_swap = crate::swap_gate::GreeterSwapGate::new();
        }
    }

    pub(super) fn retire_greeter(&mut self) {
        if let Some(handle) = self.greeter.take()
            && let Some(event) = handle.release(&self.loop_handle)
        {
            emit(&event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use calloop::EventLoop;
    use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
    use std::io::Write;
    use std::os::unix::net::UnixListener;

    fn pair() -> (UnixStream, UnixStream) {
        let (lease, supervisor) = UnixStream::pair().unwrap();
        lease.set_nonblocking(true).unwrap();
        (lease, supervisor)
    }

    #[test]
    fn fragmented_pid_then_pre_auth_exit_removes_watch() {
        let (lease, mut supervisor) = pair();
        let mut reply = Reply::default();
        assert!(matches!(
            reply.dispatch(&lease, false),
            (PostAction::Continue, None)
        ));
        let pid = 4242_i32.to_le_bytes();
        supervisor.write_all(&pid[..1]).unwrap();
        assert!(matches!(
            reply.dispatch(&lease, false),
            (PostAction::Continue, None)
        ));
        supervisor.write_all(&pid[1..]).unwrap();
        drop(supervisor);
        assert!(matches!(
            reply.dispatch(&lease, false),
            (
                PostAction::Continue,
                Some(Event::GreeterSpawned { pid: 4242 })
            )
        ));
        assert!(matches!(
            reply.dispatch(&lease, false),
            (
                PostAction::Remove,
                Some(Event::GreeterDiedPreAuth { pid: 4242 })
            )
        ));
    }

    #[test]
    fn expected_post_auth_exit_removes_watch_without_pre_auth_event() {
        let (lease, mut supervisor) = pair();
        let mut reply = Reply::default();
        supervisor.write_all(&4242_i32.to_le_bytes()).unwrap();
        assert!(matches!(
            reply.dispatch(&lease, false),
            (
                PostAction::Continue,
                Some(Event::GreeterSpawned { pid: 4242 })
            )
        ));
        assert!(matches!(
            reply.dispatch(&lease, true),
            (PostAction::Continue, None)
        ));
        drop(supervisor);
        assert!(matches!(
            reply.dispatch(&lease, true),
            (PostAction::Remove, None)
        ));
    }

    #[test]
    fn malformed_or_truncated_pid_never_announces_a_greeter() {
        for bytes in [
            &[1_u8, 2][..],
            &0_i32.to_le_bytes(),
            &(-1_i32).to_le_bytes(),
        ] {
            let (lease, mut supervisor) = pair();
            supervisor.write_all(bytes).unwrap();
            drop(supervisor);
            let mut reply = Reply::default();
            if bytes.len() < 4 {
                assert!(matches!(
                    reply.dispatch(&lease, false),
                    (PostAction::Continue, None)
                ));
            }
            assert!(matches!(
                reply.dispatch(&lease, false),
                (PostAction::Remove, None)
            ));
        }
    }

    #[test]
    fn removing_source_releases_lease_even_before_pid_reply() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("greeter.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let lease = connect_supervisor(&path).unwrap();
        let flags = fcntl(&lease, FcntlArg::F_GETFL).unwrap();
        assert!(OFlag::from_bits_retain(flags).contains(OFlag::O_NONBLOCK));
        let flags = fcntl(&lease, FcntlArg::F_GETFD).unwrap();
        assert!(FdFlag::from_bits_retain(flags).contains(FdFlag::FD_CLOEXEC));
        let (mut supervisor, _) = listener.accept().unwrap();
        supervisor.set_nonblocking(true).unwrap();
        let event_loop = EventLoop::<()>::try_new().unwrap();
        let handle = event_loop.handle();
        let token = handle
            .insert_source(
                Generic::new(lease, Interest::READ, Mode::Level),
                |_, _, ()| Ok(PostAction::Continue),
            )
            .unwrap();
        assert_eq!(
            supervisor.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let greeter = GreeterHandle::new(token);
        assert!(greeter.release(&handle).is_none());
        assert_eq!(supervisor.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn retiring_announced_greeter_closes_its_lease_and_reports_its_pid() {
        let (lease, mut supervisor) = pair();
        supervisor.set_nonblocking(true).unwrap();
        let mut event_loop = EventLoop::<GreeterHandle>::try_new().unwrap();
        let handle = event_loop.handle();
        let token = handle
            .insert_source(
                Generic::new(lease, Interest::READ, Mode::Level),
                |_, stream, greeter| {
                    let (action, event) = greeter.reply.dispatch(stream, false);
                    assert!(matches!(event, Some(Event::GreeterSpawned { pid: 4242 })));
                    Ok(action)
                },
            )
            .unwrap();
        let mut greeter = GreeterHandle::new(token);
        supervisor.write_all(&4242_i32.to_le_bytes()).unwrap();
        event_loop.dispatch(Duration::ZERO, &mut greeter).unwrap();
        assert_eq!(
            supervisor.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(matches!(
            greeter.release(&handle),
            Some(Event::GreeterTerminated { pid: 4242 })
        ));
        assert_eq!(supervisor.read(&mut [0]).unwrap(), 0);
    }
}
