//! A rolling history per connector. Wake the reporter only on promotion,
//! including unlock. An idle desktop need not flip again to flush the trace.

use std::collections::VecDeque;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nix::sys::resource::{Usage, UsageWho, getrusage};
use nix::sys::time::TimeValLike as _;

use super::{Gap, now_us};

const BEFORE: u64 = 1_000_000;
const AFTER: u64 = 4_000_000;
// Allow late DRM callbacks without extending the kernel-time window.
const GRACE: u64 = 100_000;
// Unpaced virgl can exceed 1,000 flips per second on the solid control.
const CAPACITY: usize = 8192;

// At most 2,500 non-overlapping calls of this length fit in five seconds.
const SLOW_US: u64 = 2_000;
const RENDER_CAPACITY: usize = 3072;

#[derive(Clone, Copy)]
struct Cost {
    cpu_us: i64,
    voluntary: i64,
    involuntary: i64,
}

impl Cost {
    fn between(before: Usage, after: Usage) -> Self {
        let cpu = |u: Usage| (u.user_time() + u.system_time()).num_microseconds();
        Self {
            cpu_us: cpu(after) - cpu(before),
            voluntary: after.voluntary_context_switches() - before.voluntary_context_switches(),
            involuntary: after.involuntary_context_switches()
                - before.involuntary_context_switches(),
        }
    }
}

#[derive(Clone, Copy)]
struct Render {
    start: u64,
    end: u64,
    cost: Option<Cost>,
}

struct History {
    renders: VecDeque<Render>,
    gaps: VecDeque<Gap>,
    evicted: Option<u64>,
}

impl History {
    fn new() -> Self {
        Self {
            gaps: VecDeque::with_capacity(CAPACITY),
            renders: VecDeque::with_capacity(RENDER_CAPACITY),
            evicted: None,
        }
    }

    fn record(&mut self, gap: &Gap) {
        if self.gaps.len() == CAPACITY {
            self.evicted = self.evicted.max(self.gaps.pop_front().map(|old| old.end));
        }
        self.gaps.push_back(gap.clone());
    }

    fn slow_render(&mut self, call: Render) {
        if self.renders.len() == RENDER_CAPACITY {
            self.evicted = self
                .evicted
                .max(self.renders.pop_front().map(|old| old.end));
        }
        self.renders.push_back(call);
    }

    // Attribute by physical flip, even if dispatch crossed promotion.
    fn snapshot(&self, desktop_us: u64, rows: &mut Vec<Gap>, renders: &mut Vec<Render>) -> bool {
        let window = desktop_us.saturating_sub(BEFORE)..=desktop_us.saturating_add(AFTER);
        // Include any call straddling a window edge.
        renders.clear();
        renders.extend(
            self.renders
                .iter()
                .filter(|call| call.end >= *window.start() && call.start <= *window.end())
                .copied(),
        );
        rows.clear();
        rows.extend(
            self.gaps
                .iter()
                .filter(|gap| window.contains(&gap.end))
                .cloned(),
        );
        self.evicted.is_some_and(|end| end >= *window.start())
    }
}

pub(super) struct Trace {
    history: Arc<Mutex<History>>,
    swaps: SyncSender<u64>,
}

impl Trace {
    pub(super) fn start(connector: &str) -> Option<Self> {
        let history = Arc::new(Mutex::new(History::new()));
        let reader = Arc::clone(&history);
        let (swaps, events) = sync_channel::<u64>(1);
        let connector = connector.to_owned();
        let worker = std::thread::Builder::new()
            .name("turn-trace".into())
            .spawn(move || {
                let mut rows = Vec::with_capacity(CAPACITY);
                let mut renders = Vec::with_capacity(RENDER_CAPACITY);
                for desktop_us in events {
                    let deadline = desktop_us.saturating_add(AFTER + GRACE);
                    std::thread::sleep(Duration::from_micros(deadline.saturating_sub(now_us())));
                    let overflow =
                        reader
                            .lock()
                            .unwrap()
                            .snapshot(desktop_us, &mut rows, &mut renders);
                    // Never hold the history lock across formatting or stderr.
                    report(&connector, desktop_us, &rows, &renders, overflow);
                }
            });
        if let Err(error) = worker {
            tracing::warn!(%error, "turn trace unavailable");
            return None;
        }
        Some(Self { history, swaps })
    }

    // Record the actual Smithay call, even if it returns no damage or
    // queueing later fails. Never wait on a GPU fence to take a sample.
    pub(super) fn measure<T>(&self, render: impl FnOnce() -> T) -> T {
        let before = getrusage(UsageWho::RUSAGE_THREAD).ok();
        let start = now_us();
        let result = render();
        let end = now_us();
        if end.saturating_sub(start) >= SLOW_US {
            let cost = before
                .zip(getrusage(UsageWho::RUSAGE_THREAD).ok())
                .map(|(a, b)| Cost::between(a, b));
            if let Ok(mut history) = self.history.try_lock() {
                history.slow_render(Render { start, end, cost });
            }
        }
        result
    }

    pub(super) fn desktop_swap(&self, desktop_us: u64) {
        // Bound pending promotions even if journald stalls.
        let _ = self.swaps.try_send(desktop_us);
    }

    pub(super) fn record(&self, gap: &Gap) {
        // The reader only takes the lock after the measurement window.
        if let Ok(mut history) = self.history.try_lock() {
            history.record(gap);
        }
    }
}

// One fixed set of scalar fields per line. The trailer also covers idle heads
// and lets readers detect journal truncation or rate limiting.
fn report(connector: &str, desktop_us: u64, rows: &[Gap], renders: &[Render], overflow: bool) {
    for gap in rows {
        gap.emit(connector, "turn flip", None, Some(desktop_us));
    }
    for call in renders {
        tracing::info!(target: "halmasuit::drm", %connector, desktop_us,
            start_us = call.start, end_us = call.end,
            cpu_us = call.cost.map(|c| c.cpu_us),
            voluntary = call.cost.map(|c| c.voluntary),
            involuntary = call.cost.map(|c| c.involuntary), "turn render");
    }
    tracing::info!(target: "halmasuit::drm", %connector, desktop_us,
        flips = rows.len(), renders = renders.len(), overflow, "turn trace end");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_uses_physical_time_and_keeps_full_crossing_interval() {
        let mut history = History::new();
        for end in [
            999_999, 1_000_000, 1_999_990, 2_000_020, 6_000_000, 6_000_001,
        ] {
            history.record(&Gap {
                start: end - 30,
                end,
                dispatch: end + 50,
                ..Gap::default()
            });
        }
        let mut rows = Vec::new();
        assert!(!history.snapshot(2_000_000, &mut rows, &mut Vec::new()));
        assert_eq!(
            rows.iter().map(|gap| gap.end).collect::<Vec<_>>(),
            [1_000_000, 1_999_990, 2_000_020, 6_000_000]
        );
        assert_eq!(rows[2].start, 1_999_990);
        assert!(!history.snapshot(7_000_001, &mut rows, &mut Vec::new()));
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn overflow_is_bounded_and_reported_only_for_affected_windows() {
        let mut history = History::new();
        for end in 1..=u64::try_from(CAPACITY).unwrap() + 1 {
            history.record(&Gap {
                end,
                ..Gap::default()
            });
        }
        let mut rows = Vec::new();
        assert!(history.snapshot(1, &mut rows, &mut Vec::new()));
        assert_eq!(rows.len(), CAPACITY);
        assert_eq!(rows[0].end, 2);
        assert!(!history.snapshot(BEFORE + 2, &mut rows, &mut Vec::new()));
    }

    #[test]
    fn slow_render_is_measured_even_without_a_flip() {
        let trace = Trace {
            history: Arc::new(Mutex::new(History::new())),
            swaps: sync_channel(1).0,
        };
        let start = now_us();
        let outcome = trace.measure(|| {
            std::thread::sleep(Duration::from_micros(SLOW_US * 2));
            Err::<(), _>("no frame")
        });
        assert_eq!(outcome, Err("no frame"));
        let mut calls = Vec::new();
        let history = trace.history.lock().unwrap();
        assert!(!history.snapshot(start, &mut Vec::new(), &mut calls));
        assert_eq!(calls.len(), 1);
        let call = calls[0];
        assert!(call.end - call.start >= SLOW_US);
        assert!(call.cost.is_some());
        assert!(!history.snapshot(call.end + BEFORE + 1, &mut Vec::new(), &mut calls));
        drop(history);
        assert!(calls.is_empty());
    }

    #[test]
    fn journal_has_one_line_per_flip_and_a_count_even_without_frame_attribution() {
        use super::super::{Frame, Interval, RenderSync};
        use std::io::Read as _;

        let (mut reader, writer) = std::io::pipe().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(Arc::new(writer))
            .finish();
        let mut gap = Gap {
            start: 100,
            end: 200,
            dispatch: 205,
            interval: Interval {
                dispatch: 101,
                sample_us: 8,
                ready_us: 9,
                ..Interval::default()
            },
            frame: Some(Frame {
                scene_start: 110,
                render_start: 120,
                draw_end: 140,
                sync: Some(RenderSync::Pending),
                queue_start: 143,
                queued: 145,
                submitted: 160,
                deferred_submit_us: Some(4),
                ..Frame::default()
            }),
        };
        let attributed = gap.clone();
        gap.frame = None;
        gap.start = 200;
        gap.end = 300;
        tracing::subscriber::with_default(subscriber, || {
            report(
                "DP-1",
                105,
                &[attributed, gap],
                &[Render {
                    start: 123,
                    end: 3123,
                    cost: Some(Cost {
                        cpu_us: 300,
                        voluntary: 1,
                        involuntary: 2,
                    }),
                }],
                false,
            );
        });
        let mut output = String::new();
        reader.read_to_string(&mut output).unwrap();
        let events: Vec<serde_json::Value> = output
            .lines()
            .map(|line| {
                assert!(line.len() < 2048);
                serde_json::from_str(line).unwrap()
            })
            .collect();
        assert_eq!(events.len(), 4);
        assert_eq!(events[0]["target"], "halmasuit::drm");
        let fields = &events[0]["fields"];
        assert_eq!(fields["message"], "turn flip");
        assert_eq!(fields["connector"], "DP-1");
        assert_eq!(fields["desktop_us"], 105);
        assert_eq!(fields["gap_us"], 100);
        assert_eq!(fields["dispatch_us"], 5);
        assert_eq!(fields["scene_us"], 10);
        assert_eq!(fields["draw_us"], 20);
        assert_eq!(fields["sync_us"], 3);
        assert_eq!(fields["kms_us"], 40);
        assert_eq!(fields["feed_sample_us"], 8);
        assert_eq!(fields["feed_ready_us"], 9);
        assert!(events[1]["fields"].get("kms_us").is_none());
        assert_eq!(events[2]["fields"]["message"], "turn render");
        assert_eq!(events[2]["fields"]["cpu_us"], 300);
        assert_eq!(events[2]["fields"]["voluntary"], 1);
        assert_eq!(events[2]["fields"]["involuntary"], 2);
        assert_eq!(events[3]["fields"]["message"], "turn trace end");
        assert_eq!(events[3]["fields"]["renders"], 1);
        assert_eq!(events[3]["fields"]["flips"], 2);
    }
}
