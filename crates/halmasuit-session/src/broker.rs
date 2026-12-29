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
//! `spawn_worker` (the Amendment-A1 one-handle `run_session`
//! fork), and the `ParentMessage` relay — into ONE lifecycle per
//! accepted compositor↔broker connection. Pure composition:
//! `#![forbid(unsafe_code)]`; the only unsafe in the crate stays in
//! `pam_ffi`/`worker`.
//!
//! R9 reaping: the broker owns each `WorkerHandle{pid,pidfd}`
//! and is the SOLE reaper. An auth attempt can be cancelled or
//! superseded until the broker forwards `StartSession`. From then
//! on the worker owns PAM through teardown, even if the relay
//! disconnects. For system locking or fast switching, SessionOpened
//! transfers that worker and its registrations out of the auth slot.
//! Fresh authentication for the same UID is permitted for resume, but
//! only fast switching permits StartSession for a different UID.
//! The compositor neither spawns nor reaps the worker (Epic-R9's
//! superseded "extend the compositor SIGCHLD reaper" clause is N/A —
//! `halmasuit-pam` is deleted; Amendments A4/A5). No second
//! SIGCHLD/`waitid(P_PIDFD)` reaper exists (R9 anti-pattern); reaping
//! stays synchronous and scoped to the worker that finished.
//!
//! The broker admits only the configured relay UID. Each connection
//! starts with `BeginAuth` for the broker's pinned PAM service.
//!
//! The relay is the step-driven `Relay` state machine (Amendment A2):
//! the calloop loop in `run_broker` pumps `on_worker_readable`/
//! `on_compositor_readable` on FD readiness, never blocking the thread.
//! A full send queue is relay loss. Cancel and reap pre-start auth,
//! or detach and drain a started worker through PAM teardown. Never
//! queue a credential or pidfd for retry.
//! It mirrors the PAM conversation — the worker prompts and the broker
//! pumps the answer back, then the worker reports `AuthOk` and BLOCKS
//! for the greeter's `StartSession` (Amendment A1.1 — the spec is read
//! post-auth), then `SessionOpened`/`SessionEnded`. The real libpam
//! path is proven by the flagship VM gate (Epic R12 forbids PAM
//! mocks); the state machine here is exercised PAM-free with a
//! scripted worker child (process/relay testing is not a PAM mock).
#![forbid(unsafe_code)]

#[cfg(feature = "seat-lab")]
mod playback;

use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::{EventLoop, Interest, LoopSignal, Mode, PostAction, RegistrationToken};
use halmasuit_session_ipc::{BrokerToCompositor, CompositorToBroker, SessionOutcome};
use thiserror::Error;

use crate::slot::{AuthSlot, InFlight, SlotError};
use crate::transport::{SeqpacketChannel, TransportError, peer_uid};
use crate::wire_trace;
use crate::worker::{
    BorrowedSourceFd, ParentMessage, WorkerOutcome, accept_seqpacket, own_raw_fd,
    recv_frame_with_fd, send_frame_with_fd, spawn_worker,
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
    authenticated_uid: Option<u32>,
    session_started: bool,
    #[cfg(feature = "seat-lab")]
    grant: playback::Grant,
}

impl Relay {
    pub(crate) const fn new() -> Self {
        Self {
            phase: RelayPhase::AwaitWorker,
            authenticated_uid: None,
            session_started: false,
            #[cfg(feature = "seat-lab")]
            grant: playback::Grant::DISABLED,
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
    /// [`BrokerError`] on transport failure or an out-of-phase frame.
    pub(crate) fn on_worker_readable(
        &mut self,
        worker: &InFlight,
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
        // the SessionOpened arm forwards it. Only the lab retains a
        // poll-only copy. The worker owns the reaping pidfd (R9).
        let (pm, leader_pidfd): (ParentMessage, Option<OwnedFd>) =
            recv_frame_with_fd(worker.channel())?;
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
                if self.authenticated_uid.is_some() {
                    return Err(BrokerError::UnexpectedFrame);
                }
                // R8: identity is the worker's PAM-resolved one.
                self.authenticated_uid = Some(uid);
                let frame = BrokerToCompositor::Success { username, uid, gid };
                wire_trace::emit(wire_trace::Direction::Send, &frame);
                #[cfg(feature = "seat-lab")]
                let gate = self.grant.prepare();
                #[cfg(feature = "seat-lab")]
                send_frame_with_fd(compositor, &frame, gate.as_ref().map(AsFd::as_fd))?;
                #[cfg(not(feature = "seat-lab"))]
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
            // the compositor by SCM_RIGHTS on the SAME frame. Only the lab
            // keeps a copy for the attached login's lifetime. The worker
            // remains the sole reaper/signaller (R9). The compositor's
            // copy is strictly poll-only. If the worker attached no fd
            // (older path / error) SessionOpened still goes — the
            // backstop is an accelerator, not the authoritative
            // signal (that is `SessionEnded`).
            ParentMessage::Outcome(WorkerOutcome::SessionOpened { uid, .. }) => {
                self.record_opened(uid)?;
                wire_trace::emit(
                    wire_trace::Direction::Send,
                    &BrokerToCompositor::SessionOpened,
                );
                send_frame_with_fd(
                    compositor,
                    &BrokerToCompositor::SessionOpened,
                    leader_pidfd.as_ref().map(AsFd::as_fd),
                )?;
                #[cfg(feature = "seat-lab")]
                if self.grant.enabled {
                    self.grant.leader = leader_pidfd;
                }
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
            // the session worker never emits — but if the wire
            // produced it, it's out of phase too.
            ParentMessage::Conv(
                BrokerToCompositor::Success { .. }
                | BrokerToCompositor::Failure { .. }
                | BrokerToCompositor::SessionOpened
                | BrokerToCompositor::SessionEnded { .. },
            )
            | ParentMessage::Outcome(WorkerOutcome::Success { .. }) => {
                Err(BrokerError::UnexpectedFrame)
            }
        }
    }

    // The worker owns the session even if forwarding SessionOpened fails.
    fn record_opened(&mut self, uid: u32) -> Result<(), BrokerError> {
        if !self.session_started || self.authenticated_uid != Some(uid) {
            return Err(BrokerError::UnexpectedFrame);
        }
        self.phase = RelayPhase::SessionRunning;
        Ok(())
    }

    /// Drive one step when the compositor channel is readable.
    /// Valid only while waiting for a reply from the greeter;
    /// a readiness otherwise is out-of-phase (fail closed).
    ///
    /// # Errors
    /// [`BrokerError`] on transport failure or an out-of-phase frame.
    pub(crate) fn on_compositor_readable(
        &mut self,
        worker: &InFlight,
        compositor: &SeqpacketChannel,
        start_denied: bool,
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
                if expect_start && start_denied {
                    compositor.send(&BrokerToCompositor::Failure {
                        reason: "session already active".into(),
                    })?;
                    return Ok(RelayStep::Finished(Disposition::Cancelled));
                }
                worker.channel().try_send(&frame)?;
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

/// Only pre-StartSession auth can be cancelled. A detached session
/// reaches Wait on worker EOF without a relay disposition.
enum Reap {
    Wait,
    Cancel,
}

impl From<&Disposition> for Reap {
    fn from(disp: &Disposition) -> Self {
        match disp {
            Disposition::Completed { .. } | Disposition::AuthFailed { .. } => Self::Wait,
            Disposition::Cancelled => Self::Cancel,
        }
    }
}

impl Reap {
    /// Called only after unregistering both borrowed sources.
    fn finish(self, slot: &mut AuthSlot) {
        let status = match self {
            Self::Wait => slot.reap_current(),
            Self::Cancel => slot.cancel_current(),
        };
        if let Some(Err(e)) = status {
            tracing_log(&format!("reaping worker: {e}"));
        }
    }
}

/// The in-flight connection's per-conn state (Amendment A2): the
/// broker OWNS the compositor channel (the relay's send/recv go through
/// it); the two calloop sources are level-triggered readability
/// wakeups over NON-owning [`BorrowedSourceFd`]s (A8.3 — no dup of a
/// privilege-crossing fd) — the real I/O is on the owned channels.
/// A8.2: `Active::unregister` removes both source tokens BEFORE
/// the slot reap closes the owning fd, so the borrow never dangles.
struct Active {
    /// Detached on relay loss after StartSession. The worker remains
    /// registered through PAM teardown, even after leaving the auth slot.
    compositor: Option<(SeqpacketChannel, RegistrationToken)>,
    relay: Relay,
    worker_token: RegistrationToken,
    id: u64,
}

/// No create/evict operation has access to these workers. Retain their
/// UID through relay loss and PAM teardown, including close-time prompts.
struct Opened {
    uid: u32,
    active: Active,
    worker: InFlight,
}

/// A connection past the SO_PEERCRED gate that has not sent its first
/// frame. The compositor connects as soon as a greeter connects to it
/// and sends `BeginAuth` only when the user submits, so a pending
/// connection can wait indefinitely; the broker reads its first frame
/// only once the fd is readable and never blocks the loop on it.
/// Only the relay peer gets this far. [`MAX_PENDING`] bounds how many
/// connections it can hold open before submitting credentials.
struct Pending {
    id: u64,
    chan: SeqpacketChannel,
    puid: u32,
    token: RegistrationToken,
}

/// Drop the oldest pending connection when the queue reaches this cap.
const MAX_PENDING: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoginPolicy {
    Exclusive,
    Reauthenticate,
    FastSwitch,
}

impl LoginPolicy {
    fn configured() -> Self {
        let enabled = |name| std::env::var(name).as_deref() == Ok("1");
        if enabled("HALMASUIT_FAST_USER_SWITCHING") {
            Self::FastSwitch
        } else if enabled("HALMASUIT_SYSTEM_LOCK") {
            Self::Reauthenticate
        } else {
            Self::Exclusive
        }
    }
}

/// Broker event-loop state (Amendment A2.1): ONE loop multiplexing the
/// systemd listener, the in-flight worker, the compositor relay, and an
/// idle-exit timer. `slot` is the R5 global single slot; a new
/// connection's `AuthSlot::create` can evict an auth attempt
/// (A2.3) — reachable ONLY because the listener stays armed while a
/// connection is in flight (the serial loop could not do this).
struct BrokerLoop {
    slot: AuthSlot,
    pam_service: String,
    listener_fd: RawFd,
    active: Option<Active>,
    policy: LoginPolicy,
    opened: Vec<Opened>,
    #[cfg(feature = "seat-lab")]
    playback: playback::Playback,
    /// Admitted connections whose first frame has not arrived yet,
    /// oldest first. See [`Pending`].
    pending: VecDeque<Pending>,
    next_id: u64,
    /// `Some(t)` since the broker last had nothing in flight (no
    /// active or pending connection); `None` while a connection is in
    /// flight. Drives the A2.2 idle-exit.
    idle_since: Option<Instant>,
    loop_handle: calloop::LoopHandle<'static, Self>,
    loop_signal: LoopSignal,
    running: bool,
    /// Limit journal output from repeated SO_PEERCRED refusals.
    refusal_log: RefusalLog,
}

/// Log the first refusal per UID and summarize repeats once per window.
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

    /// Record one connection refused by the relay UID gate.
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
            let reason = format!(
                "connection refused: peer uid {puid} does not match relay_peer_uid {allowed_uid}"
            );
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
            policy: LoginPolicy::Exclusive,
            opened: Vec::new(),
            #[cfg(feature = "seat-lab")]
            playback: playback::Playback::default(),
            pending: VecDeque::new(),
            next_id: 0,
            idle_since: Some(Instant::now()),
            loop_handle,
            loop_signal,
            running: true,
            refusal_log: RefusalLog::default(),
        }
    }

    fn drop_active(&mut self) {
        if let Some(a) = self.active.take() {
            a.unregister(&self.loop_handle);
        }
        self.arm_idle_if_quiet();
    }

    /// The loop is stopping (signal or dispatch error). Stop auth and
    /// give every started worker EOF before waiting for any one of them.
    /// Their PAM handles must survive until the leaders have exited.
    fn shutdown(&mut self) {
        #[cfg(feature = "seat-lab")]
        {
            self.playback = playback::Playback::default();
        }
        let started = self
            .active
            .as_ref()
            .is_some_and(|a| a.relay.session_started);
        self.drop_active();
        let mut workers = Vec::new();
        if started {
            workers.extend(self.slot.take_started());
        } else {
            Reap::Cancel.finish(&mut self.slot);
        }
        for session in self.opened.drain(..) {
            session.active.unregister(&self.loop_handle);
            workers.push(session.worker);
        }
        for worker in &workers {
            worker.finish_input();
        }
        for worker in workers {
            // Consume outstanding messages (and attached pidfds) so a
            // worker cannot block on its final send while we wait.
            while let Ok(_) | Err(TransportError::Io(nix::errno::Errno::EINTR)) =
                recv_frame_with_fd::<ParentMessage>(worker.channel())
            {}
            if let Err(e) = worker.reap() {
                tracing_log(&format!("reaping session worker: {e}"));
            }
        }
    }

    /// Whether any connection is in flight (active or pending).
    fn has_connection(&self) -> bool {
        self.active.is_some() || !self.opened.is_empty() || !self.pending.is_empty()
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
        let received = p.chan.recv::<CompositorToBroker>();
        if let Ok(ref incoming) = received {
            wire_trace::emit(wire_trace::Direction::Recv, incoming);
        }
        match received {
            Ok(CompositorToBroker::BeginAuth { service, username }) => {
                // The wire field can only confirm the pinned service.
                // Refuse a mismatch before disturbing an existing relay.
                if service != self.pam_service {
                    let _ = p.chan.send(&BrokerToCompositor::Failure {
                        reason: "PAM service mismatch".into(),
                    });
                } else if let Err(e) = activate(self, p.chan, p.puid, &username) {
                    tracing_log(&format!("activating connection failed: {e}"));
                }
            }
            Ok(
                CompositorToBroker::ConvResponse { .. }
                | CompositorToBroker::StartSession { .. }
                | CompositorToBroker::Cancel,
            ) => {
                tracing_log("first frame was not BeginAuth; dropping connection");
            }
            Err(e) => tracing_log(&format!("reading BeginAuth failed: {e}")),
        }
        self.arm_idle_if_quiet();
    }

    /// Run outside the source callback. The id follows a worker into
    /// the opened collection and never aliases a replacement auth.
    fn queue_step(&self, id: u64, worker_side: bool) {
        self.loop_handle.insert_idle(move |bl| {
            if bl.active.as_ref().is_some_and(|a| a.id == id) {
                bl.step(worker_side);
            } else if let Some(pos) = bl.opened.iter().position(|s| s.active.id == id) {
                bl.step_opened(pos, worker_side);
            }
        });
    }

    fn step_opened(&mut self, pos: usize, worker_side: bool) {
        let session = &mut self.opened[pos];
        let finished = session
            .active
            .step(&self.loop_handle, &session.worker, worker_side, false)
            .is_some();
        #[cfg(feature = "seat-lab")]
        if finished || session.active.compositor.is_none() {
            self.playback.end(session.active.id);
            session.active.relay.grant = playback::Grant::DISABLED;
        }
        if finished {
            let session = self.opened.swap_remove(pos);
            session.active.unregister(&self.loop_handle);
            if let Err(e) = session.worker.reap() {
                tracing_log(&format!("reaping session worker: {e}"));
            }
            self.arm_idle_if_quiet();
        }
    }

    /// Only an actual SessionOpened releases the auth slot. During
    /// pam_open_session the existing StartSession guard still applies.
    fn step(&mut self, worker_side: bool) {
        let Some(worker) = self.slot.current() else {
            return;
        };
        let Some(mut active) = self.active.take() else {
            return;
        };
        let start_denied = self.opened.iter().any(|s| {
            self.policy != LoginPolicy::FastSwitch || Some(s.uid) == active.relay.authenticated_uid
        });
        let result = active.step(&self.loop_handle, worker, worker_side, start_denied);
        #[cfg(feature = "seat-lab")]
        if result.is_none() && worker_side && active.compositor.is_some() {
            self.playback.publish(&mut active, &mut self.opened);
        }
        if let Some(reap) = result {
            active.unregister(&self.loop_handle);
            reap.finish(&mut self.slot);
            self.arm_idle_if_quiet();
        } else if self.policy != LoginPolicy::Exclusive
            && active.relay.phase == RelayPhase::SessionRunning
            && let Some(uid) = active.relay.authenticated_uid
            && let Some(worker) = self.slot.take_started()
        {
            self.opened.push(Opened {
                uid,
                active,
                worker,
            });
        } else {
            self.active = Some(active);
        }
    }
}

impl Active {
    fn detach_compositor(&mut self, handle: &calloop::LoopHandle<'_, BrokerLoop>) {
        if let Some((chan, token)) = self.compositor.take() {
            handle.remove(token);
            drop(chan);
        }
    }

    fn unregister(mut self, handle: &calloop::LoopHandle<'_, BrokerLoop>) {
        self.detach_compositor(handle);
        handle.remove(self.worker_token);
    }

    /// Return a terminal disposition only when it is safe to reap.
    fn step(
        &mut self,
        handle: &calloop::LoopHandle<'_, BrokerLoop>,
        worker: &InFlight,
        worker_side: bool,
        start_denied: bool,
    ) -> Option<Reap> {
        let Some((compositor, _)) = &self.compositor else {
            return if worker_side {
                self.drain_session(worker)
            } else {
                None
            };
        };
        let res = if worker_side {
            self.relay.on_worker_readable(worker, compositor)
        } else {
            self.relay
                .on_compositor_readable(worker, compositor, start_denied)
        };
        match res {
            Ok(RelayStep::Continue) => None,
            Err(_) | Ok(RelayStep::Finished(Disposition::Cancelled))
                if self.relay.session_started =>
            {
                tracing_log("session relay lost; waiting for PAM teardown");
                self.detach_compositor(handle);
                worker.finish_input();
                None
            }
            Ok(RelayStep::Finished(disp)) => {
                tracing_log(&format!("connection ended: {disp:?}"));
                Some(Reap::from(&disp))
            }
            Err(e) => {
                tracing_log(&format!("connection error: {e}"));
                Some(Reap::Cancel)
            }
        }
    }

    /// Discard any attached leader pidfd and wait for EOF, even if the
    /// compositor disappeared before SessionOpened could be delivered.
    fn drain_session(&mut self, worker: &InFlight) -> Option<Reap> {
        match recv_frame_with_fd::<ParentMessage>(worker.channel()) {
            Ok((ParentMessage::Outcome(WorkerOutcome::SessionOpened { uid, .. }), _)) => {
                if let Err(e) = self.relay.record_opened(uid) {
                    tracing_log(&format!("draining session worker: {e}"));
                }
            }
            Ok(_) => {}
            Err(TransportError::Closed) => return Some(Reap::Wait),
            Err(e) => tracing_log(&format!("draining session worker: {e}")),
        }
        None
    }
}

impl Drop for BrokerLoop {
    /// A8.2 on exit: unregister every source before the fields that own
    /// their fds drop.
    fn drop(&mut self) {
        self.drop_active();
        for session in self.opened.drain(..) {
            session.active.unregister(&self.loop_handle);
        }
        for p in self.pending.drain(..) {
            self.loop_handle.remove(p.token);
        }
    }
}

// Stderr is the unit's journal (Type=notify service). No tracing dep
// in this crate; a thin eprintln keeps the broker dependency-light.
fn tracing_log(msg: &str) {
    eprintln!("halmasuit-session: {msg}");
}

/// Accept and admit ONE pending connection on `listener_fd`.
///
/// `listener_fd` is already O_NONBLOCK. `Ok(true)` = a connection was
/// admitted as [`Pending`] (or cleanly rejected); `Ok(false)` = nothing
/// to accept (`EWOULDBLOCK`). The first frame is read later, when the
/// connection is readable ([`BrokerLoop::first_frame_ready`]).
fn admit_one(bl: &mut BrokerLoop) -> io::Result<bool> {
    let compositor = match accept_seqpacket(bl.listener_fd) {
        Ok(c) => c,
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
        Err(e) => return Err(e),
    };
    let puid = match peer_uid(&compositor) {
        Ok(u) => u,
        Err(e) => {
            tracing_log(&format!("peer_uid failed; dropping connection: {e}"));
            return Ok(true);
        }
    };
    // Abstract sockets have no mode bits. Enforce the same relay UID
    // on both transports before assigning a source or a pending slot.
    let relay_uid = bl.slot.relay_peer_uid();
    if puid != relay_uid {
        bl.refusal_log.record_refusal(puid, relay_uid);
        return Ok(true);
    }
    if bl.pending.len() >= MAX_PENDING
        && let Some(old) = bl.pending.pop_front()
    {
        bl.loop_handle.remove(old.token);
        tracing_log("pending connection cap reached; dropped the oldest");
    }
    let id = bl.next_id;
    bl.next_id += 1;
    // A8.3: a NON-owning borrowed-fd source; `Pending` owns the fd and
    // its token is removed before the fd closes (A8.2).
    let token = bl
        .loop_handle
        .insert_source(
            Generic::new(
                BorrowedSourceFd::new(compositor.as_fd().as_raw_fd()),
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
        chan: compositor,
        puid,
        token,
    });
    bl.idle_since = None;
    Ok(true)
}

/// Make `compositor` the in-flight connection for its `BeginAuth`: spawn
/// the session worker in the slot (evicting prior auth only, A2.3) and
/// arm the relay's worker and compositor sources.
fn activate(
    bl: &mut BrokerLoop,
    compositor: SeqpacketChannel,
    puid: u32,
    username: &str,
) -> io::Result<()> {
    activate_with(bl, compositor, puid, |chan, service| {
        if let Err(e) = crate::session::run_session(&chan, service, username) {
            let _ = chan.send(&WorkerOutcome::Failure {
                reason: e.to_string(),
            });
        }
    })
}

fn activate_with(
    bl: &mut BrokerLoop,
    compositor: SeqpacketChannel,
    puid: u32,
    child_main: impl FnOnce(SeqpacketChannel, &str),
) -> io::Result<()> {
    if bl.active.as_ref().is_some_and(|a| a.relay.session_started) {
        let _ = compositor.send(&BrokerToCompositor::Failure {
            reason: "session already active".into(),
        });
        return Ok(());
    }
    let mut compositor = Some(compositor);
    if let Err(e) = bl.slot.create_registered(
        Instant::now(),
        puid,
        || {
            if let Some(old) = bl.active.take() {
                old.unregister(&bl.loop_handle);
            }
        },
        || {
            spawn_worker(|chan| {
                // Fork copies the broker fd table. This child never runs
                // calloop or execs before PAM, so CLOEXEC cannot release
                // the other workers' pidfds and relay sockets. Drop only
                // our inherited owners. Removing registrations here would
                // mutate the parent's shared epoll instance.
                bl.opened.clear();
                #[cfg(feature = "seat-lab")]
                {
                    bl.playback = playback::Playback::default();
                }
                bl.pending.clear();
                drop(compositor.take());
                child_main(chan, &bl.pam_service);
            })
        },
    ) {
        tracing_log(&format!("auth slot refused: {e:?}"));
        return Ok(());
    }
    arm_relay(bl, compositor.expect("only the fork child drops the relay"))
}

fn arm_relay(bl: &mut BrokerLoop, compositor: SeqpacketChannel) -> io::Result<()> {
    if let Err(e) = register_relay(bl, compositor) {
        let _ = bl.slot.cancel_current();
        return Err(e);
    }
    Ok(())
}

fn register_relay(bl: &mut BrokerLoop, compositor: SeqpacketChannel) -> io::Result<()> {
    let id = bl.next_id;
    bl.next_id += 1;
    // A8.3: hand calloop NON-owning borrowed-fd sources — the broker
    // never dups a privilege-crossing fd. The slot's worker channel
    // and the broker-owned compositor channel remain the sole owners;
    // `Active::unregister` removes these source tokens before either fd is
    // closed (A8.2), so the raw fds the sources alias never dangle.
    let worker = bl
        .slot
        .current()
        .ok_or_else(|| io::Error::other(BrokerError::WorkerGone))?;
    let worker_src = BorrowedSourceFd::new(worker.channel().as_fd().as_raw_fd());
    let compositor_src = BorrowedSourceFd::new(compositor.as_fd().as_raw_fd());
    let worker_token = bl
        .loop_handle
        .insert_source(
            Generic::new(worker_src, Interest::READ, Mode::Level),
            move |_, _, bl: &mut BrokerLoop| {
                bl.queue_step(id, true);
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| io::Error::other(format!("insert worker source: {e}")))?;
    let compositor_token = bl
        .loop_handle
        .insert_source(
            Generic::new(compositor_src, Interest::READ, Mode::Level),
            move |_, _, bl: &mut BrokerLoop| {
                bl.queue_step(id, false);
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| {
            bl.loop_handle.remove(worker_token);
            io::Error::other(format!("insert compositor source: {e}"))
        })?;
    bl.idle_since = None;
    bl.active = Some(Active {
        id,
        compositor: Some((compositor, compositor_token)),
        #[cfg(not(feature = "seat-lab"))]
        relay: Relay::new(),
        #[cfg(feature = "seat-lab")]
        relay: Relay {
            grant: bl.playback.begin(bl.policy == LoginPolicy::FastSwitch),
            ..Relay::new()
        },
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
    run_broker_loop(
        listener_fd,
        relay_peer_uid,
        service,
        IDLE_EXIT,
        LoginPolicy::configured(),
    )
}

/// Inject the broker service and idle window so tests leave the
/// process environment alone and can observe idle exit promptly.
fn run_broker_loop(
    listener_fd: RawFd,
    relay_peer_uid: u32,
    pam_service: String,
    idle_exit: Duration,
    policy: LoginPolicy,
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

    bl.policy = policy;
    let result = loop {
        #[cfg(feature = "seat-lab")]
        if policy == LoginPolicy::FastSwitch {
            bl.playback.reconcile(&mut bl.opened);
        }
        if let Err(e) = event_loop.dispatch(Some(Duration::from_secs(1)), &mut bl) {
            break Err(io::Error::other(e));
        }
        if !bl.running {
            break Ok(());
        }
        let elapsed = bl.idle_since.is_some_and(|t| t.elapsed() >= idle_exit);
        if should_idle_exit(bl.has_connection(), elapsed) {
            // Race-drain (Amendment A2.2): one last non-blocking
            // accept; if a connection slipped in, service it and stay.
            match admit_one(&mut bl) {
                Ok(true) => {}
                Ok(false) => {
                    tracing_log("idle window elapsed; exiting (unit deactivates)");
                    break Ok(());
                }
                Err(e) => break Err(e),
            }
        }
    };
    bl.shutdown();
    result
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

    const RELAY_UID: u32 = 1000;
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
    /// `Reap::finish`/`cancel_current` the loop uses). This is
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
                    r.on_worker_readable(slot.current().unwrap(), compositor)
                }
                RelayPhase::AwaitGreeterConvResponse | RelayPhase::AwaitGreeterStartSession => {
                    r.on_compositor_readable(slot.current().unwrap(), compositor, false)
                }
            };
            match step {
                Ok(RelayStep::Continue) => {}
                Ok(RelayStep::Finished(d)) => {
                    // Same as the loop's `step()`: caller reaps once at
                    // the terminal point (A8.6 — the relay step never
                    // reaps in-step).
                    Reap::from(&d).finish(slot);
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
        let mut slot = AuthSlot::new(RELAY_UID, 5, Duration::from_secs(10));
        slot.create(RELAY_UID, || {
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
    /// to the compositor as one-way `BrokerToCompositor::SessionOpened` /
    /// `SessionEnded{outcome}` frames (crash-vs-clean preserved). The
    /// compositor is a pure sink — it never sends a lifecycle frame.
    /// Scripted-worker socketpair (NOT a PAM mock — Epic R12).
    #[test]
    fn relay_emits_session_lifecycle_frames_to_compositor() {
        let mut slot = AuthSlot::new(RELAY_UID, 5, Duration::from_secs(10));
        slot.create(RELAY_UID, || {
            spawn_worker(|w| {
                w.send(&WorkerOutcome::AuthOk {
                    username: "alice".into(),
                    uid: 1000,
                    gid: 1000,
                })
                .unwrap();
                let spec: CompositorToBroker = w.recv().unwrap();
                assert!(matches!(spec, CompositorToBroker::StartSession { .. }));
                // A pipe stands in for the poll-only leader pidfd. Its
                // byte must survive both SCM_RIGHTS transfers.
                let (reader, writer) = nix::unistd::pipe().unwrap();
                assert_eq!(nix::unistd::write(&writer, b"X").unwrap(), 1);
                send_frame_with_fd(
                    &w,
                    &WorkerOutcome::SessionOpened {
                        username: "alice".into(),
                        uid: 1000,
                        gid: 1000,
                    },
                    Some(reader.as_fd()),
                )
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

        let (compositor, broker_end) = pair();
        let gt = thread::spawn(move || {
            let (s, fd) = recv_frame_with_fd::<BrokerToCompositor>(&compositor).unwrap();
            assert!(fd.is_none());
            assert_eq!(
                s,
                BrokerToCompositor::Success {
                    username: "alice".into(),
                    uid: 1000,
                    gid: 1000,
                }
            );
            compositor
                .send(&CompositorToBroker::StartSession {
                    cmd: vec!["/bin/sh".into()],
                    env: vec![],
                })
                .unwrap();
            let (opened, fd) = recv_frame_with_fd::<BrokerToCompositor>(&compositor).unwrap();
            assert_eq!(opened, BrokerToCompositor::SessionOpened);
            let mut byte = [0];
            assert_eq!(nix::unistd::read(fd.unwrap(), &mut byte).unwrap(), 1);
            assert_eq!(byte, *b"X");
            let (ended, fd) = recv_frame_with_fd::<BrokerToCompositor>(&compositor).unwrap();
            assert!(fd.is_none());
            assert_eq!(
                ended,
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
        let mut slot = AuthSlot::new(RELAY_UID, 5, Duration::from_secs(10));
        slot.create(RELAY_UID, || {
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
        let mut slot = AuthSlot::new(RELAY_UID, 5, Duration::from_secs(10));
        slot.create(RELAY_UID, || {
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
        let mut slot = AuthSlot::new(RELAY_UID, 5, Duration::from_secs(10));
        slot.create(RELAY_UID, || {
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
            r.on_worker_readable(slot.current().unwrap(), &broker_end)
                .unwrap(),
            RelayStep::Continue
        );
        assert_eq!(r.phase(), RelayPhase::AwaitGreeterConvResponse);
        // greeter response → forwarded to worker; back to await worker.
        assert_eq!(
            r.on_compositor_readable(slot.current().unwrap(), &broker_end, false)
                .unwrap(),
            RelayStep::Continue
        );
        assert_eq!(r.phase(), RelayPhase::AwaitWorker);
        // worker SessionEnded → terminal. A8.6 caller-reaps contract:
        // the relay step does NOT reap; the loop's `step()` reaps via
        // `Reap::finish` AFTER tearing the sources down (A8.2).
        let fin = r
            .on_worker_readable(slot.current().unwrap(), &broker_end)
            .unwrap();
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
        Reap::from(&disp).finish(&mut slot);
        assert!(slot.current().is_none(), "reaped after SessionEnded");
        gt.join().unwrap();
    }

    #[test]
    fn step_machine_greeter_cancel_at_conv_finishes_cancelled() {
        let mut slot = AuthSlot::new(RELAY_UID, 5, Duration::from_secs(10));
        slot.create(RELAY_UID, || {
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
            r.on_worker_readable(slot.current().unwrap(), &broker_end)
                .unwrap(),
            RelayStep::Continue
        );
        assert_eq!(r.phase(), RelayPhase::AwaitGreeterConvResponse);
        let fin = r
            .on_compositor_readable(slot.current().unwrap(), &broker_end, false)
            .unwrap();
        assert_eq!(fin, RelayStep::Finished(Disposition::Cancelled));
        // A8.6: relay step does not reap; caller reaps post-teardown.
        let RelayStep::Finished(disp) = fin else {
            unreachable!()
        };
        Reap::from(&disp).finish(&mut slot);
        assert!(
            slot.current().is_none(),
            "greeter Cancel SIGKILLed + reaped the worker"
        );
        gt.join().unwrap();
    }

    fn switching_broker() -> (EventLoop<'static, BrokerLoop>, BrokerLoop) {
        let event_loop = EventLoop::try_new().unwrap();
        let mut bl = BrokerLoop::new(
            -1,
            RELAY_UID,
            TEST_SERVICE.into(),
            event_loop.handle(),
            event_loop.get_signal(),
        );
        bl.policy = LoginPolicy::FastSwitch;
        (event_loop, bl)
    }

    #[test]
    fn switching_throttled_retry_keeps_auth_sources_armed() {
        let (_events, mut bl) = switching_broker();
        bl.slot = AuthSlot::new(RELAY_UID, 1, Duration::MAX);
        bl.slot.create(RELAY_UID, || spawn_worker(|_| {})).unwrap();
        let (_relay, broker) = pair();
        arm_relay(&mut bl, broker).unwrap();
        let token = bl.active.as_ref().unwrap().worker_token;
        let (_other, retry) = pair();
        activate(&mut bl, retry, RELAY_UID, "bob").unwrap();
        let still_armed = bl.active.as_ref().map(|a| a.worker_token);
        bl.drop_active();
        bl.slot.reap_current().unwrap().unwrap();
        assert_eq!(still_armed, Some(token));
    }

    fn begin_scripted(bl: &mut BrokerLoop, uid: u32) -> (SeqpacketChannel, u32) {
        let (relay, pid, _) = begin_with_delivery(bl, uid, false);
        (relay, pid)
    }

    fn begin_with_delivery(
        bl: &mut BrokerLoop,
        uid: u32,
        with_leader: bool,
    ) -> (SeqpacketChannel, u32, Option<OwnedFd>) {
        let (relay, broker) = pair();
        let mut relay = Some(relay);
        activate_with(bl, broker, RELAY_UID, |w, _| {
            // In this harness the compositor is also in the
            // forking process. Release its copy for real EOF.
            drop(relay.take());
            w.send(&WorkerOutcome::AuthOk {
                username: uid.to_string(),
                uid,
                gid: uid,
            })
            .unwrap();
            if let Ok(CompositorToBroker::StartSession { .. }) = w.recv() {
                let opened = WorkerOutcome::SessionOpened {
                    username: uid.to_string(),
                    uid,
                    gid: uid,
                };
                let leader = with_leader.then(|| {
                    nix::sys::socket::getsockopt(&w, nix::sys::socket::sockopt::PeerPidfd).unwrap()
                });
                send_frame_with_fd(&w, &opened, leader.as_ref().map(AsFd::as_fd)).unwrap();
                let _ = w.recv::<CompositorToBroker>();
                w.send(&WorkerOutcome::SessionEnded {
                    outcome: SessionOutcome::Exited { code: 0 },
                })
                .unwrap();
            }
        })
        .unwrap();
        let pid = bl.slot.current().unwrap().pid;
        let relay = relay.unwrap();
        bl.step(true);
        let (success, delivery) = recv_frame_with_fd::<BrokerToCompositor>(&relay).unwrap();
        assert!(matches!(success, BrokerToCompositor::Success { uid: got, .. } if got == uid));
        (relay, pid, delivery)
    }

    fn start(relay: &SeqpacketChannel) {
        relay
            .send(&CompositorToBroker::StartSession {
                cmd: vec!["/bin/sh".into()],
                env: vec![],
            })
            .unwrap();
    }

    fn assert_reaped(pid: u32) {
        use nix::sys::wait::{WaitPidFlag, waitpid};
        let pid = nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap());
        assert_eq!(
            waitpid(pid, Some(WaitPidFlag::WNOHANG)),
            Err(nix::errno::Errno::ECHILD)
        );
    }

    fn dispatch(events: &mut EventLoop<'_, BrokerLoop>, bl: &mut BrokerLoop) {
        events.dispatch(Some(Duration::from_secs(5)), bl).unwrap();
    }

    fn open_scripted(
        events: &mut EventLoop<'_, BrokerLoop>,
        bl: &mut BrokerLoop,
        uid: u32,
    ) -> (SeqpacketChannel, u32) {
        let (relay, pid) = begin_scripted(bl, uid);
        start(&relay);
        dispatch(events, bl); // StartSession
        dispatch(events, bl); // SessionOpened
        assert!(bl.slot.current().is_none());
        assert_eq!(
            relay.recv::<BrokerToCompositor>().unwrap(),
            BrokerToCompositor::SessionOpened
        );
        (relay, pid)
    }

    #[cfg(feature = "seat-lab")]
    fn service(bl: &mut BrokerLoop) -> impl Fn() -> Option<String> + use<> {
        use nix::sys::socket::{MsgFlags, recv};
        let (tx, rx) = socketpair(
            AddressFamily::Unix,
            SockType::SeqPacket,
            None,
            SockFlag::SOCK_NONBLOCK,
        )
        .unwrap();
        bl.playback.attach(tx, &mut bl.opened);
        move || {
            let mut buf = [0; 64];
            let n = recv(rx.as_raw_fd(), &mut buf, MsgFlags::MSG_DONTWAIT).ok()?;
            Some(String::from_utf8(buf[..n].to_vec()).unwrap())
        }
    }

    #[cfg(feature = "seat-lab")]
    #[test]
    fn playback_return_requires_the_original_attached_login() {
        let (mut events, mut bl) = switching_broker();
        let record = service(&mut bl);
        let (original, _) = open_scripted(&mut events, &mut bl, 1000);
        let id = bl.opened[0].active.id;
        // No leader pidfd on this scripted login. Even fresh AuthOk
        // cannot authorize a return without a verifiable original.
        assert_eq!(record().as_deref(), Some("begin"));
        assert_eq!(record(), None);
        let (fresh, _) = begin_scripted(&mut bl, 1000);
        assert_eq!(record().as_deref(), Some("begin"));
        assert_eq!(record(), None);
        fresh.send(&CompositorToBroker::Cancel).unwrap();
        bl.step(false);
        drop(original);
        bl.step_opened(0, false);
        assert_eq!(record(), Some(format!("end {id}")));
        let (_stale, _) = begin_scripted(&mut bl, 1000);
        assert_eq!(record().as_deref(), Some("begin"));
        assert_eq!(record(), None);
        bl.shutdown();
    }

    #[cfg(feature = "seat-lab")]
    #[test]
    fn playback_reconnect_with_two_logins_offers_only_attached_activations() {
        let (mut events, mut bl) = switching_broker();
        let record = service(&mut bl);
        let open = |events: &mut EventLoop<'_, BrokerLoop>, bl: &mut BrokerLoop, uid| {
            let (relay, pid, display) = begin_with_delivery(bl, uid, true);
            start(&relay);
            dispatch(events, bl);
            dispatch(events, bl);
            assert_eq!(
                relay.recv::<BrokerToCompositor>().unwrap(),
                BrokerToCompositor::SessionOpened
            );
            assert_eq!(record().as_deref(), Some("begin"));
            (
                relay,
                pid,
                display.unwrap(),
                bl.opened.last().unwrap().active.id,
            )
        };
        let (_alice, a, old, first) = open(&mut events, &mut bl, 1000);
        assert_eq!(record(), Some(format!("offer 1 {first} 1000")));
        drop(old); // park before the second login
        let (_bob, b, display, second) = open(&mut events, &mut bl, 1001);
        assert_eq!(record(), Some(format!("offer 2 {second} 1001")));
        drop(record);
        let restarted = service(&mut bl);
        assert_eq!(restarted(), Some(format!("recover 3 {second} 1001")));
        assert_eq!(restarted(), None);
        drop(display);

        let (fresh, _, returned) = begin_with_delivery(&mut bl, 1000, false);
        assert_eq!(restarted().as_deref(), Some("begin"));
        assert_eq!(restarted(), Some(format!("offer 4 {first} 1000")));
        fresh.send(&CompositorToBroker::Cancel).unwrap();
        bl.step(false);
        drop(restarted);
        let again = service(&mut bl);
        assert_eq!(again(), Some(format!("recover 5 {first} 1000")));
        assert_eq!(again(), None);

        // Even a retained delivery socket and a live worker cannot
        // authorize recovery once the original relay is detached.
        bl.opened[0].active.detach_compositor(&bl.loop_handle);
        drop(again);
        let detached = service(&mut bl);
        assert_eq!(detached(), None);
        drop(returned);
        assert_eq!(bl.opened.len(), 2);
        bl.shutdown();
        assert_reaped(a);
        assert_reaped(b);
    }

    #[test]
    fn system_lock_fresh_auth_cannot_open_a_second_login() {
        let (mut events, mut bl) = switching_broker();
        bl.policy = LoginPolicy::Reauthenticate;
        let (original, first) = open_scripted(&mut events, &mut bl, 1000);
        let (other, attempt) = begin_scripted(&mut bl, 1001);
        start(&other);
        dispatch(&mut events, &mut bl);
        assert!(
            bl.slot.current().is_none(),
            "second StartSession was forwarded"
        );
        assert!(matches!(
            other.recv::<BrokerToCompositor>(),
            Ok(BrokerToCompositor::Failure { .. })
        ));
        assert_reaped(attempt);
        let (resume, fresh) = begin_scripted(&mut bl, 1000);
        resume.send(&CompositorToBroker::Cancel).unwrap();
        dispatch(&mut events, &mut bl);
        assert_reaped(fresh);
        assert_eq!(bl.opened.len(), 1);
        bl.opened[0].worker.finish_input();
        dispatch(&mut events, &mut bl);
        assert!(matches!(
            original.recv::<BrokerToCompositor>(),
            Ok(BrokerToCompositor::SessionEnded { .. })
        ));
        assert_reaped(first);
    }

    #[test]
    fn switching_resume_eof_and_duplicate_start_preserve_both_sessions() {
        let (mut events, mut bl) = switching_broker();
        let (alice, first) = open_scripted(&mut events, &mut bl, 1000);
        let (bob, second) = open_scripted(&mut events, &mut bl, 1001);

        // The compositor consumes fresh Success and closes before StartSession.
        let (resume, fresh) = begin_scripted(&mut bl, 1000);
        drop(resume);
        dispatch(&mut events, &mut bl);
        assert_reaped(fresh);
        assert!(bl.slot.current().is_none());

        let (duplicate, attempt) = begin_scripted(&mut bl, 1001);
        start(&duplicate);
        dispatch(&mut events, &mut bl);
        assert_eq!(
            duplicate.recv::<BrokerToCompositor>().unwrap(),
            BrokerToCompositor::Failure {
                reason: "session already active".into(),
            }
        );
        assert_reaped(attempt);
        assert_eq!(bl.opened.len(), 2);

        // Each scripted worker reports teardown on input EOF. SessionEnded
        // must follow the original registration even after swap_remove.
        for (relay, pid) in [(alice, first), (bob, second)] {
            assert_eq!(bl.opened[0].worker.pid, pid);
            assert!(bl.has_connection());
            assert!(bl.idle_since.is_none());
            bl.opened[0].worker.finish_input();
            dispatch(&mut events, &mut bl);
            assert_eq!(
                relay.recv::<BrokerToCompositor>().unwrap(),
                BrokerToCompositor::SessionEnded {
                    outcome: SessionOutcome::Exited { code: 0 },
                }
            );
            assert_reaped(pid);
        }
        assert!(!bl.has_connection());
        assert!(bl.idle_since.is_some());
    }

    #[test]
    fn switching_eviction_and_stale_readiness_only_affect_old_auth() {
        let (mut events, mut bl) = switching_broker();
        let (_alice, first) = open_scripted(&mut events, &mut bl, 1000);
        let (old, superseded) = begin_scripted(&mut bl, 1002);
        bl.queue_step(bl.active.as_ref().unwrap().id, false);
        let (bob, second) = open_scripted(&mut events, &mut bl, 1001);
        assert_reaped(superseded);
        assert!(matches!(
            old.recv::<BrokerToCompositor>(),
            Err(TransportError::Closed)
        ));
        assert_eq!(bl.opened.len(), 2);
        assert_eq!(bl.opened[0].worker.pid, first);
        assert_eq!(bl.opened[1].worker.pid, second);
        assert!(bl.opened.iter().all(|s| s.active.compositor.is_some()));

        // A detached session still reserves its UID through worker EOF.
        drop(bob);
        bl.step_opened(1, false);
        let (duplicate, attempt) = begin_scripted(&mut bl, 1001);
        start(&duplicate);
        bl.step(false);
        assert!(matches!(
            duplicate.recv::<BrokerToCompositor>(),
            Ok(BrokerToCompositor::Failure { .. })
        ));
        assert_reaped(attempt);
        bl.shutdown();
        assert_reaped(first);
        assert_reaped(second);
    }

    #[test]
    fn switching_later_worker_does_not_hold_earlier_pidfd() {
        let (mut events, mut bl) = switching_broker();
        let (_alice, first) = open_scripted(&mut events, &mut bl, 1000);
        let (_bob, second) = open_scripted(&mut events, &mut bl, 1001);
        let pid_line = format!("Pid:\t{first}");
        let inherited = std::fs::read_dir(format!("/proc/{second}/fdinfo"))
            .unwrap()
            .any(|entry| {
                std::fs::read_to_string(entry.unwrap().path())
                    .unwrap()
                    .lines()
                    .any(|line| line == pid_line)
            });
        bl.shutdown();
        assert!(
            !inherited,
            "the second worker inherited the first worker's pidfd"
        );
    }

    #[test]
    fn switching_shutdown_reaps_opened_and_inflight_workers() {
        let (mut events, mut bl) = switching_broker();
        let (_alice, alice) = open_scripted(&mut events, &mut bl, 1000);
        let (_bob, bob) = open_scripted(&mut events, &mut bl, 1001);
        let (_attempt, auth) = begin_scripted(&mut bl, 1002);
        bl.shutdown();
        drop(bl);
        assert_reaped(auth);
        assert_reaped(alice);
        assert_reaped(bob);
    }

    #[test]
    fn switching_only_opened_session_frees_auth_slot() {
        let (_events, mut bl) = switching_broker();
        let (alice, pid) = begin_scripted(&mut bl, 1000);
        start(&alice);
        bl.step(false);
        assert_eq!(bl.slot.current().unwrap().pid, pid);
        let (other, retry) = pair();
        activate(&mut bl, retry, RELAY_UID, "bob").unwrap();
        assert!(matches!(
            other.recv::<BrokerToCompositor>(),
            Ok(BrokerToCompositor::Failure { .. })
        ));
        assert_eq!(bl.slot.current().unwrap().pid, pid);
        bl.step(true);
        assert_eq!(
            alice.recv::<BrokerToCompositor>().unwrap(),
            BrokerToCompositor::SessionOpened
        );
        assert!(
            bl.slot.current().is_none(),
            "opened session must release the auth slot"
        );
        assert!(bl.has_connection());
        assert!(bl.idle_since.is_none());
        drop(alice);
        bl.step_opened(0, false); // relay EOF
        bl.step_opened(0, true); // SessionEnded
        assert!(bl.has_connection());
        bl.step_opened(0, true); // worker EOF
        assert_reaped(pid);
        assert!(!bl.has_connection());
        assert!(bl.idle_since.is_some());
    }

    #[test]
    fn started_session_survives_retries_and_relay_loss_until_worker_exit() {
        for deliver_opened in [false, true] {
            let event_loop = EventLoop::try_new().expect("event loop");
            let mut bl = BrokerLoop::new(
                -1,
                RELAY_UID,
                TEST_SERVICE.into(),
                event_loop.handle(),
                event_loop.get_signal(),
            );
            bl.slot
                .create(RELAY_UID, || {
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
                activate(bl, broker_end, RELAY_UID, "alice").unwrap();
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
            assert!(bl.active.as_ref().unwrap().compositor.is_none());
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
        let mut slot = AuthSlot::new(RELAY_UID, 5, Duration::from_secs(10));
        slot.create(RELAY_UID, || {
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
            r.on_worker_readable(slot.current().unwrap(), &broker_end),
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
        log.record_refusal(1001, RELAY_UID);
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
            log.record_refusal(1001, RELAY_UID);
        }
        let entry = log.per_puid.get(&1001).expect("entry still present");
        assert_eq!(
            entry.suppressed, 99,
            "99 follow-up refusals should be suppressed, not logged"
        );
    }

    fn test_listener(name: &str) -> (OwnedFd, impl Fn() -> SeqpacketChannel) {
        use nix::sys::socket::{Backlog, UnixAddr, bind, connect, listen, socket};

        let addr = UnixAddr::new_abstract(
            format!("halmasuit-broker-test-{name}-{}", std::process::id()).as_bytes(),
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
        let open = move || {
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
        (listener, open)
    }

    #[test]
    fn full_authorized_relay_is_reaped_and_another_auth_progresses() {
        use nix::fcntl::{FcntlArg, OFlag, fcntl};
        use nix::sys::socket::{MsgFlags, send};

        let (listener, open) = test_listener("stalled");
        let uid = nix::unistd::geteuid().as_raw();
        let mut events = EventLoop::try_new().unwrap();
        let mut bl = BrokerLoop::new(
            listener.as_raw_fd(),
            uid,
            TEST_SERVICE.into(),
            events.handle(),
            events.get_signal(),
        );
        let _stalled = open();
        assert!(admit_one(&mut bl).unwrap());
        let pending = bl.pending.pop_front().unwrap();
        bl.loop_handle.remove(pending.token);
        let sock = pending.chan.as_fd();
        let flags = fcntl(sock, FcntlArg::F_GETFL).unwrap();
        assert!(OFlag::from_bits_retain(flags).contains(OFlag::O_NONBLOCK));
        // Fill the real accepted socket to EAGAIN before relaying AuthOk.
        while send(sock.as_raw_fd(), &[0; 1024], MsgFlags::MSG_DONTWAIT).is_ok() {}
        assert_eq!(
            send(sock.as_raw_fd(), &[0], MsgFlags::MSG_DONTWAIT),
            Err(nix::errno::Errno::EAGAIN)
        );
        activate_with(&mut bl, pending.chan, pending.puid, |w, _| {
            w.send(&WorkerOutcome::AuthOk {
                username: "alice".into(),
                uid: RELAY_UID,
                gid: RELAY_UID,
            })
            .unwrap();
            let _ = w.recv::<CompositorToBroker>();
        })
        .unwrap();
        let pid = bl.slot.current().unwrap().pid;
        dispatch(&mut events, &mut bl);
        assert!(bl.active.is_none());
        assert_reaped(pid);

        // Leave the first peer open and unread throughout the next auth.
        let next = open();
        assert!(admit_one(&mut bl).unwrap());
        next.send(&CompositorToBroker::BeginAuth {
            service: TEST_SERVICE.into(),
            username: "nobody".into(),
        })
        .unwrap();
        dispatch(&mut events, &mut bl);
        dispatch(&mut events, &mut bl);
        assert!(matches!(
            next.recv::<BrokerToCompositor>().unwrap(),
            BrokerToCompositor::ConvPrompt { .. }
                | BrokerToCompositor::ConvDisplay { .. }
                | BrokerToCompositor::Failure { .. }
        ));
        bl.shutdown();
    }

    #[test]
    fn wrong_peer_is_refused_before_pending_or_idle_state_changes() {
        let (listener, open) = test_listener("peer");
        let uid = nix::unistd::geteuid().as_raw();
        let event_loop = EventLoop::try_new().unwrap();
        let mut bl = BrokerLoop::new(
            listener.as_raw_fd(),
            uid.wrapping_add(1),
            TEST_SERVICE.into(),
            event_loop.handle(),
            event_loop.get_signal(),
        );
        let idle_since = bl.idle_since;
        let client = open();
        assert!(admit_one(&mut bl).unwrap());
        assert!(!bl.has_connection());
        assert!(bl.slot.current().is_none());
        assert_eq!(bl.idle_since, idle_since);
        assert!(bl.refusal_log.per_puid.contains_key(&uid));
        assert!(matches!(
            client.recv::<BrokerToCompositor>(),
            Err(TransportError::Closed)
        ));
    }

    /// A connection that has not sent its first frame never holds up
    /// the broker: other connections are served meanwhile, and the
    /// broker does not idle-exit under it. The compositor connects as
    /// soon as the greeter does and sends `BeginAuth` only once the
    /// user submits, which can be any time later.
    #[test]
    fn broker_serves_others_and_stays_up_while_a_connection_awaits_its_first_frame() {
        use std::os::fd::IntoRawFd;

        // Queue both silent clients first. With a zero idle window,
        // every dispatch tests whether the broker can exit immediately.
        let (listener, open) = test_listener("idle");
        let silent = open();
        let auth = open();
        let uid = nix::unistd::geteuid().as_raw();
        let listener_fd = listener.into_raw_fd();
        let broker = thread::spawn(move || {
            run_broker_loop(
                listener_fd,
                uid,
                TEST_SERVICE.into(),
                Duration::ZERO,
                LoginPolicy::Exclusive,
            )
        });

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

        // No other first frame can start a worker or interrupt either
        // pending connection.
        for frame in [
            CompositorToBroker::Cancel,
            CompositorToBroker::ConvResponse {
                response: Secret::new(String::new()),
            },
            CompositorToBroker::StartSession {
                cmd: vec![],
                env: vec![],
            },
        ] {
            let client = open();
            client.send(&frame).unwrap();
            assert!(matches!(
                client.recv::<BrokerToCompositor>(),
                Err(TransportError::Closed)
            ));
        }

        let other = open();
        check_reply(&other, "served while another connection is silent");

        check_reply(&silent, "served after outliving the idle window");

        // A `BeginAuth` that arrives after a wait becomes the in-flight
        // auth: the broker answers it (PAM's first frame, whatever this
        // host's stack makes of an unknown service) instead of closing
        // the connection.
        auth.send(&CompositorToBroker::BeginAuth {
            service: TEST_SERVICE.into(),
            username: "nobody".into(),
        })
        .expect("send BeginAuth");
        let (frame, fd) = recv_frame_with_fd::<BrokerToCompositor>(&auth)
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
        assert!(fd.is_none());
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
        log.record_refusal(1001, RELAY_UID);
        log.record_refusal(1001, RELAY_UID);
        log.record_refusal(1001, RELAY_UID);
        let entry_a = log.per_puid.get(&1001).expect("entry a");
        assert_eq!(entry_a.suppressed, 2, "two refusals suppressed for 1001");
        // Different uid: starts fresh.
        log.record_refusal(1002, RELAY_UID);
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
        let mut slot = AuthSlot::new(RELAY_UID, 5, Duration::from_secs(10));
        slot.create(RELAY_UID, || {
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
            r.on_worker_readable(slot.current().unwrap(), &broker_end)
                .unwrap(),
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
            r.on_worker_readable(slot.current().unwrap(), &broker_end)
                .unwrap(),
            RelayStep::Continue
        );
        assert_eq!(r.phase(), RelayPhase::AwaitGreeterStartSession);
        slot.cancel_current().unwrap().unwrap();
        gt.join().unwrap();
    }

    #[test]
    fn step_machine_convdisplay_then_convprompt_in_sequence_advances_to_convresponse() {
        // Mirrors the production gen-399 conv shape: `pam_u2f cue`
        // emits a display ("Please touch the device"), and `pam_unix`
        // emits a prompt ("Password: "). The broker MUST stay in
        // AwaitWorker through the display and ONLY advance to
        // AwaitGreeterConvResponse on the prompt.
        let mut slot = AuthSlot::new(RELAY_UID, 5, Duration::from_secs(10));
        slot.create(RELAY_UID, || {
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
        r.on_worker_readable(slot.current().unwrap(), &broker_end)
            .unwrap();
        assert_eq!(r.phase(), RelayPhase::AwaitWorker);
        // ConvPrompt → NOW advances.
        r.on_worker_readable(slot.current().unwrap(), &broker_end)
            .unwrap();
        assert_eq!(r.phase(), RelayPhase::AwaitGreeterConvResponse);
        // Greeter responds → back to AwaitWorker.
        r.on_compositor_readable(slot.current().unwrap(), &broker_end, false)
            .unwrap();
        assert_eq!(r.phase(), RelayPhase::AwaitWorker);
        slot.reap_current().unwrap().unwrap();
        gt.join().unwrap();
    }

    #[test]
    fn step_machine_two_convdisplays_in_sequence_both_stay_in_await_worker() {
        // Batched display sequence: e.g., an info banner followed by
        // an error banner before the next conv message. Both must
        // forward AND both must leave phase AwaitWorker.
        let mut slot = AuthSlot::new(RELAY_UID, 5, Duration::from_secs(10));
        slot.create(RELAY_UID, || {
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
        r.on_worker_readable(slot.current().unwrap(), &broker_end)
            .unwrap();
        assert_eq!(r.phase(), RelayPhase::AwaitWorker);
        r.on_worker_readable(slot.current().unwrap(), &broker_end)
            .unwrap();
        assert_eq!(r.phase(), RelayPhase::AwaitWorker);
        let fin = r
            .on_worker_readable(slot.current().unwrap(), &broker_end)
            .unwrap();
        assert!(matches!(
            fin,
            RelayStep::Finished(Disposition::AuthFailed { .. })
        ));
        let RelayStep::Finished(disp) = fin else {
            unreachable!()
        };
        Reap::from(&disp).finish(&mut slot);
        gt.join().unwrap();
    }
}
