//! Studio-local, timestamped video playback.

use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Weak, mpsc},
    thread,
    time::{Duration, Instant},
};

use image::RgbaImage;

const BATCH_BYTES: usize = 32 * 1024 * 1024;

type Frame = Arc<RgbaImage>;

/// One instance per immutable set of video sources.
#[derive(Default)]
pub struct Media {
    // A paused redraw retries from layer one. Each uninterrupted run
    // needs its own pending seek and batches, even for the same file.
    clips: [Option<Clip>; super::PHASES.len()],
}

impl Media {
    /// Sample clip time in milliseconds, keyed by the first cue of the run.
    /// Live callers retry on `WouldBlock`. Exact callers wait for decoding.
    pub fn frame(
        &mut self,
        origin: usize,
        path: &Path,
        ms: f64,
        repeat: bool,
        exact: bool,
    ) -> io::Result<Frame> {
        if !(ms * 1000.).is_finite() || ms < 0. {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let slot = &mut self.clips[origin];
        let clip = match slot {
            Some(clip) => clip,
            None => slot.insert(Clip::new(path)?),
        };
        if clip.path != path {
            clip.reset(path);
        }
        clip.frame(ms, repeat, exact)
    }
}

struct Clip {
    path: PathBuf,
    index: Option<Arc<Index>>,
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
                        None => Index::probe(&job.path, &job.lifetime)
                            .map(Arc::new)
                            .map(Output::Index),
                    };
                    let _ = job.reply.send(result);
                }
            })?;
        Ok(Self {
            path: path.to_owned(),
            index: None,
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
        self.reverse = false;
        self.index = None;
        self.batches.clear();
        self.previous = 0;
        // Disconnect even if the same path subsequently returns.
        self.pending = None;
    }

    fn request(&mut self, start: usize, exact: bool) -> io::Result<()> {
        if self.pending.is_none() {
            let (reply, rx) = mpsc::channel();
            let job = Job {
                path: self.path.clone(),
                lifetime: Arc::downgrade(&self.lifetime),
                decode: self.index.clone().map(|index| (index, start)),
                reply,
            };
            if exact {
                self.worker
                    .send(job)
                    .map_err(|_| io::ErrorKind::BrokenPipe)?;
            } else {
                self.worker.try_send(job).map_err(|err| match err {
                    mpsc::TrySendError::Full(_) => io::ErrorKind::WouldBlock,
                    mpsc::TrySendError::Disconnected(_) => io::ErrorKind::BrokenPipe,
                })?;
            }
            self.pending = Some(rx);
        }
        Ok(())
    }

    fn receive(&mut self, exact: bool) -> io::Result<()> {
        let rx = self.pending.as_ref().unwrap();
        let result = if exact {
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

    fn frame(&mut self, ms: f64, repeat: bool, exact: bool) -> io::Result<Frame> {
        loop {
            if let Some(index) = &self.index {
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
                    if !exact
                        && let Some(n) = next
                        && !self.batches.iter().any(|b| b.start == n)
                    {
                        let _ = self.request(n, false);
                    }
                    return Ok(frame);
                }
                self.request(start, exact)?;
            } else {
                self.request(0, exact)?;
            }
            // A completed seek may be obsolete. Always resolve the caller's
            // timestamp against the cache again before returning any pixels.
            self.receive(exact)?;
        }
    }
}

struct Index {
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
    fn probe(path: &Path, lifetime: &Weak<()>) -> io::Result<Self> {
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
                "frame=best_effort_timestamp_time,duration_time:stream=width,height,duration",
                "-of",
                "compact=p=1:nk=1",
                "-i",
            ])
            .arg(path.canonicalize()?);
        let data = run(&mut probe, 8 * 1024 * 1024, lifetime)?;
        let mut times = Vec::new();
        let mut size = None;
        let mut last_duration = None;
        let mut duration = None;
        for line in std::str::from_utf8(&data).map_err(|_| invalid())?.lines() {
            let mut fields = line.split('|');
            match fields.next() {
                Some("frame") => {
                    times.push(
                        fields
                            .next()
                            .and_then(|s| s.parse::<f64>().ok())
                            .ok_or_else(invalid)?,
                    );
                    last_duration = fields.next().and_then(|s| s.parse::<f64>().ok());
                }
                Some("stream") => {
                    let mut dimension = || {
                        fields
                            .next()
                            .and_then(|s| s.parse::<u32>().ok())
                            .ok_or_else(invalid)
                    };
                    size = Some((dimension()?, dimension()?));
                    duration = fields.next().and_then(|s| s.parse::<f64>().ok());
                }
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
        Ok(Self {
            width,
            height,
            bytes,
            batch: (BATCH_BYTES / bytes).min(16),
            times,
            origin: (first * 1e6).round(),
            duration,
        })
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
            .arg(path.canonicalize()?)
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
        let data = run(&mut ffmpeg, count * self.bytes, lifetime)?;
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

// Drain concurrently so a full pipe cannot defeat the deadline. Closing the
// pipe at limit + 1 also bounds malformed probe output.
fn run(command: &mut Command, limit: usize, lifetime: &Weak<()>) -> io::Result<Vec<u8>> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    thread::scope(|scope| {
        let reader = scope.spawn(move || {
            let mut data = Vec::new();
            stdout
                .take(u64::try_from(limit).unwrap() + 1)
                .read_to_end(&mut data)?;
            Ok::<_, io::Error>(data)
        });
        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(Some(status)) => {
                    return Err(io::Error::other(format!(
                        "video command exited with {status}"
                    )));
                }
                Ok(None)
                    if lifetime.strong_count() != 0
                        && start.elapsed() < Duration::from_secs(15) =>
                {
                    thread::sleep(Duration::from_millis(2));
                }
                other => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(other
                        .err()
                        .unwrap_or_else(|| io::ErrorKind::TimedOut.into()));
                }
            }
        }
        let data = reader.join().unwrap()?;
        if data.len() > limit {
            return Err(invalid());
        }
        Ok(data)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(dir: &Path, name: &str, source: &str) -> PathBuf {
        let path = dir.join(name);
        assert!(
            Command::new("ffmpeg")
                .args(["-v", "error", "-f", "lavfi", "-i", source, "-c:v", "ffv1"])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        path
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
        let clip = fixture(
            dir.path(),
            "reference.mkv",
            "testsrc=size=32x24:rate=10:duration=21",
        );
        let expected = sequential(&clip, 32, 210);
        let paths = super::super::PHASES.map(|name| {
            let path = dir.path().join(format!("{name}.mkv"));
            std::fs::copy(&clip, &path).unwrap();
            path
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
            let layers: Vec<_> = paths[..count]
                .iter()
                .zip([0, 3000, 5000, 8000, 13000, 16000, 19500])
                .map(|(path, start)| {
                    let time = ms - start;
                    let path = if shared { &clip } else { path };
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
                break;
            }
        }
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
