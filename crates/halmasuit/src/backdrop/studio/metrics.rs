//! Live scene measurements. Keep one instance per renderer/context. Only
//! bracket monitored draws, including the end call on draw failure.
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::{Duration, Instant};
use std::{fs, io, thread};

use serde_json::{Value, json};
use smithay::backend::renderer::gles::{GlesRenderer, ffi};

type Unavailable = &'static str;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Frame {
    attempt: u64,
    layout: [u16; 4],
}

impl Frame {
    fn layout_json(self) -> Value {
        let [width, height, heads, hz] = self.layout;
        json!({"width": width, "height": height, "heads": heads, "hz": hz})
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Outcome {
    revision: u64,
    success: bool,
}

pub struct Metrics {
    render_node: Option<PathBuf>,
    software: Option<bool>,
    outcome: Option<Outcome>,
    renderer: String,
    previous: Option<(Frame, Instant)>,
    cadence_ns: Option<u128>,
    submit_ns: Option<u128>,
    gpu: Timer,
    load: Load,
}

fn cadence(previous: Option<(u64, Instant)>, frame: u64, now: Instant) -> Option<u128> {
    let (last, started) = previous?;
    (last.checked_add(1) == Some(frame)).then(|| now.duration_since(started).as_nanos())
}

impl Metrics {
    pub fn new(renderer: &mut GlesRenderer) -> io::Result<Self> {
        let (info, bits) = crate::studio_gl::identity(renderer)?;
        let name = info["renderer"].as_str().unwrap_or_default();
        let software = info["software"].as_bool();
        let render_node = info["render_node"].as_str().map(PathBuf::from);
        let hardware = match software {
            Some(false) => Ok(()),
            Some(true) => Err("software renderer"),
            None => Err("EGL device unknown"),
        };
        let timer = hardware.and_then(|()| {
            if (1..=64).contains(&bits) {
                Ok(bits)
            } else {
                Err("elapsed timer unavailable")
            }
        });
        let load = hardware
            .and_then(|()| Sampler::new(render_node.as_deref().ok_or("no EGL render node")?));
        Ok(Self {
            render_node,
            software,
            outcome: None,
            renderer: name.to_owned(),
            previous: None,
            cadence_ns: None,
            submit_ns: None,
            gpu: Timer {
                bits: timer,
                pending: None,
                active: None,
                sample: Err(timer.err().unwrap_or("no sample yet")),
            },
            load,
        })
    }

    /// Snapshot `[width, height, heads, hz]` before submission. A pending
    /// query may outlive several changes to the requested layout.
    pub fn begin(&mut self, renderer: &mut GlesRenderer, attempt: u64, layout: [u16; 4]) {
        let frame = Frame { attempt, layout };
        let now = Instant::now();
        if let Ok(load) = &mut self.load {
            load.poll(now);
        }
        self.gpu.begin(renderer, frame);
        let started = Instant::now();
        self.cadence_ns = cadence(
            self.previous.map(|(last, at)| (last.attempt, at)),
            attempt,
            started,
        );
        self.previous = Some((frame, started));
        self.submit_ns = None;
        self.outcome = None;
    }

    pub fn end(&mut self, renderer: &mut GlesRenderer, revision: u64, success: bool) {
        self.submit_ns = self
            .previous
            .map(|(_, started)| started.elapsed().as_nanos());
        let outcome = Outcome { revision, success };
        self.outcome = Some(outcome);
        self.gpu.end(renderer, outcome);
    }

    pub fn status(&self) -> Value {
        let load = self.load.as_ref().map_err(|&why| why);
        let percent = load.and_then(|s| s.reading(Instant::now()));
        json!({
            "renderer": self.renderer,
            "render_node": self.render_node,
            "software": self.software,
            "revision": self.outcome.map(|o| o.revision),
            "success": self.outcome.map(|o| o.success),
            "frame": self.previous.map(|(frame, _)| frame.attempt),
            "layout": self.previous.map(|(frame, _)| frame.layout_json()),
            "submit_ns": self.submit_ns,
            "cadence_ns": self.cadence_ns,
            "cadence_source": "monitored draw starts",
            "gpu_ns": self.gpu.sample.ok().map(|(_, _, ns)| ns),
            "gpu_frame": self.gpu.sample.ok().map(|(frame, _, _)| frame.attempt),
            "gpu_layout": self.gpu.sample.ok().map(|(frame, _, _)| frame.layout_json()),
            "gpu_revision": self.gpu.sample.ok().map(|(_, o, _)| o.revision),
            "gpu_success": self.gpu.sample.ok().map(|(_, o, _)| o.success),
            "gpu_reason": self.gpu.sample.err(),
            "gpu_source": "GL_EXT_disjoint_timer_query",
            "load_pct": percent.ok(),
            "load_source": load.ok().map(|s| &s.source),
            "load_scope": "whole device",
            "load_reason": percent.err(),
        })
    }
}

struct Query {
    id: u32,
    frame: Frame,
    started: Instant,
}

type Sample = Result<(Frame, Outcome, u64), Unavailable>;

impl Query {
    fn validate(
        &self,
        outcome: Outcome,
        bits: i32,
        wall: u128,
        disjoint: bool,
        elapsed: u64,
    ) -> Sample {
        if disjoint {
            Err("disjoint GPU clock")
        } else if wall >= 1_u128 << bits {
            Err("possible timer wrap")
        } else if elapsed == 0 || u128::from(elapsed) > wall {
            Err("invalid elapsed time")
        } else {
            Ok((self.frame, outcome, elapsed))
        }
    }
}

struct Timer {
    bits: Result<i32, Unavailable>,
    pending: Option<(Query, Outcome)>,
    active: Option<Query>,
    sample: Sample,
}

#[expect(
    unsafe_code,
    reason = "EXT elapsed query in the owning current GLES context"
)]
impl Timer {
    const fn disable(&mut self, why: Unavailable) {
        self.bits = Err(why);
        self.sample = Err(why);
    }

    fn begin(&mut self, renderer: &mut GlesRenderer, frame: Frame) {
        let Ok(bits) = self.bits else { return };
        if renderer
            .with_context(|gl| {
                if let Some((query, outcome)) = &self.pending {
                    // SAFETY: The query was ended in this context. Each getter
                    // writes one scalar. Fetch the result only after readiness.
                    unsafe {
                        let mut ready = 0;
                        gl.GetQueryObjectuivEXT(
                            query.id,
                            ffi::QUERY_RESULT_AVAILABLE_EXT,
                            &raw mut ready,
                        );
                        if gl.GetError() != ffi::NO_ERROR {
                            gl.DeleteQueriesEXT(1, &raw const query.id);
                            self.disable("query availability failed");
                            return;
                        }
                        if ready == 0 {
                            self.sample = Err("GPU result pending");
                            return;
                        }
                        let mut elapsed = 0;
                        let mut disjoint = 0;
                        gl.GetQueryObjectui64vEXT(
                            query.id,
                            ffi::QUERY_RESULT_EXT,
                            &raw mut elapsed,
                        );
                        gl.GetIntegerv(ffi::GPU_DISJOINT_EXT, &raw mut disjoint);
                        gl.DeleteQueriesEXT(1, &raw const query.id);
                        if gl.GetError() != ffi::NO_ERROR {
                            self.disable("timer read failed");
                            return;
                        }
                        self.sample = query.validate(
                            *outcome,
                            bits,
                            query.started.elapsed().as_nanos(),
                            disjoint != 0,
                            elapsed,
                        );
                    }
                    self.pending = None;
                }
                // SAFETY: Extension and counter width checked at initialization.
                // Clear prior disjoint events before starting this interval.
                unsafe {
                    let mut prior = 0;
                    let mut id = 0;
                    gl.GetIntegerv(ffi::GPU_DISJOINT_EXT, &raw mut prior);
                    gl.GenQueriesEXT(1, &raw mut id);
                    if id == 0 || gl.GetError() != ffi::NO_ERROR {
                        gl.DeleteQueriesEXT(1, &raw const id);
                        self.disable("timer allocation failed");
                        return;
                    }
                    let started = Instant::now();
                    gl.BeginQueryEXT(ffi::TIME_ELAPSED_EXT, id);
                    if gl.GetError() != ffi::NO_ERROR {
                        gl.DeleteQueriesEXT(1, &raw const id);
                        self.disable("timer start failed");
                        return;
                    }
                    self.active = Some(Query { id, frame, started });
                }
            })
            .is_err()
        {
            self.disable("timer context unavailable");
        }
    }

    fn end(&mut self, renderer: &mut GlesRenderer, outcome: Outcome) {
        let Some(query) = self.active.take() else {
            return;
        };
        // SAFETY: Matched to successful BeginQueryEXT on this renderer.
        let ended = renderer.with_context(|gl| unsafe {
            gl.EndQueryEXT(ffi::TIME_ELAPSED_EXT);
            if gl.GetError() != ffi::NO_ERROR {
                gl.DeleteQueriesEXT(1, &raw const query.id);
                return false;
            }
            true
        });
        if matches!(ended, Ok(true)) {
            self.pending = Some((query, outcome));
        } else {
            self.disable("timer end failed");
        }
    }
}

type Load = Result<Sampler, Unavailable>;
type Reading = Result<u8, Unavailable>;

fn parse_percent(value: &str) -> Reading {
    value
        .trim()
        .parse::<u8>()
        .ok()
        .filter(|&n| n <= 100)
        .ok_or("invalid device percentage")
}

type DeviceSample = (Instant, Reading);

struct Sampler {
    source: String,
    request: SyncSender<Instant>,
    response: Receiver<DeviceSample>,
    last: Option<Instant>,
    latest: Option<DeviceSample>,
}

impl Sampler {
    fn new(node: &Path) -> Load {
        let name = node.file_name().ok_or("invalid EGL render node")?;
        let path = Path::new("/sys/class/drm")
            .join(name)
            .join("device/gpu_busy_percent");
        let source = format!("{} (whole device)", path.display());
        let (sampler, requests, responses) = Self::channels(source);
        thread::Builder::new()
            .name("studio-load".into())
            .spawn(move || {
                while let Ok(at) = requests.recv() {
                    let value = fs::read_to_string(&path)
                        .map_err(|e| match e.kind() {
                            io::ErrorKind::NotFound => "device has no gpu_busy_percent",
                            io::ErrorKind::PermissionDenied => "device counter permission denied",
                            _ => "device counter read failed",
                        })
                        .and_then(|s| parse_percent(&s));
                    if responses.send((at, value)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|_| "load worker unavailable")?;
        Ok(sampler)
    }

    fn channels(source: String) -> (Self, Receiver<Instant>, SyncSender<DeviceSample>) {
        let (request, requests) = mpsc::sync_channel(1);
        let (responses, response) = mpsc::sync_channel(1);
        let sampler = Self {
            source,
            request,
            response,
            last: None,
            latest: None,
        };
        (sampler, requests, responses)
    }

    fn poll(&mut self, now: Instant) {
        if let Ok(sample) = self.response.try_recv() {
            self.latest = Some(sample);
        }
        if self
            .last
            .is_none_or(|at| now.duration_since(at) >= Duration::from_millis(500))
            && self.request.try_send(now).is_ok()
        {
            self.last = Some(now);
        }
    }

    fn reading(&self, now: Instant) -> Reading {
        let (at, value) = self.latest.ok_or("awaiting device sample")?;
        if now.duration_since(at) > Duration::from_secs(2) {
            return Err("stale device sample");
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_separates_delayed_gpu_and_current_cpu_samples() {
        let mut metrics = Metrics {
            renderer: "test".into(),
            software: Some(false),
            render_node: None,
            outcome: Some(Outcome {
                revision: 9,
                success: false,
            }),
            previous: Some((
                Frame {
                    attempt: 44,
                    layout: [960, 540, 1, 120],
                },
                Instant::now(),
            )),
            cadence_ns: Some(100),
            submit_ns: Some(20),
            gpu: Timer {
                bits: Ok(64),
                active: None,
                pending: None,
                sample: Query {
                    id: 1,
                    frame: Frame {
                        attempt: 41,
                        layout: [320, 180, 2, 60],
                    },
                    started: Instant::now(),
                }
                .validate(
                    Outcome {
                        revision: 7,
                        success: true,
                    },
                    64,
                    100,
                    false,
                    50,
                ),
            },
            load: Err("no EGL render node"),
        };
        let status = metrics.status();
        assert_eq!(status["frame"], 44);
        assert_eq!(status["revision"], 9);
        assert_eq!(status["success"], false);
        assert_eq!(status["gpu_revision"], 7);
        assert_eq!(status["gpu_success"], true);
        assert_eq!(status["software"], false);
        assert!(status.get("render_node").unwrap().is_null());
        assert_eq!(status["submit_ns"], 20);
        assert_eq!(status["gpu_frame"], 41);
        assert_eq!(status["gpu_ns"], 50);
        assert_eq!(
            status["layout"],
            json!({"width":960,"height":540,"heads":1,"hz":120})
        );
        assert_eq!(
            status["gpu_layout"],
            json!({"width":320,"height":180,"heads":2,"hz":60})
        );
        assert!(status["load_pct"].is_null());
        assert_eq!(status["load_reason"], "no EGL render node");
        metrics.gpu.disable("timer read failed");
        assert!(metrics.status()["gpu_frame"].is_null());
        assert!(metrics.status()["gpu_ns"].is_null());
        assert!(metrics.status()["gpu_revision"].is_null());
        assert!(metrics.status()["gpu_success"].is_null());
        assert_eq!(metrics.status().get("gpu_layout"), Some(&Value::Null));
        assert_eq!(metrics.status()["layout"], status["layout"]);
        metrics.previous = None;
        assert_eq!(metrics.status().get("layout"), Some(&Value::Null));
    }

    #[test]
    fn sampler_limits_requests_even_when_the_worker_is_ready() {
        let (mut sampler, requests, responses) = Sampler::channels("test".into());
        let start = Instant::now();
        sampler.poll(start);
        assert_eq!(requests.try_recv().unwrap(), start);
        responses.try_send((start, Ok(75))).unwrap();
        sampler.poll(start + Duration::from_millis(499));
        assert!(requests.try_recv().is_err());
        assert_eq!(sampler.reading(start + Duration::from_secs(2)), Ok(75));
        assert_eq!(
            sampler.reading(start + Duration::from_millis(2001)),
            Err("stale device sample")
        );
        let next = start + Duration::from_millis(500);
        sampler.poll(next);
        assert_eq!(requests.try_recv().unwrap(), next);
        responses.try_send((next, Err("read failed"))).unwrap();
        sampler.poll(next);
        assert_eq!(sampler.reading(next), Err("read failed"));
    }

    #[test]
    fn slow_device_cannot_queue_unbounded_reads_or_publish_stale_load() {
        let (mut sampler, requests, responses) = Sampler::channels("test".into());
        let start = Instant::now();
        for second in 0..4 {
            sampler.poll(start + Duration::from_secs(second));
        }
        assert_eq!(requests.try_recv().unwrap(), start);
        assert!(requests.try_recv().is_err());
        responses.try_send((start, Ok(75))).unwrap();
        let now = start + Duration::from_secs(4);
        assert_eq!(sampler.reading(now), Err("awaiting device sample"));
        sampler.poll(now);
        assert_eq!(sampler.reading(now), Err("stale device sample"));
    }

    #[test]
    fn delayed_result_keeps_its_frame_and_rejects_invalid_intervals() {
        let outcome = Outcome {
            revision: 12,
            success: false,
        };
        let query = Query {
            id: 1,
            frame: Frame {
                attempt: 41,
                layout: [320, 180, 2, 60],
            },
            started: Instant::now(),
        };
        assert_eq!(
            query.validate(outcome, 32, 100, false, 50),
            Ok((query.frame, outcome, 50))
        );
        assert!(query.validate(outcome, 32, 100, true, 50).is_err());
        assert!(query.validate(outcome, 32, 1 << 32, false, 50).is_err());
        assert!(query.validate(outcome, 32, 100, false, u64::MAX).is_err());
        assert!(query.validate(outcome, 64, 100, false, 0).is_err());
    }

    #[test]
    fn device_percent_requires_a_real_reading() {
        assert_eq!(parse_percent("0\n"), Ok(0));
        assert_eq!(parse_percent("100\n"), Ok(100));
        for invalid in ["101", "-1", "", "10%", "1 2"] {
            assert!(parse_percent(invalid).is_err());
        }
    }

    #[test]
    fn gaps_break_cadence() {
        let start = Instant::now();
        let next = start + Duration::from_millis(16);
        assert_eq!(cadence(Some((4, start)), 5, next), Some(16_000_000));
        assert_eq!(cadence(Some((4, start)), 6, next), None);
        assert_eq!(cadence(None, 5, next), None);
    }
}
