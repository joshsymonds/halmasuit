//! Process-level sandbox primitives for `halmasuit-decoder` (Epic
//! #12 task #4).
//!
//! Called once at startup, BEFORE the decoder sends its `Ready`
//! handshake. All subsequent code — including the `recv()` loop and
//! rsmpeg decode operations — runs under the restriction set
//! established here.
//!
//! ## What this module does
//!
//! In strict order (each step depends on the preceding one not
//! locking us out of the next):
//!
//! 1. `prctl(PR_SET_NO_NEW_PRIVS, 1, …)` — forecloses any
//!    `execve(setuid_binary)` from later upgrading privileges. Once
//!    set on a thread it cannot be cleared.
//! 2. **fd-close**: iterate `/proc/self/fd`; close every fd not in
//!    the caller's `keep_fds` allowlist. Defense against accidental
//!    fd leakage from the parent (`halmasuit`).
//! 3. **Namespace isolation** (best-effort):
//!    - `unshare(CLONE_NEWUSER)` — unprivileged user namespace.
//!      Within it we hold full caps; without it the subsequent NET /
//!      NS unshares would EPERM since we're at uid 998
//!      (`compositor`), not root.
//!    - Write identity mappings for the outer uid and gid.
//!    - `unshare(CLONE_NEWNET | CLONE_NEWNS)` — no network, private
//!      mount namespace.
//!
//!    If `CLONE_NEWUSER` fails (kernel sysctl
//!    `kernel.unprivileged_userns_clone=0`), we log a warning and
//!    skip the NET/NS isolation. Seccomp remains mandatory.
//! 4. **Rlimits**:
//!    - `RLIMIT_NPROC = 0/0` — cannot fork. Combined with seccomp
//!      this is the primary "no more processes" guarantee.
//!    - `RLIMIT_AS = 512 MiB / 512 MiB` — bounded virtual memory.
//!      rsmpeg's working set for 1080p decode is far below this; if
//!      the bound is ever exceeded the decoder dies and the
//!      compositor restarts it.
//!    - `RLIMIT_NOFILE = 32 / 32` — small file-table size. The IPC
//!      fd + stderr + wallpaper fd + rsmpeg's small overhead is well
//!      below.
//!    - `RLIMIT_CORE = 0/0` — no core dumps (decoder state could
//!      leak post-mortem).
//!
//! 5. **Seccomp**: install the syscall filter last, after setup has
//!    finished using procfs. No path opens during decoding.

#![expect(
    unsafe_code,
    reason = "this module owns the syscall-level sandbox primitives; \
              every unsafe block is the prctl/unshare/write-uid-map \
              FFI boundary, justified per-block"
)]

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::fd::RawFd;

use nix::sys::resource::{Resource, setrlimit};
use seccompiler::{SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompRule};
use thiserror::Error;
use tracing::{info, warn};

/// Bound on the decoder's virtual-memory size. 512 MiB is generous
/// for 1080p RGBA8 decode (rsmpeg working set is well under 100 MiB
/// for h264/AV1 at that resolution).
const RLIMIT_AS_BYTES: u64 = 512 * 1024 * 1024;
/// Small file-table size. IPC fd + stderr + wallpaper fd + rsmpeg's
/// few internal fds fit comfortably.
const RLIMIT_NOFILE_COUNT: u64 = 32;

/// Errors from sandbox setup terminate the decoder before `Ready`.
/// The parent applies its restart-or-fallback policy.
#[derive(Debug, Error)]
pub enum SandboxError {
    #[error("prctl(PR_SET_NO_NEW_PRIVS) failed: {0}")]
    NoNewPrivs(nix::Error),
    #[error("opendir /proc/self/fd failed: {0}")]
    OpenProcFd(std::io::Error),
    #[error("unshare({flag}) failed: {err}")]
    Unshare { flag: &'static str, err: nix::Error },
    #[error("write {file}: {err}")]
    WriteIdMap {
        file: &'static str,
        err: std::io::Error,
    },
    #[error("clear decoder capabilities: {0}")]
    Capabilities(#[from] caps::errors::CapsError),
    #[error("setrlimit({resource}) failed: {err}")]
    Rlimit {
        resource: &'static str,
        err: nix::Error,
    },
    #[error("seccompiler: {0}")]
    SeccompCompile(#[from] seccompiler::BackendError),
    #[error("seccompiler load: {0}")]
    SeccompLoad(seccompiler::Error),
}

/// Apply the full sandbox in the order documented at the module
/// head. `keep_fds` is the allowlist for the fd-close step — every
/// other fd open at call time is closed.
///
/// Order matters — each step depends on the preceding one not
/// locking us out of the next. Seccomp blocks the path opens,
/// namespace changes and rlimit setup used above.
pub fn enter_sandbox(keep_fds: &[RawFd]) -> Result<(), SandboxError> {
    set_no_new_privs()?;
    close_fds_except(keep_fds)?;
    unshare_namespaces()?;
    // CLONE_NEWUSER grants capabilities inside the new namespace.
    // Once the maps and NET/NS are installed, decoding needs none.
    for set in [
        caps::CapSet::Effective,
        caps::CapSet::Permitted,
        caps::CapSet::Inheritable,
    ] {
        caps::clear(None, set)?;
    }
    set_rlimits()?;
    install_seccomp_filter()?;
    info!("sandbox: process-level restrictions in place");
    Ok(())
}

/// Sets `PR_SET_NO_NEW_PRIVS` on the current thread. Idempotent;
/// once set, cannot be cleared.
fn set_no_new_privs() -> Result<(), SandboxError> {
    // SAFETY: prctl with PR_SET_NO_NEW_PRIVS is a documented thread-
    // local op with no pointer arguments; the 0s are required filler
    // per the prctl(2) man page.
    let rc = unsafe {
        libc::prctl(
            libc::PR_SET_NO_NEW_PRIVS,
            1_i32 as libc::c_ulong,
            0_i32 as libc::c_ulong,
            0_i32 as libc::c_ulong,
            0_i32 as libc::c_ulong,
        )
    };
    if rc == -1 {
        return Err(SandboxError::NoNewPrivs(nix::Error::last()));
    }
    Ok(())
}

/// Iterate `/proc/self/fd`; close every fd not in `keep_fds`.
///
/// Done BEFORE `unshare` so we still have access to the procfs
/// view. (`/proc/self/fd` is per-thread, not per-namespace, so the
/// later mount-ns unshare doesn't affect it — but the iteration is
/// cheaper before the kernel sets up the new ns regardless.)
fn close_fds_except(keep_fds: &[RawFd]) -> Result<(), SandboxError> {
    use nix::dir::Dir;
    use nix::fcntl::OFlag;
    use nix::sys::stat::Mode;
    use std::os::fd::AsRawFd;

    // Open /proc/self/fd with nix::dir::Dir so we can read the
    // dirfd's raw value via AsRawFd — std::fs::ReadDir doesn't
    // expose it.
    let mut dir = Dir::open(
        "/proc/self/fd",
        OFlag::O_RDONLY | OFlag::O_CLOEXEC,
        Mode::empty(),
    )
    .map_err(|err| SandboxError::OpenProcFd(std::io::Error::from_raw_os_error(err as i32)))?;
    // The dirfd backing the iterator appears in its own listing. We
    // explicitly skip it from `to_close` because the close loop below
    // runs AFTER `dir` is dropped — at which point the dirfd's
    // number can be recycled by the kernel for an unrelated fd, and
    // a stale `libc::close(old_dirfd)` would close the wrong file
    // descriptor. Race window is tiny in single-threaded sandbox
    // setup but the explicit skip is correct.
    let dirfd_raw = dir.as_raw_fd();
    let mut to_close: Vec<RawFd> = Vec::new();
    for entry in dir.iter().flatten() {
        let bytes = entry.file_name().to_bytes();
        let Ok(name) = std::str::from_utf8(bytes) else {
            continue;
        };
        let Ok(fd) = name.parse::<RawFd>() else {
            continue;
        };
        if keep_fds.contains(&fd) || fd == dirfd_raw {
            continue;
        }
        to_close.push(fd);
    }
    // Drop the Dir BEFORE the close loop so the dirfd is released
    // (the kernel may then recycle its number, but we've already
    // excluded it from to_close above).
    drop(dir);
    for fd in to_close {
        // SAFETY: each fd came from /proc/self/fd; we own it
        // implicitly (inherited at fork or opened during process
        // startup). The kernel will refuse to close fds we don't
        // own (EBADF), which we tolerate as best-effort.
        let _ = unsafe { libc::close(fd) };
    }
    Ok(())
}

/// Best-effort namespace isolation. The user-namespace step is the
/// load-bearing one; if it fails (sysctl-disabled kernel), we log
/// and continue without NET/NS isolation. The seccomp filter
/// is the primary syscall-level defense.
fn unshare_namespaces() -> Result<(), SandboxError> {
    use nix::sched::{CloneFlags, unshare};

    // Snapshot identity before entering the user namespace so we can
    // write a uid_map / gid_map that maps OUR outer uid/gid to the
    // same value inside (an "identity" mapping that doesn't surprise
    // any code reading getuid() inside the sandbox).
    let outer_uid = nix::unistd::geteuid().as_raw();
    let outer_gid = nix::unistd::getegid().as_raw();

    match unshare(CloneFlags::CLONE_NEWUSER) {
        Ok(()) => {
            // Inside the new user namespace we hold all capabilities.
            // Write the mapping files. Kernel requires writing to
            // setgroups BEFORE gid_map (CVE-2014-8989 mitigation).
            write_id_map_files(outer_uid, outer_gid)?;

            // With caps inside the new user ns, we can now do
            // NET + NS unshares.
            unshare(CloneFlags::CLONE_NEWNET).map_err(|err| SandboxError::Unshare {
                flag: "CLONE_NEWNET",
                err,
            })?;
            unshare(CloneFlags::CLONE_NEWNS).map_err(|err| SandboxError::Unshare {
                flag: "CLONE_NEWNS",
                err,
            })?;
            info!("sandbox: entered user/net/mount namespaces");
        }
        Err(err) => {
            // kernel.unprivileged_userns_clone=0 or other policy
            // forbidding unprivileged user-ns creation. Continue
            // without namespace isolation; log loudly so a future
            // sysadmin/auditor sees the gap.
            warn!(
                error = %err,
                "sandbox: unshare(CLONE_NEWUSER) failed; continuing without \
                 net/mount namespace isolation (seccomp + rlimits remain)"
            );
        }
    }
    Ok(())
}

/// Write `/proc/self/setgroups`, `/proc/self/uid_map`,
/// `/proc/self/gid_map` with an identity mapping. Must be done
/// after entering a new user ns and before unshare(NEWNET/NEWNS).
fn write_id_map_files(outer_uid: u32, outer_gid: u32) -> Result<(), SandboxError> {
    // setgroups MUST be "deny" before gid_map can be written without
    // CAP_SETGID in the outer ns (which we don't have).
    fs::write("/proc/self/setgroups", "deny").map_err(|err| SandboxError::WriteIdMap {
        file: "/proc/self/setgroups",
        err,
    })?;
    // uid_map: "inside outside count" — map our outer uid to itself
    // inside (count=1).
    let uid_line = format!("{outer_uid} {outer_uid} 1\n");
    let mut file =
        fs::File::create("/proc/self/uid_map").map_err(|err| SandboxError::WriteIdMap {
            file: "/proc/self/uid_map",
            err,
        })?;
    file.write_all(uid_line.as_bytes())
        .map_err(|err| SandboxError::WriteIdMap {
            file: "/proc/self/uid_map",
            err,
        })?;
    let gid_line = format!("{outer_gid} {outer_gid} 1\n");
    let mut file =
        fs::File::create("/proc/self/gid_map").map_err(|err| SandboxError::WriteIdMap {
            file: "/proc/self/gid_map",
            err,
        })?;
    file.write_all(gid_line.as_bytes())
        .map_err(|err| SandboxError::WriteIdMap {
            file: "/proc/self/gid_map",
            err,
        })?;
    Ok(())
}

/// Apply the rlimit set documented at the module head.
fn set_rlimits() -> Result<(), SandboxError> {
    let pairs: &[(&'static str, Resource, u64)] = &[
        ("RLIMIT_NPROC", Resource::RLIMIT_NPROC, 0),
        ("RLIMIT_AS", Resource::RLIMIT_AS, RLIMIT_AS_BYTES),
        (
            "RLIMIT_NOFILE",
            Resource::RLIMIT_NOFILE,
            RLIMIT_NOFILE_COUNT,
        ),
        ("RLIMIT_CORE", Resource::RLIMIT_CORE, 0),
    ];
    for &(name, res, bound) in pairs {
        setrlimit(res, bound, bound).map_err(|err| SandboxError::Rlimit {
            resource: name,
            err,
        })?;
    }
    Ok(())
}

/// Build the rules separately so tests can check the policy without
/// irreversibly sandboxing the test runner.
fn seccomp_rules() -> Result<BTreeMap<i64, Vec<SeccompRule>>, seccompiler::BackendError> {
    // x86_64 syscall numbers + a `TargetArch::x86_64` filter head.
    // Hard-fail the build on any other arch so a future
    // `aarch64-linux` flake build doesn't silently produce a
    // decoder that SIGSYSes on first syscall.
    #[cfg(not(target_arch = "x86_64"))]
    compile_error!(
        "halmasuit-decoder's seccomp filter is x86_64-only \
         (ALLOWED_SYSCALLS uses libc::SYS_* constants whose values \
         differ on aarch64). Add an aarch64 syscall table and \
         conditionally select TargetArch before re-enabling."
    );
    const ALLOWED_SYSCALLS: &[(i64, &str)] = &[
        // Spec allowlist (epic Req #3).
        (libc::SYS_read, "read"),
        (libc::SYS_write, "write"),
        (libc::SYS_munmap, "munmap"),
        (libc::SYS_mremap, "mremap"),
        (libc::SYS_futex, "futex"),
        (libc::SYS_clock_gettime, "clock_gettime"),
        (libc::SYS_exit, "exit"),
        (libc::SYS_exit_group, "exit_group"),
        (libc::SYS_rt_sigreturn, "rt_sigreturn"),
        (libc::SYS_brk, "brk"),
        (libc::SYS_restart_syscall, "restart_syscall"),
        (libc::SYS_madvise, "madvise"),
        // IPC: SOCK_SEQPACKET send/recv on the inherited fd.
        // sendmsg/recvmsg for SCM_RIGHTS frames + the gather-write
        // frame path; sendto/recvfrom because libc's send()/recv()
        // are thin wrappers over those syscalls (NULL dest_addr).
        (libc::SYS_sendmsg, "sendmsg"),
        (libc::SYS_recvmsg, "recvmsg"),
        (libc::SYS_sendto, "sendto"),
        (libc::SYS_recvfrom, "recvfrom"),
        // PTS pacing: wait until the next frame's presentation
        // time on the IPC fd (poll + control interrupt).
        (libc::SYS_ppoll, "ppoll"),
        (libc::SYS_poll, "poll"),
        (libc::SYS_nanosleep, "nanosleep"),
        (libc::SYS_clock_nanosleep, "clock_nanosleep"),
        // Rust panic infrastructure + libc signal setup. The
        // decoder doesn't install custom handlers, but Rust's
        // backtrace machinery may call these on a panic.
        (libc::SYS_rt_sigaction, "rt_sigaction"),
        (libc::SYS_rt_sigprocmask, "rt_sigprocmask"),
        (libc::SYS_sigaltstack, "sigaltstack"),
        // libc startup + identity calls (logging includes pid).
        (libc::SYS_getpid, "getpid"),
        // Close the received wallpaper fd after mmap.
        (libc::SYS_close, "close"),
        // libc may call this on startup (random pool init).
        (libc::SYS_getrandom, "getrandom"),
        // Rust's threading runtime allocates new pages for thread
        // stacks (we don't spawn threads, but rsmpeg may use
        // pthread_self / TLS init).
        (libc::SYS_writev, "writev"),
        (libc::SYS_readv, "readv"),
        // File::metadata on the received wallpaper fd.
        (libc::SYS_newfstatat, "newfstatat"),
        (libc::SYS_fstat, "fstat"),
        (libc::SYS_statx, "statx"),
        // pread for mmap'd region read-ahead by libavformat
        // (custom AVIO uses our read callback, but libavutil may
        // also pread the underlying file when discovering codec
        // parameters).
        (libc::SYS_pread64, "pread64"),
        // Generic fd-table operations.
        (libc::SYS_lseek, "lseek"),
        // libc startup probes (some libc init uses this).
        (libc::SYS_set_robust_list, "set_robust_list"),
        (libc::SYS_rseq, "rseq"),
        // Allocator may use these for arena management.
        (libc::SYS_membarrier, "membarrier"),
    ];

    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = BTreeMap::new();
    for &(nr, _) in ALLOWED_SYSCALLS {
        rules.insert(nr, vec![]);
    }

    // OwnedFd can check descriptor validity on drop. IPC uses
    // MSG_DONTWAIT and mapping consumes the fd, so no setters or dups.
    let eq = |index, value| {
        SeccompCondition::new(index, SeccompCmpArgLen::Dword, SeccompCmpOp::Eq, value)
    };
    let get_fd = eq(1, u64::from(libc::F_GETFD.cast_unsigned()))?;
    rules.insert(libc::SYS_fcntl, vec![SeccompRule::new(vec![get_fd])?]);
    // Terminal detection by stderr logging (isatty).
    rules.insert(
        libc::SYS_ioctl,
        vec![SeccompRule::new(vec![
            eq(0, u64::from(libc::STDERR_FILENO.cast_unsigned()))?,
            eq(1, libc::TCGETS)?,
        ])?],
    );
    // Allocator and wallpaper mappings need no executable pages.
    let no_exec = SeccompRule::new(vec![SeccompCondition::new(
        2,
        SeccompCmpArgLen::Dword,
        SeccompCmpOp::MaskedEq(u64::from(libc::PROT_EXEC.cast_unsigned())),
        0,
    )?])?;
    rules.insert(libc::SYS_mmap, vec![no_exec.clone()]);
    rules.insert(libc::SYS_mprotect, vec![no_exec]);
    Ok(rules)
}

/// A syscall outside the policy terminates the decoder with SIGSYS.
/// The relay applies its restart-or-fallback policy.
fn install_seccomp_filter() -> Result<(), SandboxError> {
    use seccompiler::{BpfProgram, SeccompAction, SeccompFilter, TargetArch};

    let rules = seccomp_rules()?;
    let allowed = rules.len();
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::KillProcess,
        SeccompAction::Allow,
        TargetArch::x86_64,
    )?;
    let program: BpfProgram = filter.try_into()?;
    seccompiler::apply_filter(&program).map_err(SandboxError::SeccompLoad)?;
    info!(
        allowed,
        "sandbox: seccomp-bpf filter installed (default: KILL_PROCESS)"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `set_no_new_privs` is idempotent and one-way; safe to call in
    /// the test process. Just verify it returns Ok.
    #[test]
    fn set_no_new_privs_succeeds() {
        set_no_new_privs().expect("PR_SET_NO_NEW_PRIVS");
        // Verify the flag actually stuck.
        // SAFETY: prctl GET path with PR_GET_NO_NEW_PRIVS is read-only.
        let got = unsafe {
            libc::prctl(
                libc::PR_GET_NO_NEW_PRIVS,
                0_i32 as libc::c_ulong,
                0_i32 as libc::c_ulong,
                0_i32 as libc::c_ulong,
                0_i32 as libc::c_ulong,
            )
        };
        assert_eq!(got, 1, "PR_GET_NO_NEW_PRIVS should return 1");
    }

    #[test]
    fn decoder_policy_excludes_path_opens_duplication_and_process_control() {
        let rules = seccomp_rules().expect("decoder policy");
        for nr in [
            libc::SYS_socket,
            libc::SYS_clone,
            libc::SYS_kill,
            libc::SYS_open,
            libc::SYS_openat,
            libc::SYS_openat2,
            libc::SYS_creat,
            libc::SYS_dup,
            libc::SYS_dup2,
            libc::SYS_dup3,
        ] {
            assert!(!rules.contains_key(&nr), "unexpected syscall {nr}");
        }
    }

    #[test]
    fn descriptor_commands_are_read_only() -> Result<(), seccompiler::BackendError> {
        let rules = seccomp_rules()?;
        let eq = |index, value| {
            SeccompCondition::new(index, SeccompCmpArgLen::Dword, SeccompCmpOp::Eq, value)
        };
        let get_fd = eq(1, u64::from(libc::F_GETFD.cast_unsigned()))?;
        assert_eq!(rules[&libc::SYS_fcntl], [SeccompRule::new(vec![get_fd])?]);
        let stderr = eq(0, u64::from(libc::STDERR_FILENO.cast_unsigned()))?;
        let tcgets = eq(1, libc::TCGETS)?;
        assert_eq!(
            rules[&libc::SYS_ioctl],
            [SeccompRule::new(vec![stderr, tcgets])?]
        );
        Ok(())
    }

    #[test]
    fn memory_protection_rules_exclude_execution() -> Result<(), seccompiler::BackendError> {
        let rules = seccomp_rules()?;
        let no_exec = SeccompCondition::new(
            2,
            SeccompCmpArgLen::Dword,
            SeccompCmpOp::MaskedEq(u64::from(libc::PROT_EXEC.cast_unsigned())),
            0,
        )?;
        let expected = [SeccompRule::new(vec![no_exec])?];
        for nr in [libc::SYS_mmap, libc::SYS_mprotect] {
            assert_eq!(rules[&nr], expected);
        }
        Ok(())
    }
}
