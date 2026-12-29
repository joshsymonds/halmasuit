//! One feedback request belongs to one applied surface commit. A spanning
//! commit can reach several CRTCs. Only the first flip carrying it wins.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::{Rc, Weak};
use std::time::Duration;

use smithay::backend::drm::{DrmEventMetadata, DrmEventTime};
use smithay::backend::renderer::element::{Id, RenderElementPresentationState, RenderElementStates};
use smithay::desktop::utils::SurfacePresentationFeedback;
use smithay::output::Output;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Clock, Monotonic};
use smithay::wayland::compositor::{SurfaceAttributes, with_states};
use smithay::wayland::presentation::{PresentationFeedbackCachedState, Refresh};

/// Smithay discards unanswered callbacks on drop. Share only between
/// snapshots of the *same* commit, never across a new surface commit.
type Feedback<T> = Rc<RefCell<Option<T>>>;
type Frame<T> = Vec<(Feedback<T>, Kind)>;
pub(super) type Snapshot = Frame<SurfacePresentationFeedback>;

/// Keep the request alive until each output has tried this commit once.
/// Only scanout then owns it, but a replacement frame can still carry
/// the unchanged commit. Output indices are fixed at DRM setup.
enum Commit<T> {
    Pending(Feedback<T>, Vec<usize>),
    Queued(Weak<RefCell<Option<T>>>),
}

impl<T> Commit<T> {
    fn new(value: T, heads: Range<usize>) -> Self {
        Self::Pending(Rc::new(RefCell::new(Some(value))), heads.collect())
    }

    fn feedback(&self) -> Option<Feedback<T>> {
        let request = match self {
            Self::Pending(feedback, _) => Rc::clone(feedback),
            Self::Queued(weak) => weak.upgrade()?,
        };
        let unanswered = request.borrow().is_some();
        unanswered.then_some(request)
    }

    fn sampled(&mut self, head: usize) -> bool {
        if let Self::Pending(request, remaining) = self {
            remaining.retain(|&i| i != head);
            if remaining.is_empty() {
                *self = Self::Queued(Rc::downgrade(request));
            }
        }
        self.feedback().is_some()
    }
}

#[derive(Default)]
pub(super) struct Commits(HashMap<Id, Commit<SurfacePresentationFeedback>>);

impl Commits {
    /// Called on application of cached state, including synchronized children,
    /// before any swap or repaint can consume the new buffers.
    /// Return whether an otherwise unchanged scene needs a callback.
    pub(super) fn commit(&mut self, surface: &WlSurface, heads: Range<usize>) -> bool {
        with_states(surface, |states| {
            if states.cached_state.has::<PresentationFeedbackCachedState>() {
                let id = Id::from(surface);
                if let Some(feedback) =
                    SurfacePresentationFeedback::from_states(states, Kind::empty())
                {
                    self.0.insert(id, Commit::new(feedback, heads));
                    return true;
                }
                self.0.remove(&id);
            }
            !states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .frame_callbacks
                .is_empty()
        })
    }

    // Capture before returning to dispatch. A second commit on the same
    // surface can replace its feedback while the first render waits for GLES.
    pub(super) fn snapshot(&self, states: &RenderElementStates) -> Snapshot {
        snapshot(&self.0, states)
    }

    /// Drop failed, occluded and no-damage commits after every head
    /// has had the opportunity to include them.
    pub(super) fn finish_repaint(&mut self, head: usize) {
        self.0.retain(|_, commit| commit.sampled(head));
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

fn snapshot<T>(commits: &HashMap<Id, Commit<T>>, states: &RenderElementStates) -> Frame<T> {
    let mut frame = Vec::new();
    if commits.is_empty() {
        return frame;
    }
    for (id, state) in &states.states {
        let Some(commit) = commits.get(id) else {
            continue;
        };
        if state.visible_area == 0 {
            continue;
        }
        let flags = match state.presentation_state {
            RenderElementPresentationState::Skipped => continue,
            RenderElementPresentationState::ZeroCopy => Kind::ZeroCopy,
            RenderElementPresentationState::Rendering { .. } => Kind::empty(),
        };
        if let Some(feedback) = commit.feedback() {
            frame.push((feedback, flags));
        }
    }
    frame
}

/// Both scanout paths have one outstanding flip and one replaceable
/// successor per CRTC. Even a wallpaper-only frame occupies its slot.
/// A lost flip leaves an empty placeholder until scanout acknowledges it.
#[derive(Default)]
struct Flips<T> {
    // Private scanout cookie, never exposed as the display's MSC.
    next_cookie: u64,
    in_flight: Option<(u64, Frame<T>)>,
    deferred: Option<(u64, Frame<T>)>,
}

impl<T> Flips<T> {
    fn queued(&mut self, frame: Frame<T>) {
        let tagged = (self.next_cookie, frame);
        self.next_cookie = self.next_cookie.wrapping_add(1);
        if self.in_flight.is_some() {
            self.deferred = Some(tagged);
        } else {
            self.in_flight = Some(tagged);
        }
    }

    fn discard(&mut self) {
        for (_, frame) in self.in_flight.iter_mut().chain(&mut self.deferred) {
            frame.clear();
        }
    }

    fn completed(&mut self, result: &std::io::Result<Option<u64>>) -> Option<Frame<T>> {
        match result {
            Ok(Some(cookie)) => {
                let (expected, frame) =
                    std::mem::replace(&mut self.in_flight, self.deferred.take())?;
                (expected == *cookie).then_some(frame)
            }
            Ok(None) => {
                self.deferred = None;
                self.in_flight = None;
                None
            }
            Err(_) => {
                // Both presenters consume the old flip before trying to
                // submit the deferred frame. Only that submission can fail.
                let previous = self.in_flight.take();
                self.deferred.take().and(previous).map(|(_, frame)| frame)
            }
        }
    }
}

enum Coverage {
    Inactive,
    Waiting(u64),
    Presented,
}

pub(super) enum Completion {
    Invalid,
    Unobserved,
    Client,
}

pub(super) struct Presentation {
    coverage: Coverage,
    flips: Flips<SurfacePresentationFeedback>,
    refresh: Refresh,
}

impl Presentation {
    pub(super) fn new(millihz: i32) -> Self {
        Self {
            flips: Flips {
                next_cookie: 0,
                in_flight: None,
                deferred: None,
            },
            refresh: refresh(millihz),
            coverage: Coverage::Inactive,
        }
    }

    pub(super) const fn set_variable(&mut self, variable: bool) {
        match (self.refresh, variable) {
            (Refresh::Fixed(d), true) => self.refresh = Refresh::Variable(d),
            (Refresh::Variable(d), false) => self.refresh = Refresh::Fixed(d),
            _ => {}
        }
    }

    // Called after withdrawing the entire outgoing scene. Every frame
    // queued from this cookie until end_lock contains only trusted pixels.
    pub(super) const fn begin_lock(&mut self) {
        self.coverage = Coverage::Waiting(self.next_cookie());
    }

    pub(super) const fn end_lock(&mut self) {
        self.coverage = Coverage::Inactive;
    }

    pub(super) const fn lock_presented(&self) -> bool {
        matches!(self.coverage, Coverage::Presented)
    }

    pub(super) const fn can_coalesce(&self) -> bool {
        matches!(self.coverage, Coverage::Inactive) && !self.in_flight()
    }

    fn finish_flip(
        &mut self,
        result: &std::io::Result<Option<u64>>,
    ) -> Option<Frame<SurfacePresentationFeedback>> {
        let frame = self.flips.completed(result)?;
        // Only a matched scanout cookie proves coverage. Errors can
        // retire feedback without proving which buffer actually flipped.
        if let (Coverage::Waiting(first), Ok(Some(cookie))) = (&self.coverage, result)
            && cookie.wrapping_sub(*first) < (1 << 63)
        {
            self.coverage = Coverage::Presented;
        }
        Some(frame)
    }

    /// VRR's nominal period is the fastest allowed rate.
    pub(super) const fn period(&self) -> Option<Duration> {
        match self.refresh {
            Refresh::Fixed(period) | Refresh::Variable(period) => Some(period),
            Refresh::Unknown => None,
        }
    }

    /// Leave at least three quarters of the mode period for composition.
    /// A commit wakes dispatch immediately, even during this grace period.
    pub(super) fn callback_wait(&self) -> Duration {
        (self.period().unwrap_or_default() / 4).min(Duration::from_millis(2))
    }

    /// Fold a due sample into a client's next frame, leaving a quarter
    /// period for the fallback draw if the client goes idle.
    pub(super) fn reply_window(&self) -> Duration {
        let period = self.period().unwrap_or_default();
        period.saturating_sub(period / 4)
    }

    pub(super) const fn in_flight(&self) -> bool {
        self.flips.in_flight.is_some()
    }

    pub(super) const fn has_deferred(&self) -> bool {
        self.flips.deferred.is_some()
    }

    pub(super) const fn next_cookie(&self) -> u64 {
        self.flips.next_cookie
    }

    pub(super) fn queued(&mut self, frame: Snapshot) {
        self.flips.queued(frame);
    }

    pub(super) fn discard(&mut self) {
        self.flips.discard();
        if matches!(self.coverage, Coverage::Waiting(_)) {
            self.begin_lock();
        }
    }

    /// A failed in-place draw can invalidate the deferred CPU-copy
    /// texture. The dumb buffer already in flight remains intact.
    pub(super) fn discard_deferred(&mut self) {
        if let Some((_, frame)) = &mut self.flips.deferred {
            frame.clear();
        }
    }

    /// Only feedback delivered by this flip starts a new reply window.
    /// A spanning commit may have already been answered on another head.
    /// Invalidate the reference scene after a failed deferred submission.
    pub(super) fn completed(
        &mut self,
        output: &Output,
        result: &std::io::Result<Option<u64>>,
        meta: Option<DrmEventMetadata>,
    ) -> Completion {
        let Some(frame) = self.finish_flip(result) else {
            return Completion::Invalid;
        };
        let mut completion = if result.is_ok() {
            Completion::Unobserved
        } else {
            Completion::Invalid
        };
        if frame.is_empty() {
            return completion;
        }
        let (time, seq, flags) = timing(meta, || Clock::<Monotonic>::new().now().into());
        for (feedback, kind) in frame {
            if let Some(mut feedback) = feedback.take() {
                if result.is_ok() {
                    completion = Completion::Client;
                }
                feedback.presented(
                    output,
                    crate::presentation_clock_id(),
                    time,
                    self.refresh,
                    seq,
                    flags | kind,
                );
            }
        }
        completion
    }
}

fn refresh(millihz: i32) -> Refresh {
    let period = u64::try_from(millihz)
        .ok()
        .and_then(|rate| 1_000_000_000_000_u64.checked_div(rate))
        .and_then(|ns| u32::try_from(ns).ok());
    period.map_or(Refresh::Unknown, |ns| {
        Refresh::fixed(Duration::from_nanos(u64::from(ns)))
    })
}

fn timing(meta: Option<DrmEventMetadata>, now: impl FnOnce() -> Duration) -> (Duration, u64, Kind) {
    // A page-flip event proves hardware completion even if its timestamp
    // cannot be used in the CLOCK_MONOTONIC domain. MSC is independent.
    let flags = Kind::Vsync | Kind::HwCompletion;
    let seq = meta.map_or(0, |event| u64::from(event.sequence));
    match meta.map(|event| event.time) {
        Some(DrmEventTime::Monotonic(time)) if !time.is_zero() => {
            (time, seq, flags | Kind::HwClock)
        }
        _ => (now(), seq, flags),
    }
}

#[cfg(test)]
mod tests {
    use smithay::backend::renderer::element::RenderElementState;

    use super::*;

    fn frame(value: u32) -> Frame<u32> {
        vec![(Rc::new(RefCell::new(Some(value))), Kind::empty())]
    }

    fn finish(flips: &mut Flips<u32>) -> Option<u32> {
        let cookie = flips.in_flight.as_ref()?.0;
        flips
            .completed(&Ok(Some(cookie)))?
            .into_iter()
            .find_map(|(request, _)| request.take())
    }

    #[test]
    fn system_lock_needs_a_matching_protected_completion_on_every_head() {
        let mut heads = [Presentation::new(60_000), Presentation::new(120_000)];
        for head in &mut heads {
            head.flips.queued(vec![]); // desktop
            head.begin_lock();
            head.flips.queued(vec![]); // protected but superseded
            head.flips.queued(vec![]);
            head.finish_flip(&Ok(Some(0)));
            assert!(!head.lock_presented());
        }
        heads[0].finish_flip(&Ok(Some(2)));
        assert!(heads[0].lock_presented());
        assert!(!heads.iter().all(Presentation::lock_presented));
        heads[1].finish_flip(&Ok(Some(1))); // wrong cookie
        assert!(!heads[1].lock_presented());
        heads[1].flips.queued(vec![]);
        heads[1].finish_flip(&Err(std::io::Error::other("lost")));
        assert!(!heads[1].lock_presented());
        heads[1].flips.queued(vec![]);
        heads[1].finish_flip(&Ok(Some(4)));
        assert!(heads.iter().all(Presentation::lock_presented));
        heads[0].begin_lock();
        heads[0].flips.queued(vec![]);
        heads[0].discard();
        heads[0].finish_flip(&Ok(Some(3)));
        assert!(!heads.iter().all(Presentation::lock_presented));
    }

    #[test]
    fn desktop_coalescing_excludes_busy_and_protected_heads() {
        let mut head = Presentation::new(120_000);
        assert!(head.can_coalesce());
        head.queued(vec![]);
        assert!(!head.can_coalesce());
        head.finish_flip(&Ok(Some(0)));
        assert!(head.can_coalesce());
        head.begin_lock();
        assert!(!head.can_coalesce());
        head.queued(vec![]);
        head.finish_flip(&Ok(Some(1)));
        assert!(head.lock_presented());
        assert!(!head.can_coalesce());
        head.end_lock();
        assert!(head.can_coalesce());
    }

    #[test]
    fn commit_while_waiting_for_gles_cannot_inherit_prepared_feedback() {
        let id = Id::new();
        let mut commits = HashMap::from([(id.clone(), Commit::new(1, 0..1))]);
        let mut states = RenderElementStates::default();
        states.states.insert(
            id.clone(),
            RenderElementState {
                visible_area: 1,
                presentation_state: RenderElementPresentationState::Rendering { reason: None },
                needs_capture: false,
            },
        );

        let mut flips = Flips::default();
        let prepared = snapshot(&commits, &states);
        commits.retain(|_, commit| commit.sampled(0));
        commits.insert(id, Commit::new(2, 0..1));
        assert_eq!(finish(&mut flips), None);
        assert_eq!(flips.next_cookie, 0);

        flips.queued(prepared);
        assert_eq!(finish(&mut flips), Some(1));
        flips.queued(snapshot(&commits, &states));
        assert_eq!(finish(&mut flips), Some(2));
    }

    #[test]
    fn old_flip_cannot_answer_new_commit_and_only_latest_deferred_survives() {
        let mut flips = Flips::default();
        flips.queued(Vec::new());
        let superseded = frame(1);
        let dropped = Rc::downgrade(&superseded[0].0);
        flips.queued(superseded);
        flips.queued(frame(2));
        assert!(dropped.upgrade().is_none());
        assert_eq!(finish(&mut flips), None);
        flips.queued(frame(3));
        assert_eq!(finish(&mut flips), Some(2));
        assert_eq!(finish(&mut flips), Some(3));
        assert_eq!(finish(&mut flips), None);
    }

    #[test]
    fn a_mismatched_scanout_cookie_never_claims_a_frame() {
        let mut flips = Flips::default();
        flips.queued(frame(1));
        assert!(flips.completed(&Ok(Some(42))).is_none());
        assert_eq!(finish(&mut flips), None);
    }

    #[test]
    fn lost_flip_keeps_its_place_and_failed_successor_is_never_credited() {
        let mut flips = Flips::default();
        flips.queued(frame(1));
        flips.discard();
        flips.queued(frame(2));
        assert_eq!(finish(&mut flips), None);
        flips.queued(frame(3));
        let failure = Err(std::io::Error::other("deferred submit failed"));
        let completed = flips.completed(&failure).unwrap();
        assert_eq!(completed[0].0.take(), Some(2));
        assert_eq!(finish(&mut flips), None);
        flips.queued(frame(4));
        assert!(flips.completed(&Ok(None)).is_none());
        assert_eq!(finish(&mut flips), None);
    }

    #[test]
    fn skipped_local_commit_does_not_wait_for_an_idle_sibling() {
        let mut commit = Commit::new(1, 1..2);
        assert!(commit.sampled(0));
        assert!(!commit.sampled(1));
    }

    #[test]
    fn skipped_commit_waits_for_the_other_head_even_across_repeated_fast_flips() {
        let id = Id::new();
        let mut commits = HashMap::from([
            (id.clone(), Commit::new(1, 0..2)),
            (Id::new(), Commit::new(2, 0..2)),
        ]);
        commits.retain(|_, commit| commit.sampled(0));
        commits.retain(|_, commit| commit.sampled(0));
        assert_eq!(commits.len(), 2);
        let mut states = RenderElementStates::default();
        states.states.insert(
            id,
            RenderElementState {
                visible_area: 1,
                presentation_state: RenderElementPresentationState::ZeroCopy,
                needs_capture: false,
            },
        );
        let mut flips = Flips::default();
        flips.queued(snapshot(&commits, &states));
        commits.retain(|_, commit| commit.sampled(1));
        assert_eq!(commits.len(), 1, "all heads skipped the other commit");
        assert_eq!(finish(&mut flips), Some(1));
    }

    #[test]
    fn only_rendered_heads_race_to_answer_the_same_commit_once() {
        let root = Id::new();
        let child = Id::new();
        let hidden = Id::new();
        let mut commits = HashMap::from([
            (root.clone(), Commit::new(1, 0..2)),
            (child.clone(), Commit::new(2, 0..2)),
            (hidden.clone(), Commit::new(3, 0..2)),
        ]);
        let rendered = RenderElementState {
            visible_area: 100,
            presentation_state: RenderElementPresentationState::Rendering { reason: None },
            needs_capture: false,
        };
        let mut states = RenderElementStates::default();
        states.states.insert(root.clone(), rendered);
        states.states.insert(
            hidden,
            RenderElementState {
                visible_area: 0,
                presentation_state: RenderElementPresentationState::Skipped,
                ..rendered
            },
        );
        let mut left = Flips::default();
        let left_frame = snapshot(&commits, &states);
        assert_eq!(left_frame.len(), 1);
        left.queued(left_frame);
        states.states.insert(
            child.clone(),
            RenderElementState {
                presentation_state: RenderElementPresentationState::ZeroCopy,
                ..rendered
            },
        );
        let mut right = Flips::default();
        right.queued(snapshot(&commits, &states));
        states.states.remove(&child);
        commits.insert(root, Commit::new(4, 0..2));
        left.queued(snapshot(&commits, &states));
        commits.clear();
        let mut answers: Vec<_> = right
            .completed(&Ok(Some(0)))
            .unwrap()
            .into_iter()
            .filter_map(|(request, flags)| Some((request.take()?, flags)))
            .collect();
        answers.sort_by_key(|(value, _)| *value);
        assert_eq!(answers, [(1, Kind::empty()), (2, Kind::ZeroCopy)]);
        assert_eq!(finish(&mut left), None);
        assert_eq!(finish(&mut left), Some(4));
    }

    #[test]
    fn repaint_of_same_commit_survives_replacement_without_owning_a_lost_frame() {
        let id = Id::new();
        let mut commits = HashMap::from([(id.clone(), Commit::new(7, 0..1))]);
        let mut states = RenderElementStates::default();
        states.states.insert(
            id,
            RenderElementState {
                visible_area: 100,
                presentation_state: RenderElementPresentationState::Rendering { reason: None },
                needs_capture: false,
            },
        );
        let mut flips = Flips::default();
        flips.queued(Vec::new());
        flips.queued(snapshot(&commits, &states));
        commits.retain(|_, commit| commit.sampled(0));
        flips.queued(snapshot(&commits, &states));
        assert_eq!(finish(&mut flips), None);
        assert_eq!(finish(&mut flips), Some(7));
        assert_eq!(snapshot(&commits, &states), Frame::new());
    }

    #[test]
    fn drm_clock_preserves_epoch_precision_and_output_sequence() {
        let timestamp = Duration::new(123_456, 123_456_789);
        let event = DrmEventMetadata {
            time: DrmEventTime::Monotonic(timestamp),
            sequence: u32::MAX,
        };
        assert_eq!(
            timing(Some(event), || panic!("unexpected fallback")),
            (
                timestamp,
                u64::from(u32::MAX),
                Kind::Vsync | Kind::HwCompletion | Kind::HwClock
            )
        );
    }

    #[test]
    fn fallback_preserves_available_msc_but_never_claims_hardware_time() {
        let now = Duration::from_secs(123_456);
        let flags = Kind::Vsync | Kind::HwCompletion;
        assert_eq!(timing(None, || now), (now, 0, flags));
        for time in [
            DrmEventTime::Monotonic(Duration::ZERO),
            DrmEventTime::Realtime(std::time::SystemTime::UNIX_EPOCH),
        ] {
            let event = DrmEventMetadata { time, sequence: 12 };
            assert_eq!(timing(Some(event), || now), (now, 12, flags));
        }
    }

    #[test]
    fn fixed_modes_use_each_heads_millihertz_and_fit_the_wire() {
        assert_eq!(
            refresh(60_000),
            Refresh::fixed(Duration::from_nanos(16_666_666))
        );
        assert_eq!(
            refresh(143_980),
            Refresh::fixed(Duration::from_nanos(1_000_000_000_000 / 143_980))
        );
        for rate in [-1, 0, 1] {
            assert_eq!(refresh(rate), Refresh::Unknown);
        }
    }
}
