//! A rolling history per connector. Wake the reporter only on promotion,
//! including unlock. An idle desktop need not flip again to flush the trace.

use std::collections::VecDeque;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{Gap, now_us};

const BEFORE: u64 = 1_000_000;
const AFTER: u64 = 4_000_000;
// Allow late DRM callbacks without extending the kernel-time window.
const GRACE: u64 = 100_000;
// Unpaced virgl can exceed 1,000 flips per second on the solid control.
const CAPACITY: usize = 8192;

struct History {
    gaps: VecDeque<Gap>,
    evicted: Option<u64>,
}

impl History {
    fn new() -> Self {
        Self {
            gaps: VecDeque::with_capacity(CAPACITY),
            evicted: None,
        }
    }

    fn record(&mut self, gap: &Gap) {
        if self.gaps.len() == CAPACITY {
            self.evicted = self.gaps.pop_front().map(|old| old.end);
        }
        self.gaps.push_back(gap.clone());
    }

    // Attribute by physical flip, even if dispatch crossed promotion.
    fn snapshot(&self, desktop_us: u64, rows: &mut Vec<Gap>) -> bool {
        let window = desktop_us.saturating_sub(BEFORE)..=desktop_us.saturating_add(AFTER);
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
                for desktop_us in events {
                    let deadline = desktop_us.saturating_add(AFTER + GRACE);
                    std::thread::sleep(Duration::from_micros(deadline.saturating_sub(now_us())));
                    let overflow = reader.lock().unwrap().snapshot(desktop_us, &mut rows);
                    // Never hold the history lock across formatting or stderr.
                    report(&connector, desktop_us, &rows, overflow);
                }
            });
        if let Err(error) = worker {
            tracing::warn!(%error, "turn trace unavailable");
            return None;
        }
        Some(Self { history, swaps })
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
fn report(connector: &str, desktop_us: u64, rows: &[Gap], overflow: bool) {
    for gap in rows {
        gap.emit(connector, "turn flip", None, Some(desktop_us));
    }
    tracing::info!(target: "halmasuit::drm", %connector, desktop_us,
        flips = rows.len(), overflow, "turn trace end");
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
        assert!(!history.snapshot(2_000_000, &mut rows));
        assert_eq!(
            rows.iter().map(|gap| gap.end).collect::<Vec<_>>(),
            [1_000_000, 1_999_990, 2_000_020, 6_000_000]
        );
        assert_eq!(rows[2].start, 1_999_990);
        assert!(!history.snapshot(7_000_001, &mut rows));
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
        assert!(history.snapshot(1, &mut rows));
        assert_eq!(rows.len(), CAPACITY);
        assert_eq!(rows[0].end, 2);
        assert!(!history.snapshot(BEFORE + 2, &mut rows));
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
            report("DP-1", 105, &[attributed, gap], false);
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
        assert_eq!(events.len(), 3);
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
        assert_eq!(events[2]["fields"]["message"], "turn trace end");
        assert_eq!(events[2]["fields"]["flips"], 2);
    }
}
