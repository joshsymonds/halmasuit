//! One approved capture stream directly on a Linux ALSA PCM. Selection
//! needs only metadata, even when a udev link names the card's control node.
use halmasuit_devices::alsa::Stamp;
use nix::sys::stat::{FileStat, SFlag, fstat, lstat};
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::fs::OpenOptionsExt;

const RATE: u32 = 48_000;
const SAMPLES: u32 = RATE / 100;
pub(super) const FRAME: usize = SAMPLES as usize * size_of::<i16>();
const INVALID: io::ErrorKind = io::ErrorKind::InvalidInput;
const CHANGED: io::ErrorKind = io::ErrorKind::NotFound;

fn number(value: &str) -> io::Result<u32> {
    let n = value.parse::<u32>().map_err(|_| INVALID)?;
    if n.to_string() != value {
        return Err(INVALID.into());
    }
    Ok(n)
}

#[derive(Debug, PartialEq, Eq)]
struct Address {
    card: u32,
    device: u32,
}

impl Address {
    fn capture(path: &str) -> io::Result<Self> {
        let (card, device) = path
            .strip_prefix("/dev/snd/pcmC")
            .and_then(|name| name.strip_suffix('c'))
            .and_then(|name| name.split_once('D'))
            .ok_or(INVALID)?;
        Ok(Self {
            card: number(card)?,
            device: number(device)?,
        })
    }

    fn path(&self) -> String {
        format!("/dev/snd/pcmC{}D{}c", self.card, self.device)
    }
}

fn stamp(stat: &FileStat) -> io::Result<Stamp> {
    if SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT != SFlag::S_IFCHR
        || libc::major(stat.st_rdev) != 116
        || stat.st_nlink == 0
    {
        return Err(INVALID.into());
    }
    Ok(Stamp::from(stat))
}

// A by-path name can itself contain colons. Only a final :N selects
// device N on a control link. Never infer a default device on that card.
fn link_target(path: &str) -> io::Result<(&str, Option<u32>)> {
    let (link, device) = match path.rsplit_once(':') {
        Some((base, suffix)) if suffix.bytes().all(|c| c.is_ascii_digit()) => {
            (base, Some(number(suffix)?))
        }
        _ => (path, None),
    };
    let name = link
        .strip_prefix("/dev/snd/by-id/")
        .or_else(|| link.strip_prefix("/dev/snd/by-path/"))
        .ok_or(INVALID)?;
    if name.contains('/') || matches!(name, "" | "." | "..") {
        return Err(INVALID.into());
    }
    Ok((link, device))
}

#[derive(PartialEq, Eq)]
struct Selection {
    address: Address,
    control: Option<Stamp>,
    pcm: Stamp,
}

impl Selection {
    fn resolve(path: &str) -> io::Result<Self> {
        let (address, control) = if path.starts_with("/dev/snd/pcmC") {
            (Address::capture(path)?, None)
        } else {
            let (link, device) = link_target(path)?;
            let target = fs::canonicalize(link)?;
            let target = target.to_str().ok_or(INVALID)?;
            if let Some(device) = device {
                let card = number(target.strip_prefix("/dev/snd/controlC").ok_or(INVALID)?)?;
                (Address { card, device }, Some(stamp(&lstat(target)?)?))
            } else {
                (Address::capture(target)?, None)
            }
        };
        let pcm = stamp(&lstat(address.path().as_str())?)?;
        Ok(Self {
            address,
            control,
            pcm,
        })
    }
}

pub(super) struct Device<'a> {
    path: &'a str,
    selected: Selection,
}

impl<'a> Device<'a> {
    pub(super) fn select(path: &'a str) -> io::Result<Self> {
        Ok(Self {
            path,
            selected: Selection::resolve(path)?,
        })
    }

    fn verify(&self) -> io::Result<()> {
        if Selection::resolve(self.path)? != self.selected {
            return Err(CHANGED.into());
        }
        Ok(())
    }

    pub(super) fn start(self, check: impl Fn() -> io::Result<()>) -> io::Result<Microphone> {
        check()?;
        self.verify()?;
        check()?;
        // Open the selected node exactly once. Never follow a replacement
        // symlink or let an ALSA configuration redirect the capture.
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NOCTTY)
            .open(self.selected.address.path())?;
        if stamp(&fstat(&file)?)? != self.selected.pcm {
            return Err(CHANGED.into());
        }
        check()?;
        self.verify()?;
        check()?;
        verify_pcm(&file, &self.selected.address)?;
        check()?;
        let channels = configure(&file)?;
        check()?;
        command(&file, Command::Prepare)?;
        check()?;
        // Explicit START makes the first POLLIN possible before any read.
        command(&file, Command::Start)?;
        let mic = Microphone { file, channels };
        check()?;
        Ok(mic)
    }
}

// <sound/asound.h> snd_pcm_info. Even a character device with ALSA's
// major must identify itself as the selected capture PCM.
#[repr(C)]
struct Info {
    device: u32,
    subdevice: u32,
    stream: i32,
    card: i32,
    rest: [u8; 272],
}

fn verify_pcm(file: &File, address: &Address) -> io::Result<()> {
    let mut info = Info {
        device: 0,
        subdevice: 0,
        stream: 0,
        card: -1,
        rest: [0; 272],
    };
    let code = libc::_IOR::<Info>(u32::from(b'A'), 0x01);
    // SAFETY: INFO writes a pointer-free snd_pcm_info synchronously.
    #[expect(unsafe_code, reason = "verify the open capture PCM")]
    let result = unsafe { libc::ioctl(file.as_raw_fd(), code, &raw mut info) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    if info.stream != 1
        || u32::try_from(info.card) != Ok(address.card)
        || info.device != address.device
    {
        return Err(CHANGED.into());
    }
    Ok(())
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Interval {
    min: u32,
    max: u32,
    flags: u32,
}

impl Interval {
    const fn closed(min: u32, max: u32) -> Self {
        Self { min, max, flags: 0 }
    }
}

// snd_pcm_hw_params. Each mask holds 256 bits. Interval indices are
// relative to SNDRV_PCM_HW_PARAM_FIRST_INTERVAL (SAMPLE_BITS = 8).
type Mask = [u32; 8];
const CHANNELS: usize = 10 - 8;
const SAMPLE_RATE: usize = 11 - 8;
const PERIOD_SIZE: usize = 13 - 8;
const PERIODS: usize = 15 - 8;

#[repr(C)]
struct Params {
    flags: u32,
    masks: [Mask; 3],
    reserved_masks: [Mask; 5],
    intervals: [Interval; 12],
    reserved_intervals: [Interval; 9],
    requested: u32,
    changed: u32,
    info: u32,
    msbits: u32,
    rate_num: u32,
    rate_den: u32,
    fifo_size: libc::c_ulong,
    reserved: [u8; 64],
}

const _: () = {
    assert!(size_of::<Info>() == 288);
    assert!(std::mem::offset_of!(Params, intervals) == 260);
    assert!(std::mem::offset_of!(Params, requested) == 512);
    assert!(size_of::<Params>() == 600 + size_of::<libc::c_ulong>());
};

impl Params {
    const fn requested() -> Self {
        let mut masks = [[0; 8]; 3];
        masks[0][0] = 1 << 3; // RW_INTERLEAVED
        masks[1][0] = 1 << 2; // S16_LE
        masks[2][0] = 1; // STD
        let mut intervals = [Interval::closed(0, u32::MAX); 12];
        intervals[CHANNELS] = Interval::closed(1, 2);
        intervals[SAMPLE_RATE] = Interval::closed(RATE, RATE);
        // The kernel initializes avail_min to the period size. Require
        // at least a whole packet per wakeup and allow hardware rounding.
        intervals[PERIOD_SIZE] = Interval::closed(SAMPLES, 2 * SAMPLES);
        intervals[PERIODS] = Interval::closed(4, 4);
        Self {
            flags: 1, // NORESAMPLE
            masks,
            reserved_masks: [[0; 8]; 5],
            intervals,
            reserved_intervals: [Interval::closed(0, 0); 9],
            requested: u32::MAX,
            changed: 0,
            info: 0,
            msbits: 0,
            rate_num: 0,
            rate_den: 0,
            fifo_size: 0,
            reserved: [0; 64],
        }
    }

    fn channels(&self) -> io::Result<usize> {
        let channels = self.intervals[CHANNELS];
        let rate = self.intervals[SAMPLE_RATE];
        let period = self.intervals[PERIOD_SIZE];
        if self.masks != Self::requested().masks
            || channels.min != channels.max
            || !matches!(channels.min, 1 | 2)
            || rate.min != RATE
            || rate.max != RATE
            || period.min != period.max
            || !(SAMPLES..=2 * SAMPLES).contains(&period.min)
        {
            return Err(io::ErrorKind::Unsupported.into());
        }
        Ok(channels.min as usize)
    }
}

fn configure(file: &File) -> io::Result<usize> {
    let mut params = Params::requested();
    let code = libc::_IOWR::<Params>(u32::from(b'A'), 0x11);
    // SAFETY: HW_PARAMS reads and updates this initialized, pointer-free
    // snd_pcm_hw_params in place. The kernel retains no user pointers.
    #[expect(unsafe_code, reason = "negotiate native ALSA capture")]
    let result = unsafe { libc::ioctl(file.as_raw_fd(), code, &raw mut params) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    params.channels()
}

#[repr(u32)]
#[derive(Clone, Copy)]
enum Command {
    Prepare = 0x40,
    Start = 0x42,
    Drop = 0x43,
}

fn command(file: &File, request: Command) -> io::Result<()> {
    let code = libc::_IO(u32::from(b'A'), request as u32);
    // SAFETY: PREPARE, START and DROP have no pointer or scalar argument.
    #[expect(unsafe_code, reason = "control the lifetime of one PCM stream")]
    let result =
        unsafe { libc::ioctl(file.as_raw_fd(), code, std::ptr::null_mut::<libc::c_void>()) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) struct Microphone {
    file: File,
    channels: usize,
}

impl AsFd for Microphone {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

impl Microphone {
    pub(super) fn read(
        &self,
        frame: &mut [u8],
        check: impl Fn() -> io::Result<()>,
    ) -> io::Result<bool> {
        read_packet(&self.file, self.channels, frame, check)
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        // No drain or recovery. If stop cannot be confirmed, let the
        // renderer observe process exit instead of acknowledging cutoff.
        if let Err(error) = command(&self.file, Command::Drop)
            && error.raw_os_error() != Some(libc::ENODEV)
        {
            std::process::exit(1);
        }
    }
}

fn read_packet(
    mut source: impl Read,
    channels: usize,
    frame: &mut [u8],
    check: impl Fn() -> io::Result<()>,
) -> io::Result<bool> {
    if frame.len() != FRAME || !matches!(channels, 1 | 2) {
        return Err(INVALID.into());
    }
    let mut samples = [0; 2 * FRAME];
    let input = &mut samples[..channels * FRAME];
    check()?;
    let read = source.read(input);
    check()?;
    match read {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
        Err(e) => return Err(e),
        Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
        // A short read never contributes to this or any future packet.
        Ok(n) if n != input.len() => return Ok(false),
        Ok(_) => {}
    }
    if channels == 1 {
        frame.copy_from_slice(input);
    } else {
        for (out, &[a, b, c, d]) in frame
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(input.as_chunks::<4>().0)
        {
            let mono = i16::midpoint(i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d]));
            out.copy_from_slice(&mono.to_le_bytes());
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn requires_canonical_capture_address() {
        let path = "/dev/snd/pcmC11D3c";
        let address = Address::capture(path).unwrap();
        assert_eq!(
            address,
            Address {
                card: 11,
                device: 3
            }
        );
        assert_eq!(address.path(), path);
        for other in [
            "hw:0,0",
            "/dev/snd/controlC1",
            "/dev/snd/pcmC0D0p",
            "/dev/snd/pcmC0D0c/extra",
            "/tmp/pcmC1D0c",
            "/dev/snd/pcmC+1D0c",
            "/dev/snd/pcmC0D01c",
            "/dev/snd/pcmC4294967296D0c",
        ] {
            assert!(Address::capture(other).is_err(), "{other}");
        }
    }

    #[test]
    fn distinguishes_capture_links_from_explicit_control_selection() {
        let capture = "/dev/snd/by-path/pci-0000:00:1f.3-capture-0";
        assert_eq!(link_target(capture).unwrap(), (capture, None));
        let control = "/dev/snd/by-path/pci-0000:00:1f.3";
        assert_eq!(
            link_target(&format!("{control}:2")).unwrap(),
            (control, Some(2))
        );
        assert_eq!(
            link_target("/dev/snd/by-id/usb-A:0").unwrap(),
            ("/dev/snd/by-id/usb-A", Some(0))
        );
        for invalid in [
            "/dev/snd/by-id/../controlC0:0",
            "/dev/snd/by-path/:0",
            "/dev/snd/by-id/usb-A:01",
        ] {
            assert!(link_target(invalid).is_err());
        }
    }

    #[test]
    fn requires_a_single_native_format_and_whole_packet_wakeups() {
        let mut params = Params::requested();
        assert!(params.channels().is_err());
        params.intervals[PERIOD_SIZE] = Interval::closed(480, 480);
        for n in [1, 2] {
            params.intervals[CHANNELS] = Interval::closed(n, n);
            assert_eq!(params.channels().unwrap(), n as usize);
        }
        params.intervals[PERIOD_SIZE] = Interval::closed(240, 240);
        assert!(params.channels().is_err());
        params.intervals[PERIOD_SIZE] = Interval::closed(512, 512);
        params.intervals[SAMPLE_RATE] = Interval::closed(44_100, 44_100);
        assert!(params.channels().is_err());
        params.intervals[SAMPLE_RATE] = Interval::closed(RATE, RATE);
        params.masks[1][0] = 1 << 3; // S16_BE
        assert!(params.channels().is_err());
    }

    #[test]
    fn short_reads_are_discarded_without_stitching_packets() {
        let mut frame = [0x55; FRAME];
        for channels in [1, 2] {
            let partial = &[0x11; 2 * FRAME][..channels * (FRAME - 2)];
            assert!(!read_packet(partial, channels, &mut frame, || Ok(())).unwrap());
            assert_eq!(frame, [0x55; FRAME]);
        }
        let fresh = [0x22; FRAME];
        assert!(read_packet(fresh.as_slice(), 1, &mut frame, || Ok(())).unwrap());
        assert_eq!(frame, fresh);
    }

    #[test]
    fn withdrawal_during_read_prevents_publication() {
        let checks = Cell::new(0);
        let mut frame = [0; FRAME];
        let result = read_packet([1; FRAME].as_slice(), 1, &mut frame, || {
            if checks.replace(1) == 0 {
                Ok(())
            } else {
                Err(io::ErrorKind::PermissionDenied.into())
            }
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(frame, [0; FRAME]);
    }

    #[test]
    fn stereo_is_averaged_as_signed_little_endian_without_overflow() {
        let mut frame = [0; FRAME];
        for (left, right, expected) in [
            (i16::MAX, i16::MAX, i16::MAX),
            (i16::MIN, i16::MIN, i16::MIN),
            (i16::MIN, i16::MAX, 0),
            (-1000, 200, -400),
        ] {
            let pair = [left.to_le_bytes(), right.to_le_bytes()].concat();
            let input = pair.repeat(FRAME / 2);
            assert!(read_packet(input.as_slice(), 2, &mut frame, || Ok(())).unwrap());
            assert_eq!(frame.as_slice(), expected.to_le_bytes().repeat(FRAME / 2));
        }
    }
}
