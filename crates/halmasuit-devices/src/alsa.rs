//! Linux discovery for direct hardware playback in a confined output service.
//!
//! Listen for devtmpfs changes, then reconcile a complete scan. Read card
//! metadata through libudev. This also works under AF_UNIX-only sandboxing.
//! Raw ALSA supplies neither a desktop default nor a graph profile. Use the
//! generic resolver with a graph inventory for those policies.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};

use nix::errno::Errno;
use nix::fcntl::{OFlag, open};
use nix::sys::inotify::{AddWatchFlags as Watch, InitFlags, Inotify};
use nix::sys::stat::{FileStat, Mode, SFlag, fstat};
use nix::unistd::{AccessFlags, access};
use udev::Device;

use crate::{Endpoint, Preference, Resolver, Selection, Token, Unavailable};

/// Neither variant authenticates hardware. A port preference follows the
/// connector even when a different peripheral occupies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identity {
    Serial(String),
    Port(String),
}

/// Address for this enumeration only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pcm {
    pub card: u32,
    pub device: u32,
}

impl Pcm {
    pub fn hardware_name(self) -> String {
        format!("hw:{},{}", self.card, self.device)
    }

    fn parse(name: &OsStr) -> Option<Self> {
        let (card, device) = name
            .to_str()?
            .strip_prefix("pcmC")?
            .strip_suffix('p')?
            .split_once('D')?;
        let number = |s: &str| {
            let n = s.parse::<u32>().ok()?;
            (n.to_string() == s).then_some(n)
        };
        Some(Self {
            card: number(card)?,
            device: number(device)?,
        })
    }
}

/// Compare all three fields against fstat of the actual hardware PCM fd.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub dev: u64,
    pub ino: u64,
    pub rdev: u64,
}

impl From<&FileStat> for Stamp {
    fn from(metadata: &FileStat) -> Self {
        Self {
            dev: metadata.st_dev,
            ino: metadata.st_ino,
            rdev: metadata.st_rdev,
        }
    }
}

/// An O_PATH pin keeps the inode from being recycled while selected. No
/// driver is opened for I/O and this descriptor never leaves discovery.
#[derive(Debug)]
pub struct Instance {
    stamp: Stamp,
    _pin: File,
}

impl Instance {
    pub const fn stamp(&self) -> Stamp {
        self.stamp
    }

    pub fn matches(&self, fd: impl AsFd) -> io::Result<bool> {
        let stat = fstat(fd)?;
        Ok(stat.st_nlink != 0 && self.stamp == Stamp::from(&stat))
    }
}

impl PartialEq for Instance {
    fn eq(&self, other: &Self) -> bool {
        self.stamp == other.stamp
    }
}

impl Eq for Instance {}

pub type Output = Selection<Identity, Pcm, Instance>;

/// Call [`Self::refresh`] at startup, on readability and periodically to pick
/// up delayed udev initialization and policy changes.
///
/// Reacquire the poll fd after each refresh. Run on the media control
/// loop, outside the renderer.
pub struct Monitor {
    dir: PathBuf,
    seat: String,
    watch: Inotify,
    available: BTreeMap<Pcm, Option<Identity>>,
    resolver: Resolver<Identity, Pcm, Instance>,
}

impl AsFd for Monitor {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.watch.as_fd()
    }
}

impl Monitor {
    pub fn new(seat: &str) -> io::Result<Self> {
        Self::at(PathBuf::from("/dev/snd"), seat)
    }

    fn at(dir: PathBuf, seat: &str) -> io::Result<Self> {
        Ok(Self {
            watch: Inotify::init(InitFlags::IN_CLOEXEC | InitFlags::IN_NONBLOCK)?,
            dir,
            seat: seat.to_owned(),
            available: BTreeMap::new(),
            resolver: Resolver::default(),
        })
    }

    /// Latest eligible outputs, including unresolved ties. A None value
    /// means the device has no persistent preference identity. Never store
    /// the map's PCM addresses as preferences.
    pub const fn available(&self) -> &BTreeMap<Pcm, Option<Identity>> {
        &self.available
    }

    pub fn current(&self) -> Result<&Output, Unavailable> {
        self.resolver.current()
    }

    pub fn is_current(&self, token: &Token) -> bool {
        self.resolver.is_current(token)
    }

    pub fn invalidate(&mut self) {
        self.available.clear();
        self.resolver.invalidate();
    }

    /// Any error retires the previous selection. Retry a racing scan on
    /// the next dispatch. No inaccessible or capture nodes are advertised.
    pub fn refresh(&mut self, preference: &Preference<Identity>) -> io::Result<()> {
        self.scan(preference, describe)
    }

    /// After opening a direct hardware PCM, rescan and compare its file
    /// descriptor with the pinned instance. Close on false or error. The
    /// activation must also still be independently authorized.
    pub fn validate_open(
        &mut self,
        preference: &Preference<Identity>,
        token: &Token,
        fd: impl AsFd,
    ) -> io::Result<bool> {
        self.refresh(preference)?;
        match self.current() {
            Ok(output) if output.token == *token => output.endpoint.connection.matches(fd),
            _ => Ok(false),
        }
    }

    fn scan(
        &mut self,
        preference: &Preference<Identity>,
        describe_node: impl Fn(&str, &Path, Pcm, &FileStat) -> io::Result<Option<Description>>,
    ) -> io::Result<()> {
        let inventory = self
            .inventory(describe_node)
            .inspect_err(|_| self.invalidate())?;
        self.available = inventory
            .iter()
            .map(|e| (e.node, e.identity.clone()))
            .collect();
        // Missing and ambiguous are valid scans. Inspect current() for the outcome.
        if matches!(
            self.resolver.reconcile(inventory, None, preference),
            Err(Unavailable::InvalidInventory)
        ) {
            self.available.clear();
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    fn inventory(
        &mut self,
        describe_node: impl Fn(&str, &Path, Pcm, &FileStat) -> io::Result<Option<Description>>,
    ) -> io::Result<Vec<Endpoint<Identity, Pcm, Instance>>> {
        // Install the next watch before retiring the old one. A gap or
        // coalesced remove/add must not preserve a token across resync.
        let (watch, present) = subscribe(&self.dir)?;
        if let Ok(output) = self.current()
            && interrupted(&self.watch, output.endpoint.node)?
        {
            self.invalidate();
        }
        self.watch = watch;
        let mut outputs = Vec::new();
        if present {
            for entry in fs::read_dir(&self.dir)? {
                let entry = entry?;
                let Some(node) = Pcm::parse(&entry.file_name()) else {
                    continue;
                };
                let path = entry.path();
                let flags = OFlag::O_PATH | OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW;
                let pin = File::from(open(&path, flags, Mode::empty())?);
                let metadata = fstat(&pin)?;
                if let Some(Description { identity }) =
                    describe_node(&self.seat, &path, node, &metadata)?
                {
                    outputs.push(Endpoint {
                        identity,
                        node,
                        connection: Instance {
                            stamp: Stamp::from(&metadata),
                            _pin: pin,
                        },
                        profile: None,
                    });
                }
            }
        }
        if changed(&self.watch)? {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(outputs)
    }
}

fn subscribe(dir: &Path) -> io::Result<(Inotify, bool)> {
    let watch = Inotify::init(InitFlags::IN_CLOEXEC | InitFlags::IN_NONBLOCK)?;
    let flags = Watch::IN_ONLYDIR
        | Watch::IN_DONT_FOLLOW
        | Watch::IN_CREATE
        | Watch::IN_MOVE
        | Watch::IN_DELETE
        | Watch::IN_DELETE_SELF
        | Watch::IN_MOVE_SELF
        | Watch::IN_ATTRIB;
    match watch.add_watch(dir, flags) {
        Ok(_) => Ok((watch, true)),
        Err(Errno::ENOENT) => {
            // A cold machine with no sound cards may lack /dev/snd entirely.
            watch.add_watch(dir.parent().ok_or(io::ErrorKind::InvalidInput)?, flags)?;
            // Close the race with creation before the parent watch.
            if dir.try_exists()? {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            Ok((watch, false))
        }
        Err(err) => Err(err.into()),
    }
}

fn interrupted(watch: &Inotify, selected: Pcm) -> io::Result<bool> {
    let events = match watch.read_events() {
        Ok(events) => events,
        Err(Errno::EAGAIN) => return Ok(false),
        Err(err) => return Err(err.into()),
    };
    let control = format!("controlC{}", selected.card);
    // Loss, directory changes and watch invalidation have no child name.
    // Keep the dispatch bounded. A backlog also forces a new selection.
    Ok(events.iter().any(|event| {
        event
            .name
            .as_deref()
            .is_none_or(|name| name == OsStr::new(&control) || Pcm::parse(name) == Some(selected))
    }) || changed(watch)?)
}

fn changed(watch: &Inotify) -> io::Result<bool> {
    match watch.read_events() {
        Ok(_) => Ok(true),
        Err(Errno::EAGAIN) => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn permitted(path: &Path) -> io::Result<bool> {
    match access(path, AccessFlags::R_OK | AccessFlags::W_OK) {
        Ok(()) => Ok(true),
        Err(Errno::EACCES) => Ok(false),
        Err(err) => Err(err.into()),
    }
}

struct Description {
    identity: Option<Identity>,
}

fn describe(
    seat: &str,
    path: &Path,
    pcm: Pcm,
    metadata: &FileStat,
) -> io::Result<Option<Description>> {
    if SFlag::from_bits_truncate(metadata.st_mode) & SFlag::S_IFMT != SFlag::S_IFCHR
        || !permitted(path)?
    {
        return Ok(None);
    }
    let node = Device::from_devnum(udev::DeviceType::Character, metadata.st_rdev)?;
    if node.subsystem() != Some(OsStr::new("sound")) || node.devnode() != Some(path) {
        return Ok(None);
    }
    let card = node.parent().ok_or(io::ErrorKind::NotFound)?;
    if card.sysname() != OsStr::new(&format!("card{}", pcm.card))
        || !permitted(&path.with_file_name(format!("controlC{}", pcm.card)))?
    {
        return Ok(None);
    }
    Ok(describe_card(seat, node.property_value("ID_SEAT"), |key| {
        card.property_value(key)
    }))
}

fn describe_card<'a>(
    seat: &str,
    node_seat: Option<&OsStr>,
    property: impl Fn(&str) -> Option<&'a OsStr>,
) -> Option<Description> {
    let card_seat = property("ID_SEAT").unwrap_or_else(|| OsStr::new("seat0"));
    if card_seat != seat
        || node_seat.is_some_and(|s| s != seat)
        || property("SOUND_INITIALIZED") != Some(OsStr::new("1"))
    {
        return None;
    }
    let value = |key| {
        property(key)
            .and_then(OsStr::to_str)
            .filter(|v| !v.is_empty())
    };
    let identity = match (value("ID_SERIAL_SHORT"), value("ID_ID")) {
        (Some(_), Some(id)) => Some(Identity::Serial(id.to_owned())),
        _ => value("ID_PATH").map(|id| Identity::Port(id.to_owned())),
    };
    Some(Description { identity })
}

#[cfg(test)]
mod tests;
