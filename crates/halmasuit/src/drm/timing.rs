//! Lab only. All stamps share the kernel flip clock. Keep the two scanout
//! slots across cadence windows, including when an immediate scene replaces
//! a deferred one. Only a matching completion can attribute work to a flip.

use smithay::backend::renderer::element::{Element, Id};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::output::Output;
use smithay::utils::{Clock, Monotonic};

use super::FlipWindow;
use super::primary::Fallback;
use super::render_sync::RenderSync;

mod turn;

pub(super) fn measure_render<T>(timing: Option<&Timing>, render: impl FnOnce() -> T) -> T {
    match timing.and_then(|timing| timing.trace.as_ref()) {
        Some(trace) => trace.measure(render),
        None => render(),
    }
}

pub(super) fn now_us() -> u64 {
    Clock::<Monotonic>::new().now().as_micros()
}

// The selected primary and how its fence was handled are independent.
// In particular a swapchain slot can have no fence or be reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Primary {
    Direct,
    Gpu(Fallback),
    Copy,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct Paths {
    direct: u64,
    copy: u64,
    scene: u64,
    buffer: u64,
    format: u64,
    rejected: u64,
    other: u64,
    unattributed: u64,
}

impl Paths {
    const fn gpu(&self) -> u64 {
        self.scene + self.buffer + self.format + self.rejected + self.other
    }

    const fn record(&mut self, primary: Option<Primary>) {
        match primary {
            Some(Primary::Direct) => self.direct += 1,
            Some(Primary::Copy) => self.copy += 1,
            Some(Primary::Gpu(reason)) => match reason {
                Fallback::Scene => self.scene += 1,
                Fallback::Buffer => self.buffer += 1,
                Fallback::Format => self.format += 1,
                Fallback::Rejected => self.rejected += 1,
                Fallback::Other => self.other += 1,
            },
            None => self.unattributed += 1,
        }
    }
}

#[derive(Clone, Default)]
struct Frame {
    primary: Option<Primary>,
    cookie: u64,
    scene_start: u64,
    render_start: u64,
    draw_end: u64,
    sync: Option<RenderSync>,
    queue_start: u64,
    queued: u64,
    submitted: u64,
    deferred_submit_us: Option<u64>,
}

// Feed pulls run outside scene construction. Accumulate wall time between
// callback entries, including polls and work on frames later superseded.
#[derive(Clone, Default)]
struct Interval {
    dispatch: u64,
    sample_us: u64,
    ready_us: u64,
    // A slow pull may have delayed entry to the preceding callback itself.
    prev_sample_us: u64,
    prev_ready_us: u64,
}

#[derive(Clone, Default)]
struct Gap {
    start: u64,
    end: u64,
    interval: Interval,
    dispatch: u64,
    frame: Option<Frame>,
}

#[derive(Default)]
pub(super) struct Timing {
    pub(super) window: FlipWindow,
    desktop_us: Option<u64>,
    trace: Option<turn::Trace>,
    interval: Interval,
    building: Frame,
    in_flight: Option<Frame>,
    deferred: Option<Frame>,
    finished: Option<Frame>,
    dispatch: u64,
    worst: Gap,
    wallpaper: Option<(Id, CommitCounter)>,
}

impl Timing {
    pub(super) fn new(connector: &str, trace: bool) -> Self {
        Self {
            trace: if trace {
                turn::Trace::start(connector)
            } else {
                None
            },
            ..Self::default()
        }
    }

    pub(super) fn desktop_swap(&mut self, desktop_us: u64) {
        self.desktop_us = Some(desktop_us);
        if let Some(trace) = &self.trace {
            trace.desktop_swap(desktop_us);
        }
    }

    pub(super) fn scene(&mut self) {
        self.building = Frame {
            scene_start: now_us(),
            ..Frame::default()
        };
    }

    // Count source changes before the optional wallpaper-only export
    // creates a different texture. A cached draw retains both id and commit.
    pub(super) fn wallpaper(&mut self, element: &impl Element, requested: bool) {
        let key = (element.id().clone(), element.current_commit());
        if self.wallpaper.as_ref() != Some(&key) {
            self.window.wallpaper_changes += 1;
            self.wallpaper = Some(key);
        }
        self.window.wallpaper_pulls += u64::from(requested);
    }

    pub(super) fn sampled(&mut self, start: u64) {
        self.interval.sample_us += now_us().saturating_sub(start);
    }

    pub(super) fn ready(&mut self, start: u64) {
        let elapsed = now_us().saturating_sub(start);
        self.interval.ready_us += elapsed;
        self.window.feed_ready_total_us += elapsed;
    }

    pub(super) fn render(&mut self) {
        self.window.renders += 1;
        self.building.render_start = now_us();
    }

    pub(super) fn drawn(&mut self, primary: Primary) {
        self.building.primary = Some(primary);
        self.building.draw_end = now_us();
    }

    pub(super) fn queue(&mut self, sync: RenderSync) {
        self.building.sync = Some(sync);
        self.building.queue_start = now_us();
    }

    pub(super) fn queued(&mut self, cookie: u64, busy: bool) {
        let mut frame = std::mem::take(&mut self.building);
        frame.cookie = cookie;
        frame.queued = now_us();
        if busy {
            self.deferred = Some(frame);
        } else {
            frame.submitted = frame.queued;
            self.in_flight = Some(frame);
        }
    }

    pub(super) fn dispatch(&mut self) {
        self.dispatch = now_us();
    }

    // frame_submitted can itself submit a successor. Timestamp its return
    // before sending client feedback, and never charge queue residency to KMS.
    pub(super) fn completed(&mut self, result: &std::io::Result<Option<u64>>) {
        let Ok(Some(cookie)) = result else {
            self.in_flight = None;
            self.deferred = None;
            self.finished = None;
            return;
        };
        self.finished = self.in_flight.take().filter(|f| f.cookie == *cookie);
        self.in_flight = self.deferred.take().map(|mut frame| {
            frame.submitted = now_us();
            frame.deferred_submit_us = Some(frame.submitted.saturating_sub(self.dispatch));
            frame
        });
    }

    pub(super) fn observe(&mut self, output: &Output, timestamp: Option<u64>) {
        let end = timestamp.unwrap_or_default();
        let start = self.window.flip_us;
        let interval = std::mem::take(&mut self.interval);
        self.interval.dispatch = self.dispatch;
        self.interval.prev_sample_us = interval.sample_us;
        self.interval.prev_ready_us = interval.ready_us;
        if start == 0 || end <= start {
            self.worst = Gap::default();
        } else {
            let gap = Gap {
                start,
                end,
                interval,
                dispatch: self.dispatch,
                frame: self.finished.take(),
            };
            // Count the matched flip ending each interval, including the
            // last one before the window rolls. The shared anchor is free.
            self.window
                .paths
                .record(gap.frame.as_ref().and_then(|f| f.primary));
            if let Some(trace) = &self.trace {
                trace.record(&gap);
            }
            // An older flip may be dispatched after switch_layers. Compare
            // the hint to kernel time, and retain the ordinary window maximum.
            if let Some(desktop) = self.desktop_us.take_if(|t| *t <= end)
                && desktop >= start
            {
                gap.report(output, None, Some(desktop));
            }
            if end - start > self.window.max_gap_us {
                self.worst = gap;
            }
        }
        if let Some(sample) = self.window.observe(timestamp) {
            std::mem::take(&mut self.worst).report(output, Some(&sample), None);
        }
    }
}

impl Gap {
    fn report(&self, output: &Output, sample: Option<&FlipWindow>, desktop_us: Option<u64>) {
        let message = if desktop_us.is_some() {
            "desktop flip gap"
        } else {
            "flip cadence"
        };
        self.emit(&output.name(), message, sample, desktop_us);
    }

    fn emit(
        &self,
        connector: &str,
        message: &str,
        sample: Option<&FlipWindow>,
        desktop_us: Option<u64>,
    ) {
        let frame = self.frame.as_ref();
        // A deferred frame can start before the previous flip was dispatched.
        // Keep absolute stamps and omit negative deltas rather than clamping.
        tracing::info!(target: "halmasuit::drm",
            message, connector = %connector, desktop_us,
            start_us = sample.map(|s| s.start_us), flip_us = sample.map(|s| s.flip_us),
            intervals = sample.map(|s| s.intervals), commits = sample.map(|s| s.commits),
            wallpaper_changes = sample.map(|s| s.wallpaper_changes),
            wallpaper_pulls = sample.map(|s| s.wallpaper_pulls),
            feed_ready_total_us = sample.map(|s| s.feed_ready_total_us),
            renders = sample.map(|s| s.renders), replaced = sample.map(|s| s.replaced),
            direct_primary = sample.map(|s| s.paths.direct),
            gpu_composed = sample.map(|s| s.paths.gpu()),
            cpu_copy = sample.map(|s| s.paths.copy),
            unattributed = sample.map(|s| s.paths.unattributed),
            gpu_scene = sample.map(|s| s.paths.scene),
            gpu_buffer = sample.map(|s| s.paths.buffer),
            gpu_format = sample.map(|s| s.paths.format),
            gpu_rejected = sample.map(|s| s.paths.rejected),
            gpu_other = sample.map(|s| s.paths.other),
            max_gap_us = sample.map(|s| s.max_gap_us),
            gap_start_us = self.start, gap_end_us = self.end, gap_us = self.end - self.start,
            prev_dispatch_us = self.interval.dispatch.checked_sub(self.start),
            dispatch_us = self.dispatch.checked_sub(self.end),
            prev_feed_sample_us = self.interval.prev_sample_us,
            prev_feed_ready_us = self.interval.prev_ready_us,
            feed_sample_us = self.interval.sample_us, feed_ready_us = self.interval.ready_us,
            scene_start_us = frame.map(|f| f.scene_start),
            scene_us = frame.map(|f| f.render_start - f.scene_start),
            render_sync_us = frame.map(|f| f.queue_start - f.render_start),
            draw_us = frame.map(|f| f.draw_end - f.render_start),
            sync = ?frame.and_then(|f| f.sync),
            // Pending includes time back in dispatch, not just GPU work.
            sync_us = frame.map(|f| f.queue_start - f.draw_end),
            queue_us = frame.map(|f| f.queued - f.queue_start),
            queued_us = frame.map(|f| f.queued),
            submitted_us = frame.map(|f| f.submitted),
            deferred_submit_us = frame.and_then(|f| f.deferred_submit_us),
            kms_us = frame.and_then(|f| self.end.checked_sub(f.submitted)),
        );
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;
    use std::sync::Arc;

    use smithay::output::{PhysicalProperties, Subpixel};

    use super::*;

    fn output() -> Output {
        Output::new(
            "DP-1".to_owned(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: String::new(),
                model: String::new(),
                serial_number: String::new(),
            },
        )
    }

    fn queued(head: &mut Timing, cookie: u64, primary: Primary) {
        head.scene();
        head.render();
        head.drawn(primary);
        head.queue(match primary {
            Primary::Direct => RenderSync::Direct,
            Primary::Copy => RenderSync::Copy,
            Primary::Gpu(_) => RenderSync::NoFence,
        });
        head.queued(cookie, head.in_flight.is_some());
    }

    fn flip(head: &mut Timing, cookie: u64, time: u64) {
        head.dispatch();
        head.completed(&Ok(Some(cookie)));
        head.observe(&output(), Some(time));
    }

    #[test]
    fn primary_counts_follow_completed_cookies_across_windows_and_replacements() {
        let mut head = Timing::default();
        let mut sibling = Timing::default();
        for h in [&mut head, &mut sibling] {
            queued(h, 0, Primary::Copy);
            flip(h, 0, 1);
            queued(h, 1, Primary::Direct);
        }
        queued(&mut head, 2, Primary::Copy);
        queued(&mut head, 3, Primary::Gpu(Fallback::Scene));
        assert_eq!(head.window.paths, Paths::default());
        flip(&mut head, 1, 2);
        assert_eq!(head.window.paths.direct, 1);
        assert_eq!(sibling.window.paths.direct, 0);
        queued(&mut head, 4, Primary::Copy);
        let (mut reader, writer) = std::io::pipe().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(Arc::new(writer))
            .finish();
        let output = output();
        head.dispatch();
        head.completed(&Ok(Some(3)));
        tracing::subscriber::with_default(subscriber, || head.observe(&output, Some(1_000_001)));
        let mut line = String::new();
        reader.read_to_string(&mut line).unwrap();
        let event: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(event["target"], "halmasuit::drm");
        let fields = &event["fields"];
        assert_eq!(fields["message"], "flip cadence");
        assert_eq!(fields["connector"], "DP-1");
        assert_eq!(fields["intervals"], 2);
        assert_eq!(fields["direct_primary"], 1);
        assert_eq!(fields["gpu_composed"], 1);
        assert_eq!(fields["gpu_scene"], 1);
        assert_eq!(fields["cpu_copy"], 0);
        assert_eq!(fields["unattributed"], 0);
        assert_eq!(head.window.paths, Paths::default());
        flip(&mut head, 4, 1_000_002);
        assert_eq!(head.window.paths.copy, 1);
        assert_eq!(head.window.intervals, 1);
    }

    #[test]
    fn pending_fence_needs_queue_acceptance_and_its_own_flip() {
        let mut head = Timing::default();
        head.window.observe(Some(1));
        head.scene();
        head.drawn(Primary::Gpu(Fallback::Other));
        assert!(head.in_flight.is_none());
        head.queue(RenderSync::Pending);
        head.queued(0, false);
        assert_eq!(head.window.paths.gpu(), 0);
        flip(&mut head, 0, 2);
        assert_eq!(head.window.paths.gpu(), 1);
        flip(&mut head, 0, 3);
        assert_eq!(head.window.paths.gpu(), 1);
        assert_eq!(head.window.paths.unattributed, 1);
    }

    #[test]
    fn no_credit_for_failed_unqueued_missing_or_mismatched_frames() {
        let mut h = Timing::default();
        h.window.observe(Some(1));
        h.drawn(Primary::Direct);
        h.queue(RenderSync::Direct);
        // Queue rejected. Retry the same cookie with an unfenced swapchain.
        h.drawn(Primary::Gpu(Fallback::Rejected));
        h.queue(RenderSync::NoFence);
        h.queued(1, false);
        flip(&mut h, 1, 2);
        assert_eq!(h.window.paths.rejected, 1);
        queued(&mut h, 2, Primary::Direct);
        flip(&mut h, 3, 3);
        queued(&mut h, 4, Primary::Direct);
        queued(&mut h, 5, Primary::Copy);
        h.completed(&Err(std::io::Error::other("deferred submit failed")));
        h.observe(&output(), Some(4));
        flip(&mut h, 5, 5);
        queued(&mut h, 6, Primary::Direct);
        h.completed(&Ok(None));
        flip(&mut h, 6, 6);
        assert_eq!(
            h.window.paths,
            Paths {
                rejected: 1,
                unattributed: 4,
                ..Paths::default()
            }
        );
    }
}
