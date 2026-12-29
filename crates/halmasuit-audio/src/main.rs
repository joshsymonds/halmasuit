//! One adapter per login, started before the leader execs the desktop.
//! The output service admits the connecting process and independently
//! verifies the selected login. This process has no grant authority and
//! opens no hardware devices.

mod monitor;
#[cfg(test)]
mod tests;

use std::{
    env,
    ffi::OsString,
    os::{
        fd::{AsFd, OwnedFd},
        unix::fs::MetadataExt,
    },
    path::PathBuf,
    rc::Rc,
    time::Duration,
};

use pipewire::{
    main_loop::MainLoopRc,
    spa::{
        param::audio::{AudioFormat, AudioInfoRaw},
        support::system::IoFlags,
        sys,
    },
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::inotify::{self, CreateFlags, WatchFlags},
    io::Errno,
    net::{
        self, AddressFamily, RecvFlags, SendFlags, SocketAddrUnix, SocketFlags, SocketType, sockopt,
    },
    process::{PidfdFlags, getppid, getuid, pidfd_open},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const DIRECTORY: &str = "/run/seat-playback";
const RETRY: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 200_000_000,
};
const FRAME: usize = 4;
const PACKET: usize = 480 * FRAME;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Login {
    Seatless,
    // Preserve the no-argument lab ABI, including peripheral activation.
    Lab,
}

impl Login {
    fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Self> {
        match (args.next(), args.next()) {
            (None, None) => Ok(Self::Lab),
            (Some(arg), None) if arg == "--seatless" => Ok(Self::Seatless),
            _ => Err("usage: halmasuit-audio [--seatless]".into()),
        }
    }

    fn select(self) -> Result<()> {
        match self {
            Self::Seatless => Err("unexpected seat activation request for seatless login".into()),
            Self::Lab => activate(),
        }
    }
}

fn main() -> Result<()> {
    let login = Login::parse(env::args_os().skip(1))?;
    let parent = getppid().ok_or("missing login parent")?;
    let leader = pidfd_open(parent, PidfdFlags::empty())?;
    if getppid() != Some(parent) || parent.is_init() {
        return Err("lost login parent".into());
    }
    let address = SocketAddrUnix::new(format!("{DIRECTORY}/pcm"))?;
    let mut retries = 0;
    loop {
        // Arm before connect so even a withdrawal and immediate rebind
        // during stream teardown will wake us. Discard the old watch with
        // this iteration, including events for the previous listener.
        let watch = inotify::init(CreateFlags::CLOEXEC)?;
        let changes = WatchFlags::CREATE
            | WatchFlags::MOVED_TO
            | WatchFlags::DELETE_SELF
            | WatchFlags::MOVE_SELF
            | WatchFlags::ATTRIB;
        match inotify::add_watch(&watch, DIRECTORY, changes) {
            Ok(_) => {}
            Err(Errno::NOENT) => {
                inotify::add_watch(&watch, "/run", changes)?;
                // The runtime directory could have appeared between watches.
                if std::fs::exists(DIRECTORY)? {
                    continue;
                }
            }
            Err(error) => return Err(error.into()),
        }
        let mut waiting = [
            PollFd::new(&leader, PollFlags::IN),
            PollFd::new(&watch, PollFlags::IN),
        ];
        if poll(&mut waiting[..1], Some(&Timespec::default()))? != 0 {
            break;
        }
        let socket = unix_socket(SocketType::SEQPACKET)?;
        sockopt::set_socket_send_buffer_size(&socket, 4 * PACKET)?;
        let retry = match net::connect(&socket, &address) {
            Ok(()) => {
                if let Err(error) = play(socket, &leader, login) {
                    eprintln!("halmasuit-audio: playback stopped ({error})");
                }
                None
            }
            // bind, chmod and listen are separate operations. Only retry
            // transient connect failures, never poll a parked route.
            Err(Errno::CONNREFUSED | Errno::ACCESS | Errno::AGAIN) if retries < 5 => Some(RETRY),
            Err(Errno::NOENT | Errno::CONNREFUSED | Errno::ACCESS | Errno::AGAIN) => None,
            Err(error) => return Err(error.into()),
        };
        retries = if poll(&mut waiting, retry.as_ref())? == 0 {
            retries + 1
        } else {
            0
        };
        if !waiting[0].revents().is_empty() {
            break;
        }
    }
    Ok(())
}

fn unix_socket(kind: SocketType) -> rustix::io::Result<OwnedFd> {
    net::socket_with(
        AddressFamily::UNIX,
        kind,
        SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
        None,
    )
}

fn private_graph(socket: &OwnedFd, leader: &OwnedFd) -> Result<OwnedFd> {
    let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").ok_or("missing runtime directory")?);
    let info = runtime.metadata()?;
    if !runtime.is_absolute() || info.uid() != getuid().as_raw() || info.mode() & 0o077 != 0 {
        return Err("expected private login runtime directory".into());
    }
    // The login can win the race with the user's PipeWire socket unit.
    // Bound the startup wait and abandon it immediately on withdrawal.
    let address = SocketAddrUnix::new(runtime.join("pipewire-0"))?;
    let mut ready = [
        PollFd::new(leader, PollFlags::IN),
        PollFd::new(socket, PollFlags::IN),
    ];
    for _ in 0..15 {
        let graph = unix_socket(SocketType::STREAM)?;
        match net::connect(&graph, &address) {
            Ok(()) => {
                if sockopt::socket_peercred(&graph)?.uid != getuid() {
                    return Err("PipeWire peer belongs to another user".into());
                }
                return Ok(graph);
            }
            Err(Errno::NOENT | Errno::CONNREFUSED | Errno::AGAIN) => {
                if poll(&mut ready, Some(&RETRY))? != 0 {
                    return Err("withdrawn while waiting for PipeWire".into());
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err("PipeWire socket unavailable".into())
}

fn activate() -> Result<()> {
    zbus::block_on(async {
        let bus = zbus::connection::Builder::system()
            .method_timeout(Duration::from_secs(3))
            .build()
            .await?;
        bus.call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            Some("org.freedesktop.login1.Manager"),
            "ActivateSessionOnSeat",
            &("self", "seat-lab"),
        )
        .await?;
        Ok(())
    })
}

fn confirm(
    socket: &OwnedFd,
    leader: &OwnedFd,
    select: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    let mut ready = [
        PollFd::new(leader, PollFlags::IN),
        PollFd::new(socket, PollFlags::IN),
    ];
    poll(&mut ready, None)?;
    if !ready[0].revents().is_empty() || ready[1].revents() != PollFlags::IN {
        return Ok(false);
    }
    let mut greeting = [0; 2];
    // Recovery must not change logind selection. A seatless login also
    // confirms its route without making a seat activation request.
    match (
        net::recv(socket, &mut greeting, RecvFlags::empty())?.0,
        greeting[0],
    ) {
        (1, b'+') => select()?,
        (1, b'=') => {}
        _ => return Ok(false),
    }
    if poll(&mut ready, Some(&Timespec::default()))? != 0 {
        return Ok(false);
    }
    Ok(net::send(socket, b"+", SendFlags::NOSIGNAL)? == 1)
}

fn play(socket: OwnedFd, leader: &OwnedFd, login: Login) -> Result<()> {
    if !confirm(&socket, leader, || login.select())? {
        return Ok(());
    }

    // Each confirmation owns a new connection, loop, stream and buffers.
    // Closing a route never drains or reuses its socket for a later login.
    let graph = private_graph(&socket, leader)?;
    let event_loop = MainLoopRc::new(None)?;
    let stop = event_loop.clone();
    let events = IoFlags::IN | IoFlags::HUP | IoFlags::ERR;
    let _logout = event_loop
        .loop_()
        .add_io(leader.as_fd(), events, move |_| stop.quit());
    let stop = event_loop.clone();
    let socket = Rc::new(socket);
    let _withdraw = event_loop
        .loop_()
        .add_io(socket.as_fd(), events, move |_| stop.quit());
    let output = socket.clone();
    playback_monitor().run(&event_loop, graph, move |samples| {
        send_pcm(&output, samples)
    })
}

fn playback_monitor() -> monitor::Monitor<'static> {
    let mut format = AudioInfoRaw::new();
    format.set_format(AudioFormat::S16LE);
    format.set_rate(48_000);
    format.set_channels(2);
    let mut position = format.position();
    position[..2].copy_from_slice(&[sys::SPA_AUDIO_CHANNEL_FL, sys::SPA_AUDIO_CHANNEL_FR]);
    format.set_position(position);
    monitor::Monitor {
        // Stable target shared with nix/seat-audio.nix and the lab fixtures.
        sink: "lab-sink",
        format,
        stride: 4,
        latency: "480/48000",
    }
}

fn send_pcm(socket: &OwnedFd, samples: &[u8]) -> bool {
    if !samples.len().is_multiple_of(FRAME) {
        return false;
    }
    for packet in samples.chunks(PACKET) {
        match net::send(socket, packet, SendFlags::NOSIGNAL | SendFlags::DONTWAIT) {
            Ok(len) if len == packet.len() => {}
            // No userspace queue. Drop the rest of this quantum on pressure.
            Err(Errno::AGAIN | Errno::NOBUFS | Errno::INTR) => break,
            _ => return false,
        }
    }
    true
}
