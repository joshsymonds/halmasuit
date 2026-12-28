//! Control only the login that supplied this display. The compositor
//! checks SO_PEERCRED on every request, including status queries.
use std::io::{self, Read};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn display() -> io::Result<PathBuf> {
    let name = std::env::var("HALMASUIT_DISPLAY")
        .or_else(|_| std::env::var("WAYLAND_DISPLAY"))
        .unwrap_or_default();
    if !name
        .strip_prefix("/run/halmasuit/session-")
        .is_some_and(|suffix| suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(io::Error::other("no hosted login in this environment"));
    }
    Ok(name.into())
}

fn control(path: &Path, command: &str) -> io::Result<&'static str> {
    let mut stream = UnixStream::connect(path.with_extension(command))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut reply = [0];
    stream.read_exact(&mut reply)?;
    match reply[0] {
        0 => Ok("unlocked"),
        1 => Ok("pending"),
        2 => Ok("locked"),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

fn lock(path: &Path) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut status = control(path, "lock")?;
    while status == "pending" && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(30));
        status = control(path, "status")?;
    }
    if status != "locked" {
        return Err(io::Error::other("lock presentation unconfirmed"));
    }
    println!("{status}");
    Ok(())
}

fn main() -> io::Result<()> {
    let mut args = std::env::args().skip(1);
    match (args.next().as_deref(), args.next()) {
        (Some("lock"), None) => lock(&display()?),
        (Some("status"), None) => {
            println!("{}", control(&display()?, "status")?);
            Ok(())
        }
        (Some("watch"), None) => {
            let path = display()?;
            let mut previous = "";
            loop {
                let state = control(&path, "status")?;
                if state != previous {
                    println!("{state}");
                    previous = state;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        _ => Err(io::Error::other(
            "usage: halmasuitctl lock | status | watch",
        )),
    }
}
