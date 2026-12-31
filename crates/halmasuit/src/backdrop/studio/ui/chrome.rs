//! Native artwork, sized in logical points. Source vectors live in design/studio/artwork.
use super::{BG, Color, GOLD, INK, Pos2, Rect, RichText, SURFACE, e, vec2};

pub(super) const MUTED: Color = Color::from_rgb(158, 169, 188);
pub(super) const EDGE: Color = Color::from_rgb(43, 51, 65);
pub(super) const FIELD: Color = Color::from_rgb(12, 16, 24);
pub(super) const LABEL: Color = Color::from_rgb(200, 207, 220);

// Horizontal order in icons.svg. The seven cue icons follow Cube in phase order.
#[derive(Clone, Copy)]
#[repr(u8)]
pub(super) enum Icon {
    Terminal,
    Code,
    Folder,
    Config,
    Undo,
    Redo,
    Inspector,
    Expand,
    Previous,
    Reverse,
    Play,
    Pause,
    Next,
    Back,
    Forward,
    Loop,
    Enter,
    Cube,
}

impl Icon {
    pub(super) fn uv(self) -> Rect {
        cell(self as u8)
    }
}

fn cell(index: u8) -> Rect {
    let n = f32::from(index);
    Rect::from_min_max(Pos2::new(n / 25., 0.), Pos2::new((n + 1.) / 25., 1.))
}

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Plain,
    Outline,
    Primary,
    Active,
}

pub(super) struct Art {
    logo: e::TextureHandle,
    icons: e::TextureHandle,
}

fn texture(ctx: &e::Context, name: &str, bytes: &[u8]) -> e::TextureHandle {
    let rgba = image::load_from_memory(bytes)
        .expect("valid bundled Studio artwork")
        .into_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    ctx.load_texture(
        name,
        e::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()),
        e::TextureOptions::LINEAR,
    )
}

impl Art {
    pub(super) fn load(ctx: &e::Context) -> Self {
        Self {
            logo: texture(ctx, "Halmasuit", include_bytes!("wordmark.png")),
            icons: texture(ctx, "Studio icons", include_bytes!("icons.png")),
        }
    }

    pub(super) fn logo(&self, ui: &mut e::Ui, width: f32) {
        ui.add(
            e::Image::new((self.logo.id(), vec2(width, width * 154. / 852.))).alt_text("Halmasuit"),
        );
    }

    fn glyph(&self, uv: Rect, size: f32, color: Color) -> e::Image<'static> {
        e::Image::new((self.icons.id(), vec2(size, size)))
            .uv(uv)
            .tint(color)
    }
    pub(super) fn cue(&self, ui: &mut e::Ui, n: u8, text: &str, width: f32, active: bool) -> bool {
        let color = if active { GOLD } else { LABEL };
        let image = self.glyph(cell(18 + n), 14., color).alt_text(text);
        let button = if width >= 86. {
            e::Button::image_and_text(image, RichText::new(text).size(12.).color(color))
        } else if width >= 60. {
            e::Button::new(RichText::new(text).size(11.).color(color))
        } else {
            e::Button::image(image)
        };
        ui.add_sized(vec2(width, 26.), button.frame_when_inactive(false))
            .on_hover_text(text)
            .clicked()
    }

    pub(super) fn button(
        &self,
        ui: &mut e::Ui,
        icon: Icon,
        label: &str,
        hint: &str,
        kind: Kind,
    ) -> bool {
        let primary = matches!(kind, Kind::Primary);
        let color = match kind {
            Kind::Primary => BG,
            Kind::Active => GOLD,
            _ => LABEL,
        };
        let image = self
            .glyph(icon.uv(), if primary { 18. } else { 16. }, color)
            .alt_text(hint);
        let button = if label.is_empty() {
            e::Button::image(image).min_size(vec2(32., 32.))
        } else {
            e::Button::image_and_text(image, RichText::new(label).color(color).size(13.))
                .min_size(vec2(0., 34.))
        };
        let button = match kind {
            Kind::Primary => button.fill(GOLD).stroke(e::Stroke::NONE).corner_radius(7),
            Kind::Outline => button.stroke((1., EDGE)),
            Kind::Plain | Kind::Active => button.frame_when_inactive(false),
        };
        ui.add(button).on_hover_text(hint).clicked()
    }

    pub(super) fn play(&self, ui: &mut e::Ui, playing: bool) -> bool {
        let icon = if playing { Icon::Pause } else { Icon::Play };
        let hint = if playing {
            "Pause (Space)"
        } else {
            "Play (Space)"
        };
        let (rect, response) = ui.allocate_exact_size(vec2(38., 38.), e::Sense::click());
        response
            .widget_info(|| e::WidgetInfo::labeled(e::WidgetType::Button, ui.is_enabled(), hint));
        let fill = if response.hovered() || response.has_focus() {
            Color::from_rgb(255, 219, 156)
        } else {
            GOLD
        };
        ui.painter().circle_filled(
            rect.center(),
            if response.is_pointer_button_down_on() {
                17.
            } else {
                18.
            },
            fill,
        );
        self.glyph(icon.uv(), 18., BG)
            .paint_at(ui, rect.shrink(10.));
        response.on_hover_text(hint).clicked()
    }

    pub(super) fn emblem(&self, ui: &mut e::Ui, icon: Icon) {
        ui.add(self.glyph(icon.uv(), 16., GOLD));
    }
}

pub(super) fn style(style: &mut e::Style) {
    for (kind, size) in [
        (e::TextStyle::Small, 11.5),
        (e::TextStyle::Body, 13.5),
        (e::TextStyle::Button, 13.),
        (e::TextStyle::Heading, 16.),
    ] {
        style
            .text_styles
            .insert(kind, e::FontId::proportional(size));
    }
    style.spacing.button_padding = vec2(9., 5.);
    style.spacing.interact_size.y = 29.;
    style.spacing.item_spacing = vec2(7., 6.);
    style.spacing.slider_width = 110.;
    let v = &mut style.visuals;
    v.panel_fill = BG;
    v.window_fill = SURFACE;
    v.window_stroke = (1., EDGE).into();
    v.extreme_bg_color = FIELD;
    v.hyperlink_color = GOLD;
    v.selection.bg_fill = Color::from_rgb(40, 70, 74);
    v.selection.stroke.color = super::TEAL;
    v.widgets.noninteractive.fg_stroke.color = INK;
    v.widgets.noninteractive.bg_stroke = (1., EDGE).into();
    for (state, fill, edge, fg) in [
        (
            &mut v.widgets.inactive,
            Color::from_rgb(26, 33, 46),
            EDGE,
            LABEL,
        ),
        (
            &mut v.widgets.hovered,
            Color::from_rgb(39, 48, 64),
            Color::from_rgb(83, 97, 115),
            INK,
        ),
        (
            &mut v.widgets.active,
            Color::from_rgb(50, 60, 75),
            GOLD,
            INK,
        ),
        (&mut v.widgets.open, Color::from_rgb(41, 47, 60), MUTED, INK),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = (1., edge).into();
        state.fg_stroke.color = fg;
        state.corner_radius = e::CornerRadius::same(6);
        state.expansion = 0.;
    }
}
