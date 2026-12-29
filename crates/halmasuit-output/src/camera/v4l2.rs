//! The single-plane MMAP subset of linux/videodev2.h. A mapping belongs
//! exclusively to this stream. Only a copy of a complete dequeued frame
//! can leave this module.
use std::fs::{self, File};
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::ptr;
use std::time::Duration;

const WIDTH: u32 = 640;
const HEIGHT: u32 = 480;
const STRIDE: u32 = WIDTH * 2;
const SIZE: u32 = STRIDE * HEIGHT;
const MAX_MAPPING: u32 = 2 * SIZE;
pub(super) const FRAME: usize = SIZE as usize;
const CAPTURE: u32 = 1;
const MMAP: u32 = 1;
const FIELD_NONE: u32 = 1;
const YUYV: u32 = u32::from_le_bytes(*b"YUYV");
const INVALID: io::ErrorKind = io::ErrorKind::InvalidData;

// V4L2 timestamps need the kernel clock's epoch, which Instant hides.
fn monotonic_now() -> io::Result<Duration> {
    let mut time = MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: clock_gettime writes a full timespec to this aligned storage
    // on success. On failure we return without reading it.
    #[expect(unsafe_code, reason = "read the V4L2 monotonic clock")]
    let time = unsafe {
        if libc::clock_gettime(libc::CLOCK_MONOTONIC, time.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        time.assume_init()
    };
    Ok(Duration::new(
        u64::try_from(time.tv_sec).map_err(|_| INVALID)?,
        u32::try_from(time.tv_nsec).map_err(|_| INVALID)?,
    ))
}

#[repr(C)]
#[derive(Default)]
struct Capability {
    identity: [u32; 20],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

impl Capability {
    const fn supports_capture(&self) -> bool {
        const DEVICE_CAPS: u32 = 0x8000_0000;
        const REQUIRED: u32 = 0x0400_0000 | 1; // STREAMING | VIDEO_CAPTURE
        let flags = if self.capabilities & DEVICE_CAPS == 0 {
            self.capabilities
        } else {
            self.device_caps
        };
        flags & REQUIRED == REQUIRED
    }
}

#[repr(C)]
struct Format {
    kind: u32,
    pix: Pixels,
}

// The 200-byte format union also contains a pointer-bearing v4l2_window.
#[repr(C)]
#[cfg_attr(target_pointer_width = "64", repr(align(8)))]
struct Pixels {
    width: u32,
    height: u32,
    fourcc: u32,
    field: u32,
    stride: u32,
    size: u32,
    rest: [u8; 176],
}

// A complete payload includes all padded rows. The driver may reserve
// additional space in sizeimage and page-round the mapping beyond that.
struct Layout {
    stride: u32,
    rows_size: u32,
    image_size: u32,
}

impl Layout {
    const fn fits(&self, length: u32) -> bool {
        self.image_size <= length && length <= MAX_MAPPING
    }
}

impl Format {
    const fn requested() -> Self {
        Self {
            kind: CAPTURE,
            pix: Pixels {
                width: WIDTH,
                height: HEIGHT,
                fourcc: YUYV,
                field: FIELD_NONE,
                stride: STRIDE,
                size: SIZE,
                rest: [0; 176],
            },
        }
    }

    fn layout(&self) -> Option<Layout> {
        let pix = &self.pix;
        let rows_size = pix.stride.checked_mul(HEIGHT)?;
        if self.kind != CAPTURE
            || pix.width != WIDTH
            || pix.height != HEIGHT
            || pix.fourcc != YUYV
            || pix.field != FIELD_NONE
            || pix.stride < STRIDE
            || !(rows_size..=MAX_MAPPING).contains(&pix.size)
        {
            return None;
        }
        Some(Layout {
            stride: pix.stride,
            rows_size,
            image_size: pix.size,
        })
    }
}

#[repr(C)]
struct Request {
    count: u32,
    kind: u32,
    memory: u32,
    capabilities: u32,
    flags_reserved: u32,
}

#[repr(C)]
#[derive(Default)]
struct Buffer {
    index: u32,
    kind: u32,
    used: u32,
    flags: u32,
    field: u32,
    timestamp: [libc::c_long; 2],
    timecode: [u32; 4],
    sequence: u32,
    memory: u32,
    // First word of the pointer-sized union is m.offset for MMAP.
    offset: u32,
    #[cfg(target_pointer_width = "64")]
    padding: u32,
    length: u32,
    reserved: [u32; 2],
}

impl Buffer {
    fn new(index: u32) -> Self {
        Self {
            index,
            kind: CAPTURE,
            memory: MMAP,
            ..Self::default()
        }
    }

    const fn complete(&self, layout: &Layout) -> bool {
        const ERROR: u32 = 0x40;
        self.flags & ERROR == 0
            && self.field == FIELD_NONE
            && self.used >= layout.rows_size
            && self.used <= layout.image_size
    }

    fn fresh(&self, approved_at: Duration, now: Duration) -> bool {
        const TIMESTAMP_MASK: u32 = 0xe000;
        const TIMESTAMP_MONOTONIC: u32 = 0x2000;
        const SOURCE_MASK: u32 = 0x0007_0000;
        const END_OF_FRAME: u32 = 0;
        const START_OF_EXPOSURE: u32 = 0x0001_0000;
        // v4l2loopback 0.15.4 write() sets MONOTONIC and clears COPY in
        // v4l2l_get_timestamp. Reject unknown, copied and mixed clock types.
        if self.flags & TIMESTAMP_MASK != TIMESTAMP_MONOTONIC
            || !matches!(self.flags & SOURCE_MASK, END_OF_FRAME | START_OF_EXPOSURE)
        {
            return false;
        }
        let [seconds, micros] = self.timestamp;
        let (Ok(seconds), Ok(micros)) = (u64::try_from(seconds), u32::try_from(micros)) else {
            return false;
        };
        // Reject malformed timeval fields before Duration can normalize them.
        if micros >= 1_000_000 {
            return false;
        }
        let captured_at = Duration::new(seconds, micros * 1_000);
        approved_at < captured_at && captured_at <= now
    }
}

const _: () = {
    assert!(size_of::<Capability>() == 104);
    assert!(size_of::<Request>() == 20);
    assert!(size_of::<Format>() == 200 + size_of::<usize>());
    #[cfg(target_pointer_width = "64")]
    {
        assert!(size_of::<Buffer>() == 88);
        assert!(std::mem::offset_of!(Buffer, offset) == 64);
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert!(size_of::<Buffer>() == 68);
        assert!(std::mem::offset_of!(Buffer, offset) == 52);
    }
};

// Bind each request to its argument type, including the size in the opcode.
macro_rules! video_ioctl {
    ($name:ident, $direction:ident, $number:literal, $arg:ty) => {
        fn $name(file: &File, arg: &mut $arg) -> io::Result<()> {
            let code = libc::$direction::<$arg>(u32::from(b'V'), $number);
            // SAFETY: the V4L2 node receives the matching writable C layout
            // for this synchronous request. No argument contains a user pointer.
            #[expect(unsafe_code, reason = "typed Linux video ioctl")]
            let status = unsafe { libc::ioctl(file.as_raw_fd(), code, ptr::from_mut(arg)) };
            if status < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    };
}

video_ioctl!(query_cap, _IOR, 0, Capability);
video_ioctl!(set_format, _IOWR, 5, Format);
video_ioctl!(request_buffers, _IOWR, 8, Request);
video_ioctl!(query_buffer, _IOWR, 9, Buffer);
video_ioctl!(queue, _IOWR, 15, Buffer);
video_ioctl!(dequeue, _IOWR, 17, Buffer);
video_ioctl!(stream_on, _IOW, 18, u32);
video_ioctl!(stream_off, _IOW, 19, u32);

struct Mapping {
    address: *mut libc::c_void,
    length: usize,
}

impl Mapping {
    fn new(file: &File, buffer: &Buffer, layout: &Layout) -> io::Result<Self> {
        // Allow page rounding but never map an arbitrary driver-supplied size.
        if !layout.fits(buffer.length) {
            return Err(INVALID.into());
        }
        let length = buffer.length as usize;
        // SAFETY: QUERYBUF supplied this offset and length for this file.
        // The kernel chooses the address. Drop releases the mapping once.
        #[expect(unsafe_code, reason = "map a private-to-service V4L2 queue buffer")]
        let address = unsafe {
            libc::mmap64(
                ptr::null_mut(),
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                i64::from(buffer.offset),
            )
        };
        if address == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let mapping = Self { address, length };
        if address.is_null() {
            return Err(INVALID.into());
        }
        Ok(mapping)
    }

    fn read(
        &self,
        layout: &Layout,
        buffer: &Buffer,
        frame: &mut [u8],
        approved_at: Duration,
        now: Duration,
    ) -> io::Result<bool> {
        const QUEUED_OR_LAST: u32 = 0x0000_0002 | 0x0010_0000;
        if buffer.kind != CAPTURE
            || buffer.memory != MMAP
            || buffer.flags & QUEUED_OR_LAST != 0
            || buffer.length as usize != self.length
            || buffer.used > buffer.length
            || frame.len() != FRAME
        {
            return Err(INVALID.into());
        }
        // Requeue incomplete or stale buffers without copying any pixels.
        // The caller's original frame deadline still applies.
        if !buffer.complete(layout) || !buffer.fresh(approved_at, now) {
            return Ok(false);
        }
        for (index, row) in frame
            .as_chunks_mut::<{ STRIDE as usize }>()
            .0
            .iter_mut()
            .enumerate()
        {
            let offset = index * layout.stride as usize;
            // SAFETY: DQBUF gives us the mapping until QBUF. The checked
            // stride * HEIGHT fits in bytesused and the mapping. STRIDE
            // fits in each source row and frame is a separate allocation.
            #[expect(unsafe_code, reason = "copy only completed V4L2 row bytes")]
            unsafe {
                let source = self.address.cast::<u8>().add(offset);
                ptr::copy_nonoverlapping(source, row.as_mut_ptr(), row.len());
            }
        }
        Ok(true)
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: this is exactly the successful mmap, still owned by us.
        #[expect(
            unsafe_code,
            reason = "release the driver mapping before closing the fd"
        )]
        let status = unsafe { libc::munmap(self.address, self.length) };
        if status != 0 {
            // A surviving mapping could pin the device. Force kernel teardown
            // and let the renderer wait on the service pidfd instead of ACK.
            std::process::exit(1);
        }
    }
}

pub(super) struct Camera {
    // Rust drops fields in declaration order after STREAMOFF.
    mappings: Vec<Mapping>,
    file: File,
    layout: Layout,
    approved_at: Duration,
}

impl AsFd for Camera {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

/// Bind the request to the configured node before asking for approval.
/// A stable by-id symlink is allowed. A replacement during consent is not.
pub(super) struct Device<'a> {
    path: &'a str,
    node: fs::Metadata,
}

impl<'a> Device<'a> {
    pub(super) fn select(path: &'a str) -> io::Result<Self> {
        let node = fs::metadata(path)?;
        if !node.file_type().is_char_device() || libc::major(node.rdev()) != 81 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self { path, node })
    }

    fn verify(&self, node: &fs::Metadata) -> io::Result<()> {
        if self.node.dev() != node.dev()
            || self.node.ino() != node.ino()
            || self.node.rdev() != node.rdev()
        {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(())
    }

    pub(super) fn start(self, check: impl Fn() -> io::Result<()>) -> io::Result<Camera> {
        let approved_at = monotonic_now()?;
        self.verify(&fs::metadata(self.path)?)?;
        check()?;
        let file = File::options()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOCTTY)
            .open(self.path)?;
        self.verify(&file.metadata()?)?;
        check()?;
        let mut cap = Capability::default();
        query_cap(&file, &mut cap)?;
        if !cap.supports_capture() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        check()?;
        let mut format = Format::requested();
        set_format(&file, &mut format)?;
        let layout = format
            .layout()
            .ok_or_else(|| io::Error::other("expected progressive 640x480 YUYV"))?;
        check()?;
        let mut request = Request {
            count: 4,
            kind: CAPTURE,
            memory: MMAP,
            capabilities: 0,
            flags_reserved: 0,
        };
        request_buffers(&file, &mut request)?;
        if request.kind != CAPTURE || request.memory != MMAP || !(1..=8).contains(&request.count) {
            return Err(INVALID.into());
        }
        let mut mappings = Vec::with_capacity(request.count as usize);
        for index in 0..request.count {
            check()?;
            let mut buffer = Buffer::new(index);
            query_buffer(&file, &mut buffer)?;
            if buffer.index != index || buffer.kind != CAPTURE || buffer.memory != MMAP {
                return Err(INVALID.into());
            }
            check()?;
            mappings.push(Mapping::new(&file, &buffer, &layout)?);
            check()?;
            queue(&file, &mut Buffer::new(index))?;
        }
        check()?;
        let mut kind = CAPTURE;
        stream_on(&file, &mut kind)?;
        Ok(Camera {
            mappings,
            file,
            layout,
            approved_at,
        })
    }
}

impl Camera {
    pub(super) fn read(
        &self,
        frame: &mut [u8],
        check: impl Fn() -> io::Result<()>,
    ) -> io::Result<bool> {
        let mut buffer = Buffer::new(0);
        match dequeue(&self.file, &mut buffer) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            result => result?,
        }
        let now = monotonic_now()?;
        check()?;
        let mapping = self.mappings.get(buffer.index as usize).ok_or(INVALID)?;
        let accepted = mapping.read(&self.layout, &buffer, frame, self.approved_at, now)?;
        check()?;
        queue(&self.file, &mut Buffer::new(buffer.index))?;
        Ok(accepted)
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        let mut kind = CAPTURE;
        // A disconnected device has no live stream. For any other failure
        // require kernel teardown and the renderer's pidfd path, never ACK.
        if let Err(error) = stream_off(&self.file, &mut kind)
            && error.raw_os_error() != Some(libc::ENODEV)
        {
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_monotonic_capture_after_approval_through_dequeue() {
        let approved_at = Duration::new(10, 1_000);
        let now = Duration::new(11, 2_000);
        let mut buffer = Buffer::new(0);
        buffer.flags = 0x2000;
        for timestamp in [
            [0, 0],
            [-1, 0],
            [11, -1],
            [10, 1_000_000],
            [10, 0],
            [10, 1],
            [11, 3],
        ] {
            buffer.timestamp = timestamp;
            assert!(!buffer.fresh(approved_at, now), "{timestamp:?}");
        }
        buffer.timestamp = [10, 2];
        assert!(buffer.fresh(approved_at, now));
        buffer.timestamp = [11, 2];
        assert!(buffer.fresh(approved_at, now));
        buffer.flags = 0x0001_2001; // MONOTONIC | SOE | MAPPED
        assert!(buffer.fresh(approved_at, now));
        for flags in [0, 0x4000, 0x6000, 0xa000, 0x0002_2000] {
            buffer.flags = flags;
            assert!(!buffer.fresh(approved_at, now), "{flags:#x}");
        }
    }

    #[test]
    fn accepts_padded_rows_with_bounded_image_size() {
        let mut format = Format::requested();
        format.pix.stride += 16;
        format.pix.size = format.pix.stride * HEIGHT;
        assert!(format.layout().is_some());
        format.pix.size += 128;
        let layout = format.layout().unwrap();
        assert!(!layout.fits(format.pix.size - 1));
        assert!(layout.fits(format.pix.size));
        assert!(layout.fits(2 * SIZE));
        assert!(!layout.fits(2 * SIZE + 1));
        format.pix.size = 2 * SIZE + 1;
        assert!(format.layout().is_none());
        // Multiplying this stride by 480 would wrap back to SIZE.
        format.pix.stride = (1 << 27) + STRIDE;
        format.pix.size = SIZE;
        assert!(format.layout().is_none());
    }

    #[test]
    fn copies_only_visible_bytes_of_every_row() {
        let expected: Vec<u8> = (0..=250).cycle().take(FRAME).collect();
        let mut frame = vec![0; FRAME];
        for (padding, tail) in [(0, 0), (16, 128), (STRIDE, 0)] {
            let mut format = Format::requested();
            format.pix.stride += padding;
            format.pix.size = format.pix.stride * HEIGHT + tail;
            let layout = format.layout().unwrap();
            let mut source = vec![0xff; format.pix.size as usize];
            for (pixels, row) in expected
                .as_chunks::<{ STRIDE as usize }>()
                .0
                .iter()
                .zip(source.chunks_exact_mut(format.pix.stride as usize))
            {
                row[..pixels.len()].copy_from_slice(pixels);
            }
            // The vector owns this synthetic mapping and must release it itself.
            let mapping = std::mem::ManuallyDrop::new(Mapping {
                address: source.as_mut_ptr().cast(),
                length: source.len(),
            });
            let mut buffer = Buffer::new(0);
            buffer.length = format.pix.size;
            buffer.used = buffer.length - tail;
            buffer.field = FIELD_NONE;
            buffer.flags = 0x2000;
            buffer.timestamp = [1, 0];
            let now = Duration::from_secs(1);
            let read = |buffer: &Buffer, frame: &mut [u8], approved_at| {
                mapping.read(&layout, buffer, frame, approved_at, now)
            };
            frame.fill(0xff);
            assert!(read(&buffer, &mut frame[1..], Duration::ZERO).is_err());
            assert!(!read(&buffer, &mut frame, now).unwrap());
            buffer.used -= 1;
            assert!(!read(&buffer, &mut frame, Duration::ZERO).unwrap());
            buffer.used = buffer.length + 1;
            assert!(read(&buffer, &mut frame, Duration::ZERO).is_err());
            buffer.length += 1;
            assert!(read(&buffer, &mut frame, Duration::ZERO).is_err());
            assert!(frame.iter().all(|&byte| byte == 0xff));
            buffer.length = format.pix.size;
            buffer.used = buffer.length - tail;
            assert!(read(&buffer, &mut frame, Duration::ZERO).unwrap());
            assert_eq!(frame, expected);
        }
    }

    #[test]
    fn rejects_driver_substitutions_and_partial_frames() {
        let mut format = Format::requested();
        let layout = format.layout().unwrap();
        format.pix.stride += 16;
        assert!(format.layout().is_none());
        format.pix.stride = STRIDE - 1;
        assert!(format.layout().is_none());
        format.pix.stride = STRIDE;
        format.pix.fourcc = u32::from_le_bytes(*b"MJPG");
        assert!(format.layout().is_none());
        format.pix.fourcc = YUYV;
        format.pix.width -= 1;
        assert!(format.layout().is_none());
        format.pix.width = WIDTH;
        format.pix.height -= 1;
        assert!(format.layout().is_none());
        format.pix.height = HEIGHT;
        format.pix.field = 0;
        assert!(format.layout().is_none());

        let mut buffer = Buffer::new(0);
        buffer.field = FIELD_NONE;
        buffer.used = SIZE - 1;
        assert!(!buffer.complete(&layout));
        buffer.used = SIZE + 1;
        assert!(!buffer.complete(&layout));
        buffer.used = SIZE;
        assert!(buffer.complete(&layout));
        buffer.flags = 0x40;
        assert!(!buffer.complete(&layout));
    }
}
