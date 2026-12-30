//! Direct playback for one authorized route. Reacquire the monitor fd for
//! each poll, since both refresh and opening a stream can replace the watch.

use std::ffi::{CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::ptr::NonNull;
use std::time::{Duration, Instant};

use halmasuit_devices::alsa::{Identity, Monitor};
use halmasuit_devices::{Preference, Token};

const FRAME: usize = 4; // S16_LE stereo
const BLOCK: usize = 480 * FRAME;
const CAPACITY: usize = 2 * BLOCK;

pub struct Output {
    monitor: Monitor,
    preference: Preference<Identity>,
    stream: Option<Stream>,
    cutoff_failed: bool,
    retry: Instant,
}

impl AsFd for Output {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.monitor.as_fd()
    }
}

fn preference(value: &str) -> io::Result<Preference<Identity>> {
    let (kind, id) = value.split_once(':').ok_or(io::ErrorKind::InvalidInput)?;
    let identity = match kind {
        "serial" if !id.is_empty() => Identity::Serial(id.to_owned()),
        "port" if !id.is_empty() => Identity::Port(id.to_owned()),
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    Ok(Preference::Pinned {
        identity,
        profile: None,
    })
}

impl Output {
    pub fn new(seat: &str) -> io::Result<Self> {
        let mut output = Self {
            monitor: Monitor::new(seat)?,
            preference: match std::env::var("HALMASUIT_PLAYBACK") {
                Ok(value) => preference(&value)?,
                Err(std::env::VarError::NotPresent) => Preference::Only,
                Err(_) => return Err(io::ErrorKind::InvalidInput.into()),
            },
            stream: None,
            cutoff_failed: false,
            retry: Instant::now(),
        };
        output.refresh();
        Ok(output)
    }

    pub fn refresh(&mut self) {
        if self.monitor.refresh(&self.preference).is_err()
            || self
                .stream
                .as_ref()
                .is_some_and(|s| !self.monitor.is_current(&s.token))
        {
            // Device gone. Never send the previous route's tail to a replacement.
            if self.stream.as_ref().is_some_and(|stream| stream.played) {
                self.cutoff_failed = true;
            }
            self.stream = None;
        }
    }

    pub fn close(&mut self) -> bool {
        let result = self.close_inner();
        if let Err(error) = result {
            eprintln!("PCM silence unconfirmed: {error}");
            self.cutoff_failed = true;
            return false;
        }
        true
    }

    fn close_inner(&mut self) -> io::Result<()> {
        if self.cutoff_failed {
            return Err(io::Error::other("previous PCM cutoff unconfirmed"));
        }
        let Some(old) = self.stream.take() else {
            return Ok(());
        };
        if !old.played {
            return Ok(());
        }
        let token = old.token.clone();
        drop(old);
        self.monitor.refresh(&self.preference)?;
        if !self.monitor.is_current(&token) {
            return Err(io::Error::other("playback device changed before silence"));
        }
        let silent = Stream::open(&mut self.monitor, &self.preference)
            .ok_or_else(|| io::Error::other("PCM unavailable for silence"))?;
        if silent.token != token || !self.monitor.is_current(&token) {
            return Err(io::Error::other("playback device changed during silence"));
        }
        let frames = finish_silently(silent.pcm)?;
        eprintln!("PCM advanced {frames} silent frames");
        Ok(())
    }

    pub fn write(&mut self, block: &[u8], authorized: impl FnOnce() -> bool) -> bool {
        if self.cutoff_failed {
            return false;
        }
        if block.is_empty() || block.len() > BLOCK || !block.len().is_multiple_of(FRAME) {
            return self.close();
        }
        if self.stream.is_none() {
            let now = Instant::now();
            if now < self.retry || self.monitor.current().is_err() {
                return true;
            }
            self.retry = now + Duration::from_millis(250);
            self.stream = Stream::open(&mut self.monitor, &self.preference);
        }
        let Some(stream) = &mut self.stream else {
            return true;
        };
        // Configuration can race both device replacement and withdrawal.
        if !self.monitor.is_current(&stream.token) || !authorized() || !stream.write(block) {
            return self.close();
        }
        true
    }
}

struct Stream {
    pcm: NonNull<c_void>,
    token: Token,
    pending: Vec<u8>,
    played: bool,
}

impl Stream {
    fn open(monitor: &mut Monitor, preference: &Preference<Identity>) -> Option<Self> {
        let target = monitor.current().ok()?;
        let name = CString::new(target.endpoint.node.hardware_name()).ok()?;
        let mut pcm = std::ptr::null_mut();
        // SAFETY: name is terminated and pcm is writable for the duration of open.
        #[expect(
            unsafe_code,
            reason = "open the selected nonblocking ALSA playback node"
        )]
        let result = unsafe { snd_pcm_open(&raw mut pcm, name.as_ptr(), PLAYBACK, NONBLOCK) };
        if result < 0 {
            return None;
        }
        let stream = Self {
            pcm: NonNull::new(pcm)?,
            token: target.token.clone(),
            pending: Vec::with_capacity(CAPACITY),
            played: false,
        };
        if !monitor
            .validate_open(preference, &stream.token, stream.hardware_fd()?)
            .ok()?
        {
            return None;
        }
        // SAFETY: stream exclusively owns this live handle. Disable resampling.
        #[expect(
            unsafe_code,
            reason = "configure interleaved hardware playback with 60 ms latency"
        )]
        let result =
            unsafe { snd_pcm_set_params(pcm, S16_LE, RW_INTERLEAVED, 2, 48_000, 0, 60_000) };
        if result < 0 {
            return None;
        }
        // The caller checks the token against this fresh scan before writing.
        monitor.refresh(preference).ok()?;
        Some(stream)
    }

    fn hardware_fd(&self) -> Option<BorrowedFd<'_>> {
        let pcm = self.pcm.as_ptr();
        let mut poll = libc::pollfd {
            fd: -1,
            events: 0,
            revents: 0,
        };
        // SAFETY: the single writable slot matches the supplied capacity.
        // ALSA owns the direct hw descriptor for the lifetime of this handle.
        #[expect(
            unsafe_code,
            reason = "borrow the single PCM poll descriptor for validation"
        )]
        unsafe {
            if snd_pcm_poll_descriptors_count(pcm) != 1
                || snd_pcm_poll_descriptors(pcm, &raw mut poll, 1) != 1
                || poll.fd < 0
            {
                return None;
            }
            Some(BorrowedFd::borrow_raw(poll.fd))
        }
    }

    fn write(&mut self, block: &[u8]) -> bool {
        let pcm = self.pcm.as_ptr();
        submit(&mut self.pending, block, |bytes| {
            let frames = c_ulong::try_from(bytes.len() / FRAME).expect("at most 960 frames");
            // SAFETY: pcm is exclusively owned and configured for four-byte
            // frames. ALSA borrows exactly this slice for the synchronous call.
            #[expect(unsafe_code, reason = "nonblocking write and one prepare on underrun")]
            unsafe {
                let written = snd_pcm_writei(pcm, bytes.as_ptr().cast(), frames);
                if written == -c_long::from(libc::EPIPE) && snd_pcm_prepare(pcm) == 0 {
                    // No frames consumed. Retry on the next authorized dispatch.
                    return 0;
                }
                self.played |= written > 0;
                written
            }
        })
    }
}

// After DROP, device-side buffers may still contain the last USB
// packets. Clock only zeros through the freshly prepared PCM. Never
// drain the outgoing user's queue. This runs in the dedicated output
// owner before it acknowledges cutoff, never in the renderer or broker.
fn finish_silently(pcm: NonNull<c_void>) -> io::Result<c_ulong> {
    // Allow up to twice the requested buffer duration for hardware rounding.
    static QUIET: [u8; 12 * BLOCK] = [0; 12 * BLOCK];
    let pcm = pcm.as_ptr();
    let mut frames = 0;
    let mut period = 0;
    // SAFETY: freshly opened, exclusively owned PCM. Both out-parameters
    // are writable. Bound the frame count before borrowing QUIET.
    #[expect(unsafe_code, reason = "write only zeros to a fresh hardware PCM")]
    unsafe {
        checked(snd_pcm_get_params(pcm, &raw mut frames, &raw mut period))?;
        if period == 0
            || period > frames
            || usize::try_from(frames).map_or(true, |n| n > QUIET.len() / FRAME)
        {
            return Err(io::Error::other("unexpected PCM buffer geometry"));
        }
        clock_silence(
            frames,
            |count| snd_pcm_writei(pcm, QUIET.as_ptr().cast(), count),
            |ms| snd_pcm_wait(pcm, ms),
        )?;
        Ok(frames)
    }
}

// Merely supplying one ring of zeros can leave them queued in ALSA.
// Once two rings have been accepted at least one has advanced. Refill
// on readiness, handling short writes without spinning on EAGAIN.
fn clock_silence(
    frames: c_ulong,
    mut write: impl FnMut(c_ulong) -> c_long,
    mut wait: impl FnMut(c_int) -> c_int,
) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_millis(250);
    let mut left = frames * 2;
    while left != 0 {
        let count = left.min(frames);
        let written = write(count);
        if written != -c_long::from(libc::EAGAIN) {
            let Ok(n) = c_ulong::try_from(written) else {
                return Err(io::Error::other(format!("silence write {written}")));
            };
            if n == 0 || n > count {
                return Err(io::Error::other("invalid silent frame count"));
            }
            left -= n;
            if left == 0 {
                break;
            }
        }
        let ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis();
        if ms == 0 {
            return Err(io::Error::other(format!(
                "timeout with {left} of {} silent frames left",
                frames * 2
            )));
        }
        let status = wait(c_int::try_from(ms).expect("at most 250 ms"));
        checked(status)?;
        if status == 0 {
            return Err(io::Error::other(format!(
                "timeout with {left} of {} silent frames left",
                frames * 2
            )));
        }
    }
    Ok(())
}

fn checked(status: c_int) -> io::Result<()> {
    if status < 0 {
        Err(io::Error::from_raw_os_error(status.saturating_neg()))
    } else {
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: this is the unique owner of a successfully opened PCM.
        #[expect(
            unsafe_code,
            reason = "discard queued client audio before releasing the PCM"
        )]
        unsafe {
            snd_pcm_drop(self.pcm.as_ptr());
            snd_pcm_close(self.pcm.as_ptr());
        }
    }
}

// One write per dispatch. Keep unwritten frames in order, shedding the
// oldest whole frames only when backpressure exceeds 20 ms of samples.
fn submit(pending: &mut Vec<u8>, block: &[u8], write: impl FnOnce(&[u8]) -> c_long) -> bool {
    let excess = (pending.len() + block.len()).saturating_sub(CAPACITY);
    pending.drain(..excess);
    pending.extend_from_slice(block);
    let written = write(pending);
    if written == -c_long::from(libc::EAGAIN) {
        return true;
    }
    let Ok(frames) = usize::try_from(written) else {
        return false;
    };
    if frames > pending.len() / FRAME {
        return false;
    }
    pending.drain(..frames * FRAME);
    true
}

// <alsa/pcm.h>
const PLAYBACK: c_uint = 0;
const NONBLOCK: c_int = 1;
const S16_LE: c_int = 2;
const RW_INTERLEAVED: c_uint = 3;

// SAFETY: snd_pcm_t is opaque. Frame counts are unsigned long on input
// and signed long on return. Stream owns all successful opens.
#[expect(unsafe_code, reason = "direct libasound PCM bindings")]
#[link(name = "asound")]
unsafe extern "C" {
    fn snd_pcm_open(
        pcm: *mut *mut c_void,
        name: *const c_char,
        stream: c_uint,
        mode: c_int,
    ) -> c_int;
    fn snd_pcm_poll_descriptors_count(pcm: *mut c_void) -> c_int;
    fn snd_pcm_poll_descriptors(pcm: *mut c_void, fds: *mut libc::pollfd, space: c_uint) -> c_int;
    fn snd_pcm_set_params(
        pcm: *mut c_void,
        format: c_int,
        access: c_uint,
        channels: c_uint,
        rate: c_uint,
        resample: c_int,
        latency: c_uint,
    ) -> c_int;
    fn snd_pcm_writei(pcm: *mut c_void, data: *const c_void, frames: c_ulong) -> c_long;
    fn snd_pcm_prepare(pcm: *mut c_void) -> c_int;
    fn snd_pcm_drop(pcm: *mut c_void) -> c_int;
    fn snd_pcm_get_params(pcm: *mut c_void, buffer: *mut c_ulong, period: *mut c_ulong) -> c_int;
    fn snd_pcm_wait(pcm: *mut c_void, timeout: c_int) -> c_int;
    fn snd_pcm_close(pcm: *mut c_void) -> c_int;
}

#[cfg(test)]
mod tests {
    use super::{BLOCK, CAPACITY, FRAME, c_long, submit};

    #[test]
    fn invalid_selection_never_falls_back_to_another_card() {
        for input in ["", "card:0", "serial:", "port:"] {
            assert!(super::preference(input).is_err());
        }
        assert!(matches!(
            super::preference("port:pci-a:0"),
            Ok(super::Preference::Pinned { identity: super::Identity::Port(id), .. }) if id == "pci-a:0"
        ));
    }

    #[test]
    fn silence_requires_a_whole_buffer_of_progress_even_with_short_writes() {
        let mut results = [8, -c_long::from(libc::EAGAIN), 2, 3, 3].into_iter();
        let mut requests = Vec::new();
        super::clock_silence(
            8,
            |count| {
                requests.push(count);
                results.next().unwrap()
            },
            |_| 1,
        )
        .unwrap();
        assert_eq!(requests, [8, 8, 8, 6, 3]);
        assert!(super::clock_silence(8, |_| 8, |_| 0).is_err());
        assert!(super::clock_silence(8, |_| 8, |_| -libc::ENODEV).is_err());
    }

    #[test]
    fn short_write_keeps_whole_frames_before_new_samples() {
        let mut pending = Vec::new();
        assert!(submit(&mut pending, &[1; FRAME * 3], |_| 1));
        assert!(submit(&mut pending, &[2; FRAME], |bytes| {
            assert_eq!(bytes, [[1; FRAME], [1; FRAME], [2; FRAME]].concat());
            3
        }));
        assert_eq!(pending, [] as [u8; 0]);
    }

    #[test]
    fn backpressure_retains_only_two_blocks() {
        let mut pending = Vec::with_capacity(CAPACITY);
        let blocked = -c_long::from(libc::EAGAIN);
        for sample in 1..=3 {
            assert!(submit(&mut pending, &[sample; BLOCK], |_| blocked));
        }
        assert_eq!(pending, [[2; BLOCK], [3; BLOCK]].concat());
    }

    #[test]
    fn fatal_error_or_impossible_count_retires_stream() {
        for result in [-c_long::from(libc::ENODEV), 2, c_long::MAX] {
            assert!(!submit(&mut Vec::new(), &[0; FRAME], |_| result));
        }
    }
}
