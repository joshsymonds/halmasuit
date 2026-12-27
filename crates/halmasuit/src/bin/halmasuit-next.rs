//! Ask the current login to cycle desktops. Invoke from an unlocked
//! compositor binding, so a locked desktop keeps control of its seat.
use std::io::{self, Read};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

fn main() -> io::Result<()> {
    let mut socket = PathBuf::from(
        std::env::var_os("HALMASUIT_DISPLAY")
            .ok_or_else(|| io::Error::other("no hosted desktop in this environment"))?,
    );
    socket.set_extension("next");
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut switched = [0];
    stream.read_exact(&mut switched)?;
    if switched != [1] {
        return Err(io::Error::other("no other desktop ready in this login"));
    }
    Ok(())
}
