//! Single-threaded seat setup. Only the unprivileged renderer starts drivers
//! and threads. The VT controller and DRM master stay in this PID across exec.

#![forbid(unsafe_code)]

use std::convert::Infallible;
use std::ffi::{CString, OsStr};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::process::{Command, ExitCode};
use std::{env, fs, io};

use caps::CapSet;
use halmasuit::{runtime, seat_drm, seat_input, task_caps, vt_switch};
use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
use nix::sys::prctl;
use nix::unistd::{self, Gid, Uid};

fn main() -> ExitCode {
    let Err(error) = bootstrap();
    eprintln!("halmasuit-bootstrap: {error}");
    ExitCode::FAILURE
}

fn bootstrap() -> io::Result<Infallible> {
    if !Uid::current().is_root() || !Uid::effective().is_root() {
        return Err(io::Error::other("seat setup requires root"));
    }
    let uid = compositor_id("HALMASUIT_COMPOSITOR_UID")?;
    let gid = compositor_id("HALMASUIT_COMPOSITOR_GID")?;
    let exe = fs::read_link("/proc/self/exe")?;
    let bin = exe
        .parent()
        .filter(|dir| dir.is_absolute())
        .ok_or_else(|| io::Error::other("missing absolute bootstrap directory"))?;
    let mut cmd = Command::new(bin.join("halmasuit"));
    cmd.env_clear()
        .envs(env::vars_os().filter(|(key, _)| inherit_key(key)))
        .env("HALMASUIT_BOOTSTRAPPED", "1");

    prctl::set_no_new_privs()?;
    for set in [CapSet::Bounding, CapSet::Ambient, CapSet::Inheritable] {
        caps::clear(None, set).map_err(io::Error::other)?;
    }
    tracing_subscriber::fmt()
        .json()
        .with_writer(io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    runtime::prepare()?;
    let mut seat = seat_drm::prepare(&mut cmd)?;
    seat.extend(vt_switch::prepare(&mut cmd)?);
    seat.extend(seat_input::prepare(&mut cmd)?);

    let manifest = seat
        .iter()
        .map(|fd| fd.as_raw_fd().to_string())
        .collect::<Vec<_>>()
        .join(",");
    cmd.env("HALMASUIT_SEAT_FDS", manifest);
    discard_inherited_fds(&seat)?;
    drop_privileges(uid, gid)?;
    for fd in &seat {
        fcntl(fd, FcntlArg::F_SETFD(FdFlag::empty()))?;
    }
    exec_renderer(&cmd)
}

fn compositor_id(key: &str) -> io::Result<u32> {
    env::var(key)
        .ok()
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse().ok())
        .filter(|id| !matches!(*id, 0 | u32::MAX))
        .ok_or_else(|| io::Error::other(format!("missing or invalid {key}")))
}

// Preserve service configuration (including driver paths and watchdog keys).
// Only prepare() may describe seat descriptors, even for optional devices.
fn inherit_key(key: &OsStr) -> bool {
    let key = key.as_bytes();
    let Some(name) = key.strip_prefix(b"HALMASUIT_") else {
        return !key.starts_with(b"LISTEN_") && key != b"WAYLAND_SOCKET";
    };
    if name.windows(2).any(|w| w == b"FD") {
        return false;
    }
    if name == b"DRM_DEVICE" || name.ends_with(b"_SOCKET") {
        return true;
    }
    !(name.starts_with(b"DRM_")
        || name.starts_with(b"SEAT_")
        || name.starts_with(b"INPUT_")
        || name.starts_with(b"VT_"))
}

// The kernel-log launcher already moved its OpenFile handle to stdin.
// Leave CLOEXEC descriptors (including the directory iterator) with their
// owners. Only take surplus inherited handles, never a prepared OwnedFd.
fn discard_inherited_fds(seat: &[OwnedFd]) -> io::Result<()> {
    for entry in fs::read_dir("/proc/self/fdinfo")? {
        let entry = entry?;
        let raw = entry
            .file_name()
            .to_string_lossy()
            .parse::<i32>()
            .map_err(io::Error::other)?;
        if raw <= 2 || seat.iter().any(|fd| fd.as_raw_fd() == raw) {
            continue;
        }
        let info = fs::read_to_string(entry.path())?;
        let flags = info
            .lines()
            .find_map(|line| line.strip_prefix("flags:"))
            .and_then(|s| i32::from_str_radix(s.trim(), 8).ok())
            .ok_or_else(|| io::Error::other(format!("missing flags for fd {raw}")))?;
        if !OFlag::from_bits_retain(flags).contains(OFlag::O_CLOEXEC) {
            unistd::close(raw)?;
        }
    }
    Ok(())
}

fn drop_privileges(uid: u32, gid: u32) -> io::Result<()> {
    prctl::set_keepcaps(false)?;
    unistd::setgroups(&[])?;
    let group = Gid::from_raw(gid);
    unistd::setresgid(group, group, group)?;
    let user = Uid::from_raw(uid);
    unistd::setresuid(user, user, user)?;
    for set in [CapSet::Effective, CapSet::Permitted] {
        caps::clear(None, set).map_err(io::Error::other)?;
    }

    // Include saved and filesystem IDs and every kernel capability bit,
    // including any newer than the caps crate's capability list.
    let status = fs::read_to_string("/proc/self/status")?;
    if !status
        .lines()
        .any(|line| line.split_whitespace().eq(["Threads:", "1"]))
    {
        return Err(io::Error::other("expected single-threaded bootstrap"));
    }
    let creds = task_caps::parse_status(&status).map_err(io::Error::other)?;
    if creds.uids != [uid; 4]
        || creds.gids != [gid; 4]
        || !creds.groups.is_empty()
        || creds.cap_inh | creds.cap_prm | creds.cap_eff | creds.cap_bnd | creds.cap_amb != 0
        || !prctl::get_no_new_privs()?
    {
        return Err(io::Error::other(format!(
            "credential drop failed: {creds:?}"
        )));
    }
    Ok(())
}

// execve takes only the absolute sibling and the environment assembled above.
// Unlike execvp it cannot retry an invalid executable through a shell.
fn exec_renderer(cmd: &Command) -> io::Result<Infallible> {
    let exe = CString::new(cmd.get_program().as_bytes())?;
    let env = cmd
        .get_envs()
        .filter_map(|(key, value)| value.map(|v| [key.as_bytes(), b"=", v.as_bytes()].concat()))
        .map(CString::new)
        .collect::<Result<Vec<_>, _>>()?;
    unistd::execve(&exe, &[&exe], &env).map_err(Into::into)
}
