//! One unprivileged greeter per systemd Accept=yes connection.
//!
//! StandardInput=socket supplies the renderer's full-duplex lease. The
//! renderer may preselect a username in system lock mode. The reply
//! is the child's diagnostic PID, sent once after exec.
//! Exiting on either EOF or child death lets KillMode=control-group
//! retire this instance, including descendants of a launcher script.

use std::env;
use std::io::{self, Read};
use std::os::fd::{AsFd, BorrowedFd};
use std::path::Path;
use std::process::{Child, Command, Stdio};

use nix::errno::Errno;
use nix::fcntl::{FcntlArg, FdFlag, fcntl};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::prctl::set_no_new_privs;
use nix::sys::signal::{SigSet, Signal};
use nix::sys::signalfd::{SfdFlags, SignalFd};
use nix::sys::socket::{SockType, getsockopt, sockopt};
use nix::unistd::{getegid, geteuid, write};

// DMS/Quickshell needs the same EGL vendor and platform discovery
// settings as the renderer on NVIDIA systems.
const GRAPHICS_ENV: [&str; 4] = [
    "__EGL_VENDOR_LIBRARY_FILENAMES",
    "__EGL_EXTERNAL_PLATFORM_CONFIG_DIRS",
    "__GLX_VENDOR_LIBRARY_NAME",
    "LIBGL_DRIVERS_PATH",
];

fn main() -> io::Result<()> {
    let uid = geteuid().as_raw();
    let gid = getegid().as_raw();
    // Preserve the former greeter-specific UID/GID floor. The service
    // manager must have selected the account before starting us.
    if !(100..u32::MAX).contains(&uid) || !(100..u32::MAX).contains(&gid) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "invalid greeter service UID or GID",
        ));
    }
    let stdin = io::stdin();
    let lease = stdin.as_fd();
    let compositor = env::var("HALMASUIT_COMPOSITOR_UID")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|uid| (1..u32::MAX).contains(uid))
        .ok_or_else(|| io::Error::other("missing or invalid HALMASUIT_COMPOSITOR_UID"))?;
    authorize(lease, compositor)?;
    fcntl(lease, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
    let hint = if env::var("HALMASUIT_SYSTEM_LOCK").as_deref() == Ok("1") {
        read_hint(stdin.lock())?
    } else {
        String::new()
    };
    // The renderer can go away while systemd is starting this instance.
    if lease_ended(
        &mut [PollFd::new(lease, PollFlags::POLLIN)],
        PollTimeout::ZERO,
    )? {
        return Ok(());
    }
    set_no_new_privs()?;
    SigSet::empty().thread_set_mask()?;

    let mut command = greeter_command(uid, |key| env::var(key).ok())?;
    if !hint.is_empty() {
        command.env("HALMASUIT_LOCK_USER", hint);
        if env::var("HALMASUIT_FAST_USER_SWITCHING").as_deref() == Ok("1") {
            command.env("HALMASUIT_FAST_USER_SWITCHING", "1");
        }
    }
    let mut child = command.spawn()?;
    announce(lease, child.id())?;
    supervise(lease, &mut child)
}

fn read_hint(mut input: impl Read) -> io::Result<String> {
    let mut len = [0];
    input.read_exact(&mut len)?;
    let mut bytes = vec![0; usize::from(len[0])];
    input.read_exact(&mut bytes)?;
    String::from_utf8(bytes).map_err(|_| io::ErrorKind::InvalidData.into())
}

fn authorize(lease: BorrowedFd<'_>, compositor: u32) -> io::Result<()> {
    if getsockopt(&lease, sockopt::SockType)? != SockType::Stream
        || getsockopt(&lease, sockopt::PeerCredentials)?.uid() != compositor
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "expected a stream from the compositor",
        ));
    }
    Ok(())
}

fn greeter_command(uid: u32, lookup: impl Fn(&str) -> Option<String>) -> io::Result<Command> {
    let program = lookup("HALMASUIT_GREETER_COMMAND")
        .filter(|value| Path::new(value).is_absolute())
        .ok_or_else(|| io::Error::other("HALMASUIT_GREETER_COMMAND must be an absolute path"))?;
    let name =
        lookup("HALMASUIT_GREETER_NAME").unwrap_or_else(|| format!("halmasuit-greeter-{uid}"));
    let home = lookup("HALMASUIT_GREETER_HOME").unwrap_or_else(|| "/var/empty".to_owned());

    // A single executable path, including any spaces. Wrappers supply
    // arguments. Only stdout and stderr inherit the unit's journal streams.
    let mut command = Command::new(program);
    command
        .stdin(Stdio::null())
        .env_clear()
        .env("USER", &name)
        .env("LOGNAME", name)
        .env("HOME", home)
        .env("XDG_RUNTIME_DIR", "/run/halmasuit")
        .env("WAYLAND_DISPLAY", "/run/halmasuit/wayland-0")
        .env("GREETD_SOCK", "/run/halmasuit/greetd.sock")
        .env(
            "PATH",
            "/run/wrappers/bin:/run/current-system/sw/bin:/usr/bin:/bin",
        );
    for key in GRAPHICS_ENV {
        if let Some(value) = lookup(key).filter(|value| !value.is_empty()) {
            command.env(key, value);
        }
    }
    Ok(command)
}

fn announce(lease: BorrowedFd<'_>, pid: u32) -> io::Result<()> {
    let bytes = i32::try_from(pid)
        .map_err(|_| io::Error::other("greeter PID out of range"))?
        .to_le_bytes();
    let mut remaining = bytes.as_slice();
    while !remaining.is_empty() {
        match write(lease, remaining) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(count) => remaining = &remaining[count..],
            Err(Errno::EINTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

// After the optional hint the renderer sends no data. EOF, socket errors and unexpected input
// on the lease (always first) all end the instance.
fn lease_ended(watched: &mut [PollFd<'_>], timeout: PollTimeout) -> io::Result<bool> {
    loop {
        match poll(watched, timeout) {
            Err(Errno::EINTR) => {}
            Err(error) => return Err(error.into()),
            Ok(_) => return Ok(watched[0].any() != Some(false)),
        }
    }
}

fn supervise(lease: BorrowedFd<'_>, child: &mut Child) -> io::Result<()> {
    // Block SIGCHLD only after spawn so the greeter can reap its own
    // children normally. The first try_wait covers an earlier exit.
    let mut mask = SigSet::empty();
    mask.add(Signal::SIGCHLD);
    mask.thread_block()?;
    let signals = SignalFd::with_flags(&mask, SfdFlags::SFD_CLOEXEC | SfdFlags::SFD_NONBLOCK)?;
    let mut fds = [
        PollFd::new(lease, PollFlags::POLLIN),
        PollFd::new(signals.as_fd(), PollFlags::POLLIN),
    ];
    loop {
        if let Some(status) = child.try_wait()? {
            eprintln!("greeter exited with {status}");
            return Ok(());
        }
        if lease_ended(&mut fds, PollTimeout::NONE)? {
            return Ok(());
        }
        // A stop or continue also wakes us. Only try_wait confirms exit.
        signals.read_signal()?;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::Read;
    use std::os::unix::net::{UnixDatagram, UnixStream};

    use super::*;

    #[test]
    fn lease_requires_a_stream_from_the_configured_uid() -> io::Result<()> {
        let (lease, _renderer) = UnixStream::pair()?;
        let uid = geteuid().as_raw();
        authorize(lease.as_fd(), uid)?;
        assert_eq!(
            authorize(lease.as_fd(), uid ^ 1).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        let (datagram, _peer) = UnixDatagram::pair()?;
        assert!(authorize(datagram.as_fd(), uid).is_err());
        Ok(())
    }

    #[test]
    fn renderer_close_expires_a_lease_even_before_launch() -> io::Result<()> {
        let (lease, renderer) = UnixStream::pair()?;
        let mut fds = [PollFd::new(lease.as_fd(), PollFlags::POLLIN)];
        assert!(!lease_ended(&mut fds, PollTimeout::ZERO)?);
        drop(renderer);
        assert!(lease_ended(&mut fds, PollTimeout::ZERO)?);
        Ok(())
    }

    #[test]
    fn only_the_little_endian_pid_precedes_eof() -> io::Result<()> {
        let (lease, mut renderer) = UnixStream::pair()?;
        announce(lease.as_fd(), 0x0001_0203)?;
        drop(lease);
        let mut bytes = Vec::new();
        renderer.read_to_end(&mut bytes)?;
        assert_eq!(bytes, [3, 2, 1, 0]);
        Ok(())
    }

    #[test]
    fn rejects_missing_or_relative_program() {
        for program in [None, Some(""), Some("greeter"), Some("./greeter")] {
            assert!(greeter_command(999, |_| program.map(str::to_owned)).is_err());
        }
    }

    #[test]
    fn launcher_is_one_path_and_environment_is_explicit() -> io::Result<()> {
        let program = "/nix/store/greeter launcher";
        let command = greeter_command(999, |key| {
            Some(
                match key {
                    "HALMASUIT_GREETER_COMMAND" => program,
                    "HALMASUIT_GREETER_NAME" => "welcome",
                    "HALMASUIT_GREETER_HOME" => "/var/lib/welcome",
                    "__EGL_VENDOR_LIBRARY_FILENAMES" => "/vendor.json",
                    "__EGL_EXTERNAL_PLATFORM_CONFIG_DIRS" => "/platform",
                    "__GLX_VENDOR_LIBRARY_NAME" => "nvidia",
                    "LIBGL_DRIVERS_PATH" => "/drivers",
                    _ => "unexpected",
                }
                .to_owned(),
            )
        })?;
        assert_eq!(command.get_program(), program);
        assert_eq!(command.get_args().len(), 0);
        let env: BTreeMap<_, _> = command
            .get_envs()
            .map(|(key, value)| (key.to_str().unwrap(), value.unwrap().to_str().unwrap()))
            .collect();
        assert_eq!(
            env,
            BTreeMap::from([
                ("USER", "welcome"),
                ("LOGNAME", "welcome"),
                ("HOME", "/var/lib/welcome"),
                ("XDG_RUNTIME_DIR", "/run/halmasuit"),
                ("WAYLAND_DISPLAY", "/run/halmasuit/wayland-0"),
                ("GREETD_SOCK", "/run/halmasuit/greetd.sock"),
                (
                    "PATH",
                    "/run/wrappers/bin:/run/current-system/sw/bin:/usr/bin:/bin"
                ),
                ("__EGL_VENDOR_LIBRARY_FILENAMES", "/vendor.json"),
                ("__EGL_EXTERNAL_PLATFORM_CONFIG_DIRS", "/platform"),
                ("__GLX_VENDOR_LIBRARY_NAME", "nvidia"),
                ("LIBGL_DRIVERS_PATH", "/drivers"),
            ])
        );
        Ok(())
    }

    #[test]
    fn unset_and_empty_graphics_variables_stay_absent() -> io::Result<()> {
        let command = greeter_command(999, |key| match key {
            "HALMASUIT_GREETER_COMMAND" => Some("/greeter".to_owned()),
            "LIBGL_DRIVERS_PATH" => Some(String::new()),
            _ => None,
        })?;
        assert_eq!(command.get_envs().count(), 7);
        Ok(())
    }
}
