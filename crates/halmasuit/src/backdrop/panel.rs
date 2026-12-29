//! Draw the preview and its controls directly into an XRGB Wayland buffer.
use super::controls::{BUTTONS, Controls, MARGIN};
use super::render::Frame;
use super::{CUES, END, cues_at};
use crate::console_font::glyph;

type Color = [u8; 4];
const fn rgb(r: u8, g: u8, b: u8) -> Color {
    [b, g, r, 255]
}
const BG: Color = rgb(12, 15, 24);
const SURFACE: Color = rgb(24, 29, 42);
const BUTTON: Color = rgb(41, 49, 68);
const INK: Color = rgb(230, 234, 247);
const MUTED: Color = rgb(159, 174, 199);
const MINT: Color = rgb(113, 233, 201);
const ERROR: Color = rgb(255, 149, 127);

struct Canvas<'a> {
    pixels: &'a mut [u8],
    stride: usize,
}

impl Canvas<'_> {
    fn rect(&mut self, x: u16, y: u16, w: u16, h: u16, color: Color) {
        let start = usize::from(x) * 4;
        let end = start + usize::from(w) * 4;
        for row in self
            .pixels
            .chunks_exact_mut(self.stride)
            .skip(usize::from(y))
            .take(usize::from(h))
        {
            for pixel in row[start..end].as_chunks_mut::<4>().0 {
                *pixel = color;
            }
        }
    }

    fn label(&mut self, x: u16, y: u16, text: &str, color: Color, scale: u16) {
        let mut left = x;
        for ch in text.chars() {
            if usize::from(left + 8 * scale) * 4 > self.stride {
                break;
            }
            for (row, bits) in (0_u16..).zip(glyph(ch)) {
                for bit in 0..8 {
                    if bits & (1 << bit) != 0 {
                        self.rect(left + bit * scale, y + row * scale, scale, scale, color);
                    }
                }
            }
            left += 8 * scale;
        }
    }

    fn button(&mut self, x: u16, y: u16, width: u16, text: &str, active: bool) {
        self.rect(x, y, width, 32, if active { MINT } else { BUTTON });
        let len = u16::try_from(text.len()).expect("short label") * 8;
        let scale = if len * 2 + 8 <= width { 2 } else { 1 };
        self.label(
            x + (width - len * scale) / 2,
            y + 16 - 4 * scale,
            text,
            if active { BG } else { INK },
            scale,
        );
    }

    // Fit the desktop as a whole. The monitor boundaries are marked in
    // the margin, leaving the continuous shader image unobscured.
    fn scene(&mut self, controls: &Controls, frame: &Frame) {
        let image = &frame.image;
        let (w, h) = image.dimensions();
        let available = u32::from(controls.strip_y() - 2 * MARGIN);
        let width = u32::from(controls.width()).min(available * w / h).max(1);
        let height = (width * h / w).clamp(1, available);
        let left = (u32::from(controls.window.0) - width) / 2;
        let top = (u32::from(controls.strip_y()) - height) / 2;
        let start = usize::try_from(left).unwrap() * 4;
        let len = usize::try_from(width).unwrap() * 4;
        for (y, row) in (0..height).zip(
            self.pixels
                .chunks_exact_mut(self.stride)
                .skip(usize::try_from(top).unwrap()),
        ) {
            let sy = y * h / height;
            for (x, out) in (0..width).zip(row[start..start + len].as_chunks_mut::<4>().0) {
                let [red, green, blue, _] = image.get_pixel(x * w / width, sy).0;
                *out = rgb(red, green, blue);
            }
        }
        for i in 1..controls.layout.heads {
            let x = u16::try_from(left + u32::from(i) * width / u32::from(controls.layout.heads))
                .unwrap();
            self.rect(x, u16::try_from(top).unwrap() - 10, 2, 8, MINT);
            self.rect(x, u16::try_from(top + height).unwrap() + 2, 2, 8, MINT);
        }
    }

    fn strip(&mut self, controls: &Controls, ms: u16, frame: Option<&Frame>, error: Option<&str>) {
        let y = controls.strip_y();
        let width = controls.width();
        let layout = controls.layout;
        self.rect(0, y, controls.window.0, controls.window.1 - y, SURFACE);
        self.button(MARGIN, y + 4, 116, &format!("H  {}x", layout.heads), false);
        self.button(
            MARGIN + 124,
            y + 4,
            168,
            &format!("S {}x{}", layout.width, layout.height),
            false,
        );
        self.label(MARGIN + 312, y + 12, &format!("{ms:05} ms"), MINT, 2);
        if let Some(f) = frame {
            self.label(MARGIN + 464, y + 16, &f.timing, MUTED, 1);
        }
        let pos = |at: u16| {
            MARGIN + u16::try_from(u32::from(width) * u32::from(at) / u32::from(END)).unwrap()
        };
        self.rect(MARGIN, y + 56, width, 4, BUTTON);
        self.rect(MARGIN, y + 56, pos(ms) - MARGIN, 4, MINT);
        for (at, _) in CUES {
            self.rect(
                pos(at) - 1,
                y + 52,
                2,
                12,
                if at <= ms { MINT } else { MUTED },
            );
        }
        self.rect(pos(ms) - 3, y + 47, 6, 22, INK);
        let span = width / 8;
        self.button(
            MARGIN,
            y + 78,
            span - 4,
            if controls.playing() { "Pause" } else { "Play" },
            false,
        );
        let active = cues_at(ms).len();
        for (i, label) in (1_u16..).zip(BUTTONS) {
            self.button(
                MARGIN + i * span,
                y + 78,
                span - 4,
                label,
                usize::from(i) == active,
            );
        }
        if let Some(error) = error {
            self.label(
                MARGIN,
                y + 126,
                &format!("Reload failed  |  {error}"),
                ERROR,
                1,
            );
        } else {
            self.label(
                MARGIN,
                y + 126,
                "SPACE play/pause   Drag / arrows seek   1-7 cues   H heads   S size   R reload   ESC exit",
                MUTED,
                1,
            );
        }
    }
}

pub fn paint(
    bytes: &mut [u8],
    controls: &Controls,
    ms: u16,
    frame: Option<&Frame>,
    error: Option<&str>,
) {
    let mut canvas = Canvas {
        pixels: bytes,
        stride: usize::from(controls.window.0) * 4,
    };
    canvas.rect(0, 0, controls.window.0, controls.strip_y(), BG);
    if let Some(frame) = frame {
        canvas.scene(controls, frame);
    } else {
        canvas.label(
            MARGIN,
            controls.strip_y() / 2,
            "Fix the shader and save to reload",
            ERROR,
            2,
        );
    }
    canvas.strip(controls, ms, frame, error);
}
