//! Fullscreen presentation probe. The initial map is unmeasured so the
//! compositor can send wl_surface.enter before the first sample.

use std::env;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::num::NonZeroU32;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use nix::sys::time::TimeValLike;
use nix::time::{ClockId, clock_gettime};
use serde_json::{Value, json};
use smithay_client_toolkit::compositor::SurfaceData;
use smithay_client_toolkit::delegate_presentation_time;
use smithay_client_toolkit::output::OutputData;
use smithay_client_toolkit::presentation_time::{
    PresentTime, PresentationTimeHandler, PresentationTimeState,
};
use smithay_client_toolkit::reexports::calloop::EventLoop;
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::client::globals::GlobalList;
use smithay_client_toolkit::reexports::client::protocol::{
    wl_output::WlOutput, wl_surface::WlSurface,
};
use smithay_client_toolkit::reexports::client::{
    Connection, EventQueue, Proxy, QueueHandle, WEnum,
};
use smithay_client_toolkit::reexports::protocols::wp::presentation_time::client::wp_presentation_feedback::{
    Kind, WpPresentationFeedback,
};
use smithay_client_toolkit::shell::WaylandSurface;

use super::State;

const TIMEOUT: Duration = Duration::from_secs(10);
const PATCH: i32 = 64;

pub struct Timing {
    presentation: PresentationTimeState,
    pub fullscreen: bool,
    pub frame_ready: bool,
    feedback: Option<Feedback>,
}

enum Feedback {
    Discarded,
    Presented {
        time: PresentTime,
        refresh: u32,
        sequence: u64,
        flags: WEnum<Kind>,
        output: Option<String>,
        received_ns: i64,
    },
}

impl Feedback {
    fn row(self, frame: u32, submit_ns: i64) -> Result<Value> {
        let Self::Presented {
            time,
            refresh,
            sequence,
            flags,
            output,
            received_ns,
        } = self
        else {
            return Ok(json!({"frame": frame, "submit_ns": submit_ns, "result": "discarded"}));
        };
        ensure!(
            i32::try_from(time.clk_id)? == ClockId::CLOCK_MONOTONIC.as_raw(),
            "presentation clock {} is not CLOCK_MONOTONIC",
            time.clk_id
        );
        let output = output.context("missing named sync_output")?;
        Ok(json!({
            "frame": frame,
            "submit_ns": submit_ns,
            "result": "presented",
            "presented_ns": time.tv_sec * 1_000_000_000 + u64::from(time.tv_nsec),
            "refresh_ns": refresh,
            "sequence": sequence,
            "flags": u32::from(flags),
            "output": output,
            "received_ns": received_ns,
        }))
    }
}

fn now_ns() -> i64 {
    clock_gettime(ClockId::CLOCK_MONOTONIC)
        .expect("CLOCK_MONOTONIC")
        .num_nanoseconds()
}

fn connector(output: &WlOutput) -> Option<String> {
    output
        .data::<OutputData>()?
        .with_output_info(|info| info.name.clone())
}

fn dispatch(
    events: &mut EventLoop<'_, State>,
    state: &mut State,
    deadline: Instant,
    waiting_for: &str,
) -> Result<()> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    ensure!(!remaining.is_zero(), "timeout waiting for {waiting_for}");
    events.dispatch(remaining, state)?;
    Ok(())
}

fn entered(state: &State, target: &WlOutput) -> bool {
    state
        .window
        .wl_surface()
        .data::<SurfaceData>()
        .expect("SCTK surface")
        .outputs()
        .any(|output| output == *target)
}

fn map(
    events: &mut EventLoop<'_, State>,
    state: &mut State,
    qh: &QueueHandle<State>,
    expected: Option<&str>,
) -> Result<()> {
    let deadline = Instant::now() + TIMEOUT;
    // Niri uses the requested output when placing a new window. Resolve
    // the connector before the initial bufferless xdg_surface commit.
    let target = if let Some(name) = expected {
        Some(loop {
            if let Some(output) = state
                .output_state
                .outputs()
                .find(|output| connector(output).as_deref() == Some(name))
            {
                break output;
            }
            dispatch(events, state, deadline, name)?;
        })
    } else {
        None
    };
    state.window.set_fullscreen(target.as_ref());
    state.window.commit();

    let surface = state.window.wl_surface().clone();
    let mut mapped = (0, 0);
    loop {
        dispatch(
            events,
            state,
            deadline,
            "fullscreen configure, output entry and first frame",
        )
        .with_context(|| format!("mapping on {expected:?}"))?;
        let size = (state.width, state.height);
        if mapped != size {
            mapped = size;
            state.timing_mut().frame_ready = false;
            surface.frame(qh, surface.clone());
            state.paint()?;
        }
        let timing = state.timing_mut();
        if timing.fullscreen
            && timing.frame_ready
            && target.as_ref().is_none_or(|o| entered(state, o))
        {
            eprintln!(
                "toplevel-test-client: fullscreen {}x{} on {expected:?}",
                size.0, size.1
            );
            return Ok(());
        }
    }
}

pub fn run(
    path: &Path,
    globals: &GlobalList,
    conn: Connection,
    queue: EventQueue<State>,
    state: &mut State,
) -> Result<()> {
    let frames = match env::var("HALMASUIT_TIMING_FRAMES") {
        Ok(s) => s
            .parse::<NonZeroU32>()
            .context("HALMASUIT_TIMING_FRAMES")?
            .get(),
        Err(env::VarError::NotPresent) => 120,
        Err(err) => return Err(err.into()),
    };
    let expected = match env::var("HALMASUIT_TIMING_EXPECT_OUTPUT") {
        Ok(name) => Some(name),
        Err(env::VarError::NotPresent) => None,
        Err(err) => return Err(err.into()),
    };
    let mut file = BufWriter::new(File::create(path).with_context(|| path.display().to_string())?);
    let qh = queue.handle();
    state.timing = Some(Timing {
        presentation: PresentationTimeState::bind(globals, &qh),
        fullscreen: false,
        frame_ready: false,
        feedback: None,
    });
    let mut events = EventLoop::try_new()?;
    WaylandSource::new(conn, queue)
        .insert(events.handle())
        .map_err(|err| anyhow::anyhow!("insert Wayland source: {err}"))?;
    map(&mut events, state, &qh, expected.as_deref())?;

    let size = (state.width, state.height);
    // Initialise each slot once. Only the patch changes between commits.
    let buffers = [state.background()?, state.background()?];
    let surface = state.window.wl_surface().clone();
    for frame in 1..=frames {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            ensure!(
                state.timing_mut().fullscreen && size == (state.width, state.height),
                "fullscreen geometry changed before frame {frame}"
            );
            if state.timing_mut().frame_ready
                && let Some(buffer) = buffers.iter().find(|b| !b.slot().has_active_buffers())
            {
                let canvas = buffer.canvas(&mut state.pool).context("busy SHM buffer")?;
                animate(canvas, buffer.stride(), frame)?;
                buffer.attach_to(&surface)?;
                surface.damage_buffer(0, 0, PATCH, PATCH);
                break;
            }
            dispatch(
                &mut events,
                state,
                deadline,
                "frame callback and SHM buffer",
            )?;
        }
        let timing = state.timing_mut();
        timing.frame_ready = false;
        surface.frame(&qh, surface.clone());
        timing.presentation.feedback(&surface, &qh)?;
        let submit_ns = now_ns();
        surface.commit();

        // Whichever arrives first, a frame callback alone must never
        // replace a commit whose presentation feedback is still pending.
        let row = loop {
            if let Some(feedback) = state.timing_mut().feedback.take() {
                break feedback.row(frame, submit_ns)?;
            }
            dispatch(&mut events, state, deadline, "presentation feedback")
                .with_context(|| format!("frame {frame}"))?;
        };
        serde_json::to_writer(&mut file, &row)?;
        writeln!(file)?;
        file.flush()?;
    }
    Ok(())
}

fn animate(canvas: &mut [u8], stride: i32, frame: u32) -> Result<()> {
    let side = usize::try_from(PATCH)?;
    let width = usize::try_from(stride)? / 4;
    // Make consecutive colours distinct even at reduced colour depth.
    let phase = frame.to_le_bytes()[0].wrapping_mul(37);
    for row in canvas
        .as_chunks_mut::<4>()
        .0
        .chunks_exact_mut(width)
        .take(side)
    {
        row[..side.min(width)].fill([phase, 0x55, !phase, 0xff]);
    }
    Ok(())
}

impl State {
    const fn timing_mut(&mut self) -> &mut Timing {
        self.timing.as_mut().expect("timing mode")
    }
}

impl PresentationTimeHandler for State {
    fn presentation_time_state(&mut self) -> &mut PresentationTimeState {
        &mut self.timing_mut().presentation
    }

    fn presented(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WpPresentationFeedback,
        _: &WlSurface,
        outputs: Vec<WlOutput>,
        time: PresentTime,
        refresh: u32,
        seq: u64,
        flags: WEnum<Kind>,
    ) {
        let received_ns = now_ns();
        self.timing_mut().feedback = Some(Feedback::Presented {
            time,
            refresh,
            sequence: seq,
            flags,
            output: outputs.iter().find_map(connector),
            received_ns,
        });
    }

    fn discarded(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WpPresentationFeedback,
        _: &WlSurface,
    ) {
        self.timing_mut().feedback = Some(Feedback::Discarded);
    }
}

delegate_presentation_time!(State);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_presented_rows_include_output_and_clock_data() -> Result<()> {
        assert_eq!(
            Feedback::Discarded.row(1, 123)?,
            json!({"frame": 1, "submit_ns": 123, "result": "discarded"})
        );
        let feedback = Feedback::Presented {
            time: PresentTime {
                clk_id: u32::try_from(ClockId::CLOCK_MONOTONIC.as_raw())?,
                tv_sec: 5,
                tv_nsec: 42,
            },
            refresh: 16_666_667,
            sequence: 1 << 40,
            flags: WEnum::Unknown(0x8000_0001),
            output: Some("Virtual-1".into()),
            received_ns: 5_000_000_100,
        };
        assert_eq!(
            feedback.row(2, 5_000_000_000)?,
            json!({
                "frame": 2, "submit_ns": 5_000_000_000_u64, "result": "presented",
                "presented_ns": 5_000_000_042_u64, "refresh_ns": 16_666_667,
                "sequence": 1_u64 << 40, "flags": 0x8000_0001_u32,
                "output": "Virtual-1", "received_ns": 5_000_000_100_u64,
            })
        );
        Ok(())
    }

    #[test]
    fn animation_changes_exactly_the_damaged_pixels() -> Result<()> {
        let side = usize::try_from(PATCH)?;
        let width = side + 5;
        let stride = i32::try_from(4 * width)?;
        let mut canvas = vec![0; (side + 1) * width * 4];
        animate(&mut canvas, stride, 255)?;
        let previous = canvas.clone();
        animate(&mut canvas, stride, 256)?;
        for (i, (a, b)) in previous
            .as_chunks::<4>()
            .0
            .iter()
            .zip(canvas.as_chunks::<4>().0)
            .enumerate()
        {
            if i / width < side && i % width < side {
                assert_ne!(a, b);
            } else {
                assert_eq!(b, &[0; 4]);
            }
        }
        Ok(())
    }
}
