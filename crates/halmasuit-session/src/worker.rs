//! The ephemeral, SIGKILL-able, `setrlimit`-bounded PRIVILEGED auth
//! fork (Epic #1 R4) — unsafe surface #2 (fork/pidfd/_exit).
//!
//! `spawn_auth_worker` `fork()`s a disposable child that runs the
//! blocking `run_pam_auth` over the SEQPACKET socketpair and reports a
//! [`WorkerOutcome`]; the parent holds a [`WorkerHandle { pid, pidfd
//! }`] and can SIGKILL it at ANY time — **SIGKILL directly, no SIGTERM
//! grace** (R4: the child is blocked in libpam, has no session to wind
//! down; SIGKILL is deterministic and stronger credential hygiene).
//! The blocking libpam call thus lives ONLY in a disposable child,
//! never on a long-lived thread (the C1 cure).
//!
//! No module `#![forbid(unsafe_code)]` (fork/pidfd need it); every
//! unsafe block carries `#[expect(unsafe_code, reason = "…")]`, the
//! same quarantine idiom as `pam_ffi`. Pidfd is the project's raw
//! `libc::syscall(SYS_pidfd_*)` idiom (mirrors `halmasuit/src/main.rs`;
//! memory `project-pidfd-over-raw-kill`): signal via pidfd, never
//! `kill(pid)` (pid-reuse race); `ESRCH` ⇒ already-exited ⇒ benign.

use std::ffi::{CStr, CString};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::sync::OnceLock;

use halmasuit_session_ipc::{SessionOutcome, encode, try_decode};
use nix::fcntl::{FcntlArg, FdFlag, fcntl};
use nix::sys::resource::{Resource::RLIMIT_CPU, getrlimit, setrlimit};
use nix::sys::socket::{ControlMessage, ControlMessageOwned, MsgFlags, recvmsg, sendmsg};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::auth::run_pam_auth;
use crate::transport::{SeqpacketChannel, TransportError};

/// What the disposable auth child reports to the broker parent, sent
/// over the SEQPACKET channel after `run_pam_auth` returns.
///
/// `{username,uid,gid}` stays ONE atomic unit (Epic R8) — PAM-resolved
/// in the child; the parent never re-derives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum WorkerOutcome {
    /// Wire tag `worker_success` — DELIBERATELY disjoint from every
    /// `BrokerToCompositor` tag (`conv_prompt`/`success`/`failure`) so
    /// the parent demuxes the one channel (conv frames + this terminal
    /// message) with no ambiguity. See [`ParentMessage`].
    #[serde(rename = "worker_success")]
    Success {
        username: String,
        uid: u32,
        gid: u32,
    },
    /// Wire tag `worker_failure` — see [`WorkerOutcome::Success`].
    #[serde(rename = "worker_failure")]
    Failure { reason: String },
    /// Amendment A1.1: auth + `setcred(ESTABLISH)` succeeded; the
    /// handle owner is now BLOCKING for a `CompositorToBroker::
    /// StartSession` frame on the same channel (greetd sequencing: the
    /// spec is read after auth success and before `pam_open_session`).
    /// `{username,uid,gid}` is the PAM-resolved identity (Epic R8) —
    /// it lets the greeter present a session picker for that user.
    /// Wire tag `worker_auth_ok` — disjoint from every conv /
    /// session-phase / `CompositorToBroker` tag.
    #[serde(rename = "worker_auth_ok")]
    AuthOk {
        username: String,
        uid: u32,
        gid: u32,
    },
    /// Session phase (Epic R1): `pam_open_session` succeeded and the
    /// session leader is running. Wire tag `worker_session_opened` —
    /// disjoint from conv frames and the auth-phase tags.
    #[serde(rename = "worker_session_opened")]
    SessionOpened {
        username: String,
        uid: u32,
        gid: u32,
    },
    /// Session phase (Epic R1): the session leader exited and
    /// `pam_close_session` ran. `outcome` preserves the leader's
    /// `WaitStatus` crash-vs-clean distinction (Amendment A5.2 — GDM
    /// `SESSION_EXITED`/`SESSION_DIED`; NOT collapsed to a bare code)
    /// so the broker can relay a faithful
    /// `BrokerToCompositor::SessionEnded`. Wire tag
    /// `worker_session_ended`.
    #[serde(rename = "worker_session_ended")]
    SessionEnded { outcome: SessionOutcome },
}

/// One datagram read by the broker parent from the worker channel.
///
/// The parent multiplexes the PAM conversation
/// (`BrokerToCompositor::ConvPrompt`, wire tag `conv_prompt`) and the
/// single terminal [`WorkerOutcome`] (`worker_success`/
/// `worker_failure`) over ONE SEQPACKET. `#[serde(untagged)]` is sound
/// here ONLY because those tag namespaces are disjoint (pinned by the
/// `worker_outcome_wire_tags_are_disjoint_from_conv_frames` test): a
/// `conv_prompt` datagram fails `WorkerOutcome` and decodes as `Conv`;
/// a `worker_*` datagram fails `BrokerToCompositor` and decodes as
/// `Outcome`. No datagram can decode as the wrong variant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ParentMessage {
    Conv(halmasuit_session_ipc::BrokerToCompositor),
    Outcome(WorkerOutcome),
}

/// Handle to a live ephemeral auth child.
///
/// SIGKILL via pidfd (race-free wrt pid reuse — memory
/// `project-pidfd-over-raw-kill`); there is deliberately NO SIGTERM
/// path (Epic R4: SIGKILL direct, no grace).
#[derive(Debug)]
pub struct WorkerHandle {
    pub pid: u32,
    pidfd: OwnedFd,
}

impl WorkerHandle {
    /// SIGKILL the child immediately — no SIGTERM, no grace (R4).
    ///
    /// # Errors
    ///
    /// Any errno from `pidfd_send_signal(2)` EXCEPT `ESRCH`
    /// (already-exited / already-reaped ⇒ benign ⇒ `Ok(())`).
    pub fn kill(&self) -> io::Result<()> {
        match pidfd_send_signal(&self.pidfd, libc::SIGKILL) {
            Ok(()) => Ok(()),
            Err(e) if e.raw_os_error() == Some(libc::ESRCH) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Block until the child terminates; reap it.
    ///
    /// The broker is the SOLE reaper of the session leader (Epic
    /// R9 / Amendments A4, A5): the compositor is never the leader's
    /// parent and never `waitid`/reaps/signals it (its SCM_RIGHTS pidfd
    /// is poll-only). This is that broker-local reap, driven by the
    /// session lifecycle (and the worker's own tests/teardown).
    ///
    /// # Errors
    ///
    /// Any errno from `waitpid(2)`.
    pub fn wait(&self) -> io::Result<nix::sys::wait::WaitStatus> {
        let pid = nix::unistd::Pid::from_raw(
            i32::try_from(self.pid).map_err(|_| io::Error::other("pid out of range"))?,
        );
        nix::sys::wait::waitpid(pid, None).map_err(io::Error::from)
    }

    /// Borrow the child's pidfd for Amendment-A5.6 SCM_RIGHTS transfer
    /// to the compositor (poll-only leader-liveness backstop). Borrowed,
    /// not consumed: the broker keeps the owning fd (it remains the
    /// sole reaper/signaller — R9; the kernel DUPs an independent copy
    /// into the peer, which treats it poll-only).
    #[must_use]
    pub fn pidfd(&self) -> BorrowedFd<'_> {
        self.pidfd.as_fd()
    }
}

// pidfd helpers — the project's raw-syscall idiom (mirrors
// `halmasuit/src/main.rs`; memory `project-pidfd-over-raw-kill`). No
// nix feature needed; libc is already a dep.
fn pidfd_open_for(pid: u32) -> io::Result<OwnedFd> {
    let pid_signed = i32::try_from(pid)
        .map_err(|_| io::Error::other(format!("pid {pid} does not fit in i32")))?;
    // SAFETY: pidfd_open(2) is a numeric syscall with no pointer
    // arguments; returns a non-negative fd or -1 with errno set. The
    // OwnedFd is built only on success.
    #[expect(unsafe_code, reason = "raw pidfd_open syscall via libc")]
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, libc::pid_t::from(pid_signed), 0_u32) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let raw_fd = i32::try_from(raw)
        .map_err(|_| io::Error::other(format!("pidfd_open returned out-of-range fd {raw}")))?;
    // SAFETY: a fresh kernel fd from the successful syscall above;
    // nothing else holds it.
    #[expect(unsafe_code, reason = "wrap fresh pidfd into OwnedFd")]
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    Ok(fd)
}

fn pidfd_send_signal(pidfd: &OwnedFd, sig: i32) -> io::Result<()> {
    // SAFETY: pidfd_send_signal(2) reads the fd numerically and a NULL
    // siginfo pointer (kernel synthesizes it); flags=0.
    #[expect(unsafe_code, reason = "raw pidfd_send_signal syscall via libc")]
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            sig,
            std::ptr::null::<libc::siginfo_t>(),
            0_u32,
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// RLIMIT_CPU soft bound (seconds) applied in the disposable child before
/// it runs PAM. SIGXCPU terminates a CPU-spinning wedged module at
/// this bound. AS/NPROC stay unchanged because pam_unix forks
/// `unix_chkpwd` and libpam allocates. The parent can also SIGKILL
/// the single active worker at any time
/// (HANDOFF §0.4: failure cost stays delegated to the PAM stack).
const RLIMIT_CPU_SECS: libc::rlim_t = 30;

// Set only in the worker after fork. The broker and direct callers of
// spawn_session_leader never see another process's saved limit.
static ORIGINAL_CPU_SOFT: OnceLock<libc::rlim_t> = OnceLock::new();

fn clear_signal_mask() -> nix::Result<()> {
    use nix::sys::signal::{SigSet, SigmaskHow, sigprocmask};
    sigprocmask(SigmaskHow::SIG_SETMASK, Some(&SigSet::empty()), None)
}

fn bound_worker_cpu() -> nix::Result<()> {
    use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};

    // Ensure SIGXCPU is fatal even if inherited ignored or blocked.
    let default = SigAction::new(SigHandler::SigDfl, SaFlags::empty(), SigSet::empty());
    // SAFETY: restore the kernel default in the single-threaded worker.
    #[expect(
        unsafe_code,
        reason = "reset SIGXCPU before applying the worker soft limit"
    )]
    unsafe {
        sigaction(Signal::SIGXCPU, &default)?;
    }
    clear_signal_mask()?;
    let (soft, hard) = getrlimit(RLIMIT_CPU)?;
    ORIGINAL_CPU_SOFT
        .set(soft)
        .map_err(|_| nix::errno::Errno::EINVAL)?;
    // Restoring a lowered hard limit would require CAP_SYS_RESOURCE.
    setrlimit(RLIMIT_CPU, soft.min(RLIMIT_CPU_SECS), hard)
}

fn child_exit(code: i32) -> ! {
    // SAFETY: _exit is async-signal-safe and skips parent atexit/Drop.
    #[expect(unsafe_code, reason = "terminate the forked child without unwinding")]
    unsafe {
        libc::_exit(code)
    }
}

/// Accept ONE connection on the systemd-passed `SOCK_SEQPACKET`
/// listening fd (Epic R6 socket activation) and wrap it as a
/// [`SeqpacketChannel`].
///
/// `listener_fd` is the inherited activation fd
/// (`SD_LISTEN_FDS_START`); systemd already did `socket`/`bind`/
/// `listen`, so this only `accept4(2)`s. The accepted fd is adopted
/// into an `OwnedFd` here — the single `unsafe` socket activation
/// needs — kept in this already-quarantined module so the binary
/// stays `#![forbid(unsafe_code)]`.
///
/// # Errors
///
/// Any errno from `accept4(2)`.
pub fn accept_seqpacket(listener_fd: std::os::fd::RawFd) -> io::Result<SeqpacketChannel> {
    use nix::sys::socket::{SockFlag, accept4};
    let accepted = accept4(listener_fd, SockFlag::SOCK_CLOEXEC).map_err(io::Error::from)?;
    // SAFETY: `accepted` is a fresh fd just returned by accept4(2);
    // nothing else owns it. Adopting it into OwnedFd gives it RAII
    // close — the same idiom as the pidfd adoption above.
    #[expect(
        unsafe_code,
        reason = "adopt the fresh accept4(2) fd into OwnedFd (RAII close); \
                  nothing else holds it. Quarantined here so the bin and \
                  transport stay #![forbid(unsafe_code)]."
    )]
    let owned = unsafe { OwnedFd::from_raw_fd(accepted) };
    Ok(SeqpacketChannel::new(owned))
}

/// Adopt a raw, already-open fd into an `OwnedFd` (Epic R6).
///
/// The fd is the systemd activation LISTEN_FDS socket, adopted so it
/// can be a calloop `Generic` source. Dropping it at process exit
/// closes only our copy (Amendment A2.2 — systemd keeps its own and
/// re-activates). The only `unsafe` socket activation needs;
/// quarantined here so the bin / `broker` event loop stay
/// `#![forbid(unsafe_code)]`.
///
/// # Panics
/// Stops broker startup if the listener cannot be marked close-on-exec.
pub fn own_raw_fd(fd: std::os::fd::RawFd) -> OwnedFd {
    // SAFETY: `fd` is a valid open fd owned by this process (handed by
    // systemd via LISTEN_FDS, validated by the caller's LISTEN_PID
    // check). We take sole ownership for RAII close; systemd retains
    // its independent copy. Same idiom as `accept_seqpacket`.
    #[expect(
        unsafe_code,
        reason = "adopt the systemd activation listener fd into OwnedFd \
                  (RAII); PID1 keeps its own copy. Quarantined so the \
                  bin/broker stay #![forbid(unsafe_code)]."
    )]
    let listener = unsafe { OwnedFd::from_raw_fd(fd) };
    // Systemd passes this fd through exec. Stop startup if we cannot
    // prevent it from passing through subsequent PAM helper execs.
    fcntl(&listener, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))
        .expect("set FD_CLOEXEC on the activation listener");
    listener
}

/// Amendment A5.6 — send one framed message with an OPTIONAL single
/// `SCM_RIGHTS` fd attached (the leader pidfd). The kernel DUPs the fd
/// into the peer; `fd` is borrowed, the caller keeps its own copy.
///
/// Lives here (not `transport.rs`) so `transport.rs` stays
/// `#![forbid(unsafe_code)]` — the matching receive needs an
/// `OwnedFd::from_raw_fd` adoption that only the quarantine modules may
/// carry. `sendmsg` itself is `nix`-safe; co-located with `recv` for
/// cohesion.
///
/// # Errors
/// [`TransportError::Codec`] on encode overflow; [`TransportError::Io`]
/// on `sendmsg`; [`TransportError::Malformed`] on a short write.
pub fn send_frame_with_fd<M: Serialize>(
    chan: &SeqpacketChannel,
    msg: &M,
    fd: Option<BorrowedFd<'_>>,
) -> Result<(), TransportError> {
    let bytes = Zeroizing::new(encode(msg)?);
    let iov = [io::IoSlice::new(&bytes)];
    let raw = [fd.map_or(-1, |f| f.as_raw_fd())];
    let cmsgs: &[ControlMessage] = if fd.is_some() {
        &[ControlMessage::ScmRights(&raw)]
    } else {
        &[]
    };
    let n = sendmsg::<()>(
        chan.as_fd().as_raw_fd(),
        &iov,
        cmsgs,
        MsgFlags::empty(),
        None,
    )
    .map_err(TransportError::Io)?;
    if n == bytes.len() {
        Ok(())
    } else {
        Err(TransportError::Malformed)
    }
}

/// Amendment A5.6 — receive one framed message plus any ONE
/// `SCM_RIGHTS` fd the peer attached. The fd is a fresh [`OwnedFd`]
/// (kernel-dup'd into this process); `None` if none was attached.
///
/// Fail-closed: received fds are adopted into `OwnedFd` BEFORE any
/// fallible decode so no error path leaks a privilege-crossing kernel
/// fd; >1 attached fd (a protocol the broker never speaks) closes them
/// all and errors. Quarantined here for the one `from_raw_fd`.
///
/// # Errors
/// [`TransportError::Closed`] on peer hangup; [`TransportError::Codec`]
/// on a bad/oversized body; [`TransportError::Malformed`] if the
/// datagram is not exactly one message or carried >1 fd;
/// [`TransportError::Io`] on `recvmsg`.
pub fn recv_frame_with_fd<T: serde::de::DeserializeOwned>(
    chan: &SeqpacketChannel,
) -> Result<(T, Option<OwnedFd>), TransportError> {
    // Reuse the channel's one-time scratch (single-owner per A6/A8) —
    // no ~1 MiB alloc+memset per SCM_RIGHTS datagram on the relay loop.
    let mut buf = chan.recv_scratch();
    let mut iov = [io::IoSliceMut::new(&mut buf)];
    let mut cmsg = nix::cmsg_space!(RawFd);
    let r = recvmsg::<()>(
        chan.as_fd().as_raw_fd(),
        &mut iov,
        Some(&mut cmsg),
        MsgFlags::MSG_CMSG_CLOEXEC,
    )
    .map_err(TransportError::Io)?;
    let n = r.bytes;
    let fd = received_fd(&r);
    let frame = &mut buf[..n];
    let result = fd.and_then(|fd| {
        if n == 0 {
            return Err(TransportError::Closed);
        }
        match try_decode::<T>(frame)? {
            Some((msg, consumed)) if consumed == n => Ok((msg, fd)),
            _ => Err(TransportError::Malformed),
        }
    });
    // Wipe only the bytes filled by recvmsg, including on ancillary or
    // codec errors. Keep the channel's scratch allocation and length.
    frame.zeroize();
    result
}

fn received_fd(
    r: &nix::sys::socket::RecvMsg<'_, '_, ()>,
) -> Result<Option<OwnedFd>, TransportError> {
    // Adopt every received fd before the caller decodes the frame.
    let mut fds: Vec<OwnedFd> = Vec::new();
    for c in r.cmsgs().map_err(TransportError::Io)? {
        if let ControlMessageOwned::ScmRights(raws) = c {
            for raw in raws {
                // SAFETY: `raw` was just produced by recvmsg(SCM_RIGHTS)
                // in THIS process; nothing else owns it. Sole ownership
                // → closed on drop on every path (no leak).
                #[expect(
                    unsafe_code,
                    reason = "adopt a kernel-fresh SCM_RIGHTS fd into \
                              OwnedFd so it is closed on every error \
                              path (no privilege-crossing-fd leak); \
                              quarantined so transport.rs stays \
                              #![forbid(unsafe_code)]"
                )]
                fds.push(unsafe { OwnedFd::from_raw_fd(raw) });
            }
        }
    }
    if fds.len() > 1 {
        // Extra fds drop (close) here. Fail closed.
        return Err(TransportError::Malformed);
    }
    Ok(fds.into_iter().next())
}

/// A NON-owning `AsFd` over a raw fd.
///
/// Registers an fd the caller still owns as a calloop readiness source
/// WITHOUT a `dup` (Amendment A8.3: no `dup`/`Rc`/`Arc` of the
/// privilege-crossing worker fd — the sole `OwnedFd` stays in the slot
/// / the greeter channel in `Active`). Has NO `Drop`: it closes
/// nothing; calloop only ever calls `as_fd()`
/// (register/reregister/unregister).
///
/// SOUNDNESS (Amendment A8.2): the calloop source built over this MUST
/// be removed before the owning `OwnedFd` is dropped. `broker.rs`
/// guarantees that — `BrokerLoop::drop_active` removes both source
/// tokens *before* the slot reap/cancel (or `AuthSlot::create`'s
/// evict) closes the worker fd, and before `Active` drops the greeter
/// channel. Quarantined here so `broker.rs`/the bin stay
/// `#![forbid(unsafe_code)]`.
pub struct BorrowedSourceFd(std::os::fd::RawFd);

impl BorrowedSourceFd {
    #[must_use]
    pub const fn new(fd: std::os::fd::RawFd) -> Self {
        Self(fd)
    }
}

impl std::os::fd::AsFd for BorrowedSourceFd {
    #[expect(
        unsafe_code,
        reason = "A8.3: hand calloop a NON-owning AsFd so the Generic \
                  source neither owns nor closes the privilege-crossing \
                  worker fd (no dup). A8.2 keeps the borrow live: the \
                  source token is removed before the owning OwnedFd is \
                  closed (broker.rs drop_active). Quarantined so \
                  broker.rs/bin stay #![forbid(unsafe_code)]."
    )]
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        // SAFETY: see the #[expect] reason — the fd outlives this
        // borrow because the calloop source is removed before the
        // owning OwnedFd is dropped (A8.2 teardown ordering).
        unsafe { std::os::fd::BorrowedFd::borrow_raw(self.0) }
    }
}

/// Fork a disposable child running `child_main` on its SEQPACKET end;
/// return the parent's handle + channel end. The generic seam lets the
/// worker's own tests exercise fork/kill/reap with a non-PAM payload
/// (process-supervision testing is NOT a PAM mock — Epic R12 intact).
///
/// # Errors
///
/// Any errno from `socketpair`/`fork`/`pidfd_open`.
pub(crate) fn spawn_worker<F>(child_main: F) -> io::Result<(WorkerHandle, SeqpacketChannel)>
where
    F: FnOnce(SeqpacketChannel),
{
    use nix::sys::socket::{AddressFamily, SockFlag, SockType, socketpair};

    let (parent_fd, child_fd) = socketpair(
        AddressFamily::Unix,
        SockType::SeqPacket,
        None,
        SockFlag::SOCK_CLOEXEC,
    )
    .map_err(io::Error::from)?;

    // SAFETY: fork(2). The child path is straight-line — drop the
    // parent fd, reset the signal mask, setrlimit, run child_main on
    // its socket end, then _exit; it never returns into Rust unwinding
    // or the test harness. The parent records the pid and opens a
    // pidfd before returning (R9 ordering: pid known before any reap).
    #[expect(unsafe_code, reason = "fork(2) for the ephemeral auth child (Epic R4)")]
    let fork = unsafe { nix::unistd::fork() }.map_err(io::Error::from)?;

    match fork {
        nix::unistd::ForkResult::Child => {
            drop(parent_fd);
            if bound_worker_cpu().is_err() {
                child_exit(88);
            }
            let chan = SeqpacketChannel::new(child_fd);
            let code = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                child_main(chan);
            })) {
                Ok(()) => 0,
                Err(_) => 101,
            };
            child_exit(code)
        }
        nix::unistd::ForkResult::Parent { child } => {
            drop(child_fd);
            let pid = u32::try_from(child.as_raw())
                .map_err(|_| io::Error::other("child pid out of range"))?;
            let pidfd = pidfd_open_for(pid)?;
            Ok((
                WorkerHandle { pid, pidfd },
                SeqpacketChannel::new(parent_fd),
            ))
        }
    }
}

/// Spawn the ephemeral privileged auth child running `run_pam_auth`
/// over the returned channel.
///
/// The parent relays the PAM conversation (greeter ↔ child) on that
/// channel and finally reads a [`WorkerOutcome`]. The child is
/// SIGKILL-able at any time via the returned [`WorkerHandle`] (Epic
/// R4). Real libpam through this fork is asserted by the real-PAM VM
/// gate — never a mock (Epic R12).
///
/// # Errors
///
/// Any errno from the underlying `spawn_worker`.
pub fn spawn_auth_worker(
    service: &str,
    username: &str,
) -> io::Result<(WorkerHandle, SeqpacketChannel)> {
    let service = service.to_owned();
    let username = username.to_owned();
    spawn_worker(move |chan| {
        let outcome = match run_pam_auth(&chan, &service, &username) {
            Ok(id) => WorkerOutcome::Success {
                username: id.username,
                uid: id.uid,
                gid: id.gid,
            },
            Err(e) => WorkerOutcome::Failure {
                reason: e.to_string(),
            },
        };
        let _ = chan.send(&outcome);
    })
}

/// Spawn the broker worker running the FULL one-handle lifecycle.
///
/// (Epic R1 + Amendment A1): `crate::session::run_session` in the
/// disposable fork — auth → emit `AuthOk` → wait for `StartSession` →
/// validate identity and command → setcred(ESTABLISH) → `pam_putenv`
/// registration fields → open_session → fork the session leader
/// → wait → close_session → setcred(DELETE) → pam_end. The session
/// program/env are NOT parameters (Amendment A1.1: read post-auth
/// from the channel). Distinct from [`spawn_auth_worker`] (auth-only;
/// the existing `run-pam-auth` gate keeps using that). On any error
/// the child reports [`WorkerOutcome::Failure`]; success emits
/// `AuthOk` → `SessionOpened` → `SessionEnded`. Real one-handle
/// auth→session is proven by the flagship pam_mount VM gate.
///
/// # Errors
///
/// Any errno from the underlying `spawn_worker`.
pub fn spawn_session_worker(
    service: &str,
    username: &str,
) -> io::Result<(WorkerHandle, SeqpacketChannel)> {
    let service = service.to_owned();
    let username = username.to_owned();
    spawn_worker(move |chan| {
        if let Err(e) = crate::session::run_session(&chan, &service, &username) {
            let _ = chan.send(&WorkerOutcome::Failure {
                reason: e.to_string(),
            });
        }
    })
}

/// Pre-fork fail-closed gates for [`spawn_session_leader`], extracted
/// so the privileged drop+exec function stays small and these gates
/// are independently unit-testable.
///
/// 1. UID/GID floor + `(uid_t)-1`/`u32::MAX` sentinel re-check — pure
///    input validation (CLAUDE.md: "UID floor is load-bearing —
///    enforced by the broker's session-leader child"; CVE-2019-14287
///    class). The sole production caller passes a `validate()`-checked
///    spec, so this is defence-in-depth — but it makes the documented
///    child-enforced floor REAL: any future caller that builds a
///    `SessionSpec` without `validate` still cannot drive a
///    sub-`UID_MIN`/sentinel privilege drop. Checked FIRST so it is
///    unit-testable without root (order is security-neutral — both
///    gates must pass).
/// 2. EUID==0 — the broker is root in the host ns; nothing else may
///    drive a session launch (Epic R7/R11).
///
/// Runs PARENT-side before any fork, so a normal `Err` is correct
/// (NOT `_exit`).
///
/// # Errors
/// [`io::ErrorKind::PermissionDenied`] on a sub-floor/sentinel uid|gid
/// or non-root EUID.
fn prefork_gates(spec: &crate::session_leader::SessionSpec) -> io::Result<()> {
    use crate::session_leader::UID_MIN;
    if spec.uid == u32::MAX || spec.gid == u32::MAX || spec.uid < UID_MIN || spec.gid < UID_MIN {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "spawn_session_leader: uid/gid ({}/{}) below UID_MIN ({UID_MIN}) \
                 or the (uid_t)-1 sentinel — refused before fork",
                spec.uid, spec.gid
            ),
        ));
    }
    if !nix::unistd::geteuid().is_root() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "spawn_session_leader requires EUID==0 (the broker is root in the host ns)",
        ));
    }
    Ok(())
}

/// Both pointer arrays borrow their CString storage through execve.
/// Build them before fork because nix::unistd::execve allocates them.
struct ExecArgs<'a> {
    path: &'a CStr,
    argv: Vec<*const libc::c_char>,
    envp: Vec<*const libc::c_char>,
}

impl<'a> ExecArgs<'a> {
    fn new(args: &'a [CString], env: &'a [CString]) -> io::Result<Self> {
        let path = args
            .first()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty session command"))?;
        let pointers = |strings: &[CString]| {
            strings
                .iter()
                .map(|s| s.as_ptr())
                .chain([std::ptr::null()])
                .collect()
        };
        Ok(Self {
            path,
            argv: pointers(args),
            envp: pointers(env),
        })
    }
}

/// The Design-A session leader (Epic R7).
///
/// The already-root broker `fork()`s; the NON-setuid child does the
/// straight-line privilege drop + `execve`; the parent gets a
/// [`WorkerHandle`] (it waits, then runs `pam_close_session` on the
/// still-held handle). EUID==0 gate FIRST — refuses a non-root caller
/// before any fork. Discipline relocated from `halmasuit-spawn`
/// (deleted at epic close, R15); supplementary groups are
/// `getgrouplist(PAM-resolved user, primary gid)` ONLY, passed by the
/// caller via [`crate::session_leader::user_groups`] (Amendment A9,
/// HANDOFF §0.13) — derived from the R8 identity, never the
/// handle-owner's own `getgroups()` (CVE-2021-41617 / sddm#1159 class).
///
/// # Errors
///
/// [`io::ErrorKind::PermissionDenied`] if EUID != 0 OR the spec's
/// uid/gid is below [`crate::session_leader::UID_MIN`] or the
/// `(uid_t)-1`/`u32::MAX` sentinel (NO fork performed — the UID floor
/// is re-checked HERE in the privilege-dropping function as
/// defence-in-depth, making CLAUDE.md's "enforced by the broker's
/// session-leader child" invariant true even if a future caller
/// bypasses [`crate::session_leader::validate`]; CVE-2019-14287
/// class); [`io::ErrorKind::InvalidInput`] on an empty command /
/// interior NUL in an arg or env entry; any errno from
/// `getrlimit`/`fork`/`pidfd_open`. The CHILD never returns through this `Result`
/// — on ANY drop/exec failure it `libc::_exit`s (never `?`/return —
/// that would re-enter the root parent with duplicated state; Epic R7
/// anti-pattern).
pub fn spawn_session_leader(
    spec: &crate::session_leader::SessionSpec,
    groups: &[u32],
) -> io::Result<WorkerHandle> {
    use nix::unistd::{Gid, Uid};

    // Pre-fork fail-closed gates (floor/sentinel re-check + EUID==0).
    prefork_gates(spec)?;

    // Build everything BEFORE the fork so the privileged window
    // between the first setres* and execve has ZERO allocations (Epic
    // R7/R11). CString::new fails closed on interior NUL.
    let to_c = |s: &str| -> io::Result<CString> {
        CString::new(s).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "interior NUL in session arg/env",
            )
        })
    };
    let argv: Vec<CString> = spec
        .cmd
        .iter()
        .map(|s| to_c(s))
        .collect::<io::Result<_>>()?;
    let envv: Vec<CString> = spec
        .env
        .iter()
        .map(|(k, v)| to_c(&format!("{k}={v}")))
        .collect::<io::Result<_>>()?;
    let args = ExecArgs::new(&argv, &envv)?;
    // Undo the worker clamp only if the soft limit still matches it.
    // Preserve a different PAM soft limit and never raise the hard limit.
    let restore_cpu = if let Some(&original) = ORIGINAL_CPU_SOFT.get() {
        let (soft, hard) = getrlimit(RLIMIT_CPU)?;
        (soft == RLIMIT_CPU_SECS && original > soft).then_some((original.min(hard), hard))
    } else {
        None
    };
    // Only the PAM-resolved user's getgrouplist (Amendment A9).
    let gids: Vec<Gid> = groups.iter().map(|&g| Gid::from_raw(g)).collect();
    let uid = Uid::from_raw(spec.uid);
    let gid = Gid::from_raw(spec.gid);

    // SAFETY: fork(2). The child path is straight-line, every syscall
    // return checked, and ends in libc::_exit on ANY failure — it
    // NEVER returns into Rust (a `?`/return would re-enter the root
    // parent with duplicated state, Epic R7). All argv/env/gids are
    // already built (no alloc between the first setres* and execve).
    // The parent records the pid + opens a pidfd before returning
    // (R9 ordering).
    #[expect(
        unsafe_code,
        reason = "fork(2) for the Design-A session leader (Epic R7)"
    )]
    let fork = unsafe { nix::unistd::fork() }.map_err(io::Error::from)?;

    match fork {
        nix::unistd::ForkResult::Child => {
            if let Some((soft, hard)) = restore_cpu
                && setrlimit(RLIMIT_CPU, soft, hard).is_err()
            {
                child_exit(88);
            }
            child_exec(uid, gid, &gids, &args)
        }
        nix::unistd::ForkResult::Parent { child } => {
            let pid = u32::try_from(child.as_raw())
                .map_err(|_| io::Error::other("child pid out of range"))?;
            let pidfd = pidfd_open_for(pid)?;
            Ok(WorkerHandle { pid, pidfd })
        }
    }
}

/// Minimum acceptable greeter uid.
///
/// Below 100 is either root (0), `bin`/`daemon`-class system uids
/// that have legacy privileges (typically 1-99 across distros), or
/// the `(uid_t)-1` sentinel. The halmasuit-greeter system user
/// NixOS auto-creates lands at 999, well above this floor. The
/// session-leader's [`crate::session_leader::UID_MIN`] (1000) is
/// the SEPARATE floor for AUTHENTICATED users — the greeter is
/// structurally lower because it's the unauthenticated entry
/// point, but still must not be root and must not be system
/// reserved.
pub const UID_FLOOR_GREETER: u32 = 100;

/// Concrete identity + paths the broker needs to spawn the greeter.
///
/// Broker reads these from its own env (`HALMASUIT_GREETER_*`).
/// The compositor never asserts any of them (Epic #47 R1
/// anti-pattern: the compositor is the unprivileged peer, broker
/// is policy authority).
#[derive(Debug, Clone)]
pub struct GreeterSpec {
    /// Target uid for the greeter process. Must be ≥ [`UID_FLOOR_GREETER`].
    pub uid: u32,
    /// Target primary gid. Must be ≥ [`UID_FLOOR_GREETER`].
    pub gid: u32,
    /// `USER` / `LOGNAME` env value.
    pub name: String,
    /// `HOME` env value (typically `/var/empty` for the system greeter).
    pub home: std::path::PathBuf,
    /// Absolute path to the greeter binary (e.g. the DankGreeter
    /// quickshell launcher wrapper).
    pub command: std::path::PathBuf,
    /// `GREETD_SOCK` env value — the path/abstract-name halmasuit's
    /// greetd listener bound to. Must match
    /// `greetd_socket_path_from_env()` in the compositor.
    pub greetd_sock: String,
}

/// Spawn the greeter from the already-root broker via fork-then-drop.
///
/// The already-root broker forks; the child drops to the greeter uid +
/// `execve`s the configured command; the parent returns a
/// [`WorkerHandle`] holding the spawned pid plus a pidfd. The pidfd
/// is what the broker hands back to the compositor (via SCM_RIGHTS)
/// for race-free `pidfd_send_signal(SIGKILL)` at the session-start
/// swap (CLAUDE.md `project-pidfd-over-raw-kill`).
///
/// Same fork-then-drop discipline as [`spawn_session_leader`] but for
/// the unauthenticated greeter — different UID floor (system users
/// land below 1000), no PAM-derived supplementary groups (greeter is
/// not a PAM principal), and a fixed env shape (broker is policy
/// authority; the env it sends is non-negotiable: USER, LOGNAME, HOME,
/// XDG_RUNTIME_DIR=/run/halmasuit, WAYLAND_DISPLAY=wayland-0,
/// GREETD_SOCK=<configured>, PATH=<systemd default>).
///
/// # Errors
///
/// [`io::ErrorKind::PermissionDenied`] if EUID != 0 OR the spec's
/// uid/gid is below [`UID_FLOOR_GREETER`] or the `(uid_t)-1`/`u32::MAX`
/// sentinel (no fork performed). [`io::ErrorKind::InvalidInput`] on an
/// interior NUL in an arg or env entry; any errno from `fork` /
/// `pidfd_open`. The CHILD never returns through this `Result` — on
/// ANY drop/exec failure it `libc::_exit`s.
pub fn spawn_greeter(spec: &GreeterSpec) -> io::Result<WorkerHandle> {
    use nix::unistd::{Gid, Uid};

    greeter_prefork_gates(spec)?;
    let (argv, envv) = build_greeter_cstrings(spec)?;
    let args = ExecArgs::new(&argv, &envv)?;
    let uid = Uid::from_raw(spec.uid);
    let gid = Gid::from_raw(spec.gid);

    // SAFETY: fork(2). Child path is straight-line, ends in libc::_exit
    // on ANY failure — NEVER returns into Rust. Same discipline as
    // spawn_session_leader; same `?`/return prohibition (Epic R7).
    #[expect(
        unsafe_code,
        reason = "fork(2) for the broker-side greeter spawn (Epic #47 R1)"
    )]
    let fork = unsafe { nix::unistd::fork() }.map_err(io::Error::from)?;

    match fork {
        // Greeter is a system user, not a PAM principal. Only its
        // primary gid, never the broker's ambient groups.
        nix::unistd::ForkResult::Child => child_exec(uid, gid, &[gid], &args),
        nix::unistd::ForkResult::Parent { child } => {
            let pid = u32::try_from(child.as_raw())
                .map_err(|_| io::Error::other("child pid out of range"))?;
            let pidfd = pidfd_open_for(pid)?;
            Ok(WorkerHandle { pid, pidfd })
        }
    }
}

/// Pre-fork fail-closed gates for [`spawn_greeter`]. EUID must be 0
/// (broker invariant); spec uid/gid must be at or above
/// [`UID_FLOOR_GREETER`] and not the `(uid_t)-1`/`u32::MAX` sentinel.
/// Defence-in-depth re-check — matches `spawn_session_leader`'s
/// posture even if a future caller bypasses validation upstream.
fn greeter_prefork_gates(spec: &GreeterSpec) -> io::Result<()> {
    if nix::unistd::geteuid().as_raw() != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "spawn_greeter requires EUID=0",
        ));
    }
    if spec.uid == u32::MAX || spec.uid < UID_FLOOR_GREETER {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "uid {} below UID_FLOOR_GREETER ({}) or is sentinel",
                spec.uid, UID_FLOOR_GREETER
            ),
        ));
    }
    if spec.gid == u32::MAX || spec.gid < UID_FLOOR_GREETER {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "gid {} below UID_FLOOR_GREETER ({}) or is sentinel",
                spec.gid, UID_FLOOR_GREETER
            ),
        ));
    }
    Ok(())
}

/// Env keys harvested from the broker's own environment at greeter
/// spawn time (Epic #35 R3).
///
/// Each is a pure path/identifier value with NO shell-injection or
/// library-loader-tampering surface (unlike `LD_*`/`MALLOC_*`/`IFS`,
/// which remain forbidden). The same risk profile as `PATH`/`HOME` —
/// they tell the loader WHERE to look for already-built artifacts;
/// they do NOT control HOW those artifacts execute.
///
/// gen-400 saw three `libEGL warning: failed to get driver name for
/// fd -1` lines from DMS Quickshell on NVIDIA hardware because the
/// greeter's env was the fixed 7-entry shape below — no NVIDIA EGL
/// vendor descriptors reachable. With this passthrough, the nix
/// module's `boot.initrd.systemd.services.halmasuit-session.environment`
/// (which already sets these for the broker on `rendering.backend
/// == "nvidia"`) cascades into the greeter's env automatically.
///
/// Empty / unset broker-side env vars are NOT propagated (preserves
/// the fixed-env contract on non-NVIDIA backends).
const GREETER_ENV_PASSTHROUGH: &[&str] = &[
    // libglvnd EGL vendor descriptor (NVIDIA's
    // `share/glvnd/egl_vendor.d/10_nvidia.json`).
    "__EGL_VENDOR_LIBRARY_FILENAMES",
    // libEGL external-platform plugin discovery
    // (`share/egl/egl_external_platform.d/*.json`).
    "__EGL_EXTERNAL_PLATFORM_CONFIG_DIRS",
    // libglvnd GLX vendor name (e.g. "nvidia").
    "__GLX_VENDOR_LIBRARY_NAME",
    // Mesa GBM/EGL driver path. Unused on NVIDIA but harmless to
    // pass through if the operator sets it.
    "LIBGL_DRIVERS_PATH",
];

/// Read [`GREETER_ENV_PASSTHROUGH`] keys from a caller-supplied env
/// lookup. Used by [`greeter_child_env_pairs`] to bridge NVIDIA EGL
/// discovery into the spawned greeter. Skips unset keys; the
/// returned vec is empty on non-NVIDIA deployments.
///
/// Generic over the lookup so tests can inject a fixed map without
/// mutating process-global state.
fn harvest_passthrough_env<F>(env_lookup: F) -> Vec<(&'static str, String)>
where
    F: Fn(&str) -> Option<String>,
{
    GREETER_ENV_PASSTHROUGH
        .iter()
        .filter_map(|k| env_lookup(k).map(|v| (*k, v)))
        .collect()
}

/// Build CString argv + envv before the fork.
///
/// All allocations happen here so the privileged window between
/// the first `setres*` and `execve` has ZERO allocations (Epic
/// R7/R11). Same discipline as `spawn_session_leader`.
fn greeter_child_env_pairs(spec: &GreeterSpec, home_str: &str) -> Vec<(&'static str, String)> {
    let mut env: Vec<(&'static str, String)> = vec![
        ("USER", spec.name.clone()),
        ("LOGNAME", spec.name.clone()),
        ("HOME", home_str.to_owned()),
        ("XDG_RUNTIME_DIR", "/run/halmasuit".to_owned()),
        ("WAYLAND_DISPLAY", "wayland-0".to_owned()),
        ("GREETD_SOCK", spec.greetd_sock.clone()),
        (
            "PATH",
            "/run/wrappers/bin:/run/current-system/sw/bin:/usr/bin:/bin".to_owned(),
        ),
    ];
    env.extend(harvest_passthrough_env(|k| std::env::var(k).ok()));
    env
}

fn build_greeter_cstrings(spec: &GreeterSpec) -> io::Result<(Vec<CString>, Vec<CString>)> {
    let to_c = |s: &str| -> io::Result<CString> {
        CString::new(s).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "interior NUL in greeter arg/env",
            )
        })
    };
    let path = to_c(spec.command.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "greeter command path is non-UTF8",
        )
    })?)?;
    // argv = [command]. Greeters take no positional args; the
    // launcher reads its config from env.
    let argv = vec![path];
    let home_str = spec.home.to_str().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "greeter HOME path is non-UTF8")
    })?;
    let envv: Vec<CString> = greeter_child_env_pairs(spec, home_str)
        .iter()
        .map(|(k, v)| to_c(&format!("{k}={v}")))
        .collect::<io::Result<_>>()?;
    Ok((argv, envv))
}

/// Final child only. Never return to the privileged parent or run its
/// destructors, even on failure. Keep exit codes distinct for diagnostics.
fn child_exec(
    uid: nix::unistd::Uid,
    gid: nix::unistd::Gid,
    groups: &[nix::unistd::Gid],
    args: &ExecArgs<'_>,
) -> ! {
    if nix::unistd::setsid().is_err() {
        child_exit(81);
    }
    if nix::unistd::setresgid(gid, gid, gid).is_err() {
        child_exit(82);
    }
    if nix::unistd::setgroups(groups).is_err() {
        child_exit(83);
    }
    if nix::unistd::setresuid(uid, uid, uid).is_err() {
        child_exit(84);
    }
    // Re-verify the drop actually happened (Epic R7).
    match nix::unistd::getresuid() {
        Ok(r) if r.real == uid && r.effective == uid && r.saved == uid => {}
        _ => child_exit(85),
    }
    match nix::unistd::getresgid() {
        Ok(r) if r.real == gid && r.effective == gid && r.saved == gid => {}
        _ => child_exit(86),
    }
    if nix::sys::prctl::set_no_new_privs().is_err() {
        child_exit(87);
    }
    if clear_signal_mask().is_err() {
        child_exit(89);
    }

    // Linux 5.9+ required. Fail closed even on ENOSYS: a loop bounded
    // by the current NOFILE limit could miss descriptors opened before
    // PAM lowered it. Include all broker and PAM fds, even without CLOEXEC.
    // SAFETY: the fork child owns a private fd table and will only exec
    // or _exit, so no Rust owner can subsequently use a closed fd.
    #[expect(unsafe_code, reason = "close all non-stdio fds in the final child")]
    let rc = unsafe { libc::syscall(libc::SYS_close_range, 3_u32, u32::MAX, 0_u32) };
    if rc != 0 {
        child_exit(90);
    }
    // SAFETY: ExecArgs borrows live NUL-terminated strings and holds
    // both NULL-terminated pointer arrays prepared before fork.
    #[expect(unsafe_code, reason = "execve without allocating in the fork child")]
    unsafe {
        libc::execve(args.path.as_ptr(), args.argv.as_ptr(), args.envp.as_ptr());
    }
    child_exit(127)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::sys::signal::Signal;
    use nix::sys::wait::WaitStatus;

    // Epic #35 R3: greeter env passthrough for NVIDIA EGL discovery.

    #[test]
    fn harvest_passthrough_env_empty_when_no_vars_set() {
        // Non-NVIDIA deployment (or unconfigured): no passthrough
        // vars in broker env → harvest returns empty, the greeter's
        // env stays the fixed 7-entry shape.
        let env = harvest_passthrough_env(|_| None);
        assert!(env.is_empty(), "expected empty harvest, got {env:?}");
    }

    #[test]
    fn harvest_passthrough_env_picks_up_egl_vars() {
        // NVIDIA deployment: halmasuit's nix module sets these on the
        // broker's environment. Harvest must propagate them to the
        // greeter so libEGL discovery can find the NVIDIA platform
        // plugin (gen-400's `libEGL warning: failed to get driver
        // name for fd -1` was the absence of this).
        let stub = |k: &str| -> Option<String> {
            match k {
                "__EGL_VENDOR_LIBRARY_FILENAMES" => {
                    Some("/nix/store/.../share/glvnd/egl_vendor.d/10_nvidia.json".to_owned())
                }
                "__EGL_EXTERNAL_PLATFORM_CONFIG_DIRS" => {
                    Some("/nix/store/.../share/egl/egl_external_platform.d".to_owned())
                }
                "__GLX_VENDOR_LIBRARY_NAME" => Some("nvidia".to_owned()),
                _ => None,
            }
        };
        let env = harvest_passthrough_env(stub);
        let map: std::collections::HashMap<_, _> =
            env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        assert_eq!(map.len(), 3);
        assert!(
            map.get("__EGL_VENDOR_LIBRARY_FILENAMES")
                .is_some_and(|v| v.contains("10_nvidia.json")),
            "expected __EGL_VENDOR_LIBRARY_FILENAMES in harvest, got {map:?}"
        );
        assert_eq!(map.get("__GLX_VENDOR_LIBRARY_NAME"), Some(&"nvidia"));
    }

    #[test]
    fn harvest_passthrough_env_skips_unset_vars() {
        // Partial NVIDIA env (e.g. operator forgot one var): harvest
        // propagates what IS set, skips the rest. No empty-string
        // passthrough (would tell libEGL "look here for nothing" and
        // break discovery worse than not setting at all).
        let stub = |k: &str| -> Option<String> {
            match k {
                "__GLX_VENDOR_LIBRARY_NAME" => Some("nvidia".to_owned()),
                _ => None,
            }
        };
        let env = harvest_passthrough_env(stub);
        assert_eq!(env.len(), 1, "expected only one entry, got {env:?}");
        assert_eq!(env[0].0, "__GLX_VENDOR_LIBRARY_NAME");
    }

    #[test]
    fn passthrough_keys_match_documented_set() {
        // Surface diff for the privileged-boundary review: any new
        // entry added to GREETER_ENV_PASSTHROUGH must be discussed.
        // This test makes the set explicit and fails-fast on drift.
        assert_eq!(
            GREETER_ENV_PASSTHROUGH,
            [
                "__EGL_VENDOR_LIBRARY_FILENAMES",
                "__EGL_EXTERNAL_PLATFORM_CONFIG_DIRS",
                "__GLX_VENDOR_LIBRARY_NAME",
                "LIBGL_DRIVERS_PATH",
            ]
        );
    }

    fn seqpacket_pair() -> (SeqpacketChannel, SeqpacketChannel) {
        use nix::sys::socket::{AddressFamily, SockFlag, SockType, socketpair};
        let (a, b) = socketpair(
            AddressFamily::Unix,
            SockType::SeqPacket,
            None,
            SockFlag::empty(),
        )
        .expect("socketpair");
        (SeqpacketChannel::new(a), SeqpacketChannel::new(b))
    }

    #[test]
    fn scm_rights_round_trips_frame_plus_one_fd_and_no_fd_is_none() {
        let (tx, rx) = seqpacket_pair();
        // A pipe whose READ end we hand across as the "leader pidfd"
        // stand-in; writing the original write end then reading the
        // RECEIVED fd proves it is the same kernel object (a real dup,
        // not the same number in a different table).
        let (pipe_r, pipe_w) = nix::unistd::pipe().expect("pipe");

        let opened = WorkerOutcome::SessionOpened {
            username: "alice".into(),
            uid: 1000,
            gid: 1000,
        };
        send_frame_with_fd(&tx, &opened, Some(pipe_r.as_fd())).expect("send with fd");
        let (got, fd): (WorkerOutcome, Option<OwnedFd>) =
            recv_frame_with_fd(&rx).expect("recv with fd");
        assert_eq!(got, opened);
        let received = fd.expect("an fd must come through SCM_RIGHTS");
        let flags = fcntl(&received, FcntlArg::F_GETFD).expect("received fd flags");
        assert!(FdFlag::from_bits_retain(flags).contains(FdFlag::FD_CLOEXEC));
        assert!(rx.recv_scratch().iter().all(|&byte| byte == 0));

        nix::unistd::write(&pipe_w, b"Z").expect("write original");
        let mut byte = [0u8; 1];
        nix::unistd::read(&received, &mut byte).expect("read received fd");
        assert_eq!(&byte, b"Z", "received fd is the same kernel object");

        // The no-fd path: a frame sent without ancillary data decodes
        // with `None` (the common case — only SessionOpened carries one).
        send_frame_with_fd(
            &tx,
            &WorkerOutcome::AuthOk {
                username: "alice".into(),
                uid: 1000,
                gid: 1000,
            },
            None,
        )
        .expect("send no fd");
        let (got2, fd2): (WorkerOutcome, Option<OwnedFd>) =
            recv_frame_with_fd(&rx).expect("recv no fd");
        assert!(
            matches!(got2, WorkerOutcome::AuthOk { .. }) && fd2.is_none(),
            "no ancillary fd ⇒ None"
        );
    }

    #[test]
    fn child_outcome_round_trips_and_child_exits_zero() {
        let (handle, chan) = spawn_worker(|chan| {
            chan.send(&WorkerOutcome::Success {
                username: "resolved".into(),
                uid: 1000,
                gid: 1000,
            })
            .expect("child send");
        })
        .expect("spawn_worker");

        let outcome: WorkerOutcome = chan.recv().expect("parent recv");
        assert_eq!(
            outcome,
            WorkerOutcome::Success {
                username: "resolved".into(),
                uid: 1000,
                gid: 1000,
            }
        );
        match handle.wait().expect("wait") {
            WaitStatus::Exited(_, 0) => {}
            other => panic!("expected clean exit, got {other:?}"),
        }
    }

    #[test]
    fn kill_sends_sigkill_and_is_reapable_then_benign() {
        let (handle, _chan) = spawn_worker(|_chan| {
            // Block forever; only SIGKILL ends this.
            loop {
                std::thread::park();
            }
        })
        .expect("spawn_worker");

        handle.kill().expect("first kill");
        match handle.wait().expect("wait") {
            WaitStatus::Signaled(_, Signal::SIGKILL, _) => {}
            other => panic!("expected SIGKILL death, got {other:?}"),
        }
        // Child already reaped → pidfd ESRCH → benign Ok(()).
        handle.kill().expect("second kill is benign (ESRCH)");
    }

    #[test]
    fn child_runs_under_rlimit_cpu_30s() {
        let (soft, hard) = getrlimit(RLIMIT_CPU).expect("parent getrlimit");
        let (handle, chan) = spawn_worker(|chan| {
            let limits = getrlimit(RLIMIT_CPU).expect("child getrlimit");
            chan.send(&limits).expect("child send");
        })
        .expect("spawn_worker");

        let limits: (libc::rlim_t, libc::rlim_t) = chan.recv().expect("parent recv");
        assert_eq!(limits, (soft.min(30), hard));
        assert_eq!(
            getrlimit(RLIMIT_CPU).expect("parent getrlimit"),
            (soft, hard)
        );
        let _ = handle.wait();
    }

    #[test]
    fn sigkill_no_grace_sigterm_handler_never_runs() {
        // The child installs a SIGTERM handler that _exit(42)s. If the
        // kill path ever sent SIGTERM (a grace period), the child would
        // die Exited(42). It dies Signaled(SIGKILL) ⇒ proves SIGKILL
        // was sent directly with NO SIGTERM grace (R4).
        let (handle, _chan) = spawn_worker(|_chan| {
            extern "C" fn on_sigterm(_sig: i32) {
                // async-signal-safe: _exit only.
                #[expect(
                    unsafe_code,
                    reason = "test child SIGTERM handler: _exit is async-signal-safe"
                )]
                unsafe {
                    libc::_exit(42)
                }
            }
            #[expect(
                unsafe_code,
                reason = "test child installs a SIGTERM handler to detect any grace signal"
            )]
            unsafe {
                libc::signal(
                    libc::SIGTERM,
                    on_sigterm as extern "C" fn(i32) as libc::sighandler_t,
                );
            }
            loop {
                std::thread::park();
            }
        })
        .expect("spawn_worker");

        handle.kill().expect("kill");
        match handle.wait().expect("wait") {
            WaitStatus::Signaled(_, Signal::SIGKILL, _) => {}
            WaitStatus::Exited(_, 42) => {
                panic!("child caught SIGTERM — a grace signal was sent (R4 violation)")
            }
            other => panic!("unexpected status {other:?}"),
        }
    }

    #[test]
    fn spawn_auth_worker_is_wired() {
        // Real libpam through the fork is asserted by the next VM gate
        // (R12 forbids mocks here). This only proves the entry point
        // forks, the child attempts auth against a non-existent
        // service and fails closed, the parent reaps it — no hang.
        let (handle, chan) = spawn_auth_worker("halmasuit-no-such-pam-service-zzz", "nobody")
            .expect("spawn_auth_worker");
        // The child will fail pam_start (unknown service) and send a
        // Failure outcome, or the channel closes — either way no hang.
        let _ = chan.recv::<WorkerOutcome>();
        let _ = handle.wait();
    }

    // ── parent-channel disambiguation (Epic R4 relay) ────────────────
    //
    // The parent channel multiplexes conv frames
    // (`BrokerToCompositor::ConvPrompt`, wire tag "conv_prompt") and
    // the terminal `WorkerOutcome`. Soundness of the single-stream
    // decode rests on the tag namespaces being DISJOINT — these tests
    // pin that invariant so a future rename can't silently reintroduce
    // ambiguity.

    #[test]
    fn worker_outcome_wire_tags_are_disjoint_from_conv_frames() {
        use halmasuit_session_ipc::{BrokerToCompositor, PromptStyle, encode};

        // encode() = [len:4][json]; lossy-utf8 the body to inspect the
        // serde tag (avoids a serde_json dev-dep).
        let body = |b: &[u8]| String::from_utf8_lossy(b).into_owned();

        let succ = body(
            &encode(&WorkerOutcome::Success {
                username: "u".into(),
                uid: 1,
                gid: 2,
            })
            .unwrap(),
        );
        let fail = body(&encode(&WorkerOutcome::Failure { reason: "x".into() }).unwrap());
        assert!(succ.contains(r#""type":"worker_success""#), "got {succ}");
        assert!(fail.contains(r#""type":"worker_failure""#), "got {fail}");

        let prompt = body(
            &encode(&BrokerToCompositor::ConvPrompt {
                style: PromptStyle::Secret,
                message: "p".into(),
            })
            .unwrap(),
        );
        // Disjoint: a conv frame's tag is never a WorkerOutcome tag.
        assert!(prompt.contains(r#""type":"conv_prompt""#));
        assert!(!prompt.contains("worker_success"));
        assert!(!prompt.contains("worker_failure"));

        // Session-phase frames (Epic R1 lifecycle) keep the same
        // disjoint-tag discipline so ParentMessage stays unambiguous.
        let opened = body(
            &encode(&WorkerOutcome::SessionOpened {
                username: "u".into(),
                uid: 1,
                gid: 2,
            })
            .unwrap(),
        );
        let ended = body(
            &encode(&WorkerOutcome::SessionEnded {
                outcome: SessionOutcome::Exited { code: 0 },
            })
            .unwrap(),
        );
        assert!(
            opened.contains(r#""type":"worker_session_opened""#),
            "got {opened}"
        );
        assert!(
            ended.contains(r#""type":"worker_session_ended""#),
            "got {ended}"
        );
        assert!(!prompt.contains("worker_session_opened"));
        assert!(!prompt.contains("worker_session_ended"));

        // Amendment A1.1: the pre-open_session "auth OK, send me the
        // session spec" frame keeps the disjoint-tag discipline.
        let authok = body(
            &encode(&WorkerOutcome::AuthOk {
                username: "u".into(),
                uid: 1,
                gid: 2,
            })
            .unwrap(),
        );
        assert!(
            authok.contains(r#""type":"worker_auth_ok""#),
            "got {authok}"
        );
        assert!(!prompt.contains("worker_auth_ok"));
        // And it is disjoint from every CompositorToBroker tag too —
        // the parent forwards a CompositorToBroker::StartSession down
        // the SAME channel right after this frame.
        for c2b_tag in ["begin_auth", "conv_response", "start_session", "cancel"] {
            assert!(
                !authok.contains(c2b_tag),
                "worker_auth_ok collides with C2B tag {c2b_tag}: {authok}"
            );
        }
    }

    #[test]
    fn parent_message_decodes_each_stream_member_unambiguously() {
        use halmasuit_session_ipc::{BrokerToCompositor, PromptStyle, encode, try_decode};

        // A conv prompt on the wire → ParentMessage::Conv.
        let prompt = BrokerToCompositor::ConvPrompt {
            style: PromptStyle::Secret,
            message: "Password: ".into(),
        };
        let bytes = encode(&prompt).unwrap();
        let (pm, _): (ParentMessage, usize) = try_decode(&bytes).unwrap().unwrap();
        assert_eq!(pm, ParentMessage::Conv(prompt));

        // A terminal outcome on the wire → ParentMessage::Outcome,
        // never decoded as a conv frame.
        let outcome = WorkerOutcome::Success {
            username: "alice".into(),
            uid: 1000,
            gid: 1000,
        };
        let bytes = encode(&outcome).unwrap();
        let (pm, _): (ParentMessage, usize) = try_decode(&bytes).unwrap().unwrap();
        assert_eq!(pm, ParentMessage::Outcome(outcome));
    }

    #[test]
    fn spawn_session_leader_refuses_when_not_root() {
        use crate::session_leader::SessionSpec;

        // The EUID==0 gate is the directly unit-testable security
        // check (Epic R7/R11). The real privileged drop+exec is the
        // later one-handle-lifecycle + flagship pam_mount VM gate.
        // If this ever runs as root, skip — we must NOT actually
        // fork+exec a session here (root path = the VM gate).
        if nix::unistd::geteuid().is_root() {
            return;
        }
        let spec = SessionSpec {
            username: "nobody".into(),
            uid: 65534,
            gid: 65534,
            cmd: vec!["/bin/true".into()],
            env: vec![],
        };
        let r = spawn_session_leader(&spec, &[65534]);
        let e = r.expect_err("must refuse when EUID != 0 (no fork)");
        assert_eq!(
            e.kind(),
            std::io::ErrorKind::PermissionDenied,
            "EUID==0 gate must reject non-root before any fork: {e:?}"
        );
    }

    #[test]
    fn spawn_session_leader_re_checks_uid_floor_before_fork() {
        use crate::session_leader::{SessionSpec, UID_MIN};

        // Amendment-A5.6-adjacent defence-in-depth (review G2 / C2):
        // the UID/GID floor + `(uid_t)-1`/`u32::MAX` sentinel is
        // re-checked INSIDE `spawn_session_leader` itself, ordered
        // BEFORE the EUID gate, so it fails closed regardless of root
        // and is unit-testable without root (CLAUDE.md: "UID floor is
        // load-bearing — enforced by the broker's session-leader
        // child"; CVE-2019-14287 class). Every case must reject with
        // PermissionDenied and a message naming UID_MIN — proving the
        // FLOOR check fired, not the EUID gate.
        for (uid, gid) in [
            (0_u32, 0_u32),         // root
            (UID_MIN - 1, UID_MIN), // uid below floor
            (UID_MIN, UID_MIN - 1), // gid below floor
            (u32::MAX, UID_MIN),    // (uid_t)-1 sentinel
            (UID_MIN, u32::MAX),    // gid sentinel
        ] {
            let spec = SessionSpec {
                username: "x".into(),
                uid,
                gid,
                cmd: vec!["/bin/true".into()],
                env: vec![],
            };
            let e = spawn_session_leader(&spec, &[gid])
                .expect_err("sub-floor / sentinel uid/gid must be refused before fork");
            assert_eq!(
                e.kind(),
                std::io::ErrorKind::PermissionDenied,
                "({uid}/{gid}) must be PermissionDenied: {e:?}"
            );
            assert!(
                e.to_string().contains("UID_MIN"),
                "({uid}/{gid}) must be refused by the FLOOR re-check (message names UID_MIN), \
                 not the EUID gate: {e}"
            );
        }
    }
}
