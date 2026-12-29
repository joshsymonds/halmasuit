//! The unlock panel receives only the presence of input, never its length or content.

#[derive(Clone, Copy)]
pub struct Question<'a> {
    pub volume: Option<&'a str>,
    pub silent: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Title {
    Unlock,
    Retry,
    Generic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct View {
    pub title: Title,
    masked: bool,
}

impl View {
    pub fn select(
        question: Option<Question<'_>>,
        last_volume: Option<&str>,
        typed: bool,
    ) -> Option<Self> {
        let question = question?;
        let title = match question.volume {
            None => Title::Generic,
            Some(volume) if last_volume == Some(volume) => Title::Retry,
            Some(_) => Title::Unlock,
        };
        Some(Self {
            title,
            masked: typed && !question.silent,
        })
    }
}

pub const WIDTH: i32 = 480;
pub const HEIGHT: i32 = 240;
const STRIDE: usize = WIDTH as usize * 4;
pub const FRAME_BYTES: usize = STRIDE * HEIGHT as usize;
const ART: &[u8; 360 * STRIDE] = include_bytes!(concat!(env!("OUT_DIR"), "/prompt.argb"));

/// Copy the panel and the selected 40-row strips from prompt.svg.
pub fn draw(canvas: &mut [u8], view: Option<View>) {
    let Some(view) = view else {
        canvas.fill(0);
        return;
    };
    canvas.copy_from_slice(&ART[..FRAME_BYTES]);
    let mut strip = |dest: usize, src: usize| {
        canvas[dest * STRIDE..(dest + 40) * STRIDE]
            .copy_from_slice(&ART[src * STRIDE..(src + 40) * STRIDE]);
    };
    match view.title {
        Title::Unlock => (),
        Title::Retry => strip(76, 240),
        Title::Generic => strip(76, 280),
    }
    if view.masked {
        strip(126, 320);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_agent_draws_nothing_even_after_submission() {
        assert_eq!(View::select(None, None, false), None);
        assert_eq!(View::select(None, Some("/dev/vdb"), true), None);
    }

    #[test]
    fn only_a_repeat_request_for_the_same_volume_suggests_retry() {
        let disk = Question {
            volume: Some("/dev/vdb"),
            silent: false,
        };
        let title = |previous| View::select(Some(disk), previous, false).unwrap().title;
        assert_eq!(title(None), Title::Unlock);
        assert_eq!(title(Some("/dev/vda")), Title::Unlock);
        assert_eq!(title(Some("/dev/vdb")), Title::Retry);
        let generic = Question {
            volume: None,
            silent: false,
        };
        for previous in [None, Some("/dev/vdb")] {
            assert_eq!(
                View::select(Some(generic), previous, false).unwrap().title,
                Title::Generic
            );
        }
    }

    #[test]
    fn silent_requests_never_change_the_input_indicator() {
        let silent = Question {
            volume: Some("disk"),
            silent: true,
        };
        assert_eq!(
            View::select(Some(silent), None, true),
            View::select(Some(silent), None, false)
        );
    }

    #[test]
    fn entering_and_erasing_input_restores_the_empty_retry_field() {
        let disk = Question {
            volume: Some("disk"),
            silent: false,
        };
        let view = |typed| View::select(Some(disk), Some("disk"), typed).unwrap();
        assert_eq!(
            view(false),
            View {
                title: Title::Retry,
                masked: false
            }
        );
        assert_eq!(
            view(true),
            View {
                title: Title::Retry,
                masked: true
            }
        );
    }
}
