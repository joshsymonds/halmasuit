//! A parked login may have a readable listener or buffered requests for a
//! long time. Wake the loop once. Only the foreground owner rearms the fd,
//! after it has had the opportunity to consume the request.
use std::cell::Cell;
use std::io;
use std::os::fd::AsFd;
use std::rc::Rc;

use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken, generic::Generic};

pub(super) struct Wake<S: 'static> {
    handle: LoopHandle<'static, S>,
    token: RegistrationToken,
    fired: Rc<Cell<bool>>,
}

impl<S> Drop for Wake<S> {
    fn drop(&mut self) {
        self.handle.remove(self.token);
    }
}

impl<S> Wake<S> {
    pub(super) fn new(handle: &LoopHandle<'static, S>, socket: &impl AsFd) -> io::Result<Self> {
        let fd = socket.as_fd().try_clone_to_owned()?;
        let fired = Rc::new(Cell::new(false));
        let notify = fired.clone();
        let token = handle
            .insert_source(
                Generic::new(fd, Interest::READ, Mode::OneShot),
                move |_, _, _| {
                    notify.set(true);
                    Ok(PostAction::Continue)
                },
            )
            .map_err(io::Error::other)?;
        Ok(Self {
            handle: handle.clone(),
            token,
            fired,
        })
    }

    pub(super) fn ready(&self) -> bool {
        self.fired.get()
    }

    pub(super) fn rearm(&self) -> io::Result<()> {
        if self.fired.replace(false) {
            self.handle.update(&self.token).map_err(io::Error::other)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        time::Duration,
    };

    #[test]
    fn parked_peer_wakes_only_once_then_rearms_on_resume() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let (mut sender, mut reader) = UnixStream::pair().unwrap();
        let wake = Wake::new(&events.handle(), &reader).unwrap();
        sender.write_all(&[1]).unwrap();
        events.dispatch(Duration::ZERO, &mut ()).unwrap();
        assert!(wake.fired.replace(false));
        events.dispatch(Duration::ZERO, &mut ()).unwrap();
        assert!(!wake.fired.replace(true));
        reader.read_exact(&mut [0]).unwrap();
        wake.rearm().unwrap();
        sender.write_all(&[2]).unwrap();
        events.dispatch(Duration::ZERO, &mut ()).unwrap();
        assert!(wake.fired.get());
        let token = wake.token;
        drop(wake);
        assert!(events.handle().update(&token).is_err());
    }
}
