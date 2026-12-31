//! One offline worker per editor. No live context, query, or mutable editor
//! state crosses the thread boundary. Keep only the last successful run.
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};

use serde_json::{Value, json};

use super::{
    bench, export, isolation, journey, project,
    scene::{self, Scene},
    story::history::History,
};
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
    preparing: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    // Null once the owning project closes. Keep the handle until poll joins it.
    header: Value,
    handle: JoinHandle<io::Result<(Value, Option<Snapshot>)>>,
}

impl Jobs {
    #[cfg(test)]
    pub(crate) fn start(&mut self, draft: &Value, status: &Value, cmd: &Value) -> io::Result<()> {
        self.start_with_inputs(draft, status, cmd, &mut Inputs::default())
    }

    pub(crate) fn start_with_inputs(
        &mut self,
        draft: &Value,
        status: &Value,
        cmd: &Value,
        inputs: &mut Inputs,
    ) -> io::Result<()> {
        if self.busy() {
            return Err(io::Error::other("Studio worker busy"));
        }
        let op = string(cmd, "op")?;
        let exporting = if op == "export" {
            Some((draft.clone(), Inputs::for_export(draft, inputs)?))
        } else {
            None
        };
        let snapshot = match op {
            "compare" | "export" => None,
            "profile" | "sweep" | "capture" => {
                Some(Snapshot::with_inputs(draft, status, cmd, inputs)?)
            }
            _ => return Err(io::Error::other("unknown Studio job")),
        };
        let mut header = json!({"op":op,"revision":status["revision"],"frame":status["frame"],
            "ms":status["ms"],"layout":{"width":status["width"],"height":status["height"],
            "heads":status["heads"],"hz":status["hz"]}});
        if let Some(run) = &snapshot {
            header["scenario"] = run.state["scenario"].clone();
            header["end_ms"] = run.state["end_ms"].clone();
        }
        let cmd = cmd.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let preparing = Arc::new(AtomicBool::new(op != "compare"));
        let pending = preparing.clone();
        let handle = thread::Builder::new()
            .name("studio-offline".into())
            .spawn(move || {
                check(&flag)?;
                if let Some((draft, inputs)) = exporting {
                    let path = Path::new(string(&cmd, "path")?);
                    inputs.freeze(&flag)?;
                    pending.store(false, Ordering::Release);
                    if draft["phases"][0]["type"] == "shader" {
                        let _lease = isolation::live()?
                            .ok_or_else(|| io::Error::other("profiling in progress"))?;
                        scene::validate_shader(&draft)?;
                    }
                    return Ok((export::write_pinned(&draft, path, &flag, &inputs)?, None));
                }
                let Some(mut snapshot) = snapshot else {
                    let diff = bench::compare(
                        Path::new(string(&cmd, "before")?),
                        Path::new(string(&cmd, "after")?),
                    )?;
                    check(&flag)?;
                    return Ok((diff, None));
                };
                snapshot.track_media(&flag)?;
                pending.store(false, Ordering::Release);
                let _lease = if cmd["op"] == "capture" {
                    isolation::capture()?
                } else {
                    isolation::profile(&flag)?
                };
                check(&flag)?;
                let mut offline = timer::Offline::new()?;
                offline.scene.bind_inputs(snapshot.media.clone());
                offline.scene.poll_exact();
                if cmd["op"] == "capture" {
                    let path = Path::new(string(&cmd, "path")?);
                    if let Err(error) = snapshot.capture(&mut offline.scene, path, &flag) {
                        offline.drain_failed_capture()?;
                        return Err(error);
                    }
                    return Ok((json!({"device":offline.device,"capture":path}), None));
                }
                let report = snapshot.measure(&mut offline, &flag)?;
                Ok((report, Some(snapshot)))
            })?;
        self.current = Some(Running {
            preparing,
            cancel,
            header,
            handle,
        });
        Ok(())
    }

    pub(crate) const fn busy(&self) -> bool {
        self.current.is_some()
    }

    pub(super) fn preparing(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|run| run.preparing.load(Ordering::Acquire) && !run.handle.is_finished())
    }

    pub(crate) fn blocks_scene(&self) -> bool {
        self.current.as_ref().is_some_and(|run| {
            matches!(
                run.header["op"].as_str(),
                Some("capture" | "profile" | "sweep")
            )
        })
    }

    pub(crate) fn cancel(&mut self) {
        if let Some(run) = &mut self.current {
            if !run.header.is_null() {
                run.header["cancel_requested"] = json!(true);
            }
            run.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn reset(&mut self) {
        self.last = None;
        if let Some(run) = &mut self.current {
            run.header = Value::Null;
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
        let result = handle
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("Studio worker panicked")));
        if header.is_null() {
            return None;
        }
        match result {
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

    pub(crate) fn replay(&self, point: usize, index: usize) -> io::Result<(Value, Value, Inputs)> {
        let snapshot = self
            .last
            .as_ref()
            .ok_or_else(|| io::Error::other("no completed profile"))?;
        let (draft, state) = snapshot.replay(point, index)?;
        let selected = snapshot.selected(u16::try_from(index).map_err(io::Error::other)?)?;
        Ok((draft, state, selected))
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        self.reset();
    }
}

pub(super) fn check(flag: &AtomicBool) -> io::Result<()> {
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

fn range(manifest: &super::Manifest, key: &str, cmd: &Value) -> io::Result<Vec<Value>> {
    let token = |value: &Value| match value {
        Value::Number(n) => Ok(n.to_string()),
        Value::String(s) => Ok(s.clone()),
        _ => Err(io::Error::other(
            "expected a numeric sweep value with optional unit",
        )),
    };
    bench::expand_sweep(
        manifest,
        key,
        &token(&cmd["min"])?,
        &token(&cmd["max"])?,
        cmd.get("step").map(token).transpose()?.as_deref(),
    )
}

// Use the same open file for every decoder and every check. In particular,
// a symlink can change targets twice while a decoder is reading.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct MediaStamp {
    device: u64,
    inode: u64,
    changed: (i64, i64),
}

impl MediaStamp {
    fn from_metadata(m: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: m.dev(),
            inode: m.ino(),
            changed: (m.ctime(), m.ctime_nsec()),
        }
    }
}

fn stamp(path: &str) -> io::Result<MediaStamp> {
    std::fs::metadata(path)
        .map(|m| MediaStamp::from_metadata(&m))
        .map_err(|e| io::Error::other(format!("{path}: {e}")))
}

#[derive(Clone)]
struct Input {
    file: Arc<std::fs::File>,
    frozen: Arc<Frozen>,
    original: MediaStamp,
}

// The preview and a job can both need the same file while it is loading.
// Only workers acquire the writer lock. Readers only see a completed copy.
#[derive(Default)]
struct Frozen {
    writer: Mutex<()>,
    bytes: OnceLock<std::fs::File>,
}

impl Input {
    fn open(path: &str) -> io::Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .map_err(|e| io::Error::other(format!("{path}: {e}")))?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::other(format!("expected a file: {path}")));
        }
        Ok(Self {
            file: Arc::new(file),
            frozen: Arc::default(),
            original: MediaStamp::from_metadata(&metadata),
        })
    }

    fn descriptor(file: &std::fs::File) -> std::path::PathBuf {
        use std::os::fd::AsRawFd;
        let fd = file.as_raw_fd();
        // FFmpeg is a separate process, so /proc/self would name the child.
        format!("/proc/{}/fd/{fd}", std::process::id()).into()
    }

    fn ready(&self) -> Option<std::path::PathBuf> {
        self.frozen.bytes.get().map(Self::descriptor)
    }

    fn freeze(&self, path: &str, cancel: &AtomicBool) -> io::Result<()> {
        while self.frozen.bytes.get().is_none() {
            check(cancel)?;
            let _writer = match self.frozen.writer.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::WouldBlock) => {
                    thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                Err(std::sync::TryLockError::Poisoned(_)) => {
                    return Err(io::Error::other("input preparation panicked"));
                }
            };
            if self.frozen.bytes.get().is_some() {
                break;
            }
            self.verify(path)?;
            let copy = tempfile::tempfile()?;
            let source = std::fs::File::open(Self::descriptor(&self.file))?;
            export::copy_chunks(source, &copy, cancel)?;
            self.verify(path)?;
            check(cancel)?;
            self.frozen.bytes.set(copy).expect("single input writer");
        }
        Ok(())
    }

    fn verify(&self, path: &str) -> io::Result<()> {
        if stamp(path)? != self.original
            || MediaStamp::from_metadata(&self.file.metadata()?) != self.original
        {
            return Err(io::Error::other(format!(
                "media changed since snapshot: {path}"
            )));
        }
        Ok(())
    }
}

// At most one live copy in flight per scene. Dropping a generation
// cancels its loader. A late completion can only fill the old cell.
struct Loading {
    path: String,
    cancel: Arc<AtomicBool>,
    handle: JoinHandle<io::Result<()>>,
}

#[derive(Default)]
pub(super) struct Inputs {
    files: std::collections::BTreeMap<String, Input>,
    loading: Option<Loading>,
    live: bool,
}

impl Drop for Inputs {
    fn drop(&mut self) {
        if let Some(loading) = &self.loading {
            loading.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl Clone for Inputs {
    fn clone(&self) -> Self {
        Self {
            files: self.files.clone(),
            loading: None,
            live: false,
        }
    }
}

impl Inputs {
    pub(super) fn for_export(draft: &Value, cache: &mut Self) -> io::Result<Self> {
        let mut inputs = Self::default();
        let assets = &draft["assets"];
        for phase in draft["phases"].as_array().into_iter().flatten() {
            if !matches!(phase["type"].as_str(), Some("image" | "video")) {
                continue;
            }
            let id = string(phase, "source")?;
            let fallback = (phase["type"] == "video")
                .then(|| assets[id]["fallback"].as_str())
                .flatten();
            for key in std::iter::once(id).chain(fallback) {
                let path = string(&assets[key], "path")?;
                inputs
                    .files
                    .insert(path.to_owned(), cache.reserve(path)?.clone());
            }
        }
        Ok(inputs)
    }

    pub(super) fn freeze(&self, cancel: &AtomicBool) -> io::Result<()> {
        self.verify()?;
        for (path, input) in &self.files {
            input.freeze(path, cancel)?;
        }
        self.verify()
    }

    pub(super) fn reader(&self, path: &Path) -> io::Result<std::fs::File> {
        let frozen = path
            .to_str()
            .and_then(|key| self.files.get(key))
            .and_then(Input::ready)
            .ok_or_else(|| io::Error::other("media unavailable at dispatch"))?;
        std::fs::File::open(frozen)
    }

    fn reserve(&mut self, key: &str) -> io::Result<&Input> {
        if !self.files.contains_key(key) {
            self.files.insert(key.to_owned(), Input::open(key)?);
        }
        Ok(&self.files[key])
    }

    // Called before live drawing. Never read file contents or wait for
    // the loader here. WouldBlock retries the same presentation time.
    fn prepare_live(&mut self, key: &str) -> io::Result<()> {
        if self.reserve(key)?.frozen.bytes.get().is_some() {
            return Ok(());
        }
        if let Some(loading) = &self.loading {
            if !loading.handle.is_finished() {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let loading = self.loading.take().unwrap();
            let result = loading
                .handle
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("input loader panicked")));
            if loading.path == key {
                return result;
            }
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let input = self.files[key].clone();
        let name = key.to_owned();
        let handle = thread::Builder::new()
            .name("studio-input".into())
            .spawn(move || input.freeze(&name, &flag))?;
        self.loading = Some(Loading {
            path: key.to_owned(),
            cancel,
            handle,
        });
        Err(io::ErrorKind::WouldBlock.into())
    }

    pub(super) const fn use_live_loader(&mut self) {
        self.live = true;
    }

    pub(super) fn pin(&mut self, path: &Path) -> io::Result<std::path::PathBuf> {
        let key = path
            .to_str()
            .ok_or_else(|| io::Error::other("non UTF-8 asset path"))?;
        if self.live {
            self.prepare_live(key)?;
        } else {
            // File-mode tools can prepare synchronously. Offline jobs
            // already hold the completed copies at dispatch.
            self.reserve(key)?.freeze(key, &AtomicBool::new(false))?;
        }
        Ok(self.files[key].ready().expect("prepared input"))
    }

    pub(super) fn verify(&self) -> io::Result<()> {
        for (path, input) in &self.files {
            input.verify(path)?;
        }
        Ok(())
    }

    fn subset(&self, paths: &std::collections::BTreeSet<String>) -> io::Result<Self> {
        let mut used = Self::default();
        for path in paths {
            let input = self
                .files
                .get(path)
                .ok_or_else(|| io::Error::other(format!("unavailable at dispatch: {path}")))?;
            input.verify(path)?;
            used.files.insert(path.clone(), input.clone());
        }
        Ok(used)
    }
}

struct Snapshot {
    // Parse on the worker, outside the timer. Sweep edits change controls only.
    history: std::cell::OnceCell<History>,
    media: Inputs,
    draft: Value,
    state: Value,
    layout: [u32; 3],
    hz: u16,
    start: f64,
    limit: f64,
    frames: u16,
    warmup: u16,
    key: Option<String>,
    phase: Option<String>,
    values: Vec<Value>,
}

impl Snapshot {
    #[cfg(test)]
    fn new(draft: &Value, status: &Value, cmd: &Value) -> io::Result<Self> {
        Self::with_inputs(draft, status, cmd, &mut Inputs::default())
    }

    fn with_inputs(
        draft: &Value,
        status: &Value,
        cmd: &Value,
        displayed: &mut Inputs,
    ) -> io::Result<Self> {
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
        let frames = count("frames", 120, 1)?;
        let (key, phase, values) = if cmd["op"] == "sweep" {
            let key = string(cmd, "key")?;
            let manifest =
                serde_json::from_value(project::describe(draft, string(status, "asset_id")?)?)?;
            let values = range(&manifest, key, cmd)?;
            let phase = cmd.get("phase").map(|_| string(cmd, "phase")).transpose()?;
            if let Some(name) = phase {
                super::check_phase(name)?;
                if !manifest.control(key)?.animatable {
                    return Err(io::Error::other(
                        "sweep requires an animatable phase control",
                    ));
                }
            }
            (Some(key.to_owned()), phase.map(str::to_owned), values)
        } else {
            (None, None, vec![Value::Null])
        };
        // Do not retain previous reports, duplicated source or editor history.
        let mut state = json!({});
        for key in [
            "revision", "frame", "active", "width", "height", "heads", "hz", "ms", "scenario",
            "end_ms",
        ] {
            state[key] = status[key].clone();
        }
        // The native end marks a playback boundary. A job can start or
        // continue in the last visit for an arbitrary dwell.
        let limit = if draft.get("journeys").is_some() {
            f64::MAX
        } else {
            super::story::DEFAULT.start(super::PHASES.len())
        };
        // Reserve descriptors at request time. The preparation phase
        // only copies layers that contribute to the requested frames.
        for index in 0..super::PHASES.len() {
            for path in scene::input_paths(draft, index) {
                if let Some(key) = path.to_str() {
                    let _ = displayed.reserve(key);
                }
            }
        }
        Ok(Self {
            history: std::cell::OnceCell::new(),
            draft: draft.clone(),
            media: displayed.clone(),
            state,
            key,
            phase,
            values,
            layout: [
                dimension("width")?,
                dimension("height")?,
                dimension("heads")?,
            ],
            hz: u16::try_from(dimension("hz")?).map_err(io::Error::other)?,
            limit,
            start: status["ms"]
                .as_f64()
                .filter(|n| (0.0..=limit).contains(n))
                .ok_or_else(|| io::Error::other("invalid storyboard time"))?,
            frames: if cmd["op"] == "capture" { 1 } else { frames },
            warmup: count("warmup", 8, 0)?,
        })
    }

    fn history(&self) -> io::Result<&History> {
        if let Some(history) = self.history.get() {
            return Ok(history);
        }
        let history = journey::history(&self.draft)?;
        Ok(self.history.get_or_init(|| history))
    }

    fn paths(
        &self,
        indices: impl Iterator<Item = u16>,
        cancel: &AtomicBool,
    ) -> io::Result<std::collections::BTreeSet<String>> {
        check(cancel)?;
        let history = self.history()?;
        if (0..super::PHASES.len()).all(|i| scene::input_paths(&self.draft, i).is_empty()) {
            return Ok(std::collections::BTreeSet::new());
        }
        let [width, _, heads] = self.layout;
        let canvas = width
            .checked_mul(heads)
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| io::Error::other("invalid canvas width"))?;
        let mut used = std::collections::BTreeSet::new();
        for i in indices {
            check(cancel)?;
            used.extend(scene::contributing(
                &self.draft,
                self.ms(i),
                canvas,
                history,
            )?);
        }
        check(cancel)?;
        used.into_iter()
            .flat_map(|i| scene::input_paths(&self.draft, i))
            .map(|p| {
                p.into_os_string()
                    .into_string()
                    .map_err(|_| io::Error::other("expected UTF-8 path"))
            })
            .collect()
    }

    fn selected(&self, index: u16) -> io::Result<Inputs> {
        self.media
            .subset(&self.paths(std::iter::once(index), &AtomicBool::new(false))?)
    }

    fn track_media(&mut self, cancel: &AtomicBool) -> io::Result<()> {
        self.media = self.media.subset(&self.paths(0..self.frames, cancel)?)?;
        self.media.freeze(cancel)
    }

    fn verify_media(&self) -> io::Result<()> {
        self.media.verify()
    }

    fn ms(&self, index: u16) -> f64 {
        (self.start + 1000. * f64::from(index) / f64::from(self.hz)).min(self.limit)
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
                &json!({"op":"set","key":key,"value":value,"phase":self.phase}),
            )?;
        }
        Ok(draft)
    }

    fn replay(&self, point: usize, index: usize) -> io::Result<(Value, Value)> {
        let index = u16::try_from(index)
            .ok()
            .filter(|&i| i < self.frames)
            .ok_or_else(|| io::Error::other("invalid sample index"))?;
        self.selected(index)?;
        let mut state = self.state.clone();
        state["ms"] = json!(self.ms(index));
        Ok((self.point(point)?, state))
    }

    fn capture(&self, scene: &mut Scene, path: &Path, flag: &AtomicBool) -> io::Result<()> {
        check(flag)?;
        let history = self.history()?;
        scene.wait_for_video(&self.draft, self.start, self.layout, flag, history)?;
        scene.render(&self.draft, self.start, self.layout, true, history)?;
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
        let history = self.history()?;
        let mut points = Vec::new();
        for (point, value) in self.values.iter().enumerate() {
            check(flag)?;
            let draft = self.point(point)?;
            let mut samples = Samples::default();
            for (warmup, count) in [(true, self.warmup), (false, self.frames)] {
                for i in 0..count {
                    check(flag)?;
                    let ms = self.ms(i % self.frames);
                    offline
                        .scene
                        .wait_for_video(&draft, ms, self.layout, flag, history)?;
                    let _sample = isolation::sample(flag)?;
                    check(flag)?;
                    let timing = offline.sample(&draft, ms, self.layout, history)?;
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
            "frames":self.frames,"warmup":self.warmup,"points":points,"key":self.key,"phase":self.phase,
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

#[cfg(test)]
mod scope_tests {
    use super::*;

    fn snapshot(draft: &Value, ms: u32, cmd: &Value) -> io::Result<Snapshot> {
        Snapshot::new(
            draft,
            &json!({"ms":ms,"width":640,"height":360,"heads":1,"hz":100}),
            cmd,
        )
    }

    #[test]
    fn reset_discards_previous_and_late_profiles_without_detaching() -> io::Result<()> {
        let profile = || snapshot(&json!({}), 0, &json!({"op":"profile"}));
        let late = profile()?;
        let cancel = Arc::new(AtomicBool::new(false));
        let (send, recv) = std::sync::mpsc::channel();
        let mut jobs = Jobs {
            last: Some(profile()?),
            current: Some(Running {
                preparing: Arc::default(),
                header: json!({}),
                cancel: cancel.clone(),
                handle: thread::spawn(move || {
                    recv.recv().map_err(io::Error::other)?;
                    Ok((json!({}), Some(late)))
                }),
            }),
        };
        jobs.reset();
        assert!(cancel.load(Ordering::Relaxed));
        assert!(jobs.replay(0, 0).is_err());
        assert!(
            jobs.start(&Value::Null, &Value::Null, &json!({"op":"compare"}))
                .is_err()
        );
        jobs.cancel();
        send.send(()).map_err(io::Error::other)?;
        let start = std::time::Instant::now();
        while jobs.busy() {
            assert!(jobs.poll().is_none());
            assert!(start.elapsed() < std::time::Duration::from_secs(5));
            thread::yield_now();
        }
        assert!(jobs.replay(0, 0).is_err());
        Ok(())
    }

    #[test]
    fn capture_and_profile_track_only_sampled_layers() -> io::Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let draft = json!({"phases":[{"type":"image","source":"missing"},
            {"type":"solid","effect":"cut"},{"type":"video","source":"clip","effect":"crossfade"},
            {"type":"image","source":"missing","effect":"cut"}],
            "assets":{"missing":{"path":"missing.png"},"clip":{"path":file.path()}}});
        let mut capture = snapshot(&draft, 5000, &json!({"op":"capture"}))?;
        capture.track_media(&AtomicBool::new(false))?;
        assert!(capture.media.files.is_empty());
        let mut boot = snapshot(
            &json!({"phases":[{"type":"shader","source":"hexrain"},
                {"type":"hold"},{"type":"hold"},{"type":"hold"},{"type":"hold"},{"type":"hold"},
                {"type":"image","source":"missing"}]}),
            1000,
            &json!({"op":"profile","frames":1,"warmup":0}),
        )?;
        let dependencies = boot.paths(0..1, &AtomicBool::new(false))?;
        assert!(dependencies.iter().any(|path| path.ends_with("scene.json")));
        assert!(!dependencies.contains("missing.png"));
        // Keep the replay fixture independent of the installed Hexrain bundle.
        boot.draft["phases"][0]["source"] = json!("embedded");
        boot.draft["assets"]["embedded"]["text"] = json!("source");
        boot.track_media(&AtomicBool::new(false))?;
        boot.replay(0, 0)?;
        let mut run = snapshot(
            &draft,
            5000,
            &json!({"op":"profile","frames":2,"warmup":400}),
        )?;
        run.track_media(&AtomicBool::new(false))?;
        run.replay(0, 1)?;
        std::fs::remove_file(file.path())?;
        run.replay(0, 0)?;
        assert!(run.replay(0, 1).is_err());
        Ok(())
    }
}
