//! Reuse a viewport's color attachments only after the last presentation
//! reference has retired. A change of pitch releases the unused allocation.
use std::sync::{Arc, Weak};

pub(super) struct Targets<T, B> {
    slots: Vec<(T, Weak<B>)>,
}

impl<T, B> Default for Targets<T, B> {
    fn default() -> Self {
        Self { slots: Vec::new() }
    }
}

impl<T, B> Targets<T, B> {
    pub(super) fn take(&mut self) -> Option<T> {
        let i = self
            .slots
            .iter()
            .position(|(_, owner)| owner.strong_count() == 0)?;
        let (texture, _) = self.slots.swap_remove(i);
        // Free the extra target when only one is needed (e.g. feed only).
        self.slots.retain(|(_, owner)| owner.strong_count() != 0);
        Some(texture)
    }

    pub(super) fn store(&mut self, texture: T, buffer: &Arc<B>) {
        self.slots.push((texture, Arc::downgrade(buffer)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_consumer_releases_the_extra_target() {
        let mut targets = Targets::default();
        targets.store(0, &Arc::new(()));
        targets.store(1, &Arc::new(()));
        assert!(targets.take().is_some());
        assert!(targets.take().is_none());
    }

    #[test]
    fn a_displayed_texture_is_immutable_until_its_replacement_finishes() {
        let mut targets = Targets::default();
        let mut current = Arc::new(0);
        targets.store(0, &current);
        assert!(targets.take().is_none());
        let mut allocations = 1;
        for frame in 1..=600 {
            let next = targets.take().unwrap_or_else(|| {
                allocations += 1;
                allocations - 1
            });
            assert_ne!(next, *current);
            let pending = Arc::new(next);
            targets.store(next, &pending);
            assert_eq!(targets.take(), None);
            current = pending;
            assert_eq!(*current, frame % 2);
        }
        assert_eq!(allocations, 2);
    }
}
