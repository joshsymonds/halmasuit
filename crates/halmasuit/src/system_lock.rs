//! The protected scene is the empty seat plus the supervised greeter.
//! An already parked login stays inaccessible while another user has
//! the seat. Only the freshly parked login has a scanout barrier to cross.
use std::time::{Duration, Instant};

use crate::{HalmasuitState, SessionState};

#[derive(Default)]
pub struct SystemLock {
    pub enabled: bool,
    pub sleeping: bool,
    inhibitor: Option<std::os::fd::OwnedFd>,
    pub owner: Option<usize>,
    retry_frame: Option<Instant>,
    retry_ui: Option<Instant>,
}

impl SystemLock {
    pub fn begin(&mut self, id: usize) {
        self.owner = Some(id);
        self.retry_frame = Some(Instant::now() + Duration::from_millis(250));
        self.retry_ui = None;
    }

    pub const fn pending(&self) -> bool {
        self.retry_frame.is_some()
    }

    pub const fn end(&mut self) {
        self.owner = None;
        self.retry_frame = None;
        self.retry_ui = None;
    }
}

impl HalmasuitState {
    /// One request per accept. No retained client fds or reads. CLI
    /// waits by querying the same endpoint, never by repeating a lock.
    pub(super) fn lock_control(&mut self, id: usize, uid: u32, request: bool) -> Option<u8> {
        if !self.switching.lock.enabled || self.shutting_down || self.should_exit {
            return None;
        }
        if let SessionState::Visible(active) = &self.session
            && active.admit(uid) == Some(id)
        {
            if !request {
                return Some(0);
            }
            self.park_login();
        }
        let login = self.switching.parked.get(&id)?;
        if login.admit(uid) != Some(id) {
            return None;
        }
        let lock = &self.switching.lock;
        #[cfg(feature = "seat-lab")]
        if lock.owner == Some(id) && self.switching.playback.capture_closing() {
            return Some(1);
        }
        Some(if lock.owner == Some(id) && lock.pending() {
            1
        } else {
            2
        })
    }

    pub(super) fn lock_retry(&self) -> Option<Instant> {
        let lock = &self.switching.lock;
        lock.owner?;
        if self.shutting_down || self.should_exit || self.drm_backend.is_none() {
            return None;
        }
        if lock.pending() {
            return lock.retry_frame;
        }
        if self.greeter.is_some() || self.session.is_some() || lock.sleeping {
            return None;
        }
        #[cfg(feature = "seat-lab")]
        if self.switching.playback.closing() {
            return None;
        }
        lock.retry_ui
    }

    /// Called once per dispatch. Static scenes also need a retry after
    /// transient KMS failure. Never credit a timeout or synthetic output.
    pub(super) fn advance_lock(&mut self) {
        if self.switching.lock.sleeping && !self.switching.lock.pending() {
            #[cfg(feature = "seat-lab")]
            if self.switching.playback.closing() {
                return;
            }
            self.switching.lock.inhibitor = None;
        }
        let Some(id) = self.switching.lock.owner else {
            return;
        };
        if self.shutting_down || self.should_exit {
            return;
        }
        let now = Instant::now();
        if let Some(deadline) = self.switching.lock.retry_frame {
            let Some(backend) = &mut self.drm_backend else {
                return;
            };
            if !backend.lock_presented() {
                if now >= deadline {
                    backend.retry_lock();
                    self.frame_pending = true;
                    self.switching.lock.retry_frame = Some(now + Duration::from_millis(250));
                }
                return;
            }
            #[cfg(feature = "seat-lab")]
            if self.switching.lock.sleeping && self.switching.playback.closing() {
                self.switching.lock.retry_frame = Some(now + Duration::from_millis(250));
                return;
            }
            self.switching.lock.retry_frame = None;
            if self.switching.lock.sleeping {
                self.switching.lock.inhibitor = None;
            }
            tracing::info!(
                login = id,
                outputs = self.outputs.len(),
                "system lock presented"
            );
        }
        if self.greeter.is_some() || self.session.is_some() || self.switching.lock.sleeping {
            return;
        }
        if self
            .switching
            .lock
            .retry_ui
            .is_some_and(|deadline| now < deadline)
        {
            return;
        }
        #[cfg(feature = "seat-lab")]
        if self.switching.playback.closing() {
            return;
        }
        self.switching.lock.retry_ui = Some(now + Duration::from_secs(2));
        if let Err(e) = self.spawn_greeter(false) {
            tracing::error!(error = %e, "cannot start lock greeter");
        }
    }
}

enum LoginEvent {
    Lock(u32),
    Inhibitor(std::os::fd::OwnedFd),
    Sleep(bool),
    WatchLost,
}

impl HalmasuitState {
    /// Cancel in-flight authentication and invalidate any media grant.
    /// An ordinary lock may keep audio. Physical absence never does.
    pub(super) fn leave_seat(&mut self) {
        #[cfg(feature = "seat-lab")]
        {
            self.retire_playback(true);
            self.switching.playback.resume = None;
            if let SessionState::Starting(login) = &self.session {
                self.switching.playback.interrupted = Some(login.connection);
            }
        }
        self.park_for_absence();
        let stale: Vec<_> = self
            .connections
            .iter()
            .filter_map(|(&id, cs)| (!cs.spawned).then_some(id))
            .collect();
        for id in stale {
            crate::remove_greeter(id, self);
        }
    }

    pub(super) fn watch_system_lock(&self) {
        if !self.switching.lock.enabled && !self.switching.fast_users {
            return;
        }
        let (tx, rx) = calloop::channel::channel();
        if let Err(e) = self.loop_handle.insert_source(rx, |event, (), state| {
            use calloop::channel::Event::{Closed, Msg};
            match event {
                Msg(LoginEvent::Lock(uid)) => {
                    if state.switching.lock.enabled
                        && let SessionState::Visible(login) = &state.session
                        && login.uid == uid
                    {
                        state.park_login();
                    }
                }
                Msg(LoginEvent::Inhibitor(fd)) => state.switching.lock.inhibitor = Some(fd),
                Msg(LoginEvent::Sleep(sleeping)) => {
                    state.switching.lock.sleeping = sleeping;
                    if sleeping {
                        state.leave_seat();
                    }
                }
                Msg(LoginEvent::WatchLost) => {
                    state.switching.lock.inhibitor = None;
                    state.leave_seat();
                }
                Closed => state.switching.lock.inhibitor = None,
            }
        }) {
            tracing::error!(error = %e, "cannot register logind lock channel");
            return;
        }
        let service = self.pam_service.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("login1-lock".into())
            .spawn(move || {
                loop {
                    match zbus::block_on(watch_login(&tx, &service)) {
                        Ok(()) => tracing::warn!("logind lock stream ended"),
                        Err(e) => tracing::warn!(error = %e, "logind lock watcher lost connection"),
                    }
                    // A disconnected bus cannot establish whether the seat was
                    // locked or suspended. Protect the visible login while
                    // reconnecting, including after a stream ends normally.
                    if tx.send(LoginEvent::WatchLost).is_err() {
                        break;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            })
        {
            tracing::error!(error = %e, "cannot start logind lock watcher");
        }
    }
}

const LOGIN: &str = "org.freedesktop.login1";
const SESSION: &str = "org.freedesktop.login1.Session";
const MANAGER: &str = "org.freedesktop.login1.Manager";

async fn inhibit(proxy: &zbus::Proxy<'_>, tx: &calloop::channel::Sender<LoginEvent>) {
    let fd: zbus::Result<zbus::OwnedFd> = proxy
        .call(
            "Inhibit",
            &("sleep", "halmasuit", "Present the protected scene", "delay"),
        )
        .await;
    match fd {
        Ok(fd) => {
            let _ = tx.send(LoginEvent::Inhibitor(fd.into()));
        }
        Err(e) => tracing::warn!(error = %e, "sleep delay inhibitor unavailable"),
    }
}

// Only the system bus owner of login1 may request locking. Resolve the
// signal's session on that connection. The broker reserves at most one
// Wayland login per UID through PAM teardown, even with fast switching.
async fn lock_user(
    conn: &zbus::Connection,
    path: zbus::ObjectPath<'_>,
    service: &str,
) -> zbus::Result<Option<u32>> {
    let session = zbus::Proxy::new(conn, LOGIN, path, SESSION).await?;
    if session.get_property::<String>("Service").await? != service
        || session.get_property::<String>("Type").await? != "wayland"
    {
        return Ok(None);
    }
    let (uid, _): (u32, zbus::OwnedObjectPath) = session.get_property("User").await?;
    Ok(Some(uid))
}

async fn watch_login(tx: &calloop::channel::Sender<LoginEvent>, service: &str) -> zbus::Result<()> {
    use zbus::export::futures_core::Stream as _;
    let conn = zbus::Connection::system().await?;
    let proxy = zbus::Proxy::new(&conn, LOGIN, "/org/freedesktop/login1", MANAGER).await?;
    let bus = zbus::fdo::DBusProxy::new(&conn).await?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(LOGIN)
        .path_namespace("/org/freedesktop/login1")
        .build()?;
    let mut stream = zbus::MessageStream::for_match_rule(rule, &conn, None).await?;
    inhibit(&proxy, tx).await;
    // A previous connection may have seen PrepareForSleep(true) but missed
    // the wake signal. The seat remains parked until fresh PAM succeeds.
    if tx.send(LoginEvent::Sleep(false)).is_err() {
        return Ok(());
    }
    while let Some(message) =
        std::future::poll_fn(|cx| std::pin::Pin::new(&mut stream).poll_next(cx)).await
    {
        let message = message?;
        let header = message.header();
        let (Some(interface), Some(member), Some(path)) =
            (header.interface(), header.member(), header.path())
        else {
            continue;
        };
        let event = (interface.as_str(), member.as_str());
        if !matches!(event, (SESSION, "Lock") | (MANAGER, "PrepareForSleep")) {
            continue;
        }
        let owner = bus.get_name_owner(LOGIN.try_into()?).await?;
        if header.sender().map(zbus::names::UniqueName::as_str) != Some(owner.as_str()) {
            continue;
        }
        if event.0 == SESSION {
            if let Ok(Some(uid)) = lock_user(&conn, path.clone(), service).await {
                let _ = tx.send(LoginEvent::Lock(uid));
            }
        } else if let Ok(sleeping) = message.body().deserialize::<bool>() {
            if tx.send(LoginEvent::Sleep(sleeping)).is_err() {
                break;
            }
            if !sleeping {
                inhibit(&proxy, tx).await;
            }
        }
    }
    Ok(())
}
