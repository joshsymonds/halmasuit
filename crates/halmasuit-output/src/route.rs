//! Per-attempt handshake and listener. Retirement closes the audio path
//! before acknowledging the renderer on the exact grant's stream.
use nix::poll::PollFd;
use rustix::net::{
    self, AddressFamily, RecvFlags, SendFlags, Shutdown, SocketAddrUnix, SocketFlags, SocketType,
};
use std::fs;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::{fs::PermissionsExt, net::UnixStream};
use std::time::{Duration, Instant};

use super::{control, login::Login, output::Output, ready, watch};

const PATH: &str = "/run/seat-playback/pcm";
const FLAGS: SocketFlags = SocketFlags::NONBLOCK.union(SocketFlags::CLOEXEC);
const PACKET: usize = 480 * 4;

pub fn unlink() -> io::Result<()> {
    match fs::remove_file(PATH) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn send(socket: &impl AsFd, byte: u8) -> bool {
    net::send(socket, &[byte], SendFlags::DONTWAIT | SendFlags::NOSIGNAL) == Ok(1)
}

pub struct Grant {
    pub id: u64,
    pub recovery: bool,
    login: Login,
    delivery: OwnedFd,
    pub gate: UnixStream,
    deadline: Instant,
}

impl Grant {
    pub fn new(
        id: u64,
        uid: u32,
        recovery: bool,
        delivery: OwnedFd,
        leader: OwnedFd,
        seat: &str,
    ) -> io::Result<Self> {
        let login = Login::new(uid, leader, seat)
            .and_then(|login| {
                let eligible = if recovery {
                    login.selected()
                } else {
                    login.valid()
                };
                if eligible {
                    Ok(login)
                } else {
                    Err(io::ErrorKind::PermissionDenied.into())
                }
            })
            .inspect_err(|_| {
                let _ = net::shutdown(&delivery, Shutdown::Write);
            })?;
        let gate = control::offer(&delivery)?;
        let kind = if recovery { "recovery" } else { "grant" };
        eprintln!("{kind} offered {id}");
        Ok(Self {
            id,
            recovery,
            login,
            delivery,
            gate,
            deadline: Instant::now() + Duration::from_secs(30),
        })
    }

    pub fn watch<'a>(&'a self, fds: &mut Vec<PollFd<'a>>) {
        fds.extend([watch(&self.gate), watch(&self.login)]);
    }

    pub fn eligible(&self, confirmed: bool) -> bool {
        if !confirmed && Instant::now() >= self.deadline {
            return false;
        }
        if confirmed || self.recovery {
            self.login.selected()
        } else {
            self.login.valid()
        }
    }

    pub fn presented(&self) -> bool {
        let mut reply = [0; 2];
        matches!(
            net::recv(&self.gate, &mut reply, RecvFlags::DONTWAIT),
            Ok((1, _))
        ) && reply[0] == b'+'
            && !ready(&self.gate)
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        // Invalidate the copy retained by the broker for crash recovery.
        let _ = net::shutdown(&self.delivery, Shutdown::Write);
        send(&self.gate, b'-');
    }
}

pub struct Live {
    pub grant: Grant,
    listener: OwnedFd,
    client: Option<OwnedFd>,
    confirmed: bool,
    greet: u8,
    last_audio: Option<Instant>,
}

impl Live {
    pub fn listen(grant: Grant, seat: &str) -> io::Result<Self> {
        let listener = net::socket_with(AddressFamily::UNIX, SocketType::SEQPACKET, FLAGS, None)?;
        net::bind(&listener, &SocketAddrUnix::new(PATH)?)?;
        fs::set_permissions(PATH, fs::Permissions::from_mode(0o666))?;
        net::listen(&listener, 8)?;
        let greet = if grant.recovery || seat == "seat0" {
            b'='
        } else {
            b'+'
        };
        eprintln!("presented {}", grant.id);
        Ok(Self {
            grant,
            listener,
            client: None,
            confirmed: false,
            greet,
            last_audio: None,
        })
    }

    pub fn watch<'a>(&'a self, fds: &mut Vec<PollFd<'a>>) {
        self.grant.watch(fds);
        fds.push(watch(&self.listener));
        if let Some(client) = &self.client {
            fds.push(watch(client));
        }
    }

    pub fn step(&mut self, output: &mut Output, broker: &OwnedFd) -> bool {
        if ready(&self.grant.gate) || !self.grant.eligible(self.confirmed) {
            return false;
        }
        // A passive sink monitor stops producing packets when the graph
        // idles. Release the device without withdrawing the login grant.
        if self
            .last_audio
            .is_some_and(|at| at.elapsed() >= Duration::from_secs(2))
        {
            output.close();
            self.last_audio = None;
        }
        if ready(&self.listener)
            && let Ok(candidate) = net::accept_with(&self.listener, FLAGS)
            && self.client.is_none()
            && self.grant.login.accepts(candidate.as_fd())
            && send(&candidate, self.greet)
        {
            self.client = Some(candidate);
        }
        let Some(client) = &self.client else {
            return true;
        };
        if !ready(client) {
            return true;
        }
        let mut data = [0; PACKET + 1];
        let Ok((size, _)) = net::recv(client, &mut data, RecvFlags::DONTWAIT) else {
            return false;
        };
        if !self.confirmed {
            self.confirmed = &data[..size] == b"+" && self.grant.login.selected();
            if self.confirmed {
                eprintln!("confirmed {}", self.grant.id);
            }
            return self.confirmed;
        }
        if size == 0 || size > PACKET || size % 4 != 0 {
            return false;
        }
        self.last_audio = Some(Instant::now());
        output.write(&data[..size], || {
            self.grant.login.selected() && !ready(broker) && !ready(&self.grant.gate)
        });
        true
    }

    pub fn retire(self) {
        drop(self.client);
        drop(self.listener);
        if let Err(e) = unlink() {
            eprintln!("unlink listener: {e}");
        }
        drop(self.grant);
    }
}
