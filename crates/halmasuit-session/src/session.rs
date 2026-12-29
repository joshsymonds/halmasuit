//! The full one-handle PAM lifecycle (Epic R1 + Amendment A1) — the
//! §0.2 reason for being: ONE `pam_handle_t` spanning auth→session so
//! credential-passing modules (pam_mount/gnome-keyring/krb5) work.
//!
//! `run_session` keeps the SAME `pam_ffi::Pam` from `pam_start`
//! through `authenticate → acct_mgmt → get_user`. Only an eligible
//! passwd identity gets `AuthOk`. The worker then blocks reading
//! `StartSession` and validates it before `setcred(ESTABLISH) →
//! pam_putenv` (session registration only) `→ open_session →` (leader env
//! is `pam_getenvlist`, allowlist-filtered — NEVER the raw greeter
//! env) `→` (fork the non-setuid session leader, R7) `→ wait →
//! close_session → setcred(DELETE) →` (Drop) `pam_end`. The handle
//! owner NEVER `execve`s (R1); the only exec is in the forked
//! `spawn_session_leader` child.
//!
//! `#![forbid(unsafe_code)]` — composes the safe `pam_ffi`/
//! `session_leader`/`worker` APIs; the only unsafe (fork/pidfd/exec)
//! stays quarantined in `worker`.
//!
//! Real one-handle auth→session is proven by the flagship pam_mount
//! VM gate (epic headline) and the new PAM-env-survives gate —
//! `open_session`/`putenv`/`getenvlist` need host-ns root and Epic
//! R12 forbids PAM mocks, so this is NOT unit-testable here. This
//! module composes only already-tested+safe pieces; the lifecycle
//! ORDERING is asserted by construction + the VM gates.
#![forbid(unsafe_code)]

use halmasuit_session_ipc::{CompositorToBroker, SessionOutcome};
use thiserror::Error;

use crate::auth::{AuthError, ResolvedIdentity, run_auth_phase};
use crate::pam_ffi::{self, PamError};
use crate::responder::ChannelResponder;
use crate::session_leader::{self, SpecError};
use crate::transport::{SeqpacketChannel, TransportError};
use crate::worker::{WorkerOutcome, send_frame_with_fd, spawn_session_leader};

/// Failure of the full session lifecycle.
#[derive(Debug, Error)]
pub enum SessionError {
    #[error("PAM: {0}")]
    Pam(#[from] PamError),
    #[error("auth: {0}")]
    Auth(#[from] AuthError),
    #[error("session spec: {0}")]
    Spec(#[from] SpecError),
    #[error("channel: {0}")]
    Transport(#[from] TransportError),
    #[error("session leader: {0}")]
    Io(#[from] std::io::Error),
    /// The greeter cancelled after auth, before sending a session spec
    /// (`CompositorToBroker::Cancel`). Clean abort — the handle drops
    /// (`pam_end`); no session was opened.
    #[error("session cancelled by the greeter before StartSession")]
    Aborted,
    /// Where Amendment A1.1 requires a `StartSession`, the channel
    /// produced a different `CompositorToBroker` frame. Fail closed.
    #[error("protocol: expected StartSession after AuthOk, got a different frame")]
    UnexpectedFrame,
}

/// Recheck the passwd entry after waiting for StartSession. Reject
/// arguments that the worker cannot convert to C strings for execve.
fn validate_start(id: &ResolvedIdentity, cmd: &[String]) -> Result<(), SessionError> {
    if cmd.iter().any(|arg| arg.contains('\0')) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "interior NUL in session command",
        )
        .into());
    }
    session_leader::validate_launch(&id.username, id.uid, id.gid, cmd)?;
    Ok(())
}

/// Match the renderer's `session_env::entries`. The broker checks the
/// display pathname syntax only. The renderer authorizes the peer UID
/// and login on accept. The leader's broader allowlist applies only to
/// the environment read back from PAM.
fn registration_entry(key: &str, value: &str, shared_vt: bool) -> bool {
    match key {
        "WAYLAND_DISPLAY" => value
            .strip_prefix("/run/halmasuit/session-")
            .is_some_and(|id| {
                id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            }),
        "XDG_SESSION_TYPE" => value == "wayland",
        "XDG_SESSION_CLASS" => value == "user",
        // The outer compositor owns the physical VT for the lifetime of
        // every nested login. Never pass seat ownership through the relay.
        "XDG_SEAT" | "XDG_VTNR" if shared_vt => false,
        "XDG_SEAT" => value == "seat0",
        "XDG_VTNR" => !value.starts_with(['+', '0']) && matches!(value.parse::<u8>(), Ok(1..=63)),
        _ => false,
    }
}

/// Run the FULL one-handle lifecycle over `ch` (Epic R1 + Amendment A1).
///
/// The session program + environment are NOT parameters: they
/// arrive as a `CompositorToBroker::StartSession` frame read on `ch`
/// AFTER auth success (greetd sequencing). Identity is ALWAYS the
/// PAM-resolved one (R8), never a caller/compositor-asserted value.
///
/// Emits [`WorkerOutcome::AuthOk`] once auth and identity validation
/// succeed and the spec is awaited, [`WorkerOutcome::SessionOpened`]
/// once the session leader is running, and
/// [`WorkerOutcome::SessionEnded`] after teardown.
///
/// # Errors
///
/// [`SessionError`] for any step. On the error path the caller
/// (`spawn_session_worker`) reports [`WorkerOutcome::Failure`].
pub fn run_session(
    ch: &SeqpacketChannel,
    service: &str,
    username: &str,
) -> Result<(), SessionError> {
    let mut responder = ChannelResponder::new(ch);
    let mut ctx = pam_ffi::ConvCtx {
        responder: &mut responder,
    };
    // ONE handle for the whole lifecycle (R1). It is NEVER execve'd
    // (the only exec is the forked session leader); it drops LAST,
    // after close_session + setcred(DELETE), running pam_end.
    let mut pam = pam_ffi::Pam::start(service, username, &mut ctx)?;
    // Only the live broker has a local greeter and VT. Both values
    // come from its own unit, independent of the login name and relay.
    if let Ok(tty) = std::env::var("HALMASUIT_PAM_TTY") {
        pam.set_tty(&tty)?;
        if let Ok(greeter) = std::env::var("HALMASUIT_GREETER_NAME") {
            pam.set_ruser(&greeter)?;
        }
    }
    let id = run_auth_phase(&mut pam)?;

    // Amendment A1.1: report auth success, then BLOCK reading the
    // session spec from the SAME channel. The broker parent forwards
    // the greeter's StartSession down here (same relay path as a
    // ConvResponse). The spec is NOT known up front.
    ch.send(&WorkerOutcome::AuthOk {
        username: id.username.clone(),
        uid: id.uid,
        gid: id.gid,
    })?;
    let (cmd, env) = match ch.recv::<CompositorToBroker>()? {
        CompositorToBroker::StartSession { cmd, env } => (cmd, env),
        CompositorToBroker::Cancel => return Err(SessionError::Aborted),
        // BeginAuth / ConvResponse here is a protocol violation.
        _ => return Err(SessionError::UnexpectedFrame),
    };

    // The command first becomes available here. Establish credentials
    // on the same handle only after the entire spec passes validation.
    validate_start(&id, &cmd)?;
    pam.set_cred_established()?;
    let shared_vt = std::env::var("HALMASUIT_FAST_USER_SWITCHING").as_deref() == Ok("1");
    for (key, value) in env {
        if registration_entry(&key, &value, shared_vt) {
            pam.putenv(&format!("{key}={value}"))?;
        }
    }
    pam.open_session()?;

    // Amendment A1.3: the leader's env is `pam_getenvlist` — the
    // registration entries this process putenv'd UNION whatever
    // pam_env/pam_systemd/pam_mount added during setcred/open_session
    // — allowlist-filtered by `validate` (the mandatory R11 LD_*
    // defense). Passing the raw greeter env here would clobber the
    // module-added vars: the forbidden env analogue of a blind
    // initgroups.
    let pam_env = pam.getenvlist()?;
    let spec = session_leader::validate(&id.username, id.uid, id.gid, cmd, pam_env)?;
    // Amendment A9 (HANDOFF §0.13): the leader's supplementary groups
    // are `getgrouplist(PAM-resolved user, primary gid)` ONLY — derived
    // from the R8 identity, NEVER from this (broker) process's own
    // `getgroups()`. The broker carries privileged groups (e.g.
    // `shadow`); sourcing the leader's set from them is the
    // CVE-2021-41617 / sddm#1159 escalation class.
    let groups = session_leader::user_groups(&id.username, id.gid)?;

    // Fork-not-exec the privilege-dropped session leader (R7). The
    // handle owner (this process) does NOT exec — it waits. Forked
    // BEFORE SessionOpened so the leader pidfd exists and rides with
    // that frame (Amendment A5.6): SessionOpened semantically means
    // "leader running", and the compositor needs the pidfd to arm its
    // poll-only liveness backstop at the same moment it learns key 1.
    let handle = spawn_session_leader(&spec, &groups)?;

    // Amendment A5.6: hand the compositor a DUP of the leader pidfd via
    // SCM_RIGHTS alongside SessionOpened. The broker keeps the owning
    // fd and remains the SOLE reaper/signaller (R9); the compositor
    // treats its copy strictly poll-only (never waitid/reap/signal).
    // No raw leader pid is ever serialized into any frame (A5) — only
    // the fd crosses, kernel-dup'd.
    let announced = send_frame_with_fd(
        ch,
        &WorkerOutcome::SessionOpened {
            username: id.username.clone(),
            uid: id.uid,
            gid: id.gid,
        },
        Some(handle.pidfd()),
    );

    // Losing the broker cannot shorten the leader's PAM lifetime.
    // Always reap first, even if the pidfd could not be delivered.
    let status = handle.wait()?;
    announced?;

    // Earlier errors take this same path in Drop. Finish before the
    // terminal frame so the broker can still service PAM conversations.
    pam.finish_session()?;
    drop(pam);

    // Preserve the leader's crash-vs-clean distinction to the wire
    // (Amendment A5.2). `handle.wait()` blocked until termination, so
    // status is Exited/Signaled; `_` is unreachable-defensive.
    let outcome = match status {
        nix::sys::wait::WaitStatus::Exited(_, c) => SessionOutcome::Exited { code: c },
        nix::sys::wait::WaitStatus::Signaled(_, s, _) => {
            SessionOutcome::Signaled { signal: s as i32 }
        }
        _ => SessionOutcome::Exited { code: -1 },
    };
    ch.send(&WorkerOutcome::SessionEnded { outcome })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_checks_command_and_passwd_before_session_setup() {
        let id = ResolvedIdentity {
            username: "root".into(),
            uid: 1000,
            gid: 1000,
        };
        assert!(matches!(
            validate_start(&id, &[]),
            Err(SessionError::Spec(SpecError::EmptyCommand))
        ));
        assert!(matches!(
            validate_start(&id, &["niri".into()]),
            Err(SessionError::Spec(SpecError::RelativeCommand))
        ));
        assert!(matches!(
            validate_start(&id, &["/bin/true".into(), "a\0b".into()]),
            Err(SessionError::Io(e)) if e.kind() == std::io::ErrorKind::InvalidInput
        ));
        assert!(matches!(
            validate_start(&id, &["/bin/true".into()]),
            Err(SessionError::Spec(SpecError::PwentMismatch(_)))
        ));
    }

    #[test]
    fn concurrent_logins_cannot_claim_the_physical_seat_or_vt() {
        assert!(registration_entry("XDG_SESSION_TYPE", "wayland", true));
        assert!(!registration_entry("XDG_SEAT", "seat0", true));
        assert!(!registration_entry("XDG_VTNR", "1", true));
    }

    #[test]
    fn registration_accepts_compositor_entries() {
        for (key, value) in [
            (
                "WAYLAND_DISPLAY",
                "/run/halmasuit/session-0123456789abcdef0123456789abcdef",
            ),
            ("XDG_SESSION_TYPE", "wayland"),
            ("XDG_SESSION_CLASS", "user"),
            ("XDG_SEAT", "seat0"),
            ("XDG_VTNR", "1"),
            ("XDG_VTNR", "63"),
        ] {
            assert!(registration_entry(key, value, false), "{key}={value}");
        }
    }

    #[test]
    fn registration_requires_exact_session_display_path() {
        let id = "0123456789abcdef0123456789abcdef";
        let path = format!("/run/halmasuit/session-{id}");
        for invalid in [
            format!("session-{id}"),
            format!("/run/user/1000/session-{id}"),
            format!("/run/halmasuit/./session-{id}"),
            path[..path.len() - 1].to_owned(),
            format!("{path}0"),
            path.replace('a', "A"),
            path.replace('f', "g"),
            path.replace('0', "/"),
            format!("{path}\n"),
            format!("{path}\0"),
        ] {
            assert!(
                !registration_entry("WAYLAND_DISPLAY", &invalid, false),
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn registration_excludes_other_values_and_leader_environment() {
        for (key, value) in [
            ("WAYLAND_DISPLAY", "wayland-0"),
            ("WAYLAND_DISPLAY", "/run/halmasuit/wayland-0"),
            ("WAYLAND_DISPLAY", "/run/halmasuit/wayland-1"),
            ("XDG_SESSION_TYPE", "x11"),
            ("XDG_SESSION_CLASS", "greeter"),
            ("XDG_SEAT", "seat1"),
            ("XDG_VTNR", "0"),
            ("XDG_VTNR", "64"),
            ("XDG_VTNR", "+1"),
            ("XDG_VTNR", "01"),
            ("XDG_VTNR", "1\n"),
            ("XDG_SESSION_ID", "2"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("HOME", "/home/alice"),
            ("PATH", "/bin"),
            ("LANG", "C"),
            ("LC_ALL", "C"),
            ("OTHER", "value"),
        ] {
            assert!(!registration_entry(key, value, false), "{key}={value}");
        }
    }
}
