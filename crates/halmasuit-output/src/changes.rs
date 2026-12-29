//! Logind can change its active seat without a message on any route.
//! Use its monitor to wake a quiet service. The login queries remain
//! authoritative, including when events coalesce.
use libc::{c_char, c_int, c_void};
use std::io;
use std::os::fd::{AsFd, BorrowedFd, RawFd};
use std::ptr::NonNull;

#[link(name = "systemd")]
#[expect(unsafe_code, reason = "opaque libsystemd login monitor API")]
unsafe extern "C" {
    fn sd_login_monitor_new(category: *const c_char, ret: *mut *mut c_void) -> c_int;
    fn sd_login_monitor_get_fd(m: *mut c_void) -> c_int;
    fn sd_login_monitor_flush(m: *mut c_void) -> c_int;
    fn sd_login_monitor_unref(m: *mut c_void) -> *mut c_void;
}

pub struct Changes {
    monitor: NonNull<c_void>,
    fd: RawFd,
}

impl Changes {
    pub fn new() -> io::Result<Self> {
        let mut ptr = std::ptr::null_mut();
        // SAFETY: NULL requests all categories. ptr is writable for the call.
        #[expect(unsafe_code, reason = "create the login monitor")]
        let result = unsafe { sd_login_monitor_new(std::ptr::null(), &raw mut ptr) };
        if result < 0 {
            return Err(io::Error::from_raw_os_error(-result));
        }
        let monitor = NonNull::new(ptr).ok_or_else(|| io::Error::other("missing login monitor"))?;
        // SAFETY: the newly acquired monitor owns the returned descriptor.
        #[expect(unsafe_code, reason = "obtain the monitor's poll descriptor")]
        let fd = unsafe { sd_login_monitor_get_fd(monitor.as_ptr()) };
        let changes = Self { monitor, fd };
        if fd < 0 {
            return Err(io::Error::from_raw_os_error(-fd));
        }
        Ok(changes)
    }

    pub fn flush(&mut self) -> io::Result<()> {
        // SAFETY: exclusive access to the owned monitor, freed only in Drop.
        #[expect(unsafe_code, reason = "consume pending logind events")]
        let result = unsafe { sd_login_monitor_flush(self.monitor.as_ptr()) };
        if result < 0 {
            return Err(io::Error::from_raw_os_error(-result));
        }
        Ok(())
    }
}

impl AsFd for Changes {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the fd remains live while self owns the monitor.
        #[expect(
            unsafe_code,
            reason = "tie libsystemd's borrowed fd to the monitor lifetime"
        )]
        unsafe {
            BorrowedFd::borrow_raw(self.fd)
        }
    }
}

impl Drop for Changes {
    fn drop(&mut self) {
        // SAFETY: this is the sole reference returned by sd_login_monitor_new.
        #[expect(
            unsafe_code,
            reason = "release the monitor and its descriptor together"
        )]
        unsafe {
            sd_login_monitor_unref(self.monitor.as_ptr());
        }
    }
}
