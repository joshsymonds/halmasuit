//! One offline worker per editor. No live context, query, or mutable editor
//! state crosses the thread boundary. Keep only the last successful run.
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use serde_json::{Value, json};

use super::{bench, project, scene::Scene};
use crate::studio_gl::Timing;

#[cfg(test)]
mod tests;
mod timer;

#[derive(Default)]
pub struct Jobs {
    current: Option<Running>,
    last: Option<Snapshot>,
}

struct Running {
    cancel: Arc<AtomicBool>,
    header: Value,
    handle: JoinHandle<io::Result<(Value, Option<Snapshot>)>>,
}

impl Jobs {
    pub(crate) fn start(&mut self, draft: &Value, status: &Value, cmd: &Value) -> io::Result<()> {
        if self.busy() {
            return Err(io::Error::other("Studio worker busy"));
        }
        let op = string(cmd, "op")?;
        let snapshot = match op {
            "compare" => None,
            "profile" | "sweep" | "capture" => Some(Snapshot::new(draft, status, cmd)?),
            _ => return Err(io::Error::other("unknown Studio job")),
        };
        let header = json!({"op":op,"revision":status["revision"],"frame":status["frame"],
            "ms":status["ms"],"layout":{"width":status["width"],"height":status["height"],
            "heads":status["heads"],"hz":status["hz"]}});
        let cmd = cmd.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let handle = thread::Builder::new()
            .name("studio-offline".into())
            .spawn(move || {
                check(&flag)?;
                let Some(mut snapshot) = snapshot else {
                    let diff = bench::compare(
                        Path::new(string(&cmd, "before")?),
                        Path::new(string(&cmd, "after")?),
                    )?;
                    check(&flag)?;
                    return Ok((diff, None));
                };
                snapshot.track_media()?;
                let mut offline = timer::Offline::new()?;
                if cmd["op"] == "capture" {
                    let path = Path::new(string(&cmd, "path")?);
                    snapshot.capture(&mut offline.scene, path, &flag)?;
                    return Ok((json!({"device":offline.device,"capture":path}), None));
                }
                let report = snapshot.measure(&mut offline, &flag)?;
                Ok((report, Some(snapshot)))
            })?;
        self.current = Some(Running {
            cancel,
            header,
            handle,
        });
        Ok(())
    }

    pub(crate) const fn busy(&self) -> bool {
        self.current.is_some()
    }

    pub(crate) fn cancel(&mut self) {
        if let Some(run) = &mut self.current {
            run.header["cancel_requested"] = json!(true);
            run.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn poll(&mut self) -> Option<Value> {
        if !self.current.as_ref()?.handle.is_finished() {
            return None;
        }
        let Running {
            handle, mut header, ..
        } = self.current.take()?;
        match handle
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("Studio worker panicked")))
        {
            Ok((fields, snapshot)) => {
                if snapshot.is_some() {
                    self.last = snapshot;
                }
                if let (Some(out), Value::Object(fields)) = (header.as_object_mut(), fields) {
                    out.extend(fields);
                }
            }
            Err(error) => {
                header["error"] = json!(error.to_string());
                header["cancelled"] = json!(error.kind() == io::ErrorKind::Interrupted);
            }
        }
        Some(header)
    }

    pub(crate) fn replay(&self, point: usize, index: usize) -> io::Result<(Value, Value)> {
        self.last
            .as_ref()
            .ok_or_else(|| io::Error::other("no completed profile"))?
            .replay(point, index)
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn check(flag: &AtomicBool) -> io::Result<()> {
    if flag.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Studio job cancelled",
        ));
    }
    Ok(())
}

fn string<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| io::Error::other(format!("expected {key}")))
}

fn range(cmd: &Value) -> io::Result<Vec<Value>> {
    let invalid = || {
        io::Error::other(
            "expected ascending numeric sweep with positive step and at most 101 points",
        )
    };
    let number = |key: &str| {
        cmd[key]
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(invalid)
    };
    let (lo, hi, step) = (number("min")?, number("max")?, number("step")?);
    if lo > hi || step <= 0. {
        return Err(invalid());
    }
    let mut values = Vec::new();
    for i in 0..=101 {
        let n = f64::from(i).mul_add(step, lo);
        if n > hi && n - hi > step * 1e-9 {
            break;
        }
        if i == 101 {
            return Err(invalid());
        }
        // Preserve integral JSON values for discrete controls.
        values.push(
            n.min(hi)
                .to_string()
                .parse::<Value>()
                .map_err(io::Error::other)?,
        );
        if n >= hi {
            break;
        }
    }
    Ok(values)
}

// Keep original project paths usable for editing and saving. Reject stale
// captures and replay if any selected external media changes on disk.
#[derive(PartialEq, Eq)]
struct MediaStamp {
    device: u64,
    inode: u64,
    changed: (i64, i64),
}

fn stamp(path: &str) -> io::Result<MediaStamp> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).map_err(|e| io::Error::other(format!("{path}: {e}")))?;
    Ok(MediaStamp {
        device: m.dev(),
        inode: m.ino(),
        changed: (m.ctime(), m.ctime_nsec()),
    })
}

struct Snapshot {
    media: std::collections::BTreeMap<String, MediaStamp>,
    draft: Value,
    state: Value,
    layout: [u32; 3],
    hz: u16,
    start: f64,
    frames: u16,
    warmup: u16,
    key: Option<String>,
    values: Vec<Value>,
}

impl Snapshot {
    fn new(draft: &Value, status: &Value, cmd: &Value) -> io::Result<Self> {
        let dimension = |name: &str| {
            status[name]
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .filter(|v| *v > 0)
                .ok_or_else(|| io::Error::other(format!("invalid {name}")))
        };
        let count = |name: &str, default: u16, min: u16| {
            cmd.get(name).map_or(Ok(default), |v| {
                v.as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|n| *n >= min)
                    .ok_or_else(|| io::Error::other(format!("invalid {name}")))
            })
        };
        let (key, values) = if cmd["op"] == "sweep" {
            (Some(string(cmd, "key")?.to_owned()), range(cmd)?)
        } else {
            (None, vec![Value::Null])
        };
        // Do not retain previous reports, duplicated source or editor history.
        let mut state = json!({});
        for key in [
            "revision", "frame", "active", "width", "height", "heads", "hz", "ms",
        ] {
            state[key] = status[key].clone();
        }
        Ok(Self {
            draft: draft.clone(),
            media: std::collections::BTreeMap::new(),
            state,
            key,
            values,
            layout: [
                dimension("width")?,
                dimension("height")?,
                dimension("heads")?,
            ],
            hz: u16::try_from(dimension("hz")?).map_err(io::Error::other)?,
            start: status["ms"]
                .as_f64()
                .filter(|n| (0.0..=24000.).contains(n))
                .ok_or_else(|| io::Error::other("invalid storyboard time"))?,
            frames: count("frames", 120, 1)?,
            warmup: count("warmup", 8, 0)?,
        })
    }

    fn track_media(&mut self) -> io::Result<()> {
        for phase in self.draft["phases"].as_array().into_iter().flatten() {
            if matches!(phase["type"].as_str(), Some("image" | "video")) {
                let asset = &self.draft["assets"][string(phase, "source")?];
                let path = string(asset, "path")?;
                self.media.insert(path.to_owned(), stamp(path)?);
            }
        }
        Ok(())
    }

    fn verify_media(&self) -> io::Result<()> {
        for (path, original) in &self.media {
            if stamp(path)? != *original {
                return Err(io::Error::other(format!(
                    "media changed since snapshot: {path}"
                )));
            }
        }
        Ok(())
    }

    fn ms(&self, index: u16) -> f64 {
        (self.start + 1000. * f64::from(index) / f64::from(self.hz)).min(24000.)
    }

    fn point(&self, point: usize) -> io::Result<Value> {
        let value = self
            .values
            .get(point)
            .ok_or_else(|| io::Error::other("invalid sweep point"))?;
        let mut draft = self.draft.clone();
        if let Some(key) = &self.key {
            project::edit(
                &mut draft,
                string(&self.state, "active")?,
                &json!({"op":"set","key":key,"value":value}),
            )?;
        }
        Ok(draft)
    }

    fn replay(&self, point: usize, index: usize) -> io::Result<(Value, Value)> {
        let index = u16::try_from(index)
            .ok()
            .filter(|&i| i < self.frames)
            .ok_or_else(|| io::Error::other("invalid sample index"))?;
        self.verify_media()?;
        let mut state = self.state.clone();
        state["ms"] = json!(self.ms(index));
        Ok((self.point(point)?, state))
    }

    fn capture(&self, scene: &mut Scene, path: &Path, flag: &AtomicBool) -> io::Result<()> {
        check(flag)?;
        scene.draw(&self.draft, self.start, self.layout, true)?;
        check(flag)?;
        let temp = tempfile::Builder::new()
            .suffix(".png")
            .tempfile_in(path.parent().unwrap_or_else(|| Path::new(".")))?;
        scene.capture(temp.path())?;
        self.verify_media()?;
        check(flag)?;
        temp.persist(path).map_err(|e| e.error)?;
        Ok(())
    }

    fn measure(&self, offline: &mut timer::Offline, flag: &AtomicBool) -> io::Result<Value> {
        let mut points = Vec::new();
        for (point, value) in self.values.iter().enumerate() {
            check(flag)?;
            let draft = self.point(point)?;
            let mut samples = Samples::default();
            for (warmup, count) in [(true, self.warmup), (false, self.frames)] {
                for i in 0..count {
                    check(flag)?;
                    let timing = offline.sample(&draft, self.ms(i % self.frames), self.layout)?;
                    if !warmup {
                        samples.push(i, &timing);
                    }
                }
            }
            let mut result = samples.report(self.hz);
            result["value"] = value.clone();
            points.push(result);
        }
        self.verify_media()?;
        check(flag)?;
        Ok(
            json!({"source":"synchronized offscreen exact scene draw","device":offline.device,
            "frames":self.frames,"warmup":self.warmup,"points":points,"key":self.key,
            "active":self.state["active"],"nativeTurns":self.draft["nativeTurns"].as_bool().unwrap_or(true)}),
        )
    }
}

#[derive(Default)]
struct Samples {
    submit: Vec<(u16, u128)>,
    wall: Vec<(u16, u128)>,
    gpu: Vec<(u16, u128)>,
    disjoint: u16,
}

impl Samples {
    fn push(&mut self, i: u16, timing: &Timing) {
        self.submit.push((i, timing.submit_ns));
        self.wall.push((i, timing.wall_ns));
        if let Some(ns) = timing.gl_elapsed_ns {
            self.gpu.push((i, u128::from(ns)));
        }
        self.disjoint += u16::from(timing.disjoint);
    }
    fn report(self, hz: u16) -> Value {
        json!({"submit":bench::stats(self.submit,hz),"wall":bench::stats(self.wall,hz),
            "gpu":bench::stats(self.gpu,hz),"disjoint":self.disjoint})
    }
}
