//! Each greetd episode reserves a new Wayland address before the broker
//! can launch a desktop. The address is public. Admission matches the
//! listener's episode and the peer's SO_PEERCRED UID to the starting or
//! visible login. An old connection cannot change episodes. A surviving
//! process with that UID can open a fresh connection on the next login.

use std::fs::{self, File, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use halmasuit_greetd::server::{PeerCredentials, peer_credentials};

use crate::{ActiveSession, ClientState, HalmasuitState, home_vt_from_env, session_env};

const RUNTIME_DIR: &str = "/run/halmasuit";
const REJECTION_LOG_INTERVAL: Duration = Duration::from_secs(60);

/// Scoped to one session listener so a public socket cannot flood the journal.
#[derive(Default)]
struct RejectionLog {
    last_logged: Option<Instant>,
    suppressed: u64,
}

impl RejectionLog {
    fn record(&mut self, now: Instant) -> Option<u64> {
        if self
            .last_logged
            .is_some_and(|last| now.saturating_duration_since(last) < REJECTION_LOG_INTERVAL)
        {
            self.suppressed = self.suppressed.saturating_add(1);
            return None;
        }
        self.last_logged = Some(now);
        Some(std::mem::take(&mut self.suppressed))
    }
}

fn fresh_name() -> io::Result<String> {
    let mut bytes = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(format!("session-{:032x}", u128::from_be_bytes(bytes)))
}

/// Arm cleanup only after bind succeeds. A name collision must never
/// unlink another listener, even on the error path.
struct BoundPath(PathBuf);

impl Drop for BoundPath {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_file(&self.0)
            && e.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(error = %e, path = ?self.0, "could not unlink session socket");
        }
    }
}

/// Owned by ConnState during authentication, then by ActiveSession
/// through the last frame. The calloop source owns the listening fd.
pub struct SessionEndpoint {
    path: BoundPath,
    pub wallpaper: Option<crate::wallpaper_feed::Listener>,
    handle: LoopHandle<'static, HalmasuitState>,
    token: RegistrationToken,
    controls: Vec<(RegistrationToken, BoundPath)>,
}

impl SessionEndpoint {
    pub fn bind(
        handle: &LoopHandle<'static, HalmasuitState>,
        connection: usize,
    ) -> io::Result<Self> {
        Self::bind_at(
            handle,
            connection,
            Path::new(RUNTIME_DIR).join(fresh_name()?),
        )
    }

    fn bind_at(
        handle: &LoopHandle<'static, HalmasuitState>,
        connection: usize,
        path: PathBuf,
    ) -> io::Result<Self> {
        let socket = UnixListener::bind(&path)?;
        let path = BoundPath(path);
        socket.set_nonblocking(true)?;
        fs::set_permissions(&path.0, Permissions::from_mode(0o666))?;
        let mut rejection_log = RejectionLog::default();
        let token = handle
            .insert_source(
                Generic::new(socket, Interest::READ, Mode::Level),
                move |_, listener, state| {
                    // One accept per turn, including rejected peers. Level
                    // readiness brings us back if the backlog is nonempty.
                    match listener.accept() {
                        Ok((stream, _)) => {
                            WaylandListener::Session(connection).accept_with_rejection_log(
                                stream,
                                state,
                                Some(&mut rejection_log),
                            );
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                        Err(e) => tracing::warn!(error = %e, "session socket accept failed"),
                    }
                    Ok(PostAction::Continue)
                },
            )
            .map_err(io::Error::other)?;
        let wallpaper = crate::wallpaper_feed::Listener::bind(&path.0, handle)
            .inspect_err(|error| tracing::warn!(%error,"login wallpaper feed disabled"))
            .ok();
        Ok(Self {
            wallpaper,
            path,
            handle: handle.clone(),
            token,
            controls: Vec::new(),
        })
    }

    /// Separate from the Wayland listener. A connect asks for precisely
    /// one switch. Never read user input, trust a PID or wait for a reply.
    pub fn enable_switch(&mut self, connection: usize) -> io::Result<()> {
        self.control("next", move |state, uid| {
            Some(u8::from(state.next_desktop(connection, uid)))
        })
    }

    pub fn enable_lock(&mut self, connection: usize) -> io::Result<()> {
        for (extension, request) in [("lock", true), ("status", false)] {
            self.control(extension, move |state, uid| {
                state.lock_control(connection, uid, request)
            })?;
        }
        Ok(())
    }

    fn control(
        &mut self,
        extension: &str,
        action: impl Fn(&mut HalmasuitState, u32) -> Option<u8> + 'static,
    ) -> io::Result<()> {
        let path = self.path.0.with_extension(extension);
        let socket = UnixListener::bind(&path)?;
        let path = BoundPath(path);
        socket.set_nonblocking(true)?;
        fs::set_permissions(&path.0, Permissions::from_mode(0o666))?;
        let token = self
            .handle
            .insert_source(
                Generic::new(socket, Interest::READ, Mode::Level),
                move |_, listener, state| {
                    if let Ok((mut stream, _)) = listener.accept()
                        && stream.set_nonblocking(true).is_ok()
                        && let Ok(peer) = peer_credentials(&stream)
                        && let Some(reply) = action(state, peer.uid)
                    {
                        let _ = stream.write(&[reply]);
                    }
                    Ok(PostAction::Continue)
                },
            )
            .map_err(io::Error::other)?;
        self.controls.push((token, path));
        Ok(())
    }

    pub fn session_env(&self) -> Vec<String> {
        session_env::entries(&self.path.0, session_env::session_vt(home_vt_from_env()))
    }
}

impl Drop for SessionEndpoint {
    fn drop(&mut self) {
        self.handle.remove(self.token);
        for (token, _) in self.controls.drain(..) {
            self.handle.remove(token);
        }
    }
}

#[derive(Clone, Copy)]
pub enum WaylandListener {
    Greeter,
    Session(usize),
}

impl WaylandListener {
    pub fn accept(self, stream: UnixStream, state: &mut HalmasuitState) {
        self.accept_with_rejection_log(stream, state, None);
    }

    fn accept_with_rejection_log(
        self,
        stream: UnixStream,
        state: &mut HalmasuitState,
        rejection_log: Option<&mut RejectionLog>,
    ) {
        let creds = match peer_credentials(&stream) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, "peer_credentials failed; dropping wayland connection");
                return;
            }
        };
        let Some(client) = self.admit(
            creds,
            state.in_initramfs,
            state.greeter_uid,
            state.session.as_ref(),
        ) else {
            let suppressed = rejection_log.map_or(Some(0), |log| log.record(Instant::now()));
            if let Some(suppressed) = suppressed {
                tracing::warn!(
                    peer_uid = creds.uid,
                    suppressed,
                    "rejected unauthorised wayland connection"
                );
            }
            return;
        };
        match state.display_handle.insert_client(stream, Arc::new(client)) {
            Ok(_) => tracing::debug!("new wl_client accepted"),
            Err(e) => tracing::error!(error = %e, "insert_client failed"),
        }
    }

    pub fn admit(
        self,
        creds: PeerCredentials,
        in_initramfs: bool,
        greeter_uid: u32,
        session: Option<&ActiveSession>,
    ) -> Option<ClientState> {
        // Even if both roles have the same uid, wayland-0 can never
        // produce a session frame or end a session.
        let login = match self {
            Self::Greeter if creds.uid == greeter_uid => None,
            Self::Session(id) if !in_initramfs && session?.admit(creds.uid) == Some(id) => session,
            _ => return None,
        };
        Some(ClientState::accepted(
            creds.uid,
            creds.pid,
            in_initramfs,
            login,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use calloop::EventLoop;

    #[test]
    fn session_rejection_log_is_bounded_and_reports_suppression() {
        let start = Instant::now();
        let before_interval =
            start + REJECTION_LOG_INTERVAL.saturating_sub(Duration::from_nanos(1));
        let mut log = RejectionLog::default();
        assert_eq!(log.record(start), Some(0));
        for _ in 0..100_000 {
            assert_eq!(log.record(before_interval), None);
        }
        assert_eq!(log.record(start + REJECTION_LOG_INTERVAL), Some(100_000));
        assert_eq!(log.record(start + REJECTION_LOG_INTERVAL), None);
        assert_eq!(log.record(start + REJECTION_LOG_INTERVAL * 2), Some(1));
        assert_eq!(RejectionLog::default().record(start), Some(0));
    }

    #[test]
    fn fresh_login_name_has_the_broker_wire_format() {
        let name = fresh_name().unwrap();
        let suffix = name.strip_prefix("session-").unwrap();
        assert_eq!(suffix.len(), 32);
        assert!(
            suffix
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        );
        assert_ne!(name, fresh_name().unwrap());
    }

    #[test]
    fn failed_launch_and_logout_retire_the_matching_listener() {
        let dir = tempfile::tempdir().unwrap();
        let event_loop = EventLoop::try_new().unwrap();
        let handle = event_loop.handle();
        let spawn = crate::SpawnRequest {
            username: "alice".into(),
            uid: 1001,
            gid: 1001,
            cmd: vec!["/bin/desktop".into()],
            env: Vec::new(),
        };
        let mut slot = crate::SessionState::Greeter;
        let first = dir.path().join(fresh_name().unwrap());
        let endpoint = SessionEndpoint::bind_at(&handle, 1, first.clone()).unwrap();
        let first_token = endpoint.token;
        crate::record_session_started(1, &spawn, Some(endpoint), &mut slot);
        assert!(first.exists());
        assert!(slot.discard_pending(1));
        assert!(!first.exists());
        assert!(matches!(
            handle.update(&first_token),
            Err(calloop::Error::InvalidToken)
        ));

        let second = dir.path().join(fresh_name().unwrap());
        let mut endpoint = SessionEndpoint::bind_at(&handle, 2, second.clone()).unwrap();
        let wallpaper = second.with_extension("wallpaper");
        UnixStream::connect(&wallpaper).expect("login wallpaper feed must be reachable");
        let control = second.with_extension("next");
        assert!(!control.exists());
        endpoint.enable_switch(2).unwrap();
        let switch_token = endpoint.controls[0].0;
        endpoint.enable_lock(2).unwrap();
        for name in ["lock", "status"] {
            assert!(UnixStream::connect(second.with_extension(name)).is_ok());
        }
        assert!(UnixStream::connect(&control).is_ok());
        let second_token = endpoint.token;
        crate::record_session_started(2, &spawn, Some(endpoint), &mut slot);
        assert!(!slot.discard_pending(1));
        assert!(slot.take_gate_for(1).is_none());
        assert!(UnixStream::connect(&second).is_ok());
        let active = slot.as_mut().unwrap();
        active.swap.session_opened();
        active.swap.session_first_frame();
        let mut ended = slot.take_gate_for(2).unwrap();
        assert!(!second.exists());
        assert!(!second.with_extension("lock").exists());
        assert!(!second.with_extension("status").exists());
        assert!(!wallpaper.exists());
        assert!(!control.exists());
        assert!(matches!(
            handle.update(&switch_token),
            Err(calloop::Error::InvalidToken)
        ));
        assert!(matches!(
            handle.update(&second_token),
            Err(calloop::Error::InvalidToken)
        ));
        assert_eq!(
            ended.session_client_gone(),
            crate::swap_gate::SwapAction::Revert
        );
    }

    #[test]
    fn dropping_an_episode_removes_only_its_own_listener() {
        let dir = tempfile::tempdir().unwrap();
        let event_loop = EventLoop::try_new().unwrap();
        let handle = event_loop.handle();
        let path = dir.path().join(fresh_name().unwrap());
        let endpoint = SessionEndpoint::bind_at(&handle, 1, path.clone()).unwrap();
        let token = endpoint.token;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o666
        );
        assert!(
            endpoint
                .session_env()
                .contains(&format!("WAYLAND_DISPLAY={}", path.display()))
        );
        assert!(SessionEndpoint::bind_at(&handle, 2, path.clone()).is_err());
        let _client = UnixStream::connect(&path).unwrap();
        let next = dir.path().join(fresh_name().unwrap());
        let _other = SessionEndpoint::bind_at(&handle, 2, next.clone()).unwrap();
        drop(endpoint);
        assert!(!path.exists());
        assert!(matches!(
            handle.update(&token),
            Err(calloop::Error::InvalidToken)
        ));
        assert!(UnixStream::connect(next).is_ok());
    }
}
