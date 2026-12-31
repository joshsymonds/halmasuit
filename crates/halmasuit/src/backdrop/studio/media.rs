//! Studio-local, timestamped video playback.

mod staging;

use std::{
    collections::{HashMap, hash_map::Entry},
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{ChildStdout, Command, Stdio},
    sync::{Arc, Weak, mpsc},
    thread,
    time::{Duration, Instant},
};

use image::RgbaImage;

const INITIAL_PROBE_MS: f64 = 24_000.;
const BATCH_BYTES: usize = 32 * 1024 * 1024;

type Frame = Arc<RgbaImage>;

/// One instance per immutable set of video sources.
#[derive(Default)]
pub struct Media {
    poll_exact: bool,
    // A row always names the same file within a presentation. Repeated
    // visits share its index and worker but resolve their own timestamps.
    presentation: Option<u64>,
    staging: staging::Staging,
    clips: HashMap<usize, Clip>,
    warm: Vec<usize>,
}

impl Media {
    /// Override either caller mode with cancellable, nonblocking exact seeks.
    pub const fn set_poll_exact(&mut self, enabled: bool) {
        self.poll_exact = enabled;
    }

    pub fn begin(&mut self, ms: f64, active: impl Fn(usize) -> bool) {
        self.clips.retain(|row, _| active(*row));
        self.warm.retain(|row| active(*row));
        if self.presentation != Some(ms.to_bits()) {
            self.finish();
            self.presentation = Some(ms.to_bits());
        }
    }

    /// Only unfinished draws need exact samples outside the batch cache.
    pub fn finish(&mut self) {
        self.presentation = None;
        self.staging = staging::Staging::default();
        for clip in self.clips.values_mut() {
            clip.samples.clear();
        }
    }

    /// Sample clip time in milliseconds, keyed by visual row.
    /// Live and polling callers retry on `WouldBlock`. Otherwise exact waits.
    pub fn frame(
        &mut self,
        row: usize,
        path: &Path,
        ms: f64,
        repeat: bool,
        exact: bool,
    ) -> io::Result<Frame> {
        let pos = self.stage(row, path, ms, repeat, exact)?;
        self.staging.load(&self.clips[&row].samples[&pos])
    }

    /// Retrying a pending stack should never read spilled pixels. Only
    /// load those once the renderer actually requests a frame for upload.
    pub fn stage(
        &mut self,
        row: usize,
        path: &Path,
        ms: f64,
        repeat: bool,
        exact: bool,
    ) -> io::Result<usize> {
        if !(ms * 1000.).is_finite() || ms < 0. {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let clip = match self.clips.entry(row) {
            Entry::Occupied(slot) => slot.into_mut(),
            Entry::Vacant(slot) => slot.insert(Clip::new(path)?),
        };
        if clip.path != path {
            clip.reset(path);
        }
        let mode = if self.poll_exact {
            Mode::Poll
        } else if exact {
            Mode::Blocking
        } else {
            Mode::Live
        };
        if let Some(index) = &clip.index
            && (!index.truncated || ms <= INITIAL_PROBE_MS)
            && clip.samples.contains_key(&index.position(ms, repeat))
        {
            return Ok(index.position(ms, repeat));
        }
        // Bound batches and speculative decode across the whole stack.
        // Only two rows can hold two batches and one pending reply each.
        // Cold rows keep their index and exact samples for retries.
        self.warm.retain(|&old| old != row);
        if self.warm.len() == 2 {
            let old = self.warm.remove(0);
            let cold = self.clips.get_mut(&old).unwrap();
            cold.batches.clear();
            cold.pending = None;
            cold.lifetime = Arc::default();
        }
        self.warm.push(row);
        let clip = self.clips.get_mut(&row).unwrap();
        let frame = clip.frame(ms, repeat, mode)?;
        let pos = clip.index.as_ref().unwrap().position(ms, repeat);
        clip.samples.insert(pos, self.staging.store(&frame)?);
        Ok(pos)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Live,
    Poll,
    Blocking,
}

struct Clip {
    requested_ms: f64,
    sampled_ms: f64,
    path: PathBuf,
    index: Option<Arc<Index>>,
    samples: HashMap<usize, staging::Sample>,
    batches: Vec<Batch>,
    previous: usize,
    reverse: bool,
    lifetime: Arc<()>,
    worker: mpsc::SyncSender<Job>,
    pending: Option<mpsc::Receiver<io::Result<Output>>>,
}

enum Output {
    Index(Arc<Index>),
    Batch(Batch),
}

struct Job {
    full_probe: bool,
    path: PathBuf,
    decode: Option<(Arc<Index>, usize)>,
    lifetime: Weak<()>,
    reply: mpsc::Sender<io::Result<Output>>,
}

struct Batch {
    start: usize,
    frames: Vec<Frame>,
}

impl Clip {
    fn new(path: &Path) -> io::Result<Self> {
        let (worker, jobs) = mpsc::sync_channel::<Job>(1);
        thread::Builder::new()
            .name("studio-video".into())
            .spawn(move || {
                for job in jobs {
                    if job.lifetime.strong_count() == 0 {
                        continue;
                    }
                    let result = match job.decode {
                        Some((index, start)) => index
                            .decode(&job.path, start, &job.lifetime)
                            .map(Output::Batch),
                        None => Index::probe(&job.path, &job.lifetime, job.full_probe)
                            .map(Arc::new)
                            .map(Output::Index),
                    };
                    let _ = job.reply.send(result);
                }
            })?;
        Ok(Self {
            requested_ms: 0.,
            sampled_ms: 0.,
            path: path.to_owned(),
            index: None,
            samples: HashMap::new(),
            batches: Vec::new(),
            previous: 0,
            reverse: false,
            lifetime: Arc::default(),
            worker,
            pending: None,
        })
    }

    fn reset(&mut self, path: &Path) {
        path.clone_into(&mut self.path);
        self.lifetime = Arc::default();
        self.sampled_ms = 0.;
        self.reverse = false;
        self.index = None;
        self.samples.clear();
        self.batches.clear();
        self.previous = 0;
        // Disconnect even if the same path subsequently returns.
        self.pending = None;
    }

    fn request(&mut self, start: usize, ms: f64, blocking: bool) -> io::Result<()> {
        if self.pending.is_none() {
            let (reply, rx) = mpsc::channel();
            let job = Job {
                full_probe: ms > INITIAL_PROBE_MS,
                path: self.path.clone(),
                lifetime: Arc::downgrade(&self.lifetime),
                decode: self.index.clone().map(|index| (index, start)),
                reply,
            };
            if blocking {
                self.worker
                    .send(job)
                    .map_err(|_| io::ErrorKind::BrokenPipe)?;
            } else {
                self.worker.try_send(job).map_err(|err| match err {
                    mpsc::TrySendError::Full(_) => io::ErrorKind::WouldBlock,
                    mpsc::TrySendError::Disconnected(_) => io::ErrorKind::BrokenPipe,
                })?;
            }
            self.requested_ms = ms;
            self.pending = Some(rx);
        }
        Ok(())
    }

    fn receive(&mut self, blocking: bool) -> io::Result<()> {
        let rx = self.pending.as_ref().unwrap();
        let result = if blocking {
            rx.recv().map_err(|_| io::ErrorKind::BrokenPipe)?
        } else {
            rx.try_recv().map_err(|err| match err {
                mpsc::TryRecvError::Empty => io::ErrorKind::WouldBlock,
                mpsc::TryRecvError::Disconnected => io::ErrorKind::BrokenPipe,
            })?
        };
        self.pending = None;
        match result? {
            Output::Index(index) => self.index = Some(index),
            Output::Batch(batch) => {
                self.batches.truncate(1);
                self.batches.insert(0, batch);
            }
        }
        Ok(())
    }

    fn frame(&mut self, ms: f64, repeat: bool, mode: Mode) -> io::Result<Frame> {
        let blocking = mode == Mode::Blocking;
        // A prefetch may have started before the pending presentation.
        // Once the caller retries that instant, aim directly at it even if
        // the older prefetch only completes on this retry.
        let moving = (ms - self.sampled_ms).abs() > f64::EPSILON;
        self.sampled_ms = ms;
        let mut lead = 0.;
        loop {
            if let Some(index) = &self.index {
                // Beyond the initial probe, all modes need the full index
                // to resolve timestamps and the real loop duration.
                if index.truncated && ms > INITIAL_PROBE_MS {
                    self.index = None;
                    self.batches.clear();
                    self.pending = None;
                    continue;
                }
                let pos = index.position(ms, repeat);
                let start = pos / index.batch * index.batch;

                if pos != self.previous {
                    self.reverse = pos < self.previous;
                    self.previous = pos;
                }
                if let Some(i) = self.batches.iter().position(|batch| batch.start == start) {
                    self.batches.swap(0, i);
                    let frame = self.batches[0].frames[pos - start].clone();
                    let next = if self.reverse {
                        start.checked_sub(index.batch)
                    } else {
                        Some(start + index.batch).filter(|&n| n < index.times.len())
                    };
                    if mode == Mode::Live
                        && let Some(n) = next
                        && !self.batches.iter().any(|b| b.start == n)
                    {
                        let _ = self.request(n, ms, false);
                    }
                    return Ok(frame);
                }
                // When a whole batch slips past during a decode, aiming at
                // "now" can miss forever. Predict one decode ahead on a live
                // miss only. A stationary retry immediately loses the lead.
                let horizon = if index.truncated {
                    INITIAL_PROBE_MS
                } else {
                    f64::MAX
                };
                let target = index.position((ms + lead).clamp(0., horizon), repeat);
                let predicted = target / index.batch * index.batch;
                let seek = if self.batches.iter().any(|b| b.start == predicted) {
                    start
                } else {
                    predicted
                };
                self.request(seek, ms, blocking)?;
                if mode == Mode::Live && moving {
                    lead = ms - self.requested_ms;
                }
            } else {
                self.request(0, ms, blocking)?;
            }
            // A completed seek may be obsolete. Always resolve the caller's
            // timestamp against the cache again before returning any pixels.
            self.receive(blocking)?;
        }
    }
}

struct Index {
    truncated: bool,
    width: u32,
    height: u32,
    bytes: usize,
    batch: usize,
    times: Vec<f64>,
    origin: f64,
    duration: f64,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid or unsupported video timing or dimensions",
    )
}

impl Index {
    fn probe(path: &Path, lifetime: &Weak<()>, full: bool) -> io::Result<Self> {
        // Keep filesystem errors such as NotFound distinct from malformed media.
        path.metadata()?;
        // Preserve /proc/<pid>/fd paths. Resolving links here would reopen
        // the mutable asset name instead of the pinned file.
        let mut probe = Command::new("ffprobe");
        probe
            .args([
                "-v",
                "error",
                "-threads",
                "1",
                "-protocol_whitelist",
                "file",
                "-select_streams",
                "v:0",
                "-show_entries",
                "frame=best_effort_timestamp_time,duration_time,width,height:stream=duration",
                "-of",
                "compact=p=1:nk=1",
                "-i",
            ])
            .arg(std::path::absolute(path)?);
        run(&mut probe, lifetime, |stdout| {
            Self::read_index(stdout, full)
        })
    }

    fn read_index(stdout: ChildStdout, full: bool) -> io::Result<(Self, bool)> {
        let mut times = Vec::new();
        let mut size = None;
        let mut last_duration = None;
        let mut duration = None;
        let mut truncated = false;
        // Decode in presentation order. Packet cutoffs can omit reordered
        // frames or count an audio lead-in against the storyboard horizon.
        let mut input = BufReader::new(stdout.take(8 * 1024 * 1024 + 1));
        let mut line = String::new();
        loop {
            line.clear();
            if input.read_line(&mut line)? == 0 {
                break;
            }
            if input.get_ref().limit() == 0 {
                return Err(invalid());
            }
            let mut fields = line.trim_end().split('|');
            match fields.next() {
                Some("frame") => {
                    let pts = fields
                        .next()
                        .and_then(|s| s.parse::<f64>().ok())
                        .ok_or_else(invalid)?;
                    times.push(pts);
                    last_duration = fields.next().and_then(|s| s.parse::<f64>().ok());
                    let mut dimension = || {
                        fields
                            .next()
                            .and_then(|s| s.parse::<u32>().ok())
                            .ok_or_else(invalid)
                    };
                    let dimensions = (dimension()?, dimension()?);
                    if size
                        .replace(dimensions)
                        .is_some_and(|old| old != dimensions)
                    {
                        return Err(invalid());
                    }
                    if !full && ((pts - times[0]) * 1e6).round() > INITIAL_PROBE_MS * 1000. {
                        // One lookahead proves no wrap is possible, even for
                        // sparse clips with unknown stream/frame duration.
                        duration = Some(pts - times[0]);
                        times.pop();
                        truncated = true;
                        break;
                    }
                }
                Some("stream") => duration = fields.next().and_then(|s| s.parse::<f64>().ok()),
                _ => {}
            }
        }
        let (width, height) = size.ok_or_else(invalid)?;
        let bytes = width
            .checked_mul(height)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(invalid)?;
        let bytes = usize::try_from(bytes).map_err(|_| invalid())?;
        if !(1..=BATCH_BYTES).contains(&bytes) {
            return Err(invalid());
        }
        let first = *times.first().ok_or_else(invalid)?;
        for time in &mut times {
            *time = ((*time - first) * 1e6).round();
        }
        if !times.iter().all(|v| v.is_finite()) || times.windows(2).any(|pair| pair[1] <= pair[0]) {
            return Err(invalid());
        }
        let last = *times.last().ok_or_else(invalid)?;
        let duration = duration
            .map(|s| (s * 1e6).round())
            .filter(|&t| t > last)
            .or_else(|| {
                last_duration
                    .map(|s| last + (s * 1e6).round())
                    .filter(|&t| t > last)
            })
            .ok_or_else(invalid)?;
        Ok((
            Self {
                truncated,
                width,
                height,
                bytes,
                batch: (BATCH_BYTES / bytes).min(16),
                times,
                origin: (first * 1e6).round(),
                duration,
            },
            truncated,
        ))
    }

    fn position(&self, ms: f64, repeat: bool) -> usize {
        let us = (ms * 1000.).round();
        let us = if repeat { us % self.duration } else { us };
        self.times
            .partition_point(|&pts| pts <= us)
            .saturating_sub(1)
    }

    fn decode(&self, path: &Path, start: usize, lifetime: &Weak<()>) -> io::Result<Batch> {
        let count = self.batch.min(self.times.len() - start);
        let mut ffmpeg = Command::new("ffmpeg");
        // Seek just before the PTS to tolerate rounding to AV_TIME_BASE.
        let seek = self.origin + self.times[start] - 1.;
        ffmpeg
            .args([
                "-nostdin",
                "-v",
                "error",
                "-threads",
                "1",
                "-filter_threads",
                "1",
                "-protocol_whitelist",
                "file",
                "-noautorotate",
                "-seek_timestamp",
                "1",
                "-ss",
                &format!("{seek:.0}us"),
                "-i",
            ])
            .arg(std::path::absolute(path)?)
            .args([
                "-map",
                "0:v:0",
                "-frames:v",
                &count.to_string(),
                "-fps_mode",
                "passthrough",
                "-threads",
                "1",
                "-pix_fmt",
                "rgba",
                "-f",
                "rawvideo",
                "pipe:1",
            ]);
        let data = run(&mut ffmpeg, lifetime, |stdout| {
            let mut data = Vec::with_capacity(count * self.bytes + 1);
            stdout
                .take(u64::try_from(count * self.bytes).unwrap() + 1)
                .read_to_end(&mut data)?;
            Ok((data, false))
        })?;
        if data.len() != count * self.bytes {
            return Err(invalid());
        }
        let frames = data
            .chunks_exact(self.bytes)
            .map(|raw| {
                RgbaImage::from_raw(self.width, self.height, raw.to_vec())
                    .map(Arc::new)
                    .ok_or_else(invalid)
            })
            .collect::<io::Result<_>>()?;
        Ok(Batch { start, frames })
    }
}

// Drain concurrently so a full pipe cannot defeat cancellation or timeout.
// A true flag signals that the reader deliberately stopped before EOF.
fn run<T: Send>(
    command: &mut Command,
    lifetime: &Weak<()>,
    read: impl FnOnce(ChildStdout) -> io::Result<(T, bool)> + Send,
) -> io::Result<T> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    thread::scope(|scope| {
        let reader = scope.spawn(move || read(stdout));
        let start = Instant::now();
        let wait = || {
            if lifetime.strong_count() == 0 || start.elapsed() >= Duration::from_secs(15) {
                return Err(io::Error::from(io::ErrorKind::TimedOut));
            }
            thread::sleep(Duration::from_millis(2));
            Ok(())
        };
        let result = (|| {
            while !reader.is_finished() {
                wait()?;
            }
            let (output, truncated) = reader.join().unwrap()?;
            if !truncated {
                loop {
                    if let Some(status) = child.try_wait()? {
                        if status.success() {
                            break;
                        }
                        return Err(io::Error::other(format!(
                            "video command exited with {status}"
                        )));
                    }
                    wait()?;
                }
            }
            Ok(output)
        })();
        // On a normal exit try_wait already reaped it. Otherwise this covers
        // cancellation, malformed output and intentional early probe cutoff.
        let _ = child.kill();
        let _ = child.wait();
        result
    })
}

// Cache encoded bytes only. Every test still gets an independent file
// to replace, pin or delete and drives the real probe and decoder.
#[cfg(test)]
pub(super) fn encode(path: &Path, source: &str, lossless: bool) -> io::Result<()> {
    use std::sync::{LazyLock, Mutex};
    type Encodes = HashMap<(String, bool), Vec<u8>>;
    static ENCODED: LazyLock<Mutex<Encodes>> = LazyLock::new(Mutex::default);
    let mut encoded = ENCODED.lock().unwrap();
    match encoded.entry((source.to_owned(), lossless)) {
        Entry::Occupied(slot) => std::fs::write(path, slot.get()),
        Entry::Vacant(slot) => {
            let mut ffmpeg = Command::new("ffmpeg");
            ffmpeg.args([
                "-v", "error", "-y", "-f", "lavfi", "-i", source, "-threads", "1",
            ]);
            if lossless {
                ffmpeg.args(["-c:v", "ffv1"]);
            }
            assert!(ffmpeg.arg(path).status()?.success());
            slot.insert(std::fs::read(path)?);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn fixture(dir: &Path, name: &str, source: &str) -> PathBuf {
        let path = dir.join(name);
        encode(&path, source, true).unwrap();
        path
    }

    #[test]
    fn probe_and_decode_use_the_pinned_file_after_replacement() -> io::Result<()> {
        use super::super::jobs::Inputs;

        let dir = tempfile::tempdir()?;
        let path = fixture(
            dir.path(),
            "pin.mkv",
            "testsrc=size=32x24:rate=1:duration=1",
        );
        let mut inputs = Inputs::default();
        let pinned = inputs.pin(&path)?;
        std::fs::remove_file(&path)?;
        std::fs::write(&path, b"replacement")?;
        // Publication must fail, but neither decoder may follow the new name.
        assert!(inputs.verify().is_err());
        let frame = Media::default().frame(0, &pinned, 0., false, true)?;
        assert_eq!(frame.dimensions(), (32, 24));
        Ok(())
    }

    #[test]
    fn probe_stops_after_inclusive_storyboard_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(
            dir.path(),
            "long.mkv",
            "testsrc=size=32x24:rate=4:duration=60",
        );
        let lifetime = Arc::new(());
        let index = Index::probe(&path, &Arc::downgrade(&lifetime), false).unwrap();
        assert!(
            index.times.len() <= 98,
            "indexed {} frames",
            index.times.len()
        );
        assert_eq!(index.position(24_000., true), 96);
        let reference = sequential(&path, 32, 240);
        let mut media = Media::default();
        assert_eq!(
            media.frame(0, &path, 24_000., true, true).unwrap().as_raw(),
            &reference[96]
        );
        assert_eq!(
            media.frame(0, &path, 61_000., true, true).unwrap().as_raw(),
            &reference[4]
        );
        assert_eq!(
            media
                .frame(17, &path, 121_000., true, true)
                .unwrap()
                .as_raw(),
            &reference[4]
        );
    }

    #[test]
    fn switching_path_discards_pending_and_cached_pixels() {
        let dir = tempfile::tempdir().unwrap();
        let a = fixture(dir.path(), "a.mkv", "testsrc=size=32x24:rate=20:duration=3");
        let b = fixture(
            dir.path(),
            "b.mkv",
            "testsrc2=size=32x24:rate=20:duration=3",
        );
        let first = sequential(&a, 32, 60);
        let second = sequential(&b, 32, 60);
        assert_ne!(first[20], second[20]);
        let mut media = Media::default();
        assert_eq!(
            media.frame(0, &a, 1000., false, true).unwrap().as_raw(),
            &first[20]
        );
        media.finish();
        // Start a prefetch, switch away and back before consuming it.
        media.frame(0, &a, 1000., false, false).unwrap();
        assert!(media.clips[&0].pending.is_some());
        assert_eq!(
            media.frame(0, &b, 1000., false, false).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(
            media.frame(0, &a, 2000., false, true).unwrap().as_raw(),
            &first[40]
        );
        assert_eq!(
            media.frame(0, &b, 1000., false, true).unwrap().as_raw(),
            &second[20]
        );
    }

    #[test]
    fn polling_exact_never_serves_a_superseded_seek() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(
            dir.path(),
            "poll.mkv",
            "testsrc=size=32x24:rate=20:duration=3",
        );
        let reference = sequential(&path, 32, 60);
        let mut media = Media::default();
        media.set_poll_exact(true);
        for ms in [0., 1000.] {
            assert_eq!(
                media.frame(0, &path, ms, true, true).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
        }
        let start = Instant::now();
        loop {
            match media.frame(0, &path, 2000., true, false) {
                Ok(frame) => {
                    assert_eq!(frame.as_raw(), &reference[40]);
                    break;
                }
                Err(e) => {
                    assert_eq!(e.kind(), io::ErrorKind::WouldBlock);
                    assert!(start.elapsed() < Duration::from_secs(5));
                    thread::sleep(Duration::from_millis(2));
                }
            }
        }
        media.set_poll_exact(false);
        assert_eq!(
            media.frame(0, &path, 0., true, true).unwrap().as_raw(),
            &reference[0]
        );
    }

    #[test]
    fn project_clock() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(
            dir.path(),
            "clip.mkv",
            "testsrc=size=32x24:rate=4:duration=1",
        );
        let mut media = Media::default();
        let mut at = |ms, repeat| media.frame(0, &path, ms, repeat, true).unwrap();
        let first = at(0., true);
        assert_eq!(first, at(249.99, true));
        assert_ne!(first, at(250., true));
        let last = at(999., true);
        assert_ne!(last, first);
        assert_eq!(first, at(1000., true));
        assert_eq!(last, at(24000., false));
        assert_eq!(at(1250., true), at(250., false));
        assert_eq!(first, at(0., false));
    }

    #[test]
    fn variable_frame_intervals_and_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gaps.mkv");
        let mut media = Media::default();
        assert_eq!(
            media.frame(0, &path, 0., true, true).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(
            Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc=size=32x24:rate=10:duration=1",
                    "-vf",
                    "select='eq(n,0)+eq(n,1)+eq(n,8)'",
                    "-fps_mode",
                    "passthrough",
                    "-c:v",
                    "ffv1"
                ])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let mut at = |ms| media.frame(0, &path, ms, false, true).unwrap();
        assert_ne!(at(0.), at(100.));
        assert_eq!(at(100.), at(799.));
        assert_ne!(at(799.), at(800.));
    }

    #[test]
    fn delayed_video_track() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audio first.mp4");
        assert!(
            Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc=size=32x24:rate=30000/1001:duration=2",
                    "-f",
                    "lavfi",
                    "-i",
                    "anullsrc=duration=3",
                    "-vf",
                    "setpts=PTS+1/TB",
                    "-fps_mode",
                    "passthrough",
                    "-c:v",
                    "libx264"
                ])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let sequential = Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&path)
            .args([
                "-fps_mode",
                "passthrough",
                "-pix_fmt",
                "rgba",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(sequential.status.success());
        let reference = sequential.stdout.as_chunks::<{ 32 * 24 * 4 }>().0;
        assert_eq!(reference.len(), 60);
        let mut media = Media::default();
        for (n, raw) in reference.iter().enumerate() {
            let ms = f64::from(u32::try_from(n).unwrap()) * 1001. / 30.;
            assert_eq!(media.frame(0, &path, ms, true, true).unwrap().as_raw(), raw);
        }
    }

    fn sequential(path: &Path, width: usize, count: usize) -> Vec<Vec<u8>> {
        let output = Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(path)
            .args([
                "-fps_mode",
                "passthrough",
                "-pix_fmt",
                "rgba",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        let bytes = width * 24 * 4;
        assert_eq!(output.stdout.len(), bytes * count);
        output
            .stdout
            .chunks_exact(bytes)
            .map(<[u8]>::to_vec)
            .collect()
    }

    #[test]
    fn paused_seek_retries_from_first_layer() {
        let dir = tempfile::tempdir().unwrap();
        // Feed the unmarked reference and all seven distinct encodes
        // from the same source in one ffmpeg invocation.
        let clip = dir.path().join("reference.mkv");
        let mut encode = Command::new("ffmpeg");
        encode
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=32x24:rate=10:duration=21",
                "-c:v",
                "ffv1",
            ])
            .arg(&clip);
        let paths: [_; super::super::PHASES.len()] = std::array::from_fn(|marker| {
            let name = super::super::PHASES[marker];
            let path = dir.path().join(format!("{name}.mkv"));
            encode
                .args([
                    "-vf",
                    &format!("drawbox=x={marker}:y=0:w=2:h=24:color=magenta:t=fill"),
                    "-c:v",
                    "ffv1",
                ])
                .arg(&path);
            path
        });
        assert!(encode.status().unwrap().success());
        let expected = sequential(&clip, 32, 210);
        let paths = paths.map(|path| {
            let pixels = sequential(&path, 32, 210);
            assert_ne!(pixels[140], expected[140]);
            (path, pixels)
        });
        let mut live = Media::default();
        // Reuse the same player when switching to independent runs of one file.
        for (ms, count, shared) in [
            (14_000_u32, 5, false),
            (20_000, paths.len(), false),
            (14_000, 5, true),
            (20_000, paths.len(), true),
            (14_000, 5, true),
        ] {
            live.begin(f64::from(ms), |row| row < count);
            let layers: Vec<_> = paths[..count]
                .iter()
                .zip([0, 3000, 5000, 8000, 13000, 16000, 19500])
                .map(|((path, pixels), start)| {
                    let time = ms - start;
                    let (path, expected) = if shared {
                        (&clip, &expected)
                    } else {
                        (path, pixels)
                    };
                    let index = usize::try_from(time / 100).unwrap();
                    (path, f64::from(time), &expected[index])
                })
                .collect();
            // Like Scene, abandon the entire pass on the first pending layer.
            let start = Instant::now();
            'retry: loop {
                for (i, (path, time, expected)) in layers.iter().enumerate() {
                    match live.frame(i, path, *time, true, false) {
                        Ok(frame) => assert_eq!(frame.as_raw(), *expected),
                        Err(e) => {
                            assert_eq!(e.kind(), io::ErrorKind::WouldBlock);
                            assert!(start.elapsed() < Duration::from_secs(10), "stalled at {ms}");
                            thread::sleep(Duration::from_millis(2));
                            continue 'retry;
                        }
                    }
                }
                assert!(
                    live.clips
                        .values()
                        .filter(|c| !c.batches.is_empty() || c.pending.is_some())
                        .count()
                        <= 2
                );
                break;
            }
        }
    }

    #[test]
    fn stationary_retry_after_late_prefetch_targets_pending_instant() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(
            dir.path(),
            "late.mkv",
            "testsrc=size=32x24:rate=20:duration=1",
        );
        let mut clip = Clip::new(&path).unwrap();
        let mut index = Index::probe(&path, &Arc::downgrade(&clip.lifetime), false).unwrap();
        index.batch = 1;
        clip.index = Some(Arc::new(index));
        clip.frame(0., false, Mode::Blocking).unwrap();
        let (sender, jobs) = mpsc::sync_channel(1);
        clip.worker = sender;
        clip.frame(0., false, Mode::Live).unwrap();
        let prefetch = jobs.try_recv().unwrap();

        // Playback jumped forward after the previous draw. While that draw's
        // prefetch is late, the app retries the exact pending presentation.
        let retry = |clip: &mut Clip| {
            assert_eq!(
                clip.frame(150., false, Mode::Live).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
        };
        retry(&mut clip);
        retry(&mut clip);
        let deliver = |job: Job| {
            let (index, start) = job.decode.unwrap();
            let batch = index.decode(&path, start, &job.lifetime).unwrap();
            let frame = batch.frames[0].clone();
            job.reply.send(Ok(Output::Batch(batch))).unwrap();
            frame
        };
        deliver(prefetch);
        retry(&mut clip);
        let pending = jobs.try_recv().unwrap();
        assert_eq!(pending.decode.as_ref().unwrap().1, 3);
        let expected = deliver(pending);
        assert!(Arc::ptr_eq(
            &expected,
            &clip.frame(150., false, Mode::Live).unwrap()
        ));
    }

    #[test]
    fn live_clock_can_advance_a_batch_per_decode() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(
            dir.path(),
            "fast.mkv",
            "testsrc=size=32x24:rate=20:duration=6",
        );
        let reference = sequential(&path, 32, 120);
        let mut clip = Clip::new(&path).unwrap();
        let mut index = Index::probe(&path, &Arc::downgrade(&clip.lifetime), false).unwrap();
        // Same batch capacity as 3840×2160 RGBA at the 32 MiB cap.
        index.batch = 1;
        clip.index = Some(Arc::new(index));
        // Deterministic slow decoder. Advance by a full batch before
        // delivering each reply, without relying on machine speed.
        let (sender, jobs) = mpsc::sync_channel(1);
        clip.worker = sender;
        let mut hits = 0;
        for tick in 0_u32..6 {
            match clip.frame(f64::from(tick) * 50., false, Mode::Live) {
                Ok(frame) => {
                    hits += 1;
                    assert_eq!(frame.as_raw(), &reference[usize::try_from(tick).unwrap()]);
                }
                Err(e) => assert_eq!(e.kind(), io::ErrorKind::WouldBlock),
            }
            let job = jobs.try_recv().unwrap();
            let (index, start) = job.decode.unwrap();
            let batch = index.decode(&path, start, &job.lifetime).unwrap();
            job.reply.send(Ok(Output::Batch(batch))).unwrap();
        }
        assert!(hits >= 3, "only {hits} live hits");
    }

    #[test]
    fn moving_crossfade_and_seek() {
        let dir = tempfile::tempdir().unwrap();
        let a = fixture(dir.path(), "a.mkv", "testsrc=size=32x24:rate=20:duration=3");
        let b = fixture(dir.path(), "b.mkv", "testsrc=size=48x24:rate=20:duration=3");
        let mut live = Media::default();
        let reference = [sequential(&a, 32, 60), sequential(&b, 48, 60)];
        let start = Instant::now();
        let mut seen = [0_u32; 2];
        for tick in 0.. {
            assert!(start.elapsed() < Duration::from_secs(10));
            let ms = f64::from(tick * 10);
            live.begin(ms, |_| true);
            for (i, path) in [&a, &b].into_iter().enumerate() {
                match live.frame(i, path, ms, true, false) {
                    Ok(frame) => {
                        let index = usize::try_from((tick % 300) / 5).unwrap();
                        assert_eq!(frame.as_raw(), &reference[i][index]);
                        assert!(Arc::ptr_eq(
                            &frame,
                            &live.frame(i, path, ms, true, false).unwrap()
                        ));
                        seen[i] |= 1 << ((tick % 300) / 80);
                    }
                    Err(e) => assert_eq!(e.kind(), io::ErrorKind::WouldBlock),
                }
            }
            if seen.iter().all(|mask| mask.count_ones() >= 2) {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        for (ms, n) in [(2850., 57), (1300., 26), (10., 0)] {
            assert_eq!(
                live.frame(0, &a, ms, true, true).unwrap().as_raw(),
                &reference[0][n]
            );
        }
    }
}
