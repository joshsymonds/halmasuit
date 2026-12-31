//! Compositor-side relay for the sandboxed `halmasuit-decoder`
//! subprocess (Epic #12 task #7).
//!
//! Owns one `OwnedFd` (SOCK_SEQPACKET to the decoder) plus a pidfd
//! to the decoder process. Single-owner per Amendment A6/A8;
//! mirrors the established `BrokerEpisode` / `SeqpacketChannel`
//! pattern.
//!
//! ## Lifecycle
//!
//! 1. Check the compositor's identity before every launch. The
//!    decoder inherits its IPC socket on fd 3. Send the wallpaper
//!    via SCM_RIGHTS only after acquiring a pidfd.
//! 2. Each render or keepalive poll consumes a bounded batch of
//!    datagrams and retains the newest validated frame.
//! 3. On failure, retire the session before attempting a replacement.
//!    Allow three restarts in ten seconds. A terminal failure leaves
//!    the last good frame available until any configured fallback.
//! 4. Session drop sends Shutdown and signals via pidfd. The main
//!    loop's SIGCHLD handler reaps children without blocking renders.
//!
//! ## Hard rules honored
//!
//! - Single `OwnedFd` for the IPC socket (A6/A8); no
//!   `dup`/`Rc`/`Arc`.
//! - Decoder replies carry no fds. Supply no ancillary buffer so
//!   the kernel discards any rights.
//! - All send/recv are MSG_DONTWAIT (compositor never blocks on
//!   decoder IPC).
//! - Pidfd-based signaling, never raw `kill(pid, sig)` (CLAUDE.md
//!   memory: `project-pidfd-over-raw-kill`).
//! - Frame validation before GLES upload: `bytes_len <=
//!   MAX_FRAME_BYTES` AND `width * height * 4 == bytes_len` AND
//!   non-zero dims, enforced via `validate_frame_header`.

use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::fs::File;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use super::config::VideoCue;
use halmasuit_decoder_ipc::{
    CompositorToDecoder, DecoderToCompositor, MAX_CONTROL_MSG_BYTES, MAX_FRAME_BYTES, WIRE_VERSION,
    encode_control, try_decode_control, validate_frame_header,
};
use nix::sys::socket::{
    AddressFamily, ControlMessage, MsgFlags, SockFlag, SockType, recvmsg, sendmsg, socketpair,
};
use nix::unistd::{ResGid, ResUid, getresgid, getresuid};
use thiserror::Error;
use tracing::{debug, error, info, warn};

/// fd number the parent dup2's the child's IPC socket end to before
/// exec. Mirrors `halmasuit_decoder::IPC_FD`.
const IPC_CHILD_FD: RawFd = 3;

/// A Ready and a frame can arrive together. Count control messages
/// too, and bound copying to at most two maximum-size datagrams.
const MAX_DATAGRAMS_PER_POLL: usize = 2;

/// Restart policy: at most this many decoder restarts per window
/// before the relay gives up and the wallpaper engine falls back.
const MAX_RESTARTS_PER_WINDOW: u32 = 3;
/// Sliding window for the restart counter (seconds).
const RESTART_WINDOW_SECS: u64 = 10;

/// Errors from the relay's setup and per-frame loop.
#[derive(Debug, Error)]
pub enum RelayError {
    #[error("waiting for compositor privilege drop")]
    AwaitingDrop,
    #[error("cannot check decoder identity: {0}")]
    Identity(nix::Error),
    #[error("socketpair failed: {0}")]
    Socketpair(nix::Error),
    #[error("setsockopt SO_SNDBUF/SO_RCVBUF failed: {0}")]
    SetSockOpt(nix::Error),
    #[error("failed to open wallpaper file {path:?}: {err}")]
    OpenWallpaper {
        path: std::path::PathBuf,
        err: std::io::Error,
    },
    #[error("failed to spawn halmasuit-decoder: {0}")]
    Spawn(std::io::Error),
    #[error("pidfd_open failed: {0}")]
    PidfdOpen(nix::Error),
    #[error("IPC error: {0}")]
    Ipc(IpcError),
}

/// Errors from the IPC encode/decode path. Distinct from `RelayError`
/// so callers can match without the spawn-side variants getting in
/// the way.
#[derive(Debug, Error)]
pub enum IpcError {
    #[error("codec: {0}")]
    Codec(halmasuit_decoder_ipc::CodecError),
    #[error("io: {0}")]
    Io(nix::Error),
    #[error("partial-frame datagram from decoder")]
    PartialFrame,
    #[error("peer closed connection")]
    Closed,
}

impl From<IpcError> for RelayError {
    fn from(e: IpcError) -> Self {
        Self::Ipc(e)
    }
}

/// One RGBA8 frame ready for GLES upload by the VideoBackend.
#[derive(Debug)]
pub struct LatestFrame {
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
    /// Relay-local monotonic counter, preserved across respawns.
    pub frame_idx: u64,
}

/// Thin wrapper around the IPC socket fd. Owns the OwnedFd plus a
/// reusable receive buffer sized for the largest expected datagram
/// (frame header + control msg cap). Buffer is in `RefCell` to keep
/// `&self` recv on the calloop borrow path while allowing interior
/// mutation. Single-owner per A6/A8: never `dup`/`Rc`/`Arc` this.
pub struct DecoderChannel {
    fd: OwnedFd,
    recv_buf: RefCell<Vec<u8>>,
}

impl DecoderChannel {
    fn new(fd: OwnedFd) -> Self {
        // Buffer sized for the largest possible atomic frame datagram:
        // [length_prefix:4][header_json:N][payload:M] where M ≤
        // MAX_FRAME_BYTES and N ≤ MAX_CONTROL_MSG_BYTES. Sizing at
        // exactly MAX_FRAME_BYTES would truncate a max-bound frame
        // by the header bytes — kernel would set MSG_TRUNC and the
        // downstream `payload_end != n` check would respawn-loop.
        // Allocate once at startup and reuse forever.
        const BUF_SIZE: usize =
            MAX_FRAME_BYTES as usize + MAX_CONTROL_MSG_BYTES as usize + std::mem::size_of::<u32>();
        Self {
            fd,
            recv_buf: RefCell::new(vec![0u8; BUF_SIZE]),
        }
    }

    /// Send a control message — JSON header, one datagram.
    /// `MSG_DONTWAIT`: a wedged decoder is fail-closed.
    fn send_control(&self, msg: &CompositorToDecoder) -> Result<(), IpcError> {
        let bytes = encode_control(msg).map_err(IpcError::Codec)?;
        let n = nix::sys::socket::send(self.fd.as_raw_fd(), &bytes, MsgFlags::MSG_DONTWAIT)
            .map_err(IpcError::Io)?;
        if n == bytes.len() {
            Ok(())
        } else {
            Err(IpcError::PartialFrame)
        }
    }

    /// Send a `LoadFile` control message with the wallpaper fd in
    /// SCM_RIGHTS ancillary data.
    fn send_load_file(
        &self,
        loop_playback: bool,
        wallpaper_fd: BorrowedFd<'_>,
    ) -> Result<(), IpcError> {
        let msg = CompositorToDecoder::LoadFile { loop_playback };
        let bytes = encode_control(&msg).map_err(IpcError::Codec)?;
        let iov = [std::io::IoSlice::new(&bytes)];
        let raw_fd_array = [wallpaper_fd.as_raw_fd()];
        let cmsgs = [ControlMessage::ScmRights(&raw_fd_array)];
        sendmsg::<()>(
            self.fd.as_raw_fd(),
            &iov,
            &cmsgs,
            MsgFlags::MSG_DONTWAIT,
            None,
        )
        .map_err(IpcError::Io)?;
        Ok(())
    }

    /// Non-blocking recv of one decoder→compositor message. Returns
    /// `Ok(None)` on EAGAIN. The buffer is reused; the returned slice
    /// is valid only until the next recv.
    ///
    /// Wire v2 (Epic #12 task 10): a FRAME datagram packs
    /// `[length_prefix:4][header_json:N][payload:M]` into one atomic
    /// `recvmsg` — no second recv, no half-frame deadlock.
    fn recv_one(&self, payload_out: &mut Vec<u8>) -> Result<Option<RecvOutcome>, IpcError> {
        let mut buf = self.recv_buf.borrow_mut();
        let mut iov = [std::io::IoSliceMut::new(&mut buf)];
        let r = match recvmsg::<()>(self.fd.as_raw_fd(), &mut iov, None, MsgFlags::MSG_DONTWAIT) {
            Ok(r) => r,
            Err(nix::errno::Errno::EAGAIN) => return Ok(None),
            Err(e) => return Err(IpcError::Io(e)),
        };
        // MSG_TRUNC: the kernel had a larger datagram than our recv_buf
        // and the trailing bytes are gone. With recv_buf sized to
        // MAX_FRAME_BYTES + MAX_CONTROL_MSG_BYTES + 4 this should
        // never trip in normal operation; if it does, the peer is
        // sending oversized garbage and we treat it as a protocol
        // violation.
        if r.flags.contains(MsgFlags::MSG_TRUNC) {
            return Err(IpcError::Io(nix::errno::Errno::EMSGSIZE));
        }
        if r.bytes == 0 {
            return Err(IpcError::Closed);
        }
        let n = r.bytes;
        // Decode the header JSON from the front of the datagram.
        // `try_decode_control` returns `(msg, consumed)` where
        // `consumed = 4 + json_len`. For FrameHeader, payload bytes
        // are at `&buf[consumed..]`.
        let (msg, consumed): (DecoderToCompositor, usize) = try_decode_control(&buf[..n])
            .map_err(IpcError::Codec)?
            .ok_or(IpcError::PartialFrame)?;
        match msg {
            DecoderToCompositor::FrameHeader {
                frame_idx,
                pts_us,
                width,
                height,
                format,
                bytes_len,
            } => {
                validate_frame_header(width, height, format, bytes_len).map_err(IpcError::Codec)?;
                let payload_start = consumed;
                let payload_end = payload_start + bytes_len as usize;
                if payload_end != n {
                    // The datagram's trailing payload doesn't match
                    // the header's declared length — protocol
                    // violation (oversized or truncated).
                    return Err(IpcError::PartialFrame);
                }
                let _ = pts_us; // not yet consumed downstream
                let _ = frame_idx; // overwritten by the relay's monotonic counter
                // Fill the caller-owned payload buffer in place;
                // poll_frames swaps it with the existing
                // LatestFrame.bytes Vec so capacity is reused
                // across calls (eliminates the per-frame 8 MiB
                // allocation the prior `.to_vec()` caused).
                payload_out.clear();
                payload_out.extend_from_slice(&buf[payload_start..payload_end]);
                Ok(Some(RecvOutcome::Frame(FrameMeta { width, height })))
            }
            DecoderToCompositor::Ready { wire_version } => {
                if wire_version != WIRE_VERSION {
                    return Err(IpcError::Codec(
                        halmasuit_decoder_ipc::CodecError::WireVersionMismatch {
                            got: wire_version,
                            expected: WIRE_VERSION,
                        },
                    ));
                }
                Ok(Some(RecvOutcome::Ready))
            }
            DecoderToCompositor::EndOfFile => Ok(Some(RecvOutcome::EndOfFile)),
            DecoderToCompositor::DecoderError { code, message } => {
                Ok(Some(RecvOutcome::DecoderError { code, message }))
            }
        }
    }
}

impl AsFd for DecoderChannel {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

/// Outcome of one `recv_one` call. Pulled out so the relay's
/// `poll_frames` can act on each message kind without re-decoding.
/// `Frame` carries only metadata; the payload bytes are filled
/// into the caller-owned scratch passed to `recv_one`.
#[derive(Debug)]
enum RecvOutcome {
    Ready,
    Frame(FrameMeta),
    EndOfFile,
    DecoderError {
        code: halmasuit_decoder_ipc::DecoderErrorCode,
        message: String,
    },
}

/// Per-frame metadata extracted from the wire header.
#[derive(Debug)]
struct FrameMeta {
    width: u32,
    height: u32,
}

/// Own the socket and signaling authority together, including while
/// setup is fallible. No file is sent until pidfd_open succeeds.
struct DecoderSession {
    chan: DecoderChannel,
    pidfd: Option<OwnedFd>,
}

impl Drop for DecoderSession {
    fn drop(&mut self) {
        let _ = self.chan.send_control(&CompositorToDecoder::Shutdown);
        // On pidfd_open failure the decoder is still awaiting LoadFile.
        // Closing the channel also delivers EOF. Never signal a raw PID.
        if let Some(pidfd) = &self.pidfd
            && let Err(err) = crate::pidfd_send_signal(pidfd, libc::SIGKILL)
            && err.raw_os_error() != Some(libc::ESRCH)
        {
            warn!(error = %err, "wallpaper: failed to terminate decoder");
        }
        // main's SIGCHLD source drains waitpid(-1, WNOHANG), including
        // children that exit after this callback returns.
    }
}

/// The last validated frame and restart budget survive replacement
/// of the decoder session. An empty slot means the relay is dead.
pub struct DecoderRelay {
    session: RefCell<Option<DecoderSession>>,
    /// Wallpaper source path, kept so [`Self::respawn`] can re-open
    /// the file and re-send `LoadFile` after a decoder failure.
    source: PathBuf,
    loop_playback: bool,
    /// Reusable RGBA payload buffer for the recv path. On a
    /// successful frame recv, `recv_one` fills this in place
    /// (clear + extend_from_slice into preserved capacity); then
    /// `poll_frames` swaps it with the existing
    /// `LatestFrame.bytes` Vec, so capacity is reused both sides
    /// of the swap. Steady-state recv produces ZERO allocations.
    payload_scratch: RefCell<Vec<u8>>,
    latest_frame: RefCell<Option<LatestFrame>>,
    /// Monotonic frame counter assigned by the relay across the
    /// relay's entire lifetime (NOT per decoder session). The wire-
    /// protocol `FrameHeader::frame_idx` resets to 0 on every
    /// LoadFile (= every respawn), so VideoBackend's
    /// `last_uploaded_idx` cache would falsely match the new
    /// decoder's frame 0 against the old decoder's frame 0 and skip
    /// the re-upload. Relabeling at the relay boundary makes the
    /// idx strictly monotonic for the consumer.
    next_frame_idx: Cell<u64>,
    /// Sliding-window restart bookkeeping.
    restart_history: RefCell<Vec<Instant>>,
    /// True once Ready handshake received; spuriously-arriving frames
    /// before Ready are protocol violations.
    ready: RefCell<bool>,
}

impl DecoderRelay {
    /// Spawn the decoder, send LoadFile + wallpaper fd, return relay.
    pub fn spawn(wallpaper_path: &Path, loop_playback: bool) -> Result<Self, RelayError> {
        let session = spawn_decoder_session(wallpaper_path, loop_playback)?;
        Ok(Self::new(wallpaper_path, session, loop_playback))
    }

    fn new(wallpaper_path: &Path, session: DecoderSession, loop_playback: bool) -> Self {
        Self {
            session: RefCell::new(Some(session)),
            source: wallpaper_path.to_path_buf(),
            loop_playback,
            payload_scratch: RefCell::new(Vec::new()),
            latest_frame: RefCell::new(None),
            next_frame_idx: Cell::new(0),
            restart_history: RefCell::new(Vec::new()),
            ready: RefCell::new(false),
        }
    }

    /// Retarget the same sandbox. Only advance the restart configuration
    /// after a successful non-blocking send. The old frame remains drawable.
    /// Returns false when the requested clip can continue without a reload.
    pub fn switch(&mut self, cue: &VideoCue, file: &File) -> Result<bool, IpcError> {
        let session = self.session.get_mut().as_ref().ok_or(IpcError::Closed)?;
        if cue.continue_if_current
            && self.source == cue.source
            && self.loop_playback == cue.loop_playback
        {
            return Ok(false);
        }
        session
            .chan
            .send_load_file(cue.loop_playback, file.as_fd())?;
        self.source.clone_from(&cue.source);
        self.loop_playback = cue.loop_playback;
        Ok(true)
    }

    /// Start a fresh handshake, retaining the last good frame.
    fn respawn(&self) -> Result<(), RelayError> {
        let session = spawn_decoder_session(&self.source, self.loop_playback)?;
        *self.session.borrow_mut() = Some(session);
        *self.ready.borrow_mut() = false;
        info!("wallpaper: decoder respawned in-place");
        Ok(())
    }

    /// Read a bounded batch without blocking. Updates
    /// `latest_frame` to the newest validated frame. Returns `true`
    /// if at least one frame was received this call.
    pub fn poll_frames(&self) -> bool {
        let mut got_frame = false;
        for _ in 0..MAX_DATAGRAMS_PER_POLL {
            // Release the borrow before note_failure retires this session.
            let recv = {
                let slot = self.session.borrow();
                let Some(session) = slot.as_ref() else {
                    break;
                };
                session
                    .chan
                    .recv_one(&mut self.payload_scratch.borrow_mut())
            };
            match recv {
                Ok(None) => break, // EAGAIN: drained
                Ok(Some(RecvOutcome::Ready)) => {
                    *self.ready.borrow_mut() = true;
                    debug!("wallpaper: decoder Ready");
                }
                Ok(Some(RecvOutcome::Frame(meta))) => {
                    if !*self.ready.borrow() {
                        warn!("wallpaper: frame before Ready; protocol violation");
                        self.note_failure();
                        break;
                    }
                    // Relabel with the relay-local monotonic counter
                    // so VideoBackend's `last_uploaded_idx` is
                    // strictly increasing across respawns. Wire-
                    // protocol resets frame_idx to 0 on each
                    // LoadFile; relay-local is unique forever.
                    let idx = self.next_frame_idx.get();
                    self.next_frame_idx.set(idx.wrapping_add(1));
                    // Swap the freshly-filled payload_scratch with
                    // the old LatestFrame's bytes Vec — both Vecs
                    // are reused next iteration.
                    let mut slot = self.latest_frame.borrow_mut();
                    let mut bytes = slot.take().map(|f| f.bytes).unwrap_or_default();
                    std::mem::swap(&mut bytes, &mut *self.payload_scratch.borrow_mut());
                    *slot = Some(LatestFrame {
                        width: meta.width,
                        height: meta.height,
                        bytes,
                        frame_idx: idx,
                    });
                    got_frame = true;
                }
                Ok(Some(RecvOutcome::EndOfFile)) => {
                    info!("wallpaper: decoder EOF (no loop)");
                }
                Ok(Some(RecvOutcome::DecoderError { code, message })) => {
                    error!(?code, message, "wallpaper: decoder error frame");
                    self.note_failure();
                    break;
                }
                Err(IpcError::Closed) => {
                    warn!("wallpaper: decoder closed connection");
                    self.note_failure();
                    break;
                }
                Err(err) => {
                    error!(error = %err, "wallpaper: IPC error");
                    self.note_failure();
                    break;
                }
            }
        }
        got_frame
    }

    /// Latest validated frame, if any. Returns a borrow that the
    /// caller copies-or-uploads then releases.
    pub fn latest_frame(&self) -> Option<std::cell::Ref<'_, LatestFrame>> {
        if self.latest_frame.borrow().is_none() {
            None
        } else {
            Some(std::cell::Ref::map(self.latest_frame.borrow(), |o| {
                o.as_ref().unwrap()
            }))
        }
    }

    /// True if recovery failed or the budget ran out and the wallpaper
    /// engine should fall back. Consumed by `VideoBackend` after each
    /// poll to short-circuit the "keep rendering forever" path.
    pub fn is_dead(&self) -> bool {
        self.session.borrow().is_none()
    }

    fn note_failure(&self) {
        // Retire the old child even on exhaustion or a failed respawn.
        drop(self.session.take());
        let now = Instant::now();
        let count_after = {
            let mut hist = self.restart_history.borrow_mut();
            hist.retain(|t| now.duration_since(*t).as_secs() < RESTART_WINDOW_SECS);
            hist.push(now);
            u32::try_from(hist.len()).unwrap_or(u32::MAX)
        };
        if count_after > MAX_RESTARTS_PER_WINDOW {
            warn!(
                count = count_after,
                "wallpaper: decoder restart budget exhausted; relay dead"
            );
            return;
        }
        if let Err(err) = self.respawn() {
            error!(error = %err, "wallpaper: decoder respawn failed; relay dead");
        }
    }
}

// The saved input gid may differ from the primary gid. No component
// of the compositor's identity may still be root.
const fn decoder_identity_ready(uid: ResUid, gid: ResGid) -> bool {
    !uid.real.is_root()
        && !uid.effective.is_root()
        && !uid.saved.is_root()
        && gid.real.as_raw() != 0
        && gid.effective.as_raw() != 0
        && gid.saved.as_raw() != 0
}

/// Shared by the initial launch and every respawn. Check before even
/// opening the wallpaper, as ticks can run throughout the initrd.
fn spawn_decoder_session(
    wallpaper_path: &Path,
    loop_playback: bool,
) -> Result<DecoderSession, RelayError> {
    if !decoder_identity_ready(
        getresuid().map_err(RelayError::Identity)?,
        getresgid().map_err(RelayError::Identity)?,
    ) {
        return Err(RelayError::AwaitingDrop);
    }

    let (parent_end, child_end) = socketpair(
        AddressFamily::Unix,
        SockType::SeqPacket,
        None,
        SockFlag::SOCK_CLOEXEC,
    )
    .map_err(RelayError::Socketpair)?;

    // Bump SO_SNDBUF/SO_RCVBUF on BOTH ends. Each side of an AF_UNIX
    // socketpair has its own send/receive queues — setsockopt on the
    // parent doesn't propagate to the child. We're transient owners
    // of both fds here (between socketpair and fork-exec); set both
    // now so the child inherits a SNDBUF wide enough to send a
    // full-frame datagram without EMSGSIZE. Capped by the kernel's
    // wmem_max / rmem_max sysctls — nix/module.nix raises those to
    // MAX_FRAME_BYTES when wallpaper.type = "video".
    set_socket_buffers(&parent_end)?;
    set_socket_buffers(&child_end)?;

    let wallpaper_file = File::open(wallpaper_path).map_err(|err| RelayError::OpenWallpaper {
        path: wallpaper_path.to_path_buf(),
        err,
    })?;

    // Keep the parent's fd owned through all spawn error paths.
    let child_pid = fork_exec_decoder(child_end.as_fd())?;
    drop(child_end);
    let mut session = DecoderSession {
        chan: DecoderChannel::new(parent_end),
        pidfd: None,
    };
    session.pidfd = Some(pidfd_open(child_pid)?);
    session
        .chan
        .send_load_file(loop_playback, wallpaper_file.as_fd())?;
    // `wallpaper_file` drops here; the kernel-dup'd copy in the
    // decoder process keeps the underlying inode open.

    info!(
        decoder_pid = child_pid.as_raw(),
        "wallpaper: spawned halmasuit-decoder"
    );
    Ok(session)
}

/// Increase the socket buffers so a 1080p RGBA frame fits in one
/// SOCK_SEQPACKET datagram without ENOBUFS. The kernel doubles the
/// requested value internally; we ask for the frame cap.
fn set_socket_buffers(fd: &OwnedFd) -> Result<(), RelayError> {
    use nix::sys::socket::setsockopt;
    use nix::sys::socket::sockopt::{RcvBuf, SndBuf};
    let target = MAX_FRAME_BYTES as usize;
    setsockopt(fd, SndBuf, &target).map_err(RelayError::SetSockOpt)?;
    setsockopt(fd, RcvBuf, &target).map_err(RelayError::SetSockOpt)?;
    Ok(())
}

/// Open a pidfd for `pid` for race-free signaling. Pure libc syscall;
/// nix's wrapper exists in newer versions but we keep this local.
fn pidfd_open(pid: nix::unistd::Pid) -> Result<OwnedFd, RelayError> {
    #[expect(
        unsafe_code,
        reason = "pidfd_open is a numeric syscall (SYS_pidfd_open); the returned fd is wrapped in OwnedFd for RAII"
    )]
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid.as_raw() as libc::pid_t, 0_u32) };
    if raw < 0 {
        return Err(RelayError::PidfdOpen(nix::errno::Errno::last()));
    }
    let raw_i32 =
        i32::try_from(raw).map_err(|_| RelayError::PidfdOpen(nix::errno::Errno::EINVAL))?;
    #[expect(
        unsafe_code,
        reason = "pidfd_open just returned a fresh fd we own; OwnedFd::from_raw_fd takes ownership"
    )]
    let owned = unsafe { OwnedFd::from_raw_fd(raw_i32) };
    Ok(owned)
}

/// Fork+exec `halmasuit-decoder` with `child_socket_fd` dup2'd to
/// fd 3. Returns the child's pid.
fn fork_exec_decoder(child_socket: BorrowedFd<'_>) -> Result<nix::unistd::Pid, RelayError> {
    let child_socket_fd = child_socket.as_raw_fd();
    // The NixOS module supplies an absolute path. Otherwise use PATH.
    let binary: std::path::PathBuf = std::env::var_os("HALMASUIT_DECODER_PATH").map_or_else(
        || std::path::PathBuf::from("halmasuit-decoder"),
        std::path::PathBuf::from,
    );

    let mut cmd = Command::new(binary);
    cmd.arg0(OsStr::new("halmasuit-decoder"));

    // SAFETY: only credential checks, prctl, signal mask and fd
    // operations in the forked child. No allocation or locking.
    #[expect(
        unsafe_code,
        reason = "pre_exec runs in the child between fork and exec"
    )]
    unsafe {
        cmd.pre_exec(move || {
            if !decoder_identity_ready(getresuid()?, getresgid()?) {
                return Err(std::io::Error::from_raw_os_error(libc::EPERM));
            }
            // Prevent the exec itself from granting privileges.
            nix::sys::prctl::set_no_new_privs()?;
            // Reset the signal mask: calloop's signalfd in the parent
            // blocks SIGTERM/SIGINT; an inherited block is poison in
            // the child (memory: project-pre-exec-signal-mask).
            let empty: libc::sigset_t = std::mem::zeroed();
            let _ = libc::sigprocmask(
                libc::SIG_SETMASK,
                std::ptr::from_ref(&empty),
                std::ptr::null_mut(),
            );
            // dup2(fd, fd) is a no-op and would leave SOCK_CLOEXEC
            // set. The original socket otherwise closes on exec.
            let rc = if child_socket_fd == IPC_CHILD_FD {
                libc::fcntl(child_socket_fd, libc::F_SETFD, 0)
            } else {
                libc::dup2(child_socket_fd, IPC_CHILD_FD)
            };
            if rc < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let child = cmd.spawn().map_err(RelayError::Spawn)?;
    Ok(nix::unistd::Pid::from_raw(
        i32::try_from(child.id())
            .map_err(|_| RelayError::Spawn(std::io::Error::other("child pid out of i32 range")))?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    // The visual-wallpaper-video VM covers the live decoder and GPU.
    #[test]
    fn decoder_requires_a_complete_drop_but_allows_the_saved_input_gid() {
        use nix::unistd::{Gid, ROOT, Uid};

        let uid = ResUid {
            real: Uid::from_raw(998),
            effective: Uid::from_raw(998),
            saved: Uid::from_raw(998),
        };
        let gid = ResGid {
            real: Gid::from_raw(997),
            effective: Gid::from_raw(997),
            saved: Gid::from_raw(174),
        };
        assert!(!decoder_identity_ready(ResUid { real: ROOT, ..uid }, gid));
        assert!(!decoder_identity_ready(
            ResUid {
                effective: ROOT,
                ..uid
            },
            gid
        ));
        assert!(!decoder_identity_ready(ResUid { saved: ROOT, ..uid }, gid));
        assert!(!decoder_identity_ready(
            uid,
            ResGid {
                effective: Gid::from_raw(0),
                ..gid
            }
        ));
        assert!(decoder_identity_ready(uid, gid));
    }

    fn relay_pair() -> (DecoderRelay, OwnedFd) {
        let (parent, child) = socketpair(
            AddressFamily::Unix,
            SockType::SeqPacket,
            None,
            SockFlag::SOCK_CLOEXEC,
        )
        .unwrap();
        let session = DecoderSession {
            chan: DecoderChannel::new(parent),
            pidfd: None,
        };
        // Opening an empty path fails before any attempt to fork.
        (DecoderRelay::new(Path::new(""), session, true), child)
    }

    #[test]
    fn greeter_continues_the_intro_but_restores_it_after_logout() {
        use nix::sys::socket::recv;

        let (mut relay, child) = relay_pair();
        relay.source = "intro.mp4".into();
        let file = tempfile::tempfile().unwrap();
        let mut cue: VideoCue =
            serde_json::from_str(r#"{"source":"intro.mp4","continue_if_current":true}"#).unwrap();
        let mut buffer = [0; 128];
        let mut load = |cue: &VideoCue, expected: bool| {
            let sent = relay.switch(cue, &file).unwrap();
            let result = recv(child.as_raw_fd(), &mut buffer, MsgFlags::MSG_DONTWAIT);
            if expected {
                let bytes = encode_control(&CompositorToDecoder::LoadFile {
                    loop_playback: cue.loop_playback,
                })
                .unwrap();
                assert_eq!(&buffer[..result.unwrap()], bytes.as_slice());
            } else {
                assert_eq!(result, Err(nix::errno::Errno::EAGAIN));
            }
            assert_eq!(sent, expected);
        };
        load(&cue, false);
        let desktop = serde_json::from_str(r#"{"source":"desktop.mp4"}"#).unwrap();
        load(&desktop, true);
        load(&cue, true);
        load(&cue, false);
        cue.loop_playback = false;
        load(&cue, true);
        load(&cue, false);
        // Existing hand-written cues still restart even on the same file.
        load(
            &serde_json::from_str(r#"{"source":"intro.mp4","loop":false}"#).unwrap(),
            true,
        );
    }

    #[test]
    fn poll_counts_ready_and_leaves_excess_frames_for_the_next_tick() {
        use halmasuit_decoder_ipc::{FrameFormat, encode_frame_datagram};
        use nix::sys::socket::send;

        let (relay, child) = relay_pair();
        let ready = encode_control(&DecoderToCompositor::Ready {
            wire_version: WIRE_VERSION,
        })
        .unwrap();
        send(child.as_raw_fd(), &ready, MsgFlags::MSG_DONTWAIT).unwrap();
        for frame_idx in 0..3 {
            let header = DecoderToCompositor::FrameHeader {
                frame_idx,
                pts_us: 0,
                width: 1,
                height: 1,
                format: FrameFormat::Rgba8,
                bytes_len: 4,
            };
            let frame = encode_frame_datagram(&header, &[0; 4]).unwrap();
            send(child.as_raw_fd(), &frame, MsgFlags::MSG_DONTWAIT).unwrap();
        }
        assert!(relay.poll_frames());
        assert_eq!(relay.latest_frame().unwrap().frame_idx, 0);
        assert!(relay.poll_frames());
        assert_eq!(relay.latest_frame().unwrap().frame_idx, 2);
        assert!(!relay.poll_frames());
    }

    #[test]
    fn failed_respawn_retires_the_old_channel_while_relay_is_still_alive() {
        use nix::sys::socket::recv;

        let (relay, child) = relay_pair();
        relay.note_failure();
        assert!(relay.is_dead());
        let mut buf = [0; 128];
        let n = recv(child.as_raw_fd(), &mut buf, MsgFlags::MSG_DONTWAIT).unwrap();
        let shutdown = encode_control(&CompositorToDecoder::Shutdown).unwrap();
        assert_eq!(&buf[..n], shutdown.as_slice());
        assert_eq!(
            recv(child.as_raw_fd(), &mut buf, MsgFlags::MSG_DONTWAIT),
            Ok(0)
        );
        assert!(!relay.poll_frames());
    }

    #[test]
    fn relay_error_display_for_open_failure() {
        let err = RelayError::OpenWallpaper {
            path: "/missing".into(),
            err: std::io::Error::from(std::io::ErrorKind::NotFound),
        };
        let s = format!("{err}");
        assert!(s.contains("/missing"));
        assert!(s.contains("wallpaper"));
    }

    #[test]
    fn ipc_error_categories_distinct() {
        // Exhaustiveness check that the wire-error categories are
        // discriminable for the relay's failure-counting logic.
        let cases = [
            IpcError::Codec(halmasuit_decoder_ipc::CodecError::OversizedControl(0, 0)),
            IpcError::Io(nix::errno::Errno::EAGAIN),
            IpcError::PartialFrame,
            IpcError::Closed,
        ];
        for err in &cases {
            assert!(!format!("{err}").is_empty(), "Display impl");
        }
    }
}
