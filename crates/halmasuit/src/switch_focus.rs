//! Seat teardown at a change of foreground principal.
//!
//! Feed libinput through `accept_scene_input` after validating focus and
//! route touch cancellation through `cancel_scene_touches`. This lets
//! `clear_scene_input` retire every button and contact before the swap.
//! Pointer coordinates stay on the physical desktop across the handoff.

use std::cell::{RefCell, RefMut};
use std::collections::{HashMap, HashSet};

use smithay::backend::input::{
    AbsolutePositionEvent, ButtonState, InputEvent, InputTime, PointerButtonEvent, TouchEvent,
    TouchSlot,
};
use smithay::backend::libinput::LibinputInputBackend;
use smithay::input::keyboard::KeyboardSource;
use smithay::input::pointer::{ButtonEvent, CursorImageStatus, MotionEvent};
use smithay::input::touch;
use smithay::input::{Seat, SeatHandler};
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use smithay::wayland::selection::{data_device, primary_selection};

use crate::HalmasuitState;

// The public Smithay handles expose neither the full set of pressed
// buttons nor the live touch slots. Keep them alongside the seat.
#[derive(Default)]
struct HeldInput {
    buttons: HashSet<u32>,
    contacts: HashMap<TouchSlot, Point<f64, Logical>>,
}

fn held<D: SeatHandler>(seat: &Seat<D>) -> RefMut<'_, HeldInput> {
    seat.user_data()
        .get_or_insert(RefCell::default)
        .borrow_mut()
}

impl HeldInput {
    fn button(&mut self, button: u32, state: ButtonState) -> bool {
        match state {
            ButtonState::Pressed => self.buttons.insert(button),
            ButtonState::Released => self.buttons.remove(&button),
        }
    }
}

impl HalmasuitState {
    /// Run before dispatching libinput events. Discard the tail of an
    /// outgoing click or touch sequence until the next press or down.
    pub(super) fn accept_scene_input(&self, event: &InputEvent<LibinputInputBackend>) -> bool {
        match event {
            InputEvent::PointerButton { event } => {
                held(&self.seat).button(event.button_code(), event.state())
            }
            InputEvent::TouchDown { event } => {
                let location = self
                    .desktop
                    .clamp(event.position_transformed(self.desktop.size));
                held(&self.seat).contacts.insert(event.slot(), location);
                true
            }
            InputEvent::TouchMotion { event } => {
                let mut input = held(&self.seat);
                let Some(location) = input.contacts.get_mut(&event.slot()) else {
                    return false;
                };
                *location = self
                    .desktop
                    .clamp(event.position_transformed(self.desktop.size));
                true
            }
            InputEvent::TouchUp { event } => {
                held(&self.seat).contacts.remove(&event.slot()).is_some()
            }
            _ => true,
        }
    }

    /// Also used on ordinary focus changes and libinput cancellation.
    pub(super) fn cancel_scene_touches(&mut self) {
        cancel_touches(self, &self.seat.clone());
    }

    /// Leaving the VT detaches all recipients, but the foreground
    /// principal hasn't changed. Keep its selection sources intact.
    pub(super) fn release_seat(&mut self) {
        clear_seat(self, &self.seat.clone());
        self.intercepted_keys.clear();
    }

    /// Call while the outgoing scene still owns the seat, before changing
    /// the foreground or desktop. The caller installs focus and repaints.
    pub(super) fn clear_scene_input(&mut self) {
        self.release_seat();
        clear_selections(&self.display_handle, &self.seat);

        self.overlay = None;
        self.overlay_journal.clear();
        if let Some(backend) = &mut self.drm_backend {
            backend.set_overlay(None);
        }
    }
}

fn clear_selections(display: &DisplayHandle, seat: &Seat<HalmasuitState>) {
    // Detaching the selection recipients alone leaves both sources
    // available to the next client that receives keyboard focus.
    data_device::clear_data_device_selection(display, seat);
    primary_selection::clear_primary_selection(display, seat);
}

fn cancel_touches<D: SeatHandler>(data: &mut D, seat: &Seat<D>) {
    let contacts = std::mem::take(&mut held(seat).contacts);
    let Some(touch) = seat.get_touch() else {
        return;
    };
    if contacts.is_empty() && !touch.is_grabbed() {
        return;
    }
    touch.unset_grab(data);
    // Smithay 8a27023 cancels only slots updated in the pending frame.
    // Reassert each contact at its last position before cancellation,
    // including stationary fingers whose last frame already ended.
    let time = InputTime::now();
    for (slot, location) in contacts {
        touch.motion(
            data,
            None,
            &touch::MotionEvent {
                slot,
                location,
                time,
            },
        );
    }
    touch.cancel(data);
}

fn clear_seat<D: SeatHandler>(data: &mut D, seat: &Seat<D>) {
    let serial = SERIAL_COUNTER.next_serial();
    if let Some(keyboard) = seat.get_keyboard() {
        keyboard.unset_grab(data);
        keyboard.set_focus(data, None, serial);
        // Forget keys forwarded on enter, including held modifiers. The
        // physical release is then absorbed by Smithay before filtering.
        keyboard.release_source(data, KeyboardSource::MAIN);
        // Key releases alone leave locks (e.g. Caps Lock) and latches.
        keyboard.with_xkb_state(data, |mut xkb| xkb.set_modifier_mask(0, 0, 0, 0));
    }
    // At this pin set_focus(None) sends leave but skips focus_changed.
    // Explicitly detach the clipboard, primary and text-input recipients.
    data.focus_changed(seat, None);
    cancel_touches(data, seat);

    let buttons = std::mem::take(&mut held(seat).buttons);
    if let Some(pointer) = seat.get_pointer() {
        let time = InputTime::now();
        let location = pointer.current_location();
        // unset_grab restores pending focus. Clear it first so the old
        // client cannot regain focus, even for a stationary pointer.
        pointer.motion(
            data,
            None,
            &MotionEvent {
                location,
                serial,
                time,
            },
        );
        if pointer.is_grabbed() {
            pointer.unset_grab(data, serial, time);
        }
        // Clear Smithay's pressed-button list only after leaving and
        // cancelling the grab. A release inside a drag can mean drop.
        for button in buttons {
            pointer.button(
                data,
                &ButtonEvent {
                    button,
                    state: ButtonState::Released,
                    serial,
                    time,
                },
            );
        }
        pointer.frame(data);
    }
    // A leave is not guaranteed. This setter also updates the DRM cache.
    data.cursor_image(seat, CursorImageStatus::default_named());
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::backend::input::{KeyState, Keycode};
    use smithay::input::SeatState;
    use smithay::input::keyboard::{FilterResult, XkbConfig};
    use smithay::input::touch::{self, FrameMarker, TouchTarget};
    use smithay::reexports::wayland_server::{Display, protocol::wl_surface::WlSurface};
    use smithay::utils::IsAlive;
    use smithay::wayland::pointer_constraints::PointerConstraintsHandler;

    #[test]
    fn both_selections_are_empty_before_the_next_focus() {
        let display = Display::<HalmasuitState>::new().unwrap();
        let dh = display.handle();
        let seat = SeatState::<HalmasuitState>::new().new_seat("test");
        data_device::set_data_device_selection(&dh, &seat, vec!["text/plain".into()], ());
        primary_selection::set_primary_selection(&dh, &seat, vec!["text/plain".into()], ());
        assert!(data_device::current_data_device_selection_userdata(&seat).is_some());
        assert!(primary_selection::current_primary_selection_userdata(&seat).is_some());

        clear_selections(&dh, &seat);

        assert!(data_device::current_data_device_selection_userdata(&seat).is_none());
        assert!(primary_selection::current_primary_selection_userdata(&seat).is_none());
    }

    #[derive(Default)]
    struct State {
        seats: SeatState<Self>,
        marker: Option<FrameMarker>,
        cancellations: usize,
        motions: usize,
        default_cursor: bool,
        cleared_focus: bool,
    }

    impl SeatHandler for State {
        type KeyboardFocus = WlSurface;
        type PointerFocus = WlSurface;
        type TouchFocus = Target;

        fn seat_state(&mut self) -> &mut SeatState<Self> {
            &mut self.seats
        }

        fn focus_changed(&mut self, _: &Seat<Self>, focus: Option<&WlSurface>) {
            self.cleared_focus = focus.is_none();
        }

        fn cursor_image(&mut self, _: &Seat<Self>, image: CursorImageStatus) {
            self.default_cursor = image == CursorImageStatus::default_named();
        }
    }

    impl PointerConstraintsHandler for State {}

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Target;

    impl IsAlive for Target {
        fn alive(&self) -> bool {
            true
        }
    }

    impl TouchTarget<State> for Target {
        fn down(&self, _: &Seat<State>, _: &mut State, _: &touch::DownEvent) {}
        fn up(&self, _: &Seat<State>, _: &mut State, _: &touch::UpEvent) {}
        fn shape(&self, _: &Seat<State>, _: &mut State, _: &touch::ShapeEvent) {}
        fn orientation(&self, _: &Seat<State>, _: &mut State, _: &touch::OrientationEvent) {}
        fn motion(&self, _: &Seat<State>, data: &mut State, _: &touch::MotionEvent) {
            data.motions += 1;
        }
        fn frame(&self, _: &Seat<State>, data: &mut State, marker: FrameMarker) {
            data.marker = Some(marker);
        }
        fn cancel(&self, _: &Seat<State>, data: &mut State, marker: FrameMarker) {
            data.marker = Some(marker);
            data.cancellations += 1;
        }
        fn last_frame(&self, _: &Seat<State>, data: &mut State) -> Option<FrameMarker> {
            data.marker
        }
    }

    #[test]
    fn locked_modifiers_do_not_follow_the_next_user() {
        let mut state = State::default();
        let mut seat = state.seats.new_seat("test");
        let keyboard = seat.add_keyboard(XkbConfig::default(), 200, 25).unwrap();
        for key_state in [KeyState::Pressed, KeyState::Released] {
            keyboard.input::<(), _>(
                &mut state,
                Keycode::new(66), // Caps Lock
                key_state,
                SERIAL_COUNTER.next_serial(),
                InputTime::now(),
                |_, _, _| FilterResult::Forward,
            );
        }
        assert!(keyboard.modifier_state().caps_lock);

        clear_seat(&mut state, &seat);

        assert!(!keyboard.modifier_state().caps_lock);
    }

    #[test]
    fn no_keyboard_focus_still_clears_keys_grabs_and_cursor() {
        let mut state = State::default();
        let mut seat = state.seats.new_seat("test");
        let keyboard = seat.add_keyboard(XkbConfig::default(), 200, 25).unwrap();
        let pointer = seat.add_pointer();
        let time = InputTime::now();
        let key = Keycode::new(50); // left Shift
        keyboard.input::<(), _>(
            &mut state,
            key,
            KeyState::Pressed,
            SERIAL_COUNTER.next_serial(),
            time,
            |_, _, _| FilterResult::Forward,
        );
        assert!(keyboard.modifier_state().shift);
        for button in [272, 273] {
            assert!(held(&seat).button(button, ButtonState::Pressed));
            pointer.button(
                &mut state,
                &ButtonEvent {
                    button,
                    state: ButtonState::Pressed,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
        }
        assert!(pointer.is_grabbed());

        clear_seat(&mut state, &seat);

        assert!(keyboard.pressed_keys().is_empty());
        assert!(!keyboard.modifier_state().shift);
        assert!(!pointer.is_grabbed());
        for button in [272, 273] {
            assert!(!held(&seat).button(button, ButtonState::Released));
        }
        // A new click must release its implicit grab even if neither
        // original button has physically come up.
        for button_state in [ButtonState::Pressed, ButtonState::Released] {
            pointer.button(
                &mut state,
                &ButtonEvent {
                    button: 274,
                    state: button_state,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
        }
        assert!(!pointer.is_grabbed());
        assert!(state.cleared_focus);
        assert!(state.default_cursor);
        keyboard.input::<(), _>(
            &mut state,
            key,
            KeyState::Released,
            SERIAL_COUNTER.next_serial(),
            time,
            |_, _, _| panic!("old release reached new scene"),
        );
    }

    #[test]
    fn cancel_also_retires_contacts_in_a_completed_touch_frame() {
        let mut state = State::default();
        let mut seat = state.seats.new_seat("test");
        let touch = seat.add_touch();
        let time = InputTime::now();
        let location = (12., 24.).into();
        let slots = [TouchSlot::from(Some(0)), TouchSlot::from(Some(1))];
        for slot in slots {
            held(&seat).contacts.insert(slot, location);
            touch.down(
                &mut state,
                Some((Target, Point::default())),
                &touch::DownEvent {
                    slot,
                    location,
                    time,
                    serial: SERIAL_COUNTER.next_serial(),
                },
            );
        }
        touch.frame(&mut state);
        assert!(touch.is_grabbed());

        clear_seat(&mut state, &seat);

        assert!(!touch.is_grabbed());
        assert_eq!(state.cancellations, 1);
        let before = state.motions;
        for slot in slots {
            touch.motion(
                &mut state,
                None,
                &touch::MotionEvent {
                    slot,
                    location,
                    time,
                },
            );
        }
        assert_eq!(state.motions, before);
    }
}
