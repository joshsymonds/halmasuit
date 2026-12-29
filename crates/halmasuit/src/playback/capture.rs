//! Each capture class can present once. Native consent lasts for one request.
//! A completed request leaves the gate (and its cutoff obligation) live.
use calloop::LoopHandle;

use super::transport::{Event, Latch, Nonce, Offer};
use crate::HalmasuitState;

#[derive(Default)]
enum Phase {
    #[default]
    Available,
    Idle(Option<Nonce>),
    Pending(Nonce),
    Active(Nonce),
    Stopping(Nonce),
    Retired,
}

#[derive(Default)]
pub(super) struct Capture {
    latch: Option<Latch>,
    phase: Phase,
}

impl Capture {
    pub fn present(
        &mut self,
        offer: Offer,
        uid: Option<u32>,
        handle: &LoopHandle<'static, HalmasuitState>,
    ) -> bool {
        if matches!(self.phase, Phase::Available)
            && let Some(latch) = offer.present(uid, handle)
        {
            self.latch = Some(latch);
            self.phase = Phase::Idle(None);
            return true;
        }
        false
    }

    pub const fn held(&self) -> bool {
        self.latch.is_some()
    }

    pub fn withdraw(&mut self) {
        if !matches!(self.phase, Phase::Retired)
            && let Some(latch) = &self.latch
        {
            latch.withdraw();
        }
        self.phase = Phase::Retired;
    }

    pub fn advance(&mut self) {
        if let Some(latch) = &self.latch
            && latch.ready()
        {
            self.receive();
        }
    }

    pub fn receive(&mut self) {
        let Some(latch) = &mut self.latch else { return };
        match (&self.phase, latch.event()) {
            (Phase::Idle(last), Event::Request(nonce)) if *last != Some(nonce) => {
                self.phase = Phase::Pending(nonce);
            }
            (
                Phase::Pending(current) | Phase::Active(current) | Phase::Stopping(current),
                Event::Idle(nonce),
            ) if *current == nonce => self.phase = Phase::Idle(Some(nonce)),
            (_, Event::Released) => {
                self.latch = None;
                self.phase = Phase::Retired;
            }
            // EOF cannot clear an active indicator. Only the pinned
            // provider's exit or covering the seat can now do that.
            (Phase::Active(nonce), Event::Disconnected) => self.phase = Phase::Stopping(*nonce),
            (Phase::Pending(_), Event::Disconnected) => self.phase = Phase::Retired,
            _ => {}
        }
    }

    pub fn chord(&mut self) {
        let Some(latch) = &self.latch else { return };
        match self.phase {
            Phase::Pending(nonce) if latch.reply(b'+', nonce) => self.phase = Phase::Active(nonce),
            Phase::Active(nonce) => {
                // A full or broken socket must never silently lose a stop.
                if !latch.reply(b'!', nonce) {
                    latch.withdraw();
                }
                self.phase = Phase::Stopping(nonce);
            }
            _ => {}
        }
    }

    pub const fn status(&self, microphone: bool) -> &'static str {
        match (&self.phase, microphone) {
            (Phase::Pending(_), false) => "Camera pending - Ctrl+Alt+Shift+C to approve",
            (Phase::Pending(_), true) => "Microphone pending - Ctrl+Alt+Shift+M to approve",
            (Phase::Active(_), false) => "Camera active - Ctrl+Alt+Shift+C to stop",
            (Phase::Active(_), true) => "Microphone active - Ctrl+Alt+Shift+M to stop",
            (Phase::Stopping(_), false) => "Camera stopping",
            (Phase::Stopping(_), true) => "Microphone stopping",
            _ => "",
        }
    }
}
