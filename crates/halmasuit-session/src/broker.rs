//! The per-connection broker handler (Epic R6 core; Amendment A1
//! frame routing).
//!
//! ## PAM conversation contract (Epic #24)
//!
//! The broker's wire protocol with the compositor encodes libpam's
//! asymmetric conv contract directly: prompts (`PAM_PROMPT_ECHO_ON`/
//! `PAM_PROMPT_ECHO_OFF`) are two-way (greeter MUST respond), while
//! display-only messages (`PAM_TEXT_INFO`/`PAM_ERROR_MSG`) are one-way
//! (`pam_response_t.resp = NULL`, conv returns `PAM_SUCCESS`). On the
//! broker wire this materializes as two distinct frame types —
//! [`BrokerToCompositor::ConvPrompt`] and
//! [`BrokerToCompositor::ConvDisplay`] — with narrowed
//! [`halmasuit_session_ipc::PromptStyle`] and
//! [`halmasuit_session_ipc::DisplayStyle`]; constructing a response for
//! a display is type-impossible.
//!
//! [`Relay::on_worker_readable`] gates its phase transition on which
//! frame the worker emitted: `ConvPrompt → AwaitGreeterConvResponse`
//! (worker blocks waiting for the response), `ConvDisplay → unchanged
//! AwaitWorker` (worker did NOT block; it may emit another frame
//! immediately). Match arms over `BrokerToCompositor` are exhaustive
//! with nested or-patterns — NO `_ =>` default and NO `Conv(_)`
//! absorber that would silently route a future variant to
//! `UnexpectedFrame`. This is what prevents the gen-399 production
//! failure class from recurring silently when libpam adds a new
//! `msg_style`.
//!
//! Authoritative references for the contract:
//!
//! - `pam_conv(3)` — the manpage; the `pam_message`/`pam_response_t`
//!   asymmetry comes straight from here.
//! - Linux-PAM Application Developers' Guide §6.2 — conv function
//!   semantics across all four `msg_style` codes.
//! - OpenSSH `auth-pam.c` + `monitor_wrap_do_pam_account` — the
//!   architectural ancestor of this privileged-broker conv proxy
//!   (forked PAM child, conv relayed over a socket; the most
//!   security-audited implementation of this exact shape).
//! - greetd `protocol.md`
//!   (<https://man.sr.ht/~kennylevinsen/greetd/protocol.md>) — the
//!   compositor↔greeter wire contract (a `post_auth_message_response`
//!   for every `auth_message`, which the compositor swallows for
//!   display-class messages so the asymmetry survives end-to-end).
//!
//! Composes the already-built pieces — `AuthSlot` (R5 global single
//! slot, evict-old, SO_PEERCRED relay-peer gate, churn throttle),
//! `spawn_session_worker` (the Amendment-A1 one-handle `run_session`
//! fork), and the `ParentMessage` relay — into ONE lifecycle per
//! accepted compositor↔broker connection. Pure composition:
//! `#![forbid(unsafe_code)]`; the only unsafe in the crate stays in
//! `pam_ffi`/`worker`.
//!
//! R9 reaping: the broker's `AuthSlot` owns `WorkerHandle{pid,pidfd}`
//! and is the SOLE reaper. An auth attempt can be cancelled or
//! superseded until the broker forwards `StartSession`. From then
//! on the worker owns PAM through teardown, even if the relay
//! disconnects. The slot waits for that worker without killing it. The
//! compositor neither spawns nor reaps the worker (Epic-R9's
//! superseded "extend the compositor SIGCHLD reaper" clause is N/A —
//! `halmasuit-pam` is deleted; Amendments A4/A5). No second
//! SIGCHLD/`waitid(P_PIDFD)` reaper exists (R9 anti-pattern); reaping
//! stays slot-owned and synchronous.
//!
//! Greeters the broker forks for `SpawnGreeter` are not slot workers:
//! the broker keeps each one's pidfd as a loop source and, when that
//! greeter exits, SIGKILLs its process group and reaps it. A greeter is never in flight, so the broker
//! idle-exits while one runs; the unit's `KillMode=process` leaves the
//! greeter running, and it reparents to PID 1.
//!
//! The relay is the step-driven `Relay` state machine (Amendment A2):
//! the calloop loop in `run_broker` pumps `on_worker_readable`/
//! `on_greeter_readable` on FD readiness, never blocking the thread.
//! It mirrors the PAM conversation — the worker prompts and the broker
//! pumps the answer back, then the worker reports `AuthOk` and BLOCKS
//! for the greeter's `StartSession` (Amendment A1.1 — the spec is read
//! post-auth), then `SessionOpened`/`SessionEnded`. The real libpam
//! path is proven by the flagship VM gate (Epic R12 forbids PAM
//! mocks); the state machine here is exercised PAM-free with a
//! scripted worker child (process/relay testing is not a PAM mock).
#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::{EventLoop, Interest, LoopSignal, Mode, PostAction, RegistrationToken};
use halmasuit_session_ipc::{BrokerToCompositor, CompositorToBroker, SessionOutcome};
use thiserror::Error;

use crate::slot::{AuthSlot, SlotError};
use crate::transport::{SeqpacketChannel, TransportError, peer_uid};
use crate::wire_trace;
use crate::worker::{
    BorrowedSourceFd, ParentMessage, WorkerHandle, WorkerOutcome, accept_seqpacket, own_raw_fd,
    recv_frame_with_fd, send_frame_with_fd, spawn_session_worker,
};

/// Idle window (Amendment A2.2): with no connection in flight (active
/// or pending) and the slot empty for this long, the broker `exit(0)`s
/// so the unit deactivates — systemd's PID1-retained socket
/// re-activates it on the next connection.
const IDLE_EXIT: Duration = Duration::from_secs(30);

/// Whether the broker should idle-exit now (Amendment A2.2). Pure so
/// the policy is unit-tested without the loop: exit ONLY when there is
/// no in-flight connection AND the idle window has elapsed. An active
/// connection never idle-exits regardless of elapsed time.
#[must_use]
pub(crate) const fn should_idle_exit(has_active_conn: bool, idle_window_elapsed: bool) -> bool {
    !has_active_conn && idle_window_elapsed
}

/// How one accepted connection's lifecycle ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Disposition {
    /// The session ran; `outcome` is the leader's crash-vs-clean
    /// `WaitStatus` (relayed to the greeter as
    /// [`BrokerToCompositor::SessionEnded`], Amendment A5.2).
    Completed { outcome: SessionOutcome },
    /// PAM rejected the attempt (no session opened); `reason` was
    /// relayed to the greeter as [`BrokerToCompositor::Failure`].
    AuthFailed { reason: String },
    /// The greeter sent [`CompositorToBroker::Cancel`]; the worker was
    /// SIGKILLed + reaped (Epic R4/R5).
    Cancelled,
}

/// Failure handling one broker connection.
#[derive(Debug, Error)]
pub enum BrokerError {
    #[error("channel: {0}")]
    Transport(#[from] TransportError),
    /// `AuthSlot::create` refused (non-relay-peer / churn throttle /
    /// spawn errno). `SlotError` has no `Display`; shown via `Debug`.
    #[error("auth slot refused: {0:?}")]
    Slot(SlotError),
    /// A frame arrived that the protocol does not permit at this point
    /// (e.g. a non-`StartSession` after `AuthOk`). Fail closed.
    #[error("protocol: unexpected frame for the current phase")]
    UnexpectedFrame,
    /// The in-flight worker vanished from the slot mid-relay.
    #[error("worker is no longer in the slot")]
    WorkerGone,
}

/// Which side the relay is waiting on next (Amendment A2: the relay is
/// a step-driven state machine the calloop loop pumps on FD readiness,
/// NOT a blocking loop that owns the thread).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RelayPhase {
    /// Expect a `ParentMessage` from the in-flight worker.
    AwaitWorker,
    /// Sent `ConvPrompt` to the greeter; expect `ConvResponse`/`Cancel`.
    AwaitGreeterConvResponse,
    /// Sent `Success` to the greeter (A1.1); expect
    /// `StartSession`/`Cancel`.
    AwaitGreeterStartSession,
    /// `SessionOpened` seen; the leader runs — expect `SessionEnded`
    /// from the worker (the worker side is still the next read).
    SessionRunning,
}

/// Outcome of one relay step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RelayStep {
    /// More frames to relay; keep the sources armed.
    Continue,
    /// Terminal: the connection's lifecycle ended this way.
    Finished(Disposition),
}

/// The step-driven relay state machine (Amendment A1 frame routing,
/// Amendment A2 shape). Session ownership survives conversation phase
/// changes, including any prompts during PAM open or close.
#[derive(Debug)]
pub(crate) struct Relay {
    phase: RelayPhase,
    session_started: bool,
}

impl Relay {
    pub(crate) const fn new() -> Self {
        Self {
            phase: RelayPhase::AwaitWorker,
            session_started: false,
        }
    }

    /// Test-only phase accessor. The production driver is the calloop
    /// loop's `BrokerLoop::step`, which dispatches by WHICH fd became
    /// readable (calloop tells it), never by querying the phase; only
    /// the turn-based test harness (`drive`) and the `step_machine_*`
    /// phase-transition assertions need this getter.
    #[cfg(test)]
    pub(crate) const fn phase(&self) -> RelayPhase {
        self.phase
    }

    /// Drive one step from the WORKER side (call when the worker
    /// channel is readable). Valid in `AwaitWorker`/`SessionRunning`;
    /// a readiness in a greeter-await phase is an out-of-phase
    /// protocol violation (fail closed).
    ///
    /// # Errors
    /// [`BrokerError`] on transport failure / out-of-phase frame /
    /// vanished worker.
    pub(crate) fn on_worker_readable(
        &mut self,
        slot: &AuthSlot,
        compositor: &SeqpacketChannel,
    ) -> Result<RelayStep, BrokerError> {
        if !matches!(
            self.phase,
            RelayPhase::AwaitWorker | RelayPhase::SessionRunning
        ) {
            // R9: the caller reaps on this terminal error AFTER tearing
            // down the calloop sources (A8.2) — the relay never reaps.
            return Err(BrokerError::UnexpectedFrame);
        }
        // recv-with-fd (never bare recv) so the Amendment-A5.6 leader
        // pidfd the worker attaches to `SessionOpened` survives the
        // worker→broker hop. For every other frame `leader_pidfd` is
        // `None`; if it is `Some` it is closed at end of scope unless
        // the SessionOpened arm forwards it (the broker keeps no copy —
        // the WORKER owns the reaping pidfd; R9).
        let (pm, leader_pidfd): (ParentMessage, Option<OwnedFd>) =
            recv_frame_with_fd(slot.current().ok_or(BrokerError::WorkerGone)?.channel())?;
        match pm {
            // Epic #24 R4: a Prompt frame requires a response — advance
            // to the greeter-await phase. A Display frame is one-way,
            // so the broker stays in AwaitWorker because the worker
            // hasn't blocked (it called `display()` which returns
            // immediately) and is already processing the next conv
            // message or PAM step.
            ParentMessage::Conv(prompt @ BrokerToCompositor::ConvPrompt { .. }) => {
                wire_trace::emit(wire_trace::Direction::Send, &prompt);
                compositor.send(&prompt)?;
                self.phase = RelayPhase::AwaitGreeterConvResponse;
                Ok(RelayStep::Continue)
            }
            ParentMessage::Conv(display @ BrokerToCompositor::ConvDisplay { .. }) => {
                wire_trace::emit(wire_trace::Direction::Send, &display);
                compositor.send(&display)?;
                // Phase invariant unchanged: still AwaitWorker. The
                // worker did NOT block in display(); the next worker
                // frame (another conv, a Success, a Failure, etc.)
                // may arrive immediately.
                Ok(RelayStep::Continue)
            }
            ParentMessage::Outcome(WorkerOutcome::AuthOk { username, uid, gid }) => {
                // R8: identity is the worker's PAM-resolved one.
                let frame = BrokerToCompositor::Success { username, uid, gid };
                wire_trace::emit(wire_trace::Direction::Send, &frame);
                compositor.send(&frame)?;
                self.phase = RelayPhase::AwaitGreeterStartSession;
                Ok(RelayStep::Continue)
            }
            // Amendment A5: forward the session-lifecycle outcome to
            // the greeter as a one-way BrokerToCompositor frame (the
            // compositor never emits these). SessionOpened is the
            // authorization key of the two-key flash-free swap; the
            // visible swap is gated compositor-side on the first
            // session-client frame (#34), not here.
            //
            // Amendment A5.6: relay the worker-attached leader pidfd to
            // the compositor by SCM_RIGHTS on the SAME frame. The
            // broker forwards a kernel-dup and keeps NO copy (its
            // `leader_pidfd` drops/closes after this); the worker
            // remains the sole reaper/signaller (R9). The compositor's
            // copy is strictly poll-only. If the worker attached no fd
            // (older path / error) SessionOpened still goes — the
            // backstop is an accelerator, not the authoritative
            // signal (that is `SessionEnded`).
            ParentMessage::Outcome(WorkerOutcome::SessionOpened { .. }) => {
                wire_trace::emit(
                    wire_trace::Direction::Send,
                    &BrokerToCompositor::SessionOpened,
                );
                send_frame_with_fd(
                    compositor,
                    &BrokerToCompositor::SessionOpened,
                    leader_pidfd.as_ref().map(AsFd::as_fd),
                )?;
                self.phase = RelayPhase::SessionRunning;
                Ok(RelayStep::Continue)
            }
            ParentMessage::Outcome(WorkerOutcome::SessionEnded { outcome }) => {
                let frame = BrokerToCompositor::SessionEnded { outcome };
                wire_trace::emit(wire_trace::Direction::Send, &frame);
                compositor.send(&frame)?;
                Ok(RelayStep::Finished(Disposition::Completed { outcome }))
            }
            ParentMessage::Outcome(WorkerOutcome::Failure { reason }) => {
                let frame = BrokerToCompositor::Failure {
                    reason: reason.clone(),
                };
                wire_trace::emit(wire_trace::Direction::Send, &frame);
                compositor.send(&frame)?;
                Ok(RelayStep::Finished(Disposition::AuthFailed { reason }))
            }
            // Epic #24 R4: nested or-patterns enumerate every non-conv
            // BrokerToCompositor variant explicitly. NO `_ =>` and NO
            // `Conv(_)` absorbing pattern: adding a future variant MUST
            // be a compile error here, not a silent swallow (the
            // failure mode behind gen 399). The worker only ever emits
            // ConvPrompt or ConvDisplay inside a Conv; broker→greeter
            // lifecycle variants are not valid here.
            // WorkerOutcome::Success is the auth-only variant
            // `spawn_session_worker` never emits — but if the wire
            // produced it, it's out of phase too.
            ParentMessage::Conv(
                BrokerToCompositor::Success { .. }
                | BrokerToCompositor::Failure { .. }
                | BrokerToCompositor::SessionOpened
                | BrokerToCompositor::SessionEnded { .. }
                | BrokerToCompositor::RootFd
                | BrokerToCompositor::GreeterSpawned { .. },
            )
            | ParentMessage::Outcome(WorkerOutcome::Success { .. }) => {
                Err(BrokerError::UnexpectedFrame)
            }
        }
    }

    /// Drive one step from the GREETER side (call when the compositor
    /// channel is readable). Valid only in the greeter-await phases;
    /// a readiness otherwise is out-of-phase (fail closed).
    ///
    /// # Errors
    /// [`BrokerError`] on transport failure / out-of-phase frame /
    /// vanished worker.
    pub(crate) fn on_greeter_readable(
        &mut self,
        slot: &AuthSlot,
        compositor: &SeqpacketChannel,
    ) -> Result<RelayStep, BrokerError> {
        let expect_start = match self.phase {
            RelayPhase::AwaitGreeterConvResponse => false,
            RelayPhase::AwaitGreeterStartSession => true,
            RelayPhase::AwaitWorker | RelayPhase::SessionRunning => {
                return Err(BrokerError::UnexpectedFrame);
            }
        };
        let frame = compositor.recv::<CompositorToBroker>()?;
        wire_trace::emit(wire_trace::Direction::Recv, &frame);
        match (&frame, expect_start) {
            (CompositorToBroker::ConvResponse { .. }, false)
            | (CompositorToBroker::StartSession { .. }, true) => {
                slot.current()
                    .ok_or(BrokerError::WorkerGone)?
                    .channel()
                    .send(&frame)?;
                // The worker can enter pam_open_session immediately.
                // Waiting for SessionOpened would leave a race here.
                self.session_started |= expect_start;
                self.phase = RelayPhase::AwaitWorker;
                Ok(RelayStep::Continue)
            }
            (CompositorToBroker::Cancel, _) => Ok(RelayStep::Finished(Disposition::Cancelled)),
            _ => Err(BrokerError::UnexpectedFrame),
        }
    }
}

/// Reap the in-flight worker for a terminal disposition (R9: reaped
/// exactly once at every connection-terminal point, no transient
/// zombie). The relay no longer reaps in-step — the caller reaps here,
/// AFTER tearing down the calloop sources, so the source token is gone
/// before the worker fd closes (Amendment A8.2; this is what lets the
/// loop watch the worker fd via a NON-owning borrowed-fd source with
/// no `dup`). `Completed`/`AuthFailed`: the worker `_exit`s after
/// reporting → `reap_current` (waitpid). `Cancelled`: the worker is
/// still blocked (greeter cancelled mid-conversation) → `cancel_current`
/// (SIGKILL + reap). Both idempotent (a no-op if the slot is empty).
fn reap_for_disposition(slot: &mut AuthSlot, disp: &Disposition) {
    match disp {
        Disposition::Completed { .. } | Disposition::AuthFailed { .. } => {
            let _ = slot.reap_current();
        }
        Disposition::Cancelled => {
            let _ = slot.cancel_current();
        }
    }
}

/// The in-flight connection's per-conn state (Amendment A2): the
/// broker OWNS the greeter channel (the relay's send/recv go through
/// it); the two calloop sources are level-triggered readability
/// wakeups over NON-owning [`BorrowedSourceFd`]s (A8.3 — no dup of a
/// privilege-crossing fd) — the real I/O is on the owned channels.
/// A8.2: `drop_active` removes both source tokens (epoll del) BEFORE
/// the slot reap closes the owning fd, so the borrow never dangles.
struct Active {
    /// Detached on relay loss after StartSession. The worker remains
    /// registered and keeps the slot occupied through PAM teardown.
    greeter: Option<(SeqpacketChannel, RegistrationToken)>,
    relay: Relay,
    worker_token: RegistrationToken,
}

/// A connection past the SO_PEERCRED gate that has not sent its first
/// frame. The compositor connects as soon as a greeter connects to it
/// and sends `BeginAuth` only when the user submits, so a pending
/// connection can wait indefinitely; the broker reads its first frame
/// only once the fd is readable and never blocks the loop on it.
/// Only root or the relay peer gets this far; [`MAX_PENDING`] bounds
/// what even that peer can hold open.
struct Pending {
    id: u64,
    chan: SeqpacketChannel,
    puid: u32,
    token: RegistrationToken,
}

/// A greeter the broker forked for `SpawnGreeter`. The broker is its
/// parent and reaps it once its pidfd turns readable. It never counts
/// as in flight (see the module doc).
struct SpawnedGreeter {
    handle: WorkerHandle,
    token: RegistrationToken,
}

/// Cap on simultaneously pending connections. The compositor holds at
/// most one per greetd connection (it caps those at 4) plus short-lived
/// `RequestRootFd`/`SpawnGreeter` connections. Past the cap the oldest
/// pending connection is dropped.
const MAX_PENDING: usize = 8;

/// Broker event-loop state (Amendment A2.1): ONE loop multiplexing the
/// systemd listener, the in-flight worker, the greeter, and an
/// idle-exit timer. `slot` is the R5 global single slot; a new
/// connection's `AuthSlot::create` can evict an auth attempt
/// (A2.3) — reachable ONLY because the listener stays armed while a
/// connection is in flight (the serial loop could not do this).
struct BrokerLoop {
    slot: AuthSlot,
    pam_service: String,
    listener_fd: RawFd,
    active: Option<Active>,
    /// Admitted connections whose first frame has not arrived yet,
    /// oldest first. See [`Pending`].
    pending: VecDeque<Pending>,
    next_pending_id: u64,
    /// Greeters forked for `SpawnGreeter` that have not exited yet.
    greeters: Vec<SpawnedGreeter>,
    /// `Some(t)` since the broker last had nothing in flight (no
    /// active or pending connection); `None` while a connection is in
    /// flight. Drives the A2.2 idle-exit.
    idle_since: Option<Instant>,
    loop_handle: calloop::LoopHandle<'static, Self>,
    loop_signal: LoopSignal,
    running: bool,
    /// Rate-limiter for the `RequestRootFd` refusal log. An
    /// unprivileged peer can spam the SO_PEERCRED gate by repeatedly
    /// connecting and sending the frame; without a limiter every
    /// refused attempt would emit a journal line. See
    /// [`RefusalLog::record_refusal`].
    refusal_log: RefusalLog,
}

/// Token-bucket-ish suppressor for the `RequestRootFd` refusal log.
/// Keyed by peer uid (the uid the SO_PEERCRED check refused), it
/// records one log line per peer per `SUPPRESS_WINDOW`, including a
/// suppressed-count summary when the window rolls over. Bounds
/// journald spam from a peer in a tight `connect + RequestRootFd +
/// disconnect` loop while still surfacing first-occurrence and
/// periodic re-occurrence.
#[derive(Default)]
struct RefusalLog {
    per_puid: std::collections::HashMap<u32, RefusalState>,
}

struct RefusalState {
    last_logged: Instant,
    suppressed: u32,
}

impl RefusalLog {
    /// 1-minute log-suppression window per peer uid. Long enough to
    /// dampen a serious spam attempt; short enough that occasional
    /// "is the gate still refusing?" debugging finds a line.
    const SUPPRESS_WINDOW: Duration = Duration::from_mins(1);

    /// Record a refused connection or root-fd request and emit the
    /// log line iff this peer hasn't logged within the suppression
    /// window. On window roll-over the line carries a
    /// `(+N suppressed in last <window>s)` summary.
    fn record_refusal(&mut self, puid: u32, allowed_uid: u32) {
        let now = Instant::now();
        let entry = self.per_puid.entry(puid).or_insert_with(|| RefusalState {
            // Initialise as if the last log were one window ago, so
            // the very first refusal from this peer logs immediately.
            // `checked_sub` defends against the (theoretically
            // possible but vanishingly unlikely) case where `now`
            // is less than the suppression window since process
            // start — in that case fall back to `now`, which
            // suppresses the first refusal-log line (harmless).
            last_logged: now
                .checked_sub(Self::SUPPRESS_WINDOW + Duration::from_secs(1))
                .unwrap_or(now),
            suppressed: 0,
        });
        if now.duration_since(entry.last_logged) >= Self::SUPPRESS_WINDOW {
            let reason = if allowed_uid == 0 {
                format!("RequestRootFd refused: peer uid {puid} is not root")
            } else {
                format!(
                    "connection refused: peer uid {puid} is neither root nor relay_peer_uid {allowed_uid}"
                )
            };
            if entry.suppressed > 0 {
                tracing_log(&format!(
                    "{reason} (+{} suppressed in last {}s)",
                    entry.suppressed,
                    Self::SUPPRESS_WINDOW.as_secs()
                ));
            } else {
                tracing_log(&reason);
            }
            entry.last_logged = now;
            entry.suppressed = 0;
        } else {
            entry.suppressed = entry.suppressed.saturating_add(1);
        }
    }
}

impl BrokerLoop {
    fn new(
        listener_fd: RawFd,
        relay_peer_uid: u32,
        pam_service: String,
        loop_handle: calloop::LoopHandle<'static, Self>,
        loop_signal: LoopSignal,
    ) -> Self {
        Self {
            slot: AuthSlot::with_defaults(relay_peer_uid),
            pam_service,
            listener_fd,
            active: None,
            pending: VecDeque::new(),
            next_pending_id: 0,
            greeters: Vec::new(),
            idle_since: Some(Instant::now()),
            loop_handle,
            loop_signal,
            running: true,
            refusal_log: RefusalLog::default(),
        }
    }

    /// Watch a greeter forked for `SpawnGreeter` so it is reaped when
    /// it exits. A8.3: the source borrows the pidfd `handle` owns, and
    /// its token is removed before the handle drops (A8.2).
    fn track_greeter(&mut self, handle: WorkerHandle) -> io::Result<()> {
        let pid = handle.pid;
        let token = self
            .loop_handle
            .insert_source(
                Generic::new(
                    BorrowedSourceFd::new(handle.pidfd().as_raw_fd()),
                    Interest::READ,
                    Mode::Level,
                ),
                move |_, _, bl: &mut Self| {
                    // Reap after calloop unregisters this source, as in
                    // `admit_one`.
                    bl.loop_handle
                        .insert_idle(move |bl: &mut Self| bl.reap_greeter(pid));
                    Ok(PostAction::Remove)
                },
            )
            .map_err(|e| io::Error::other(format!("insert greeter pidfd source: {e}")))?;
        self.greeters.push(SpawnedGreeter { handle, token });
        Ok(())
    }

    /// A tracked greeter exited: SIGKILL its process group, then reap
    /// it. The greeter `setsid`s, so its pid is its process group id,
    /// and the group holds only processes of the greeter's session.
    /// Until the reap the greeter is a zombie whose pid cannot be
    /// reused, so the pid is also a unique key here and the group
    /// signal reaches only what the greeter left behind.
    fn reap_greeter(&mut self, pid: u32) {
        let Some(pos) = self.greeters.iter().position(|g| g.handle.pid == pid) else {
            return;
        };
        let g = self.greeters.swap_remove(pos);
        match i32::try_from(pid) {
            Ok(raw) => {
                if let Err(e) = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(raw),
                    nix::sys::signal::Signal::SIGKILL,
                ) && e != nix::errno::Errno::ESRCH
                {
                    tracing_log(&format!(
                        "killing greeter {pid}'s process group failed: {e}"
                    ));
                }
            }
            Err(_) => tracing_log(&format!("greeter pid {pid} out of range")),
        }
        match g.handle.wait() {
            Ok(status) => tracing_log(&format!("greeter {pid} exited: {status:?}")),
            Err(e) => tracing_log(&format!("reaping greeter {pid} failed: {e}")),
        }
    }

    /// Active sources are removed outside their callbacks (A8.2).
    fn detach_greeter(&mut self) {
        if let Some((chan, token)) = self.active.as_mut().and_then(|a| a.greeter.take()) {
            self.loop_handle.remove(token);
            drop(chan);
        }
    }

    fn drop_active(&mut self) {
        self.detach_greeter();
        if let Some(a) = self.active.take() {
            self.loop_handle.remove(a.worker_token);
        }
        self.arm_idle_if_quiet();
    }

    /// Whether any connection is in flight (active or pending).
    fn has_connection(&self) -> bool {
        self.active.is_some() || !self.pending.is_empty()
    }

    /// Start the idle window if nothing is in flight.
    fn arm_idle_if_quiet(&mut self) {
        if !self.has_connection() {
            self.idle_since = Some(Instant::now());
        }
    }

    /// A pending connection's fd became readable: take it out of
    /// `pending`, read its first frame, and activate it if that frame
    /// is `BeginAuth`. Runs as an idle callback, after calloop has
    /// unregistered the connection's pending source (A8.2: the source
    /// is gone before the fd is closed or registered again).
    fn first_frame_ready(&mut self, id: u64) {
        let Some(pos) = self.pending.iter().position(|p| p.id == id) else {
            return;
        };
        let Some(p) = self.pending.remove(pos) else {
            return;
        };
        match dispatch_first_frame(&p.chan, p.puid, self) {
            FirstFrame::BeginAuth { username } => {
                if let Err(e) = activate(self, p.chan, p.puid, &username) {
                    tracing_log(&format!("activating connection failed: {e}"));
                }
            }
            FirstFrame::GreeterSpawned(handle) => {
                if let Err(e) = self.track_greeter(handle) {
                    tracing_log(&format!("tracking spawned greeter failed: {e}"));
                }
            }
            FirstFrame::Handled => {}
        }
        self.arm_idle_if_quiet();
    }

    /// A step can drop either borrowed fd. Run it after the source
    /// callback returns so calloop unregisters before close. Discard
    /// stale readiness if an earlier callback replaced the auth attempt.
    fn queue_step(&self, worker_side: bool) {
        let Some(token) = self.active.as_ref().map(|a| a.worker_token) else {
            return;
        };
        self.loop_handle.insert_idle(move |bl| {
            if bl.active.as_ref().is_some_and(|a| a.worker_token == token) {
                bl.step(worker_side);
            }
        });
    }

    /// Drive one relay step for whichever side fired.
    fn step(&mut self, worker_side: bool) {
        let Some(a) = self.active.as_mut() else {
            return;
        };
        let Some((greeter, _)) = &a.greeter else {
            if worker_side {
                self.drain_session();
            }
            return;
        };
        let res = if worker_side {
            a.relay.on_worker_readable(&self.slot, greeter)
        } else {
            a.relay.on_greeter_readable(&self.slot, greeter)
        };
        match res {
            Ok(RelayStep::Continue) => {}
            Err(_) | Ok(RelayStep::Finished(Disposition::Cancelled)) if a.relay.session_started => {
                tracing_log("session relay lost; waiting for PAM teardown");
                self.detach_greeter();
                // A prompt may already be waiting for a response. Give
                // the worker EOF on reads but keep draining its output.
                if let Some(worker) = self.slot.current() {
                    worker.finish_input();
                }
            }
            Ok(RelayStep::Finished(disp)) => {
                tracing_log(&format!("connection ended: {disp:?}"));
                self.drop_active();
                reap_for_disposition(&mut self.slot, &disp);
            }
            Err(e) => {
                tracing_log(&format!("connection error: {e}"));
                self.drop_active();
                let _ = self.slot.cancel_current();
            }
        }
    }

    /// Consume one detached worker message per readiness, dropping any
    /// attached leader pidfd. Only reap at EOF, after the handle owner
    /// has finished. Never wait synchronously for the leader here.
    fn drain_session(&mut self) {
        let Some(worker) = self.slot.current() else {
            return;
        };
        match recv_frame_with_fd::<ParentMessage>(worker.channel()) {
            Ok(_) => {}
            Err(TransportError::Closed) => {
                self.drop_active();
                let _ = self.slot.reap_current();
            }
            Err(e) => tracing_log(&format!("draining session worker: {e}")),
        }
    }
}

impl Drop for BrokerLoop {
    /// A8.2 on exit: unregister every source before the fields that own
    /// their fds drop. Greeters are not reaped; they outlive the broker.
    fn drop(&mut self) {
        self.drop_active();
        for p in self.pending.drain(..) {
            self.loop_handle.remove(p.token);
        }
        for g in self.greeters.drain(..) {
            self.loop_handle.remove(g.token);
        }
    }
}

// Stderr is the unit's journal (Type=notify service). No tracing dep
// in this crate; a thin eprintln keeps the broker dependency-light.
fn tracing_log(msg: &str) {
    eprintln!("halmasuit-session: {msg}");
}

/// Serve a `CompositorToBroker::RequestRootFd` frame: SO_PEERCRED-
/// gate the request, then attach `/proc/self/root` to a
/// `BrokerToCompositor::RootFd` reply via SCM_RIGHTS.
///
/// Phase B v2 cross-pivot per-process-root migration: halmasuit
/// inherits the initramfs's process-root through `switch_root`; the
/// broker (in rootfs's process-root) hands its `/proc/self/root` over
/// so halmasuit can `fchdir(fd) + chroot(".")` into rootfs's view
/// before binding the post-pivot greetd listener / spawning the
/// greeter / dropping privileges.
///
/// Only a uid-0 peer may request this boot handoff. The compositor
/// does it before dropping privileges and losing CAP_SYS_CHROOT.
///
/// The connection is dedicated to the root-fd transfer; the caller
/// closes it after this returns (either we sent the fd, or we
/// refused — no further frames are expected on this channel).
fn serve_root_fd_request(greeter: &SeqpacketChannel, puid: u32, refusal_log: &mut RefusalLog) {
    if puid != 0 {
        refusal_log.record_refusal(puid, 0);
        return;
    }
    match std::fs::File::open("/proc/self/root") {
        Ok(root) => {
            use std::os::fd::AsFd;
            wire_trace::emit(wire_trace::Direction::Send, &BrokerToCompositor::RootFd);
            if let Err(e) =
                send_frame_with_fd(greeter, &BrokerToCompositor::RootFd, Some(root.as_fd()))
            {
                tracing_log(&format!("send RootFd failed: {e:?}"));
            }
        }
        Err(e) => {
            tracing_log(&format!("open /proc/self/root failed: {e}"));
        }
    }
}

/// Outcome of the first-frame dispatch in [`BrokerLoop::first_frame_ready`].
enum FirstFrame {
    /// The frame is `BeginAuth` — the caller proceeds to slot creation.
    BeginAuth { username: String },
    /// The frame was `SpawnGreeter` and a greeter was forked; the
    /// caller tracks it until it exits.
    GreeterSpawned(WorkerHandle),
    /// The frame was a transient request (`RequestRootFd`, or a
    /// refused `SpawnGreeter`), fully served by its handler, OR the frame was
    /// unexpected / unreadable. Either way, the connection has been
    /// handled and the caller drops it.
    Handled,
}

/// Read and dispatch the first frame of a pending connection; called
/// only once its fd is readable, so the `recv` never blocks. All
/// transient-connection handlers (`RequestRootFd`, `SpawnGreeter`) run
/// inline; the `BeginAuth` path returns up so the caller can proceed
/// to slot creation.
fn dispatch_first_frame(greeter: &SeqpacketChannel, puid: u32, bl: &mut BrokerLoop) -> FirstFrame {
    let received = greeter.recv::<CompositorToBroker>();
    if let Ok(ref incoming) = received {
        wire_trace::emit(wire_trace::Direction::Recv, incoming);
    }
    match received {
        Ok(CompositorToBroker::BeginAuth { service, username }) => {
            // The wire field is a consistency check only. Refuse a
            // mismatch before touching the slot or an existing relay.
            if service != bl.pam_service {
                let _ = greeter.send(&BrokerToCompositor::Failure {
                    reason: "PAM service mismatch".into(),
                });
                return FirstFrame::Handled;
            }
            FirstFrame::BeginAuth { username }
        }
        Ok(CompositorToBroker::RequestRootFd) => {
            serve_root_fd_request(greeter, puid, &mut bl.refusal_log);
            FirstFrame::Handled
        }
        Ok(CompositorToBroker::SpawnGreeter) => serve_spawn_greeter_request(
            greeter,
            puid,
            bl.slot.relay_peer_uid(),
            &mut bl.refusal_log,
        )
        .map_or(FirstFrame::Handled, FirstFrame::GreeterSpawned),
        Ok(_) => {
            tracing_log("first frame was not BeginAuth; dropping connection");
            FirstFrame::Handled
        }
        Err(e) => {
            tracing_log(&format!("reading BeginAuth failed: {e}"));
            FirstFrame::Handled
        }
    }
}

/// Serve a `CompositorToBroker::SpawnGreeter` frame (Epic #47 R1):
/// SO_PEERCRED-gate the peer and resolve greeter identity from the
/// broker's OWN env (NEVER from the frame — compositor is the
/// unprivileged peer and asserts no policy), fork-then-drop a child
/// to the greeter uid, return a `BrokerToCompositor::GreeterSpawned`
/// reply with the spawned pid AND its pidfd attached via SCM_RIGHTS,
/// and return the greeter's handle so the broker reaps it on exit.
///
/// Errors are logged + the connection is closed (compositor's spawn
/// request just doesn't get fulfilled). No further frames are
/// expected on this channel; it's a dedicated transient connection.
///
/// The fork-then-drop machinery lives in [`crate::worker::spawn_greeter`]
/// next to [`crate::worker::spawn_session_leader`] (same safety
/// posture: pre-fork gate, no-alloc privileged window, child never
/// returns into Rust). Env lookup keys mirror the existing pre-drop
/// `spawn_greeter` in `halmasuit/src/main.rs` so the same NixOS
/// module sets both unit's `Environment=`.
fn serve_spawn_greeter_request(
    greeter: &SeqpacketChannel,
    puid: u32,
    relay_peer_uid: u32,
    refusal_log: &mut RefusalLog,
) -> Option<WorkerHandle> {
    use std::os::fd::AsFd;

    use crate::worker::spawn_greeter;

    if puid != 0 && puid != relay_peer_uid {
        refusal_log.record_refusal(puid, relay_peer_uid);
        return None;
    }

    let spec = match greeter_spec_from_env() {
        Ok(s) => s,
        Err(e) => {
            tracing_log(&format!(
                "greeter spec from env failed: {e}; refusing SpawnGreeter"
            ));
            return None;
        }
    };

    match spawn_greeter(&spec) {
        Ok(handle) => {
            // pid is informational; pidfd is authority (CLAUDE.md hard
            // rule: no raw leader pid in frame, signal capability via
            // SCM_RIGHTS pidfd). i32 narrowing: pids are positive
            // 31-bit values on linux; the wire type is i32.
            let pid = i32::try_from(handle.pid).unwrap_or(-1);
            wire_trace::emit(
                wire_trace::Direction::Send,
                &BrokerToCompositor::GreeterSpawned { pid },
            );
            if let Err(e) = send_frame_with_fd(
                greeter,
                &BrokerToCompositor::GreeterSpawned { pid },
                Some(handle.pidfd().as_fd()),
            ) {
                tracing_log(&format!("send GreeterSpawned failed: {e:?}"));
            }
            // The SCM_RIGHTS send gave the compositor its own pidfd;
            // the broker keeps this one to reap the greeter.
            Some(handle)
        }
        Err(e) => {
            tracing_log(&format!("spawn_greeter failed: {e}"));
            None
        }
    }
}

/// Resolve the greeter spec from the broker's own env.
///
/// The compositor never asserts spawn policy; the broker reads
/// `HALMASUIT_GREETER_UID`, `HALMASUIT_GREETER_COMMAND`,
/// `HALMASUIT_GREETER_GID`, `HALMASUIT_GREETER_NAME`,
/// `HALMASUIT_GREETER_HOME`, `HALMASUIT_GREETD_SOCKET` from its own
/// process env (set by the NixOS module's `Environment=` directive
/// on the broker unit).
fn greeter_spec_from_env() -> Result<crate::worker::GreeterSpec, String> {
    use std::path::PathBuf;

    let uid = std::env::var("HALMASUIT_GREETER_UID")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or("HALMASUIT_GREETER_UID missing or unparsable")?;
    let command_str = std::env::var("HALMASUIT_GREETER_COMMAND").unwrap_or_default();
    if command_str.is_empty() {
        return Err("HALMASUIT_GREETER_COMMAND empty".to_owned());
    }
    // gid defaults to uid (matches existing pre-drop spawn_greeter
    // fallback when getpwuid fails and HALMASUIT_GREETER_GID is unset).
    let gid = std::env::var("HALMASUIT_GREETER_GID")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(uid);
    let name = std::env::var("HALMASUIT_GREETER_NAME")
        .unwrap_or_else(|_| format!("halmasuit-greeter-{uid}"));
    let home = PathBuf::from(
        std::env::var("HALMASUIT_GREETER_HOME").unwrap_or_else(|_| "/var/empty".to_owned()),
    );
    // GREETD_SOCK must match what halmasuit's setup_greetd_listener
    // bound to. The NixOS module sets HALMASUIT_GREETD_SOCKET to the
    // same value on BOTH the broker unit AND the compositor unit's
    // Environment= directive, so reading it from broker env is
    // equivalent to reading it from compositor env.
    let greetd_sock = std::env::var("HALMASUIT_GREETD_SOCKET")
        .unwrap_or_else(|_| "/run/halmasuit/greetd.sock".to_owned());
    Ok(crate::worker::GreeterSpec {
        uid,
        gid,
        name,
        home,
        command: PathBuf::from(command_str),
        greetd_sock,
    })
}

/// Accept and admit ONE pending connection on `listener_fd`.
///
/// `listener_fd` is already O_NONBLOCK. `Ok(true)` = a connection was
/// admitted as [`Pending`] (or cleanly rejected); `Ok(false)` = nothing
/// to accept (`EWOULDBLOCK`). The first frame is read later, when the
/// connection is readable ([`BrokerLoop::first_frame_ready`]).
fn admit_one(bl: &mut BrokerLoop) -> io::Result<bool> {
    let greeter = match accept_seqpacket(bl.listener_fd) {
        Ok(c) => c,
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
        Err(e) => return Err(e),
    };
    let puid = match peer_uid(&greeter) {
        Ok(u) => u,
        Err(e) => {
            tracing_log(&format!("peer_uid failed; dropping connection: {e}"));
            return Ok(true);
        }
    };
    // The filesystem socket is private to the relay. The abstract
    // initrd socket has no mode bits. Reject peers before the
    // connection gets a loop source or a pending slot, so a peer
    // outside {root, relay_peer_uid} costs only an accept+getsockopt
    // round-trip and can never occupy one of the MAX_PENDING slots.
    // Per-uid refusal-log bounds the matching log spam.
    //
    // Root performs the boot handoff. Each request still has its own
    // authorization check after dispatch.
    let relay_uid = bl.slot.relay_peer_uid();
    if puid != 0 && puid != relay_uid {
        bl.refusal_log.record_refusal(puid, relay_uid);
        return Ok(true);
    }
    if bl.pending.len() >= MAX_PENDING
        && let Some(old) = bl.pending.pop_front()
    {
        bl.loop_handle.remove(old.token);
        tracing_log("pending connection cap reached; dropped the oldest");
    }
    let id = bl.next_pending_id;
    bl.next_pending_id += 1;
    // A8.3: a NON-owning borrowed-fd source; `Pending` owns the fd and
    // its token is removed before the fd closes (A8.2).
    let token = bl
        .loop_handle
        .insert_source(
            Generic::new(
                BorrowedSourceFd::new(greeter.as_fd().as_raw_fd()),
                Interest::READ,
                Mode::Level,
            ),
            move |_, _, bl: &mut BrokerLoop| {
                // A source that removes itself is unregistered only
                // after its callback returns, so the connection is
                // handled in an idle callback, which runs after that.
                bl.loop_handle
                    .insert_idle(move |bl: &mut BrokerLoop| bl.first_frame_ready(id));
                Ok(PostAction::Remove)
            },
        )
        .map_err(|e| io::Error::other(format!("insert pending source: {e}")))?;
    bl.pending.push_back(Pending {
        id,
        chan: greeter,
        puid,
        token,
    });
    bl.idle_since = None;
    Ok(true)
}

/// Make `greeter` the in-flight connection for its `BeginAuth`: spawn
/// the session worker in the slot (evicting prior auth only, A2.3) and
/// arm the relay's worker and greeter sources.
fn activate(
    bl: &mut BrokerLoop,
    greeter: SeqpacketChannel,
    puid: u32,
    username: &str,
) -> io::Result<()> {
    if bl.active.as_ref().is_some_and(|a| a.relay.session_started) {
        let _ = greeter.send(&BrokerToCompositor::Failure {
            reason: "session already active".into(),
        });
        return Ok(());
    }
    // A new auth attempt can supersede another. Drop the old
    // loop sources BEFORE create() so a stale readiness can't fire
    // against the worker create() is about to SIGKILL.
    bl.drop_active();
    if let Err(e) = bl
        .slot
        .create(puid, || spawn_session_worker(&bl.pam_service, username))
    {
        tracing_log(&format!("auth slot refused: {e:?}"));
        return Ok(());
    }
    arm_relay(bl, greeter)
}

fn arm_relay(bl: &mut BrokerLoop, greeter: SeqpacketChannel) -> io::Result<()> {
    // A8.3: hand calloop NON-owning borrowed-fd sources — the broker
    // never dups a privilege-crossing fd. The slot's worker channel
    // and the broker-owned greeter channel remain the sole owners;
    // `drop_active` removes these source tokens before either fd is
    // closed (A8.2), so the raw fds the sources alias never dangle.
    let Some(worker_raw) = bl.slot.current().map(|i| i.channel().as_fd().as_raw_fd()) else {
        tracing_log("worker vanished immediately after create");
        let _ = bl.slot.cancel_current();
        return Ok(());
    };
    let worker_src = BorrowedSourceFd::new(worker_raw);
    let greeter_src = BorrowedSourceFd::new(greeter.as_fd().as_raw_fd());
    let worker_token = bl
        .loop_handle
        .insert_source(
            Generic::new(worker_src, Interest::READ, Mode::Level),
            |_, _, bl: &mut BrokerLoop| {
                bl.queue_step(true);
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| io::Error::other(format!("insert worker source: {e}")))?;
    let greeter_token = bl
        .loop_handle
        .insert_source(
            Generic::new(greeter_src, Interest::READ, Mode::Level),
            |_, _, bl: &mut BrokerLoop| {
                bl.queue_step(false);
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| {
            bl.loop_handle.remove(worker_token);
            io::Error::other(format!("insert greeter source: {e}"))
        })?;
    bl.idle_since = None;
    bl.active = Some(Active {
        greeter: Some((greeter, greeter_token)),
        relay: Relay::new(),
        worker_token,
    });
    Ok(())
}

/// Run the Epic-R6 / Amendment-A2 broker event loop.
///
/// `listener_fd` is the validated systemd activation socket;
/// `relay_peer_uid` is the SO_PEERCRED-authorized peer. Returns when
/// SIGTERM/SIGINT or the idle-exit fires — the process then exits 0
/// and the unit deactivates (no standing root; PID1's retained socket
/// re-activates on the next connection).
///
/// # Errors
///
/// [`io::Error`] if the broker unit's `HALMASUIT_PAM_SERVICE` is
/// missing or invalid, on event-loop setup failure or a fatal accept error.
pub fn run_broker(listener_fd: RawFd, relay_peer_uid: u32) -> io::Result<()> {
    let service = std::env::var("HALMASUIT_PAM_SERVICE")
        .ok()
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "missing or invalid HALMASUIT_PAM_SERVICE",
            )
        })?;
    run_broker_loop(listener_fd, relay_peer_uid, service, IDLE_EXIT)
}

/// Inject the broker service and idle window so tests leave the
/// process environment alone and can observe idle exit promptly.
fn run_broker_loop(
    listener_fd: RawFd,
    relay_peer_uid: u32,
    pam_service: String,
    idle_exit: Duration,
) -> io::Result<()> {
    let mut event_loop: EventLoop<'static, BrokerLoop> =
        EventLoop::try_new().map_err(io::Error::other)?;
    let loop_handle = event_loop.handle();
    let loop_signal = event_loop.get_signal();

    // Adopt the systemd listener fd (the only fd adoption — quarantined
    // in `worker`), then make it non-blocking via its safe `AsFd` so
    // the listener callback and the idle race-drain never block in
    // accept(2). No unsafe here.
    let listener_src = own_raw_fd(listener_fd);
    nix::fcntl::fcntl(
        listener_src.as_fd(),
        nix::fcntl::FcntlArg::F_SETFL(nix::fcntl::OFlag::O_NONBLOCK),
    )
    .map_err(io::Error::from)?;
    loop_handle
        .insert_source(
            Generic::new(listener_src, Interest::READ, Mode::Level),
            |_, _, bl: &mut BrokerLoop| {
                // Drain all pending connections; each admit may evict
                // the prior (Amendment A2.3).
                loop {
                    match admit_one(bl) {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(e) => {
                            tracing_log(&format!("accept failed: {e}"));
                            break;
                        }
                    }
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| io::Error::other(format!("insert listener source: {e}")))?;

    loop_handle
        .insert_source(
            calloop::signals::Signals::new(&[
                calloop::signals::Signal::SIGTERM,
                calloop::signals::Signal::SIGINT,
            ])
            .map_err(io::Error::other)?,
            |_, &mut (), bl: &mut BrokerLoop| {
                bl.running = false;
                bl.loop_signal.stop();
            },
        )
        .map_err(|e| io::Error::other(format!("insert signal source: {e}")))?;

    let mut bl = BrokerLoop::new(
        listener_fd,
        relay_peer_uid,
        pam_service,
        loop_handle,
        loop_signal,
    );

    while bl.running {
        event_loop
            .dispatch(Some(Duration::from_secs(1)), &mut bl)
            .map_err(io::Error::other)?;
        let elapsed = bl.idle_since.is_some_and(|t| t.elapsed() >= idle_exit);
        if should_idle_exit(bl.has_connection(), elapsed) {
            // Race-drain (Amendment A2.2): one last non-blocking
            // accept; if a connection slipped in, service it and stay.
            match admit_one(&mut bl) {
                Ok(true) => {}
                Ok(false) => {
                    tracing_log("idle window elapsed; exiting (unit deactivates)");
                    break;
                }
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot::AuthSlot;
    use crate::transport::SeqpacketChannel;
    use crate::worker::{WorkerOutcome, spawn_worker};
    use halmasuit_session_ipc::{
        BrokerToCompositor, CompositorToBroker, DisplayStyle, PromptStyle, Secret, SessionOutcome,
    };
    use nix::sys::socket::{AddressFamily, SockFlag, SockType, socketpair};
    use std::thread;
    use std::time::Duration;

    const GREETER: u32 = 1000;
    const TEST_SERVICE: &str = "halmasuit-broker-test";

    fn pair() -> (SeqpacketChannel, SeqpacketChannel) {
        let (a, b) = socketpair(
            AddressFamily::Unix,
            SockType::SeqPacket,
            None,
            SockFlag::empty(),
        )
        .expect("socketpair");
        (SeqpacketChannel::new(a), SeqpacketChannel::new(b))
    }

    /// Test harness: drive a fresh [`Relay`] to a terminal
    /// [`Disposition`] turn-by-turn, EXACTLY as the production calloop
    /// loop's [`BrokerLoop::step`] does (phase-dispatch the step
    /// methods; on a terminal step reap via the same
    /// `reap_for_disposition`/`cancel_current` the loop uses). This is
    /// the test-only end-to-end orchestration of the SAME step methods
    /// `run_broker` calls — there is NO production turn-based driver
    /// (the old `relay`/`handle_connection` are deleted; the loop is
    /// the sole production driver).
    fn drive(
        slot: &mut AuthSlot,
        compositor: &SeqpacketChannel,
    ) -> Result<Disposition, BrokerError> {
        let mut r = Relay::new();
        loop {
            let step = match r.phase() {
                RelayPhase::AwaitWorker | RelayPhase::SessionRunning => {
                    r.on_worker_readable(slot, compositor)
                }
                RelayPhase::AwaitGreeterConvResponse | RelayPhase::AwaitGreeterStartSession => {
                    r.on_greeter_readable(slot, compositor)
                }
            };
            match step {
                Ok(RelayStep::Continue) => {}
                Ok(RelayStep::Finished(d)) => {
                    // Same as the loop's `step()`: caller reaps once at
                    // the terminal point (A8.6 — the relay step never
                    // reaps in-step).
                    reap_for_disposition(slot, &d);
                    return Ok(d);
                }
                Err(e) => {
                    // This driver only covers errors during auth.
                    // Detached sessions are exercised through BrokerLoop.
                    assert!(!r.session_started);
                    let _ = slot.cancel_current();
                    return Err(e);
                }
            }
        }
    }

    /// End-to-end relay walk of the full Amendment-A1 sequence via the
    /// production step methods (driven by the `drive` harness, the
    /// shape `run_broker` calls them in). Scripted worker child (real
    /// fork, NO libpam — process/relay testing, Epic R12 intact) + a
    /// greeter thread on the compositor end. Asserts R8 `Success`
    /// identity passthrough and A5 one-way `SessionOpened`/
    /// `SessionEnded` forwarding.
    #[test]
    fn relay_full_lifecycle_auth_then_session() {
        let mut slot = AuthSlot::new(GREETER, 5, Duration::from_secs(10));
        slot.create(GREETER, || {
            spawn_worker(|w| {
                // worker → broker → greeter: one prompt.
                w.send(&BrokerToCompositor::ConvPrompt {
                    style: PromptStyle::Secret,
                    message: "PW: ".into(),
                })
                .unwrap();
                let resp: CompositorToBroker = w.recv().unwrap();
                assert!(matches!(resp, CompositorToBroker::ConvResponse { .. }));
                // A1.1: auth ok, then BLOCK for the spec.
                w.send(&WorkerOutcome::AuthOk {
                    username: "alice".into(),
                    uid: 1000,
                    gid: 1000,
                })
                .unwrap();
                let spec: CompositorToBroker = w.recv().unwrap();
                assert!(matches!(spec, CompositorToBroker::StartSession { .. }));
                w.send(&WorkerOutcome::SessionOpened {
                    username: "alice".into(),
                    uid: 1000,
                    gid: 1000,
                })
                .unwrap();
                w.send(&WorkerOutcome::SessionEnded {
                    outcome: SessionOutcome::Exited { code: 0 },
                })
                .unwrap();
            })
        })
        .unwrap();

        let (greeter, broker_end) = pair();
        let gt = thread::spawn(move || {
            let p: BrokerToCompositor = greeter.recv().unwrap();
            assert_eq!(
                p,
                BrokerToCompositor::ConvPrompt {
                    style: PromptStyle::Secret,
                    message: "PW: ".into()
                }
            );
            greeter
                .send(&CompositorToBroker::ConvResponse {
                    response: Secret::new("pw".into()),
                })
                .unwrap();
            // Amendment A1: Success carries the worker's PAM-resolved
            // identity; the greeter then sends StartSession.
            let s: BrokerToCompositor = greeter.recv().unwrap();
            assert_eq!(
                s,
                BrokerToCompositor::Success {
                    username: "alice".into(),
                    uid: 1000,
                    gid: 1000
                }
            );
            greeter
                .send(&CompositorToBroker::StartSession {
                    cmd: vec!["/bin/sh".into()],
                    env: vec![],
                })
                .unwrap();
            // Amendment A5: the broker forwards the lifecycle frames
            // one-way; the greeter (compositor) consumes them.
            assert_eq!(
                greeter.recv::<BrokerToCompositor>().unwrap(),
                BrokerToCompositor::SessionOpened
            );
            assert_eq!(
                greeter.recv::<BrokerToCompositor>().unwrap(),
                BrokerToCompositor::SessionEnded {
                    outcome: SessionOutcome::Exited { code: 0 },
                }
            );
        });

        let disp = drive(&mut slot, &broker_end).expect("relay ok");
        assert_eq!(
            disp,
            Disposition::Completed {
                outcome: SessionOutcome::Exited { code: 0 }
            }
        );
        assert!(slot.current().is_none(), "slot reaped after SessionEnded");
        gt.join().unwrap();
    }

    /// Amendment A5: the broker FORWARDS the session-lifecycle outcomes
    /// to the greeter as one-way `BrokerToCompositor::SessionOpened` /
    /// `SessionEnded{outcome}` frames (crash-vs-clean preserved). The
    /// compositor is a pure sink — it never sends a lifecycle frame.
    /// Scripted-worker socketpair (NOT a PAM mock — Epic R12).
    #[test]
    fn relay_emits_session_lifecycle_frames_to_greeter() {
        let mut slot = AuthSlot::new(GREETER, 5, Duration::from_secs(10));
        slot.create(GREETER, || {
            spawn_worker(|w| {
                w.send(&WorkerOutcome::AuthOk {
                    username: "alice".into(),
                    uid: 1000,
                    gid: 1000,
                })
                .unwrap();
                let spec: CompositorToBroker = w.recv().unwrap();
                assert!(matches!(spec, CompositorToBroker::StartSession { .. }));
                w.send(&WorkerOutcome::SessionOpened {
                    username: "alice".into(),
                    uid: 1000,
                    gid: 1000,
                })
                .unwrap();
                // Signalled exit → crash-vs-clean must survive to the
                // wire frame (GDM SESSION_DIED; not collapsed).
                w.send(&WorkerOutcome::SessionEnded {
                    outcome: SessionOutcome::Signaled { signal: 9 },
                })
                .unwrap();
            })
        })
        .unwrap();

        let (greeter, broker_end) = pair();
        let gt = thread::spawn(move || {
            let s: BrokerToCompositor = greeter.recv().unwrap();
            assert_eq!(
                s,
                BrokerToCompositor::Success {
                    username: "alice".into(),
                    uid: 1000,
                    gid: 1000,
                }
            );
            greeter
                .send(&CompositorToBroker::StartSession {
                    cmd: vec!["/bin/sh".into()],
                    env: vec![],
                })
                .unwrap();
            assert_eq!(
                greeter.recv::<BrokerToCompositor>().unwrap(),
                BrokerToCompositor::SessionOpened
            );
            assert_eq!(
                greeter.recv::<BrokerToCompositor>().unwrap(),
                BrokerToCompositor::SessionEnded {
                    outcome: SessionOutcome::Signaled { signal: 9 },
                }
            );
        });

        let disp = drive(&mut slot, &broker_end).expect("relay ok");
        assert_eq!(
            disp,
            Disposition::Completed {
                outcome: SessionOutcome::Signaled { signal: 9 }
            }
        );
        assert!(slot.current().is_none(), "slot reaped after SessionEnded");
        gt.join().unwrap();
    }

    #[test]
    fn relay_auth_failure_is_relayed_then_reaped() {
        let mut slot = AuthSlot::new(GREETER, 5, Duration::from_secs(10));
        slot.create(GREETER, || {
            spawn_worker(|w| {
                w.send(&WorkerOutcome::Failure {
                    reason: "PAM step failed: status 7".into(),
                })
                .unwrap();
            })
        })
        .unwrap();

        let (greeter, broker_end) = pair();
        let gt = thread::spawn(move || {
            let f: BrokerToCompositor = greeter.recv().unwrap();
            assert_eq!(
                f,
                BrokerToCompositor::Failure {
                    reason: "PAM step failed: status 7".into()
                }
            );
        });

        let disp = drive(&mut slot, &broker_end).expect("relay ok");
        assert!(matches!(disp, Disposition::AuthFailed { .. }));
        assert!(slot.current().is_none());
        gt.join().unwrap();
    }

    // (greeter-cancel-SIGKILLs-the-worker is covered by
    // `step_machine_greeter_cancel_at_conv_finishes_cancelled`, which
    // drives the SAME live step methods — no separate driver test.)

    #[test]
    fn relay_worker_dies_mid_relay_is_reaped_no_zombie() {
        // R9 closure: a worker that exits abruptly mid-relay (drops
        // its channel) makes the broker's next recv error. The
        // connection ends for a transport reason — the slot worker
        // MUST still be reaped exactly once, with no transient zombie
        // lingering until the next create-evict or the ≤30s
        // idle-exit. Scripted-worker socketpair, NOT a PAM mock
        // (Epic R12 — process-supervision testing is not PAM mocking).
        let mut slot = AuthSlot::new(GREETER, 5, Duration::from_secs(10));
        slot.create(GREETER, || {
            spawn_worker(|_w| {
                // Return immediately → _exit(0), dropping the worker
                // channel end. The broker's first recv sees the peer
                // closed (TransportError::Closed) — the worker-died-
                // mid-relay path.
            })
        })
        .unwrap();
        assert!(slot.current().is_some());

        let (_greeter, broker_end) = pair();
        let r = drive(&mut slot, &broker_end);
        assert!(
            matches!(r, Err(BrokerError::Transport(_))),
            "worker death mid-relay surfaces as a transport error: {r:?}"
        );
        assert!(
            slot.current().is_none(),
            "R9: the dead worker was reaped on the transport-error \
             path (no transient zombie)"
        );
    }

    // (SO_PEERCRED relay-peer-gate refusal is owned and directly
    // tested by `AuthSlot::create` — see slot.rs
    // `non_authorized_peer_cannot_create_on_empty_slot` /
    // `non_authorized_peer_cannot_evict_inflight_untouched`. The
    // deleted `handle_connection` only re-mapped that `SlotError`; the
    // gate itself loses no coverage.)

    // ── Amendment A2: the step-driven state machine ──────────────────
    // Same scripted-worker socketpair harness (NOT a PAM mock — R12);
    // these drive the step methods directly, the shape the calloop
    // event loop will call them in.

    #[test]
    fn step_machine_conv_then_response_then_end_transitions_phases() {
        let mut slot = AuthSlot::new(GREETER, 5, Duration::from_secs(10));
        slot.create(GREETER, || {
            spawn_worker(|w| {
                w.send(&BrokerToCompositor::ConvPrompt {
                    style: PromptStyle::Secret,
                    message: "PW: ".into(),
                })
                .unwrap();
                let r: CompositorToBroker = w.recv().unwrap();
                assert!(matches!(r, CompositorToBroker::ConvResponse { .. }));
                w.send(&WorkerOutcome::SessionEnded {
                    outcome: SessionOutcome::Exited { code: 0 },
                })
                .unwrap();
            })
        })
        .unwrap();

        let (greeter, broker_end) = pair();
        let gt = thread::spawn(move || {
            let p: BrokerToCompositor = greeter.recv().unwrap();
            assert!(matches!(p, BrokerToCompositor::ConvPrompt { .. }));
            greeter
                .send(&CompositorToBroker::ConvResponse {
                    response: Secret::new("pw".into()),
                })
                .unwrap();
            // Amendment A5: drain the one-way SessionEnded frame so
            // the broker's send completes (and validate it).
            assert_eq!(
                greeter.recv::<BrokerToCompositor>().unwrap(),
                BrokerToCompositor::SessionEnded {
                    outcome: SessionOutcome::Exited { code: 0 },
                }
            );
        });

        let mut r = Relay::new();
        assert_eq!(r.phase(), RelayPhase::AwaitWorker);
        // worker prompt → forwarded to greeter; await its response.
        assert_eq!(
            r.on_worker_readable(&slot, &broker_end).unwrap(),
            RelayStep::Continue
        );
        assert_eq!(r.phase(), RelayPhase::AwaitGreeterConvResponse);
        // greeter response → forwarded to worker; back to await worker.
        assert_eq!(
            r.on_greeter_readable(&slot, &broker_end).unwrap(),
            RelayStep::Continue
        );
        assert_eq!(r.phase(), RelayPhase::AwaitWorker);
        // worker SessionEnded → terminal. A8.6 caller-reaps contract:
        // the relay step does NOT reap; the loop's `step()` reaps via
        // `reap_for_disposition` AFTER tearing the sources down (A8.2).
        let fin = r.on_worker_readable(&slot, &broker_end).unwrap();
        assert_eq!(
            fin,
            RelayStep::Finished(Disposition::Completed {
                outcome: SessionOutcome::Exited { code: 0 }
            })
        );
        assert!(
            slot.current().is_some(),
            "relay step must NOT reap in-step (A8.6)"
        );
        let RelayStep::Finished(disp) = fin else {
            unreachable!()
        };
        reap_for_disposition(&mut slot, &disp);
        assert!(slot.current().is_none(), "reaped after SessionEnded");
        gt.join().unwrap();
    }

    #[test]
    fn step_machine_greeter_cancel_at_conv_finishes_cancelled() {
        let mut slot = AuthSlot::new(GREETER, 5, Duration::from_secs(10));
        slot.create(GREETER, || {
            spawn_worker(|w| {
                w.send(&BrokerToCompositor::ConvPrompt {
                    style: PromptStyle::Secret,
                    message: "PW: ".into(),
                })
                .unwrap();
                let _: Result<CompositorToBroker, _> = w.recv();
                loop {
                    std::thread::park();
                }
            })
        })
        .unwrap();

        let (greeter, broker_end) = pair();
        let gt = thread::spawn(move || {
            let _p: BrokerToCompositor = greeter.recv().unwrap();
            greeter.send(&CompositorToBroker::Cancel).unwrap();
        });

        let mut r = Relay::new();
        assert_eq!(
            r.on_worker_readable(&slot, &broker_end).unwrap(),
            RelayStep::Continue
        );
        assert_eq!(r.phase(), RelayPhase::AwaitGreeterConvResponse);
        let fin = r.on_greeter_readable(&slot, &broker_end).unwrap();
        assert_eq!(fin, RelayStep::Finished(Disposition::Cancelled));
        // A8.6: relay step does not reap; caller reaps post-teardown.
        let RelayStep::Finished(disp) = fin else {
            unreachable!()
        };
        reap_for_disposition(&mut slot, &disp);
        assert!(
            slot.current().is_none(),
            "greeter Cancel SIGKILLed + reaped the worker"
        );
        gt.join().unwrap();
    }

    #[test]
    fn started_session_survives_retries_and_relay_loss_until_worker_exit() {
        for deliver_opened in [false, true] {
            let event_loop = EventLoop::try_new().expect("event loop");
            let mut bl = BrokerLoop::new(
                -1,
                GREETER,
                TEST_SERVICE.into(),
                event_loop.handle(),
                event_loop.get_signal(),
            );
            bl.slot
                .create(GREETER, || {
                    spawn_worker(|w| {
                        w.send(&WorkerOutcome::AuthOk {
                            username: "alice".into(),
                            uid: 1000,
                            gid: 1000,
                        })
                        .unwrap();
                        assert!(matches!(
                            w.recv::<CompositorToBroker>(),
                            Ok(CompositorToBroker::StartSession { .. })
                        ));
                        w.send(&WorkerOutcome::SessionOpened {
                            username: "alice".into(),
                            uid: 1000,
                            gid: 1000,
                        })
                        .unwrap();
                        // Relay detachment ends input but must leave the
                        // output channel usable until teardown completes.
                        assert!(matches!(
                            w.recv::<CompositorToBroker>(),
                            Err(TransportError::Closed)
                        ));
                        w.send(&WorkerOutcome::SessionEnded {
                            outcome: SessionOutcome::Exited { code: 0 },
                        })
                        .unwrap();
                    })
                })
                .unwrap();
            let pid = bl.slot.current().unwrap().pid;
            let (relay, broker_end) = pair();
            arm_relay(&mut bl, broker_end).unwrap();
            bl.step(true);
            assert!(matches!(
                relay.recv::<BrokerToCompositor>().unwrap(),
                BrokerToCompositor::Success { .. }
            ));
            relay
                .send(&CompositorToBroker::StartSession {
                    cmd: vec!["/bin/sh".into()],
                    env: vec![],
                })
                .unwrap();
            bl.step(false);

            let retry = |bl: &mut BrokerLoop| {
                let (other, broker_end) = pair();
                activate(bl, broker_end, GREETER, "alice").unwrap();
                assert_eq!(
                    other.recv::<BrokerToCompositor>().unwrap(),
                    BrokerToCompositor::Failure {
                        reason: "session already active".into(),
                    }
                );
                assert_eq!(bl.slot.current().unwrap().pid, pid);
                assert!(bl.has_connection());
                assert!(bl.idle_since.is_none());
            };
            retry(&mut bl);
            if deliver_opened {
                bl.step(true);
                assert_eq!(
                    relay.recv::<BrokerToCompositor>().unwrap(),
                    BrokerToCompositor::SessionOpened
                );
            }
            drop(relay);
            // Either the peer hangup or a failed SessionOpened send.
            bl.step(!deliver_opened);
            assert!(bl.active.as_ref().unwrap().greeter.is_none());
            retry(&mut bl);
            bl.step(true); // SessionEnded
            assert_eq!(bl.slot.current().unwrap().pid, pid);
            bl.step(true); // worker EOF
            assert!(bl.slot.current().is_none());
            assert!(!bl.has_connection());
            assert!(bl.idle_since.is_some());
        }
    }

    #[test]
    fn idle_exit_only_when_no_active_conn_and_window_elapsed() {
        // Amendment A2.2: the broker exits (→ unit deactivates, no
        // standing root) ONLY when there is no in-flight connection
        // AND the idle window has elapsed. An active connection (auth
        // or session in flight) NEVER triggers idle-exit regardless of
        // elapsed time.
        assert!(should_idle_exit(false, true), "idle + elapsed → exit");
        assert!(
            !should_idle_exit(true, true),
            "active conn must never idle-exit"
        );
        assert!(
            !should_idle_exit(false, false),
            "idle but window not elapsed → stay"
        );
        assert!(
            !should_idle_exit(true, false),
            "active + not elapsed → stay"
        );
    }

    #[test]
    fn step_machine_out_of_phase_worker_frame_fails_closed() {
        let mut slot = AuthSlot::new(GREETER, 5, Duration::from_secs(10));
        slot.create(GREETER, || {
            spawn_worker(|w| {
                // `Success` is the auth-only variant; the full
                // lifecycle worker never emits it — out of phase.
                w.send(&WorkerOutcome::Success {
                    username: "x".into(),
                    uid: 1,
                    gid: 2,
                })
                .unwrap();
            })
        })
        .unwrap();
        let (_greeter, broker_end) = pair();
        let mut r = Relay::new();
        assert!(matches!(
            r.on_worker_readable(&slot, &broker_end),
            Err(BrokerError::UnexpectedFrame)
        ));
        // A8.6: relay step no longer reaps on error; the caller
        // (`relay()`/loop `step()`) is the sole error-path reaper.
        let _ = slot.cancel_current();
        assert!(
            slot.current().is_none(),
            "out-of-phase frame fails closed: worker cancelled + reaped"
        );
    }

    #[test]
    fn root_fd_request_refuses_non_root_including_the_relay_peer() {
        let event_loop = EventLoop::try_new().expect("event loop");
        let mut bl = BrokerLoop::new(
            -1,
            GREETER,
            TEST_SERVICE.into(),
            event_loop.handle(),
            event_loop.get_signal(),
        );
        for uid in [GREETER, GREETER + 1] {
            let (compositor, broker_end) = pair();
            compositor.send(&CompositorToBroker::RequestRootFd).unwrap();
            assert!(matches!(
                dispatch_first_frame(&broker_end, uid, &mut bl),
                FirstFrame::Handled
            ));
            drop(broker_end);
            assert!(matches!(
                recv_frame_with_fd::<BrokerToCompositor>(&compositor),
                Err(TransportError::Closed)
            ));
            assert!(bl.refusal_log.per_puid.contains_key(&uid));
        }
    }

    /// The live boot handoff runs before the compositor drops uid 0.
    #[test]
    fn root_fd_request_allows_root_peer_regardless_of_relay_peer_uid() {
        use std::os::fd::OwnedFd;
        let (compositor, broker_end) = pair();
        let mut refusal_log = RefusalLog::default();
        serve_root_fd_request(&broker_end, 0, &mut refusal_log);
        drop(broker_end);
        let (frame, fd): (BrokerToCompositor, Option<OwnedFd>) =
            recv_frame_with_fd(&compositor).expect("root peer receives the RootFd frame");
        assert!(
            matches!(frame, BrokerToCompositor::RootFd),
            "expected BrokerToCompositor::RootFd, got {frame:?}"
        );
        assert!(
            fd.is_some(),
            "RootFd frame must carry an SCM_RIGHTS fd attachment"
        );
    }

    /// `RefusalLog` suppresses repeat-refusal log lines from the same
    /// peer uid within a window. Verifies the suppression itself
    /// (state mutation: a non-zero suppressed count is recorded), not
    /// the log output (`tracing_log` writes to stderr — the test
    /// would race against journald). One refused attempt logs; the
    /// next 99 record into `suppressed`.
    #[test]
    fn refusal_log_suppresses_repeat_refusals_within_window() {
        let mut log = RefusalLog::default();
        // First refusal: logs immediately, suppressed remains 0.
        log.record_refusal(1001, GREETER);
        let entry = log
            .per_puid
            .get(&1001)
            .expect("first refusal recorded an entry");
        assert_eq!(
            entry.suppressed, 0,
            "first refusal must log; suppressed should be 0"
        );
        // 99 more refusals within the suppression window: all should
        // bump the suppressed counter without logging.
        for _ in 0..99 {
            log.record_refusal(1001, GREETER);
        }
        let entry = log.per_puid.get(&1001).expect("entry still present");
        assert_eq!(
            entry.suppressed, 99,
            "99 follow-up refusals should be suppressed, not logged"
        );
    }

    /// A connection that has not sent its first frame never holds up
    /// the broker: other connections are served meanwhile, and the
    /// broker does not idle-exit under it. The compositor connects as
    /// soon as the greeter does and sends `BeginAuth` only once the
    /// user submits, which can be any time later.
    /// When a greeter exits, whatever it left running in its process
    /// group dies with it.
    #[test]
    fn exited_greeter_takes_its_process_group_with_it() {
        let mut event_loop: EventLoop<'static, BrokerLoop> =
            EventLoop::try_new().expect("event loop");
        let mut bl = BrokerLoop::new(
            -1,
            GREETER,
            TEST_SERVICE.into(),
            event_loop.handle(),
            event_loop.get_signal(),
        );
        // Stands in for the greeter: leads its own session like the
        // real one, leaves a child running, and exits when its channel
        // closes.
        let (handle, chan) = spawn_worker(|c| {
            if nix::unistd::setsid().is_err() {
                return;
            }
            let Ok(child) = std::process::Command::new("sleep").arg("600").spawn() else {
                return;
            };
            let _ = c.send(&child.id());
            let _ = c.recv::<WorkerOutcome>();
        })
        .expect("spawn stand-in greeter");
        let left_behind: u32 = chan.recv().expect("left-behind child pid");
        bl.track_greeter(handle).expect("track greeter");

        drop(chan);
        let stat = format!("/proc/{left_behind}/stat");
        let gone = || {
            std::fs::read_to_string(&stat).map_or(true, |s| {
                s.rsplit_once(") ")
                    .is_some_and(|(_, rest)| rest.starts_with('Z') || rest.starts_with('X'))
            })
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !(bl.greeters.is_empty() && gone()) {
            if Instant::now() >= deadline {
                let _ = nix::sys::signal::kill(
                    nix::unistd::Pid::from_raw(i32::try_from(left_behind).expect("pid fits i32")),
                    nix::sys::signal::Signal::SIGKILL,
                );
                panic!("the greeter's left-behind child outlived it");
            }
            event_loop
                .dispatch(Some(Duration::from_millis(100)), &mut bl)
                .expect("dispatch");
        }
    }

    /// A greeter the broker forked is its child: the broker reaps it
    /// when it exits (no zombie for the rest of the session), and a
    /// live greeter never holds the broker up past its idle window.
    #[test]
    fn spawned_greeter_is_reaped_on_exit_and_never_holds_the_broker_up() {
        use nix::errno::Errno;
        use nix::sys::wait::{WaitPidFlag, waitpid};
        use nix::unistd::Pid;

        let mut event_loop: EventLoop<'static, BrokerLoop> =
            EventLoop::try_new().expect("event loop");
        let mut bl = BrokerLoop::new(
            -1,
            GREETER,
            TEST_SERVICE.into(),
            event_loop.handle(),
            event_loop.get_signal(),
        );
        // Stands in for the greeter: runs until its channel closes.
        let (handle, chan) = spawn_worker(|c| {
            let _ = c.recv::<WorkerOutcome>();
        })
        .expect("spawn stand-in greeter");
        let pid = Pid::from_raw(i32::try_from(handle.pid).expect("pid fits i32"));
        bl.track_greeter(handle).expect("track greeter");
        assert!(
            !bl.has_connection(),
            "a running greeter must not count as in flight"
        );

        drop(chan);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !bl.greeters.is_empty() {
            assert!(
                Instant::now() < deadline,
                "broker never reaped the exited greeter"
            );
            event_loop
                .dispatch(Some(Duration::from_millis(100)), &mut bl)
                .expect("dispatch");
        }
        assert_eq!(
            waitpid(pid, Some(WaitPidFlag::WNOHANG)),
            Err(Errno::ECHILD),
            "the greeter must already be reaped"
        );
    }

    #[test]
    fn broker_serves_others_and_stays_up_while_a_connection_awaits_its_first_frame() {
        use nix::sys::socket::{Backlog, UnixAddr, bind, connect, listen, socket};
        use std::os::fd::{IntoRawFd, OwnedFd};

        let addr = UnixAddr::new_abstract(
            format!("halmasuit-broker-test-{}", std::process::id()).as_bytes(),
        )
        .expect("abstract address");
        let listener = socket(
            AddressFamily::Unix,
            SockType::SeqPacket,
            SockFlag::SOCK_CLOEXEC,
            None,
        )
        .expect("listener socket");
        bind(listener.as_raw_fd(), &addr).expect("bind");
        listen(&listener, Backlog::new(8).expect("backlog")).expect("listen");
        let uid = nix::unistd::getuid().as_raw();
        let idle = Duration::from_millis(200);
        let listener_fd = listener.into_raw_fd();
        let broker =
            thread::spawn(move || run_broker_loop(listener_fd, uid, TEST_SERVICE.into(), idle));

        let open = || {
            let s = socket(
                AddressFamily::Unix,
                SockType::SeqPacket,
                SockFlag::SOCK_CLOEXEC,
                None,
            )
            .expect("client socket");
            connect(s.as_raw_fd(), &addr).expect("connect");
            nix::sys::socket::setsockopt(
                &s,
                nix::sys::socket::sockopt::ReceiveTimeout,
                &nix::sys::time::TimeVal::new(5, 0),
            )
            .expect("client SO_RCVTIMEO");
            SeqpacketChannel::new(s)
        };
        // Exercise a deterministic reply even when the test runs as an
        // unprivileged relay. A mismatched service must never reach PAM.
        let check_reply = |chan: &SeqpacketChannel, what: &str| {
            chan.send(&CompositorToBroker::BeginAuth {
                service: "different-service".into(),
                username: "nobody".into(),
            })
            .expect("send BeginAuth");
            let (frame, fd) = recv_frame_with_fd::<BrokerToCompositor>(chan)
                .unwrap_or_else(|e| panic!("{what}: {e:?}"));
            assert_eq!(
                frame,
                BrokerToCompositor::Failure {
                    reason: "PAM service mismatch".into(),
                },
                "{what}"
            );
            assert!(fd.is_none());
        };

        let silent = open();
        let other = open();
        check_reply(&other, "served while another connection is silent");

        thread::sleep(idle * 5);
        check_reply(&silent, "served after outliving the idle window");

        // A `BeginAuth` that arrives after a wait becomes the in-flight
        // auth: the broker answers it (PAM's first frame, whatever this
        // host's stack makes of an unknown service) instead of closing
        // the connection.
        let auth = open();
        thread::sleep(idle * 5);
        auth.send(&CompositorToBroker::BeginAuth {
            service: TEST_SERVICE.into(),
            username: "nobody".into(),
        })
        .expect("send BeginAuth");
        let (frame, _fd): (BrokerToCompositor, Option<OwnedFd>) = recv_frame_with_fd(&auth)
            .unwrap_or_else(|e| panic!("BeginAuth after a wait got no answer: {e:?}"));
        assert!(
            matches!(
                frame,
                BrokerToCompositor::ConvPrompt { .. }
                    | BrokerToCompositor::ConvDisplay { .. }
                    | BrokerToCompositor::Failure { .. }
            ),
            "expected the auth's first frame, got {frame:?}"
        );
        drop(auth);

        drop(silent);
        drop(other);
        broker
            .join()
            .expect("broker thread")
            .expect("broker idle-exits cleanly once no connection is left");
    }

    /// Suppression is per-peer-uid: a refusal from a different uid
    /// should NOT inherit the prior peer's suppression state.
    #[test]
    fn refusal_log_suppression_is_per_peer_uid() {
        let mut log = RefusalLog::default();
        log.record_refusal(1001, GREETER);
        log.record_refusal(1001, GREETER);
        log.record_refusal(1001, GREETER);
        let entry_a = log.per_puid.get(&1001).expect("entry a");
        assert_eq!(entry_a.suppressed, 2, "two refusals suppressed for 1001");
        // Different uid: starts fresh.
        log.record_refusal(1002, GREETER);
        let entry_b = log.per_puid.get(&1002).expect("entry b");
        assert_eq!(
            entry_b.suppressed, 0,
            "first refusal from a different uid must log, not inherit"
        );
    }

    #[test]
    fn step_machine_convdisplay_keeps_phase_in_await_worker() {
        // Epic #24 R4: a `ConvDisplay` from the worker is forwarded to
        // the compositor but the broker MUST NOT advance phase. The
        // worker has NOT blocked on a response (display() returns
        // immediately); the next worker frame may follow immediately.
        let mut slot = AuthSlot::new(GREETER, 5, Duration::from_secs(10));
        slot.create(GREETER, || {
            spawn_worker(|w| {
                // Worker emits one display frame, then a Success
                // outcome (the simplest happy path after a display).
                w.send(&BrokerToCompositor::ConvDisplay {
                    style: DisplayStyle::Info,
                    message: "Please touch the device".into(),
                })
                .unwrap();
                w.send(&WorkerOutcome::AuthOk {
                    username: "alice".into(),
                    uid: 1001,
                    gid: 1001,
                })
                .unwrap();
                let _: Result<CompositorToBroker, _> = w.recv();
            })
        })
        .unwrap();

        let (greeter, broker_end) = pair();
        let gt = thread::spawn(move || {
            // Greeter receives the display frame. It MUST NOT respond
            // — the wire contract for display is one-way (the
            // compositor swallows DMS's greetd-side
            // PostAuthMessageResponse; that swallow lives in
            // broker_session.rs, not exercised here).
            assert_eq!(
                greeter.recv::<BrokerToCompositor>().unwrap(),
                BrokerToCompositor::ConvDisplay {
                    style: DisplayStyle::Info,
                    message: "Please touch the device".into(),
                }
            );
            // Then the success frame, which IS expected to advance phase.
            assert!(matches!(
                greeter.recv::<BrokerToCompositor>().unwrap(),
                BrokerToCompositor::Success { .. }
            ));
        });

        let mut r = Relay::new();
        assert_eq!(r.phase(), RelayPhase::AwaitWorker);
        // Worker→broker: ConvDisplay. Forwarded; phase UNCHANGED.
        assert_eq!(
            r.on_worker_readable(&slot, &broker_end).unwrap(),
            RelayStep::Continue
        );
        assert_eq!(
            r.phase(),
            RelayPhase::AwaitWorker,
            "ConvDisplay must NOT advance the broker's phase \
             (Epic #24 R4: worker did not block; broker still waits \
             on the worker, not on the greeter)"
        );
        // Worker→broker: AuthOk. THIS advances phase (existing path).
        assert_eq!(
            r.on_worker_readable(&slot, &broker_end).unwrap(),
            RelayStep::Continue
        );
        assert_eq!(r.phase(), RelayPhase::AwaitGreeterStartSession);
        gt.join().unwrap();
    }

    #[test]
    fn step_machine_convdisplay_then_convprompt_in_sequence_advances_to_convresponse() {
        // Mirrors the production gen-399 conv shape: `pam_u2f cue`
        // emits a display ("Please touch the device"), and `pam_unix`
        // emits a prompt ("Password: "). The broker MUST stay in
        // AwaitWorker through the display and ONLY advance to
        // AwaitGreeterConvResponse on the prompt.
        let mut slot = AuthSlot::new(GREETER, 5, Duration::from_secs(10));
        slot.create(GREETER, || {
            spawn_worker(|w| {
                w.send(&BrokerToCompositor::ConvDisplay {
                    style: DisplayStyle::Info,
                    message: "Please touch the device".into(),
                })
                .unwrap();
                w.send(&BrokerToCompositor::ConvPrompt {
                    style: PromptStyle::Secret,
                    message: "Password: ".into(),
                })
                .unwrap();
                // Wait for the greeter's response then exit.
                let _: Result<CompositorToBroker, _> = w.recv();
            })
        })
        .unwrap();

        let (greeter, broker_end) = pair();
        let gt = thread::spawn(move || {
            assert_eq!(
                greeter.recv::<BrokerToCompositor>().unwrap(),
                BrokerToCompositor::ConvDisplay {
                    style: DisplayStyle::Info,
                    message: "Please touch the device".into(),
                }
            );
            assert_eq!(
                greeter.recv::<BrokerToCompositor>().unwrap(),
                BrokerToCompositor::ConvPrompt {
                    style: PromptStyle::Secret,
                    message: "Password: ".into(),
                }
            );
            // Respond to the prompt — display has no response path.
            greeter
                .send(&CompositorToBroker::ConvResponse {
                    response: Secret::new("hunter2".into()),
                })
                .unwrap();
        });

        let mut r = Relay::new();
        // ConvDisplay → phase stays AwaitWorker.
        r.on_worker_readable(&slot, &broker_end).unwrap();
        assert_eq!(r.phase(), RelayPhase::AwaitWorker);
        // ConvPrompt → NOW advances.
        r.on_worker_readable(&slot, &broker_end).unwrap();
        assert_eq!(r.phase(), RelayPhase::AwaitGreeterConvResponse);
        // Greeter responds → back to AwaitWorker.
        r.on_greeter_readable(&slot, &broker_end).unwrap();
        assert_eq!(r.phase(), RelayPhase::AwaitWorker);
        gt.join().unwrap();
    }

    #[test]
    fn step_machine_two_convdisplays_in_sequence_both_stay_in_await_worker() {
        // Batched display sequence: e.g., an info banner followed by
        // an error banner before the next conv message. Both must
        // forward AND both must leave phase AwaitWorker.
        let mut slot = AuthSlot::new(GREETER, 5, Duration::from_secs(10));
        slot.create(GREETER, || {
            spawn_worker(|w| {
                w.send(&BrokerToCompositor::ConvDisplay {
                    style: DisplayStyle::Info,
                    message: "first".into(),
                })
                .unwrap();
                w.send(&BrokerToCompositor::ConvDisplay {
                    style: DisplayStyle::Error,
                    message: "second".into(),
                })
                .unwrap();
                w.send(&WorkerOutcome::Failure {
                    reason: "denied".into(),
                })
                .unwrap();
            })
        })
        .unwrap();

        let (greeter, broker_end) = pair();
        let gt = thread::spawn(move || {
            for expected in [
                BrokerToCompositor::ConvDisplay {
                    style: DisplayStyle::Info,
                    message: "first".into(),
                },
                BrokerToCompositor::ConvDisplay {
                    style: DisplayStyle::Error,
                    message: "second".into(),
                },
                BrokerToCompositor::Failure {
                    reason: "denied".into(),
                },
            ] {
                assert_eq!(greeter.recv::<BrokerToCompositor>().unwrap(), expected);
            }
        });

        let mut r = Relay::new();
        r.on_worker_readable(&slot, &broker_end).unwrap();
        assert_eq!(r.phase(), RelayPhase::AwaitWorker);
        r.on_worker_readable(&slot, &broker_end).unwrap();
        assert_eq!(r.phase(), RelayPhase::AwaitWorker);
        let fin = r.on_worker_readable(&slot, &broker_end).unwrap();
        assert!(matches!(
            fin,
            RelayStep::Finished(Disposition::AuthFailed { .. })
        ));
        let RelayStep::Finished(disp) = fin else {
            unreachable!()
        };
        reap_for_disposition(&mut slot, &disp);
        gt.join().unwrap();
    }
}
