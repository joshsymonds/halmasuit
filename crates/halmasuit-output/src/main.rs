//! Socket-activated, unprivileged device providers for concurrent logins.
//! A single thread owns the control connection, every latch and the PCM.
//! A switch may proceed only after explicit cutoff or this process's exit.
mod camera;
mod changes;
mod control;
mod login;
mod output;
mod route;

use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use rustix::net::{self, SocketType, sockopt};
use std::io;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use control::Command;
use output::Output;
use route::{Grant, Live};

fn listener() -> io::Result<OwnedFd> {
    #[link(name = "systemd")]
    #[expect(unsafe_code, reason = "libsystemd socket activation API")]
    unsafe extern "C" {
        fn sd_listen_fds(unset_environment: libc::c_int) -> libc::c_int;
    }
    // SAFETY: no pointer arguments, leave the environment untouched.
    #[expect(unsafe_code, reason = "query the inherited descriptor count")]
    let count = unsafe { sd_listen_fds(0) };
    if count != 1 {
        return Err(io::Error::other("expected one systemd socket"));
    }
    // SAFETY: systemd verified our PID and the sole activation descriptor
    // at SD_LISTEN_FDS_START. Called once before opening any other files.
    #[expect(unsafe_code, reason = "take ownership of the activation socket")]
    let fd = unsafe { OwnedFd::from_raw_fd(3) };
    if sockopt::socket_type(&fd)? != SocketType::SEQPACKET || !sockopt::socket_acceptconn(&fd)? {
        return Err(io::Error::other("invalid broker listener"));
    }
    Ok(fd)
}

fn main() -> io::Result<()> {
    let listener = listener()?;
    let mut args = std::env::args().skip(1);
    let mode = args.next();
    if matches!(mode.as_deref(), Some("camera" | "microphone")) {
        let device = args.next().ok_or(io::ErrorKind::InvalidInput)?;
        if args.next().is_some() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        return if mode.as_deref() == Some("camera") {
            camera::run(&listener, &device)
        } else {
            camera::microphone(&listener, &device)
        };
    }
    let seat = mode
        .filter(|seat| matches!(seat.as_str(), "seat0" | "seat-lab"))
        .ok_or_else(|| io::Error::other("expected seat0 or seat-lab"))?;
    route::unlink()?;
    loop {
        let broker = net::accept_with(
            &listener,
            net::SocketFlags::CLOEXEC | net::SocketFlags::NONBLOCK,
        )?;
        if !sockopt::socket_peercred(&broker).is_ok_and(|peer| peer.uid.is_root()) {
            continue;
        }
        let mut handoff = Handoff::new(&seat, broker)?;
        if let Err(error) = handoff.run() {
            eprintln!("control lost: {error}");
        }
    }
}

fn watch(fd: &impl AsFd) -> PollFd<'_> {
    PollFd::new(fd.as_fd(), PollFlags::POLLIN)
}

fn ready(fd: &impl AsFd) -> bool {
    // Fail closed when checking for withdrawal. HUP and ERR count too.
    poll(&mut [watch(fd)], PollTimeout::ZERO) != Ok(0)
}

fn retire_after_quiet<T>(quiet: bool, live: &mut Option<T>, retire: impl FnOnce(T)) -> bool {
    if quiet && let Some(live) = live.take() {
        retire(live);
    }
    quiet
}

struct Handoff<'a> {
    seat: &'a str,
    broker: OwnedFd,
    serial: u64,
    changes: changes::Changes,
    pending: Vec<Grant>,
    live: Option<Live>,
    output: Output,
    next_scan: Instant,
}

impl<'a> Handoff<'a> {
    fn new(seat: &'a str, broker: OwnedFd) -> io::Result<Self> {
        Ok(Self {
            seat,
            broker,
            changes: changes::Changes::new()?,
            serial: 0,
            pending: Vec::new(),
            live: None,
            output: Output::new(seat)?,
            next_scan: Instant::now(),
        })
    }

    fn cutoff(&mut self) {
        if self.live.is_some()
            && !retire_after_quiet(self.output.close(), &mut self.live, Live::retire)
        {
            // Exit without dropping Live: its Presentation drop would
            // acknowledge cutoff even though the PCM remains unconfirmed.
            std::process::exit(1);
        }
    }

    // Preserve only delivery for broker revalidation. Drop still
    // closes PCM, the client, listener and each old cutoff latch.
    fn disconnect(&mut self) {
        if let Some(live) = &mut self.live {
            live.control_lost();
        }
        for grant in &mut self.pending {
            if grant.eligible(false) {
                grant.presentation.control_lost();
            }
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Begin => self.pending.retain(|g| g.recovery),
            Command::End(id) => {
                self.pending.retain(|g| g.id != id);
                if self.live.as_ref().is_some_and(|live| live.grant.id == id) {
                    self.cutoff();
                }
            }
            Command::Offer {
                login,
                uid,
                recovery,
                delivery,
                leader,
            } => {
                if !recovery {
                    self.pending.retain(|g| g.recovery);
                }
                match Grant::new(login, uid, recovery, delivery, leader, self.seat) {
                    Ok(grant) => self.pending.push(grant),
                    Err(error) => eprintln!("grant refused {login}: {error}"),
                }
            }
        }
    }

    fn wait(&self) -> io::Result<()> {
        let mut fds = Vec::with_capacity(7 + 2 * self.pending.len());
        fds.push(watch(&self.broker));
        if let Some(live) = &self.live {
            fds.push(watch(&self.output));
            live.watch(&mut fds);
        }
        for grant in &self.pending {
            grant.watch(&mut fds);
        }
        // No timer when parked. For active routes, a slow rescan picks
        // up delayed udev metadata even without another /dev event.
        let timeout = if fds.len() == 1 {
            PollTimeout::NONE
        } else {
            fds.push(watch(&self.changes));
            PollTimeout::from(1000_u16)
        };
        poll(&mut fds, timeout)?;
        Ok(())
    }

    fn scan(&mut self) {
        self.output.refresh();
        self.next_scan = Instant::now() + Duration::from_secs(1);
    }

    fn run(&mut self) -> io::Result<()> {
        loop {
            self.wait()?;
            // Process broker changes and withdrawals before attempting a
            // promotion, including when all three become readable at once.
            if ready(&self.broker) {
                match control::receive(&self.broker, &mut self.serial) {
                    Ok(Some(command)) => self.command(command),
                    Ok(None) => break,
                    Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {
                        break;
                    }
                    Err(error) => return Err(error),
                }
                continue;
            }
            if ready(&self.changes) {
                self.changes.flush()?;
            }
            if self.live.is_some() && (Instant::now() >= self.next_scan || ready(&self.output)) {
                self.scan();
            }
            if let Some(live) = &mut self.live
                && !live.step(&mut self.output, &self.broker)
            {
                self.cutoff();
            }
            let mut index = 0;
            while index < self.pending.len() {
                let grant = &self.pending[index];
                if !grant.eligible(false) {
                    self.pending.remove(index);
                } else if ready(&grant.presentation.gate) {
                    let grant = self.pending.remove(index);
                    if self.live.is_none() && grant.presented() {
                        self.scan();
                        if grant.eligible(false) && !ready(&grant.presentation.gate) {
                            self.live = Some(Live::listen(grant, self.seat)?);
                        }
                    }
                } else {
                    index += 1;
                }
            }
        }
        self.disconnect();
        Ok(())
    }
}

impl Drop for Handoff<'_> {
    fn drop(&mut self) {
        self.cutoff();
    }
}
