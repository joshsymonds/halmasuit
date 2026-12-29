//! Transport and hit testing share geometry with the window's control strip.
use std::time::{Duration, Instant};

use smithay_client_toolkit::seat::keyboard::Keysym;

use super::{CUES, END, Layout};

pub const MARGIN: u16 = 16;
pub const STRIP: u16 = 152;
pub const MIN_WIDTH: u16 = 736;
pub const MIN_HEIGHT: u16 = 360;
pub const BUTTONS: [&str; 7] = [
    "Boot", "LUKS", "Greeter", "Desktop", "Lock", "Unlock", "Shutdown",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Toggle,
    Step(i16),
    Seek(u16),
    Heads,
    Size,
    Reload,
    Close,
}

pub fn keyboard(key: Keysym) -> Option<Action> {
    Some(match key {
        Keysym::space => Action::Toggle,
        Keysym::Left => Action::Step(-100),
        Keysym::Right => Action::Step(100),
        Keysym::Home => Action::Seek(0),
        Keysym::End => Action::Seek(END),
        Keysym::s | Keysym::S => Action::Size,
        Keysym::h | Keysym::H => Action::Heads,
        Keysym::r | Keysym::R => Action::Reload,
        Keysym::Escape | Keysym::q => Action::Close,
        k if (Keysym::_1..=Keysym::_7).contains(&k) => {
            let idx = usize::try_from(k.raw() - Keysym::_1.raw()).ok()?;
            Action::Seek(CUES[idx].0)
        }
        _ => return None,
    })
}

pub struct Controls {
    pub layout: Layout,
    initial: Layout,
    pub window: (u16, u16),
    ms: u16,
    started: Option<Instant>,
    pub dragging: bool,
}

impl Controls {
    pub fn new(layout: Layout, ms: Option<u16>, now: Instant) -> Self {
        Self {
            layout,
            initial: layout,
            window: (1184, 832),
            ms: ms.unwrap_or(0),
            started: ms.is_none().then_some(now),
            dragging: false,
        }
    }

    pub const fn playing(&self) -> bool {
        self.started.is_some()
    }

    pub fn position(&self, now: Instant) -> u16 {
        let Some(start) = self.started else {
            return self.ms;
        };
        let ms = now.saturating_duration_since(start).as_millis() + u128::from(self.ms);
        u16::try_from(ms % u128::from(END)).expect("within timeline")
    }

    pub fn apply(&mut self, action: Action, now: Instant) {
        match action {
            Action::Toggle if self.playing() => self.seek(self.position(now)),
            Action::Toggle => self.started = Some(now),
            Action::Step(delta) => {
                self.seek(self.position(now).saturating_add_signed(delta).min(END));
            }
            Action::Seek(ms) => self.seek(ms),
            Action::Heads => {
                let next = self.layout.heads % 4 + 1;
                self.layout.heads =
                    if Layout::new((self.layout.width, self.layout.height), next).is_ok() {
                        next
                    } else {
                        1
                    };
            }
            Action::Size => {
                let sizes = [
                    (640, 360),
                    (1152, 648),
                    (1920, 1080),
                    (2560, 1440),
                    (3840, 2160),
                    (1080, 1920),
                ];
                let custom = (self.initial.width, self.initial.height);
                let mut choices = sizes.to_vec();
                if !choices.contains(&custom) {
                    choices.push(custom);
                }
                let idx = choices
                    .iter()
                    .position(|&s| s == (self.layout.width, self.layout.height))
                    .expect("preset or initial size");
                let next = choices[(idx + 1) % choices.len()];
                self.layout = Layout::new(next, self.layout.heads).unwrap_or(self.initial);
            }
            Action::Reload | Action::Close => {}
        }
    }

    const fn seek(&mut self, ms: u16) {
        self.ms = ms;
        self.started = None;
    }

    pub const fn width(&self) -> u16 {
        self.window.0 - 2 * MARGIN
    }

    pub const fn strip_y(&self) -> u16 {
        self.window.1 - STRIP
    }

    pub fn scrub(&self, x: f64) -> Action {
        let fraction = ((x - f64::from(MARGIN)) / f64::from(self.width())).clamp(0., 1.);
        let duration = Duration::from_millis(END.into()).mul_f64(fraction);
        Action::Seek(u16::try_from(duration.as_millis()).expect("clamped"))
    }

    pub fn click(&mut self, (x, y): (f64, f64)) -> Option<Action> {
        let y = y - f64::from(self.strip_y());
        let left = f64::from(MARGIN);
        if (42.0..76.0).contains(&y) {
            self.dragging = true;
            return Some(self.scrub(x));
        }
        if (78.0..110.0).contains(&y) {
            let span = f64::from(self.width() / 8);
            let index = (0_u16..8).find(|i| {
                let edge = f64::from(*i).mul_add(span, left);
                (edge..edge + span - 4.).contains(&x)
            })?;
            return Some(if index == 0 {
                Action::Toggle
            } else {
                Action::Seek(CUES[usize::from(index - 1)].0)
            });
        }
        if (4.0..38.0).contains(&y) {
            return match x - left {
                0.0..116.0 => Some(Action::Heads),
                124.0..292.0 => Some(Action::Size),
                _ => None,
            };
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn controls(now: Instant) -> Controls {
        Controls::new(Layout::new((1152, 648), 1).unwrap(), None, now)
    }

    #[test]
    fn playback_pause_resume_wrap_and_seek() {
        let start = Instant::now();
        let mut c = controls(start);
        let later = start + Duration::from_millis(12_800);
        assert_eq!(c.position(later), 300);
        c.apply(Action::Toggle, later);
        let resumed = later + Duration::from_secs(7);
        assert_eq!(c.position(resumed), 300);
        c.apply(Action::Toggle, resumed);
        let at = resumed + Duration::from_millis(125);
        assert_eq!(c.position(at), 425);
        c.apply(keyboard(Keysym::_6).unwrap(), at);
        assert_eq!(c.position(at), 8500);
        assert!(!c.playing());
        c.apply(Action::Seek(END), at);
        c.apply(Action::Step(100), at);
        assert_eq!(c.position(at), END);
        c.apply(Action::Toggle, at);
        assert_eq!(c.position(at), 0);
    }

    #[test]
    fn scrub_clamps_outside_window_and_buttons_match_hotkeys() {
        let now = Instant::now();
        let mut c = controls(now);
        let y = f64::from(c.strip_y());
        assert_eq!(c.click((592., y + 58.)), Some(Action::Seek(6250)));
        assert!(c.dragging);
        assert_eq!(c.scrub(-1.), Action::Seek(0));
        assert_eq!(c.scrub(2000.), Action::Seek(END));
        assert_eq!(c.click((480., y + 90.)), keyboard(Keysym::_3));
        c.apply(keyboard(Keysym::h).unwrap(), now);
        c.apply(keyboard(Keysym::s).unwrap(), now);
        assert_eq!(c.layout, Layout::new((1920, 1080), 2).unwrap());
    }
}
