//! Bind a broker offer and its connecting audio client to one logind session.

use std::ffi::{CStr, CString, c_char, c_int};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::ptr;

use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::socket::{getsockopt, sockopt};

pub struct Login {
    uid: u32,
    leader: OwnedFd,
    sid: CString,
    service: CString,
    seat: &'static CStr,
}

impl AsFd for Login {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.leader.as_fd()
    }
}

impl Login {
    pub fn new(uid: u32, leader: OwnedFd, seat: &str) -> io::Result<Self> {
        let seat = match seat {
            "seat0" => c"seat0",
            "seat-lab" => c"seat-lab",
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        };
        let sid = Query::Session(leader.as_fd()).read()?;
        let service =
            std::env::var_os("HALMASUIT_PAM_SERVICE").unwrap_or_else(|| "halmasuit".into());
        let login = Self {
            service: CString::new(service.into_encoded_bytes())?,
            uid,
            leader,
            sid,
            seat,
        };
        if !login.valid() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(login)
    }

    /// A fresh peripheral login may still need to request activation.
    pub fn valid(&self) -> bool {
        let sid = self.sid.as_c_str();
        let mut uid = libc::uid_t::MAX;
        // SAFETY: sid is NUL-terminated and uid is writable for the call.
        #[expect(unsafe_code, reason = "read the logind session owner")]
        let status = unsafe { sd_session_get_uid(sid.as_ptr(), &raw mut uid) };
        status == 0
            && uid == self.uid
            && self.placed(Query::Seat(sid).read())
            && Query::Service(sid).read().is_ok_and(|s| s == self.service)
            && Query::State(sid)
                .read()
                .is_ok_and(|s| matches!(s.as_bytes(), b"online" | b"active"))
            && self.member(self.as_fd())
    }

    fn placed(&self, seat: io::Result<CString>) -> bool {
        if self.seat == c"seat0" {
            // The nested login must be seatless, even on the physical seat0 host.
            no_data(seat)
        } else {
            seat.is_ok_and(|s| s.as_c_str() == self.seat)
        }
    }

    pub fn selected(&self) -> bool {
        if !self.valid() {
            return false;
        }
        let mut uid = libc::uid_t::MAX;
        let active = Query::Active(self.seat, &mut uid).read();
        self.selection_matches(active, uid)
    }

    fn selection_matches(&self, active: io::Result<CString>, uid: u32) -> bool {
        if self.seat == c"seat0" {
            no_data(active)
        } else {
            uid == self.uid && active.is_ok_and(|sid| sid == self.sid)
        }
    }

    pub fn accepts(&self, client: BorrowedFd<'_>) -> bool {
        getsockopt(&client, sockopt::PeerCredentials).is_ok_and(|peer| peer.uid() == self.uid)
            && getsockopt(&client, sockopt::PeerPidfd).is_ok_and(|peer| self.member(peer.as_fd()))
            && self.valid()
    }

    fn member(&self, pidfd: BorrowedFd<'_>) -> bool {
        Query::Session(pidfd)
            .read()
            .is_ok_and(|sid| sid == self.sid)
            && live(pidfd)
    }
}

fn live(pidfd: BorrowedFd<'_>) -> bool {
    let mut watch = [PollFd::new(pidfd, PollFlags::POLLIN)];
    poll(&mut watch, PollTimeout::ZERO) == Ok(0)
}

fn no_data(result: io::Result<CString>) -> bool {
    result.is_err_and(|error| error.raw_os_error() == Some(libc::ENODATA))
}

// Keep the allocation contract local to the sd-login calls that return char **.
enum Query<'a> {
    Session(BorrowedFd<'a>),
    Seat(&'a CStr),
    Service(&'a CStr),
    State(&'a CStr),
    Active(&'a CStr, &'a mut libc::uid_t),
}

impl Query<'_> {
    fn read(self) -> io::Result<CString> {
        let mut value = ptr::null_mut();
        let out = &raw mut value;
        // SAFETY: all inputs are borrowed for the call, strings are NUL-terminated
        // and both the string output slot and any UID output are writable.
        #[expect(unsafe_code, reason = "query sd-login with borrowed inputs")]
        let status = unsafe {
            match self {
                Self::Session(fd) => sd_pidfd_get_session(fd.as_raw_fd(), out),
                Self::Seat(sid) => sd_session_get_seat(sid.as_ptr(), out),
                Self::Service(sid) => sd_session_get_service(sid.as_ptr(), out),
                Self::State(sid) => sd_session_get_state(sid.as_ptr(), out),
                Self::Active(seat, uid) => sd_seat_get_active(seat.as_ptr(), out, uid),
            }
        };
        if status < 0 {
            return Err(io::Error::from_raw_os_error(-status));
        }
        if value.is_null() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // SAFETY: on success sd-login transfers a malloc-owned C string.
        // Copy before freeing it exactly once with the matching allocator.
        #[expect(unsafe_code, reason = "copy and release the sd-login result")]
        let result = unsafe {
            let copy = CStr::from_ptr(value).to_owned();
            libc::free(value.cast());
            copy
        };
        if result.as_bytes().is_empty() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(result)
    }
}

// SAFETY: signatures match <systemd/sd-login.h>.
#[expect(unsafe_code, reason = "libsystemd sd-login declarations")]
#[link(name = "systemd")]
unsafe extern "C" {
    fn sd_pidfd_get_session(pidfd: c_int, session: *mut *mut c_char) -> c_int;
    fn sd_session_get_uid(session: *const c_char, uid: *mut libc::uid_t) -> c_int;
    fn sd_session_get_seat(session: *const c_char, seat: *mut *mut c_char) -> c_int;
    fn sd_session_get_service(session: *const c_char, service: *mut *mut c_char) -> c_int;
    fn sd_session_get_state(session: *const c_char, state: *mut *mut c_char) -> c_int;
    fn sd_seat_get_active(
        seat: *const c_char,
        session: *mut *mut c_char,
        uid: *mut libc::uid_t,
    ) -> c_int;
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;

    use super::*;

    fn login(seat: &'static CStr) -> (Login, UnixStream) {
        let (socket, peer) = UnixStream::pair().unwrap();
        let login = Login {
            uid: 1000,
            leader: socket.into(),
            sid: c"42".to_owned(),
            service: c"halmasuit".to_owned(),
            seat,
        };
        (login, peer)
    }

    #[test]
    fn seatless_requires_explicit_absence_in_both_lookups() {
        let (login, _) = login(c"seat0");
        let error = |code| Err(io::Error::from_raw_os_error(code));
        assert!(login.placed(error(libc::ENODATA)));
        assert!(login.selection_matches(error(libc::ENODATA), u32::MAX));
        assert!(!login.placed(Ok(c"seat0".to_owned())));
        assert!(!login.selection_matches(Ok(login.sid.clone()), login.uid));
        for code in [libc::ENOENT, libc::EACCES, libc::EIO] {
            assert!(!login.placed(error(code)));
            assert!(!login.selection_matches(error(code), login.uid));
        }
    }

    #[test]
    fn peripheral_requires_exact_seat_session_and_uid() {
        let (login, _) = login(c"seat-lab");
        assert!(login.placed(Ok(c"seat-lab".to_owned())));
        assert!(!login.placed(Ok(c"seat0".to_owned())));
        assert!(!login.placed(Err(io::Error::from_raw_os_error(libc::ENODATA))));
        assert!(login.selection_matches(Ok(login.sid.clone()), login.uid));
        assert!(!login.selection_matches(Ok(c"43".to_owned()), login.uid));
        assert!(!login.selection_matches(Ok(login.sid.clone()), 1001));
        assert!(!login.selection_matches(Err(io::ErrorKind::PermissionDenied.into()), login.uid));
    }

    #[test]
    fn leader_poll_rejects_readiness_and_hangup() {
        // A socket lets us drive each poll condition without a racing child.
        let (login, writer) = login(c"seat0");
        assert!(live(login.as_fd()));
        assert_eq!(nix::unistd::write(&writer, b"x"), Ok(1));
        assert!(!live(login.as_fd()));
        assert_eq!(nix::unistd::read(&login, &mut [0]), Ok(1));
        assert!(live(login.as_fd()));
        drop(writer);
        assert!(!live(login.as_fd()));
    }

    #[test]
    fn rejects_unknown_topology_and_non_pidfd_leader() {
        let (a, b) = UnixStream::pair().unwrap();
        assert!(matches!(
            Login::new(1000, a.into(), "seat1"),
            Err(e) if e.kind() == io::ErrorKind::InvalidInput
        ));
        assert!(Login::new(1000, b.into(), "seat-lab").is_err());
    }
}
