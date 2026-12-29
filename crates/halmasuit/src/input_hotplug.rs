//! Stage each device before libinput's synchronous open callback.
//!
//! Bootstrap supplies startup fds. Once rootfs is up, inotify drives a queue of
//! one-shot, nonblocking requests to the seat opener. Only bare developer
//! launches open their own event nodes.
//!
//! Wait for the udev database entry before hotplug admission. Otherwise
//! path_add_device can sleep for up to two seconds on the render thread.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::{self, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use nix::errno::Errno;
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::sys::inotify::{AddWatchFlags, InitFlags, Inotify};
use nix::sys::stat::{major, minor};
use smithay::reexports::input::Libinput;
use smithay::reexports::rustix::{
    cmsg_space,
    net::{self, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendFlags},
};

const OPENER: &str = "/run/halmasuit-input.sock";
const DEV_INPUT: &str = "/dev/input";
const UDEV_DATA: &str = "/run/udev/data";

/// Events on `/dev/input` that can change which nodes are candidates:
/// creation, removal, a metadata change (udevd sets the group before it
/// writes the database entry), or a rename into place.
const DEV_INPUT_MASK: AddWatchFlags = AddWatchFlags::IN_CREATE
    .union(AddWatchFlags::IN_DELETE)
    .union(AddWatchFlags::IN_ATTRIB)
    .union(AddWatchFlags::IN_MOVED_TO);

/// Events on the udev database that make a node admissible: udevd
/// writes each entry by rename, so `IN_MOVED_TO` is the arrival signal.
const UDEV_DATA_MASK: AddWatchFlags = AddWatchFlags::IN_CREATE.union(AddWatchFlags::IN_MOVED_TO);

/// Open fds libinput holds, counted per device number (`st_rdev`).
#[derive(Default)]
pub struct HeldDevices {
    counts: HashMap<u64, usize>,
    prepared: Option<(PathBuf, u64, OwnedFd)>,
    on_release: Option<Box<dyn Fn()>>,
    /// Collect the initramfs grants only during libinput teardown.
    pub(super) suspending: Option<Vec<OwnedFd>>,
}

/// The initramfs has no opener. Only reuse a bootstrap descriptor after
/// exhausting its nonblocking evdev queue. Drop unplugged or continuously
/// busy devices instead of blocking the loop or replaying their backlog.
pub fn discard_pending(fd: &OwnedFd) -> bool {
    if !fcntl(fd, FcntlArg::F_GETFL).is_ok_and(|flags| flags & libc::O_NONBLOCK != 0) {
        return false;
    }
    let mut bytes = zeroize::Zeroizing::new([0u8; 4096]);
    for _ in 0..64 {
        match nix::unistd::read(fd, &mut bytes[..]) {
            Err(Errno::EAGAIN) => return true,
            Err(Errno::EINTR) | Ok(1..) => {}
            Err(_) | Ok(0) => return false,
        }
    }
    false
}

impl HeldDevices {
    pub fn take(&mut self, path: &Path) -> Result<OwnedFd, i32> {
        let (_, rdev, fd) = self
            .prepared
            .take_if(|(expected, _, _)| expected == path)
            .ok_or(libc::EACCES)?;
        self.open(rdev);
        Ok(fd)
    }

    fn open(&mut self, rdev: u64) {
        *self.counts.entry(rdev).or_default() += 1;
    }

    pub fn close(&mut self, rdev: u64) {
        if let Some(count) = self.counts.get_mut(&rdev) {
            *count -= 1;
            if *count == 0 {
                self.counts.remove(&rdev);
                // A new keyd device can reuse this number before libinput
                // processes the removal of the previous one.
                if let Some(wake) = &self.on_release {
                    wake();
                }
            }
        }
    }

    pub fn contains(&self, rdev: u64) -> bool {
        self.counts.contains_key(&rdev)
    }
}

/// Name of the udev database entry for a device number:
/// `c<major>:<minor>` under `/run/udev/data`.
pub fn udev_db_entry_name(rdev: u64) -> String {
    format!("c{}:{}", major(rdev), minor(rdev))
}

fn event_name(name: &str) -> bool {
    name.strip_prefix("event")
        .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether a `/dev/input` node should be handed to libinput now.
pub fn admits(
    name: &str,
    is_char_device: bool,
    rdev: u64,
    held: &HeldDevices,
    udev_dir: &Path,
) -> bool {
    event_name(name)
        && is_char_device
        && !held.contains(rdev)
        && udev_dir.join(udev_db_entry_name(rdev)).exists()
}

fn bootstrapped() -> bool {
    std::env::var_os("HALMASUIT_BOOTSTRAPPED").is_some()
}

fn parse_fds(list: &str) -> io::Result<Vec<RawFd>> {
    let mut fds = Vec::new();
    if list.is_empty() {
        return Ok(fds);
    }
    for field in list.split(',') {
        let raw = field.parse::<RawFd>().map_err(io::Error::other)?;
        if raw < 3 || !field.bytes().all(|b| b.is_ascii_digit()) || fds.contains(&raw) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid HALMASUIT_INPUT_FDS",
            ));
        }
        fds.push(raw);
    }
    Ok(fds)
}

/// Consume the list once at startup, before any subsequent exec. The
/// post-pivot fallback must never adopt the same fd numbers a second time.
pub fn inherited() -> io::Result<Vec<OwnedFd>> {
    if !bootstrapped() {
        return Ok(Vec::new());
    }
    let list = std::env::var("HALMASUIT_INPUT_FDS").map_err(io::Error::other)?;
    parse_fds(&list)?
        .into_iter()
        .map(halmasuit::seat_fds::take)
        .collect()
}

fn developer_open(path: &Path) -> io::Result<OwnedFd> {
    let flags =
        OFlag::O_RDWR | OFlag::O_NONBLOCK | OFlag::O_NOCTTY | OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW;
    Ok(nix::fcntl::open(
        path,
        flags,
        nix::sys::stat::Mode::empty(),
    )?)
}

/// Check the open inode against the current node too. A device number
/// alone can describe both sides of an unplug/replug during a request.
fn add_device(
    context: &mut Libinput,
    held: &RefCell<HeldDevices>,
    path: &Path,
    rdev: u64,
    fd: OwnedFd,
) -> io::Result<bool> {
    let file = std::fs::File::from(fd);
    let actual = file.metadata()?;
    let current = path.symlink_metadata()?;
    let flags = OFlag::from_bits_retain(fcntl(&file, FcntlArg::F_GETFL)?);
    if !actual.file_type().is_char_device()
        || actual.rdev() != rdev
        || actual.dev() != current.dev()
        || actual.ino() != current.ino()
        || flags & OFlag::O_ACCMODE != OFlag::O_RDWR
        || !flags.contains(OFlag::O_NONBLOCK)
        || held.borrow().contains(rdev)
    {
        return Err(Errno::ENODEV.into());
    }
    let path_str = path.to_str().ok_or(Errno::EINVAL)?;
    held.borrow_mut().prepared = Some((path.to_owned(), rdev, file.into()));
    // No RefCell borrow across re-entry. Drop the grant even if libinput
    // declines the device without calling open_restricted.
    let added = context.path_add_device(path_str).is_some();
    held.borrow_mut().prepared = None;
    Ok(added)
}

fn add_initial(
    context: &mut Libinput,
    held: &RefCell<HeldDevices>,
    fd: OwnedFd,
) -> io::Result<bool> {
    let path = std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))?;
    if path.parent() != Some(Path::new(DEV_INPUT))
        || !path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(event_name)
    {
        return Err(Errno::ENODEV.into());
    }
    let rdev = nix::sys::stat::fstat(&fd)?.st_rdev;
    add_device(context, held, &path, rdev, fd)
}

pub fn enumerate(context: &mut Libinput, held: &RefCell<HeldDevices>, mut initial: Vec<OwnedFd>) {
    if !bootstrapped() {
        visit_nodes(|path, _| {
            if let Ok(fd) = developer_open(&path) {
                initial.push(fd);
            }
        });
    }
    let mut device_count = 0_u32;
    for fd in initial {
        match add_initial(context, held, fd) {
            Ok(true) => device_count += 1,
            Ok(false) => tracing::debug!("libinput.path_add_device refused"),
            Err(e) => tracing::warn!(error = %e, "libinput: skipping invalid or removed input fd"),
        }
    }
    tracing::info!(
        device_count,
        "libinput direct: enumerated /dev/input/event* devices"
    );
}

fn visit_nodes(mut visit: impl FnMut(PathBuf, u64)) {
    let entries = match std::fs::read_dir(DEV_INPUT) {
        Ok(entries) => entries,
        Err(e) => {
            tracing::warn!(error = %e, "input hotplug: read_dir /dev/input failed");
            return;
        }
    };
    for entry in entries.flatten() {
        if entry.file_name().to_str().is_some_and(event_name)
            && let Ok(metadata) = entry.metadata()
            && metadata.file_type().is_char_device()
        {
            visit(entry.path(), metadata.rdev());
        }
    }
}

fn request(rdev: u64) -> io::Result<OwnedFd> {
    let fd = net::socket_with(
        net::AddressFamily::UNIX,
        net::SocketType::SEQPACKET,
        net::SocketFlags::CLOEXEC | net::SocketFlags::NONBLOCK,
        None,
    )?;
    net::connect(&fd, &net::SocketAddrUnix::new(OPENER)?)?;
    if !net::sockopt::socket_peercred(&fd)?.uid.is_root() {
        return Err(Errno::EACCES.into());
    }
    let packet = rdev.to_le_bytes();
    if net::send(&fd, &packet, SendFlags::NOSIGNAL | SendFlags::DONTWAIT)? != packet.len() {
        return Err(Errno::EIO.into());
    }
    Ok(fd)
}

fn receive(socket: &OwnedFd, rdev: u64) -> io::Result<OwnedFd> {
    let mut packet = [0; 8];
    // rustix owns the received rights, including any discarded on error.
    let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let msg = net::recvmsg(
        socket,
        &mut [IoSliceMut::new(&mut packet)],
        &mut control,
        RecvFlags::DONTWAIT | RecvFlags::CMSG_CLOEXEC,
    )?;
    if msg.bytes != packet.len()
        || msg
            .flags
            .intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
        || packet != rdev.to_le_bytes()
    {
        return Err(Errno::EPROTO.into());
    }
    let mut messages = control.drain();
    let Some(RecvAncillaryMessage::ScmRights(mut rights)) = messages.next() else {
        return Err(Errno::EPROTO.into());
    };
    let fd = rights.next().ok_or(Errno::EPROTO)?;
    if rights.next().is_some() || messages.next().is_some() {
        return Err(Errno::EPROTO.into());
    }
    Ok(fd)
}

struct Pending {
    path: PathBuf,
    rdev: u64,
    failures: u32,
    ready: Instant,
    reply: Option<(OwnedFd, Instant)>,
}

impl Pending {
    fn admissible(&self, held: &HeldDevices) -> bool {
        self.path.symlink_metadata().is_ok_and(|metadata| {
            metadata.rdev() == self.rdev
                && admits(
                    self.path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or_default(),
                    metadata.file_type().is_char_device(),
                    self.rdev,
                    held,
                    Path::new(UDEV_DATA),
                )
        })
    }

    /// One attempt per connection. A full accept queue, EOF or timeout
    /// retires this socket before the request goes to the back of the queue.
    fn poll(&mut self, now: Instant) -> io::Result<Option<OwnedFd>> {
        if let Some((socket, deadline)) = &self.reply {
            return match receive(socket, self.rdev) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if now >= *deadline {
                        return Err(Errno::ETIMEDOUT.into());
                    }
                    Ok(None)
                }
                result => result.map(Some),
            };
        }
        if !bootstrapped() {
            return developer_open(&self.path).map(Some);
        }
        self.reply = Some((request(self.rdev)?, now + Duration::from_secs(2)));
        Ok(None)
    }
}

#[derive(Default)]
struct Queue {
    pending: VecDeque<Pending>,
}

impl Queue {
    fn enqueue(&mut self, path: PathBuf, rdev: u64, now: Instant) {
        if !self.pending.iter().any(|job| job.rdev == rdev) {
            self.pending.push_back(Pending {
                path,
                rdev,
                failures: 0,
                ready: now,
                reply: None,
            });
        }
    }

    fn rescan(&mut self, held: &HeldDevices, now: Instant) {
        self.pending.retain(|job| job.admissible(held));
        visit_nodes(|path, rdev| {
            if !held.contains(rdev) && Path::new(UDEV_DATA).join(udev_db_entry_name(rdev)).exists()
            {
                self.enqueue(path, rdev, now);
            }
        });
    }

    fn retry(&mut self, mut job: Pending, now: Instant, error: &io::Error) {
        if job.failures >= 6 {
            tracing::warn!(rdev = job.rdev, %error, "input hotplug: opener retries exhausted");
            return;
        }
        job.reply = None;
        job.ready = now + Duration::from_millis(250 << job.failures);
        job.failures += 1;
        self.pending.push_back(job);
    }

    fn next(&mut self, now: Instant) -> Option<Pending> {
        let pos = self.pending.iter().position(|job| job.ready <= now)?;
        self.pending.remove(pos)
    }
}

struct Hotplug {
    context: Libinput,
    held: Rc<RefCell<HeldDevices>>,
    queue: Queue,
    dirty: bool,
    armed: bool,
}

impl Hotplug {
    fn advance(&mut self, mut job: Pending, now: Instant) {
        // Release the registry borrow before libinput re-enters it.
        if !job.admissible(&self.held.borrow()) {
            return;
        }
        let fd = match job.poll(now) {
            Ok(Some(fd)) => fd,
            Ok(None) => {
                self.queue.pending.push_front(job);
                return;
            }
            Err(e) => {
                self.queue.retry(job, now, &e);
                return;
            }
        };
        match add_device(&mut self.context, &self.held, &job.path, job.rdev, fd) {
            Ok(true) => {
                tracing::info!(path = %job.path.display(), "input hotplug: added device");
            }
            Ok(false) => {
                tracing::debug!(path = %job.path.display(), "input hotplug: libinput refused device");
            }
            Err(e) => self.queue.retry(job, now, &e),
        }
    }

    /// Only the front job may have a socket. Keep waiting for its reply
    /// without blocking dispatch, and let other devices pass delayed retries.
    fn tick(&mut self) -> TimeoutAction {
        let now = Instant::now();
        if std::mem::take(&mut self.dirty) {
            self.queue.rescan(&self.held.borrow(), now);
        }
        if let Some(job) = self.queue.next(now) {
            self.advance(job, now);
        }
        if self.queue.pending.is_empty() {
            self.armed = false;
            TimeoutAction::Drop
        } else if self.queue.pending.iter().any(|job| job.ready <= now) {
            TimeoutAction::ToDuration(Duration::from_millis(25))
        } else {
            // During backoff bound the delay for a new inotify wake.
            TimeoutAction::ToDuration(Duration::from_millis(250))
        }
    }

    fn wake<D: 'static>(this: &Rc<RefCell<Self>>, handle: &LoopHandle<'static, D>) {
        // A synchronous close inside path_add_device means libinput
        // rejected this device. Retrying on that close would spin forever.
        let Ok(mut state) = this.try_borrow_mut() else {
            return;
        };
        state.dirty = true;
        if state.armed {
            return;
        }
        let weak = Rc::downgrade(this);
        match handle.insert_source(Timer::immediate(), move |_, &mut (), _| {
            weak.upgrade()
                .map_or(TimeoutAction::Drop, |live| live.borrow_mut().tick())
        }) {
            Ok(_) => state.armed = true,
            Err(e) => tracing::error!(error = %e, "input hotplug: cannot schedule rescan"),
        }
    }
}

/// Removing the inotify source drops the sole strong reference to the
/// queue, including any outstanding socket and the watch's libinput clone.
pub fn start<D: 'static>(
    loop_handle: &LoopHandle<'static, D>,
    context: Libinput,
    held: Rc<RefCell<HeldDevices>>,
) -> io::Result<RegistrationToken> {
    let inotify = Inotify::init(InitFlags::IN_NONBLOCK | InitFlags::IN_CLOEXEC)?;
    inotify.add_watch(DEV_INPUT, DEV_INPUT_MASK)?;
    inotify.add_watch(UDEV_DATA, UDEV_DATA_MASK)?;
    let watch = Rc::new(RefCell::new(Hotplug {
        context,
        held,
        queue: Queue::default(),
        dirty: false,
        armed: false,
    }));
    let handle = loop_handle.downgrade();
    let weak = Rc::downgrade(&watch);
    watch.borrow().held.borrow_mut().on_release = Some(Box::new(move || {
        if let (Some(watch), Some(handle)) = (weak.upgrade(), handle.upgrade()) {
            Hotplug::wake(&watch, &handle);
        }
    }));
    Hotplug::wake(&watch, loop_handle);
    let handle = loop_handle.downgrade();
    loop_handle
        .insert_source(
            Generic::new(inotify, Interest::READ, Mode::Level),
            move |_, inotify, _: &mut D| match drain(inotify) {
                Ok(true) => {
                    if let Some(handle) = handle.upgrade() {
                        Hotplug::wake(&watch, &handle);
                    }
                    Ok(PostAction::Continue)
                }
                Ok(false) => Ok(PostAction::Continue),
                Err(e) => {
                    tracing::error!(error = %e, "input hotplug: inotify read failed; hotplug stopped");
                    Ok(PostAction::Remove)
                }
            },
        )
        .map_err(|e| io::Error::other(format!("insert input hotplug watch: {e}")))
}

/// Read every queued event without blocking. Returns whether any arrived.
fn drain(inotify: &Inotify) -> Result<bool, Errno> {
    let mut any = false;
    loop {
        match inotify.read_events() {
            Ok(events) => any |= !events.is_empty(),
            Err(Errno::EAGAIN) => return Ok(any),
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::sys::socket::{
        AddressFamily, ControlMessage, MsgFlags, SockFlag, SockType, send, sendmsg, socketpair,
    };
    use nix::sys::stat::makedev;
    use std::io::IoSlice;

    #[test]
    fn bootstrap_list_is_decimal_unique_and_can_be_empty() {
        assert_eq!(parse_fds("").unwrap(), Vec::<RawFd>::new());
        assert_eq!(parse_fds("4,12,5").unwrap(), [4, 12, 5]);
        for invalid in ["2", "-1", "+3", "3,03", "7,", ",5", "5, 6", "2147483648"] {
            assert!(parse_fds(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn prepared_fd_matches_one_path_and_one_open() {
        let path = Path::new("/dev/input/event5");
        let fd = tempfile::tempfile().unwrap();
        let number = fd.as_raw_fd();
        let mut held = HeldDevices {
            prepared: Some((path.to_owned(), 5, fd.into())),
            ..HeldDevices::default()
        };
        assert!(held.take(Path::new("/dev/input/event4")).is_err());
        let opened = held.take(path).unwrap();
        assert_eq!(opened.as_raw_fd(), number);
        assert!(held.contains(5));
        assert!(held.take(path).is_err());
        held.close(5);
        assert!(!held.contains(5));
    }

    fn pair() -> (OwnedFd, OwnedFd) {
        socketpair(
            AddressFamily::Unix,
            SockType::SeqPacket,
            None,
            SockFlag::SOCK_NONBLOCK | SockFlag::SOCK_CLOEXEC,
        )
        .unwrap()
    }

    #[test]
    fn bootstrap_input_requires_a_drained_live_nonblocking_fd() {
        let (device, writer) = pair();
        for byte in [1, 2, 3] {
            send(writer.as_raw_fd(), &[byte], MsgFlags::empty()).unwrap();
        }
        assert!(discard_pending(&device));
        let mut probe = [0];
        assert_eq!(nix::unistd::read(&device, &mut probe), Err(Errno::EAGAIN));
        send(writer.as_raw_fd(), &[4], MsgFlags::empty()).unwrap();
        assert_eq!(nix::unistd::read(&device, &mut probe), Ok(1));
        assert_eq!(probe, [4]);
        drop(writer);
        assert!(!discard_pending(&device));
        let (blocking, _writer) = nix::unistd::pipe().unwrap();
        assert!(!discard_pending(&blocking));
    }

    fn reply(socket: &OwnedFd, packet: &[u8], fds: &[RawFd]) {
        sendmsg::<()>(
            socket.as_raw_fd(),
            &[IoSlice::new(packet)],
            &[ControlMessage::ScmRights(fds)],
            MsgFlags::MSG_NOSIGNAL,
            None,
        )
        .unwrap();
    }

    #[test]
    fn reply_is_nonblocking_and_preserves_one_cloexec_fd() {
        let (client, server) = pair();
        let file = tempfile::tempfile().unwrap();
        let rdev = makedev(13, 65);
        assert_eq!(
            receive(&client, rdev).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        reply(&server, &rdev.to_le_bytes(), &[file.as_raw_fd()]);
        let fd = receive(&client, rdev).unwrap();
        assert_eq!(
            nix::sys::stat::fstat(&fd).unwrap().st_ino,
            file.metadata().unwrap().ino()
        );
        assert_eq!(fcntl(&fd, FcntlArg::F_GETFD).unwrap(), libc::FD_CLOEXEC);
    }

    #[test]
    fn rejects_wrong_device_packet_size_and_fd_count() {
        let (client, server) = pair();
        let file = tempfile::tempfile().unwrap();
        let raw = file.as_raw_fd();
        let packet = 3_u64.to_le_bytes();
        let mut oversized = [0; 9];
        oversized[..8].copy_from_slice(&packet);
        for invalid in [&packet[..7], &[0; 8], &oversized] {
            reply(&server, invalid, &[raw]);
            assert!(receive(&client, 3).is_err());
        }
        for fds in [&[raw, raw][..], &[raw; 8]] {
            reply(&server, &packet, fds);
            assert!(receive(&client, 3).is_err());
        }
        send(server.as_raw_fd(), &packet, MsgFlags::MSG_NOSIGNAL).unwrap();
        assert!(receive(&client, 3).is_err());
        drop(server);
        assert!(receive(&client, 3).is_err());
    }

    #[test]
    fn busy_device_yields_to_second_arrival_and_retries_once_per_deadline() {
        let now = Instant::now();
        let mut queue = Queue::default();
        for rdev in [1, 2, 1, 2] {
            queue.enqueue(PathBuf::from(format!("event{rdev}")), rdev, now);
        }
        let mut first = queue.next(now).unwrap();
        assert_eq!(first.rdev, 1);
        let (client, _server) = pair();
        first.reply = Some((client, now));
        let error = first.poll(now).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        queue.retry(first, now, &error);
        queue.enqueue(PathBuf::from("event1"), 1, now);
        assert_eq!(queue.next(now).unwrap().rdev, 2);
        assert!(queue.next(now).is_none());
        let mut deadline = now;
        for attempt in 0..6 {
            deadline += Duration::from_millis(250 << attempt);
            let retry = queue.next(deadline).unwrap();
            assert_eq!(retry.rdev, 1);
            assert!(retry.reply.is_none());
            queue.retry(retry, deadline, &error);
        }
        assert!(queue.pending.is_empty());
    }

    fn udev_dir_with_c13_64() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("c13:64"), b"").expect("write entry");
        dir
    }

    #[test]
    fn udev_entry_name_is_char_major_minor() {
        assert_eq!(udev_db_entry_name(makedev(13, 64)), "c13:64");
        assert_eq!(udev_db_entry_name(makedev(259, 1)), "c259:1");
    }

    #[test]
    fn admits_event_char_device_with_udev_entry_and_not_held() {
        let rdev = makedev(13, 64);
        let udev = udev_dir_with_c13_64();
        assert!(admits(
            "event3",
            true,
            rdev,
            &HeldDevices::default(),
            udev.path()
        ));
    }

    #[test]
    fn refuses_non_event_name() {
        let rdev = makedev(13, 64);
        let udev = udev_dir_with_c13_64();
        for name in ["mouse0", "event", "event2a", "event-1", "event2 (deleted)"] {
            assert!(!admits(
                name,
                true,
                rdev,
                &HeldDevices::default(),
                udev.path()
            ));
        }
    }

    #[test]
    fn refuses_non_char_file() {
        let rdev = makedev(13, 64);
        let udev = udev_dir_with_c13_64();
        assert!(!admits(
            "event3",
            false,
            rdev,
            &HeldDevices::default(),
            udev.path()
        ));
    }

    #[test]
    fn refuses_held_device_number() {
        let rdev = makedev(13, 64);
        let udev = udev_dir_with_c13_64();
        let mut held = HeldDevices::default();
        held.open(rdev);
        assert!(!admits("event3", true, rdev, &held, udev.path()));
    }

    #[test]
    fn refuses_missing_udev_entry() {
        let rdev = makedev(13, 64);
        let udev = tempfile::tempdir().expect("tempdir");
        assert!(!admits(
            "event3",
            true,
            rdev,
            &HeldDevices::default(),
            udev.path()
        ));
    }

    #[test]
    fn two_opens_then_one_close_is_still_held() {
        let rdev = makedev(13, 64);
        let mut held = HeldDevices::default();
        held.open(rdev);
        held.open(rdev);
        held.close(rdev);
        assert!(held.contains(rdev));
    }

    #[test]
    fn second_close_releases_device_number_and_wakes_rescan_for_replacement() {
        let rdev = makedev(13, 64);
        let wakes = Rc::new(std::cell::Cell::new(0));
        let counter = Rc::clone(&wakes);
        let mut held = HeldDevices {
            on_release: Some(Box::new(move || counter.set(counter.get() + 1))),
            ..HeldDevices::default()
        };
        held.open(rdev);
        held.open(rdev);
        held.close(rdev);
        assert_eq!(wakes.get(), 0);
        held.close(rdev);
        assert!(!held.contains(rdev));
        assert_eq!(wakes.get(), 1);
    }
}
