//! Firmware picture and dissolve shared by live scanout and the offline preview.
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::time::{Duration, Instant};

use image::imageops::{FilterType, replace};
use image::{DynamicImage, GenericImage, ImageFormat, Rgba, RgbaImage};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::texture::{TextureBuffer, TextureRenderElement};
use smithay::backend::renderer::gles::element::TextureShaderElement;
use smithay::backend::renderer::gles::{
    GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName, UniformType, UniformValue,
};
use smithay::utils::{Logical, Rectangle, Size, Transform};

use crate::drm::SceneElement;

pub const DISSOLVE_MS: u32 = 2000;
const DURATION: Duration = Duration::from_millis(DISSOLVE_MS as u64);

pub fn firmware(bgrt: &Path, boot_params: &Path) -> io::Result<RgbaImage> {
    let number = |key: &str| -> io::Result<u32> {
        let mut text = String::new();
        fs::File::open(bgrt.join(key))?
            .take(32)
            .read_to_string(&mut text)?;
        text.trim().parse().map_err(io::Error::other)
    };
    if number("status")? != 1 || number("type")? != 0 {
        return Err(io::Error::other(
            "expected a displayed, unrotated BGRT bitmap",
        ));
    }
    // x86 boot_params.screen_info.lfb_width and lfb_height.
    let mut data = [0; 0x16];
    fs::File::open(boot_params)?.read_exact(&mut data)?;
    let [wl, wh, hl, hh] = [data[0x12], data[0x13], data[0x14], data[0x15]];
    let width = u32::from(u16::from_le_bytes([wl, wh]));
    let height = u32::from(u16::from_le_bytes([hl, hh]));
    let x = number("xoffset")?;
    let y = number("yoffset")?;
    if x >= width || y >= height {
        return Err(io::Error::other("BGRT origin outside the firmware mode"));
    }
    let mut limits = image::Limits::default();
    limits
        .reserve_buffer(width, height, image::ColorType::Rgba8)
        .map_err(io::Error::other)?;
    limits.max_image_width = Some(width - x);
    limits.max_image_height = Some(height - y);
    let bmp = io::BufReader::new(fs::File::open(bgrt.join("image"))?);
    let mut reader = image::ImageReader::with_format(bmp, ImageFormat::Bmp);
    reader.limits(limits);
    let mut logo = reader.decode().map_err(io::Error::other)?.into_rgba8();
    // BGRT's fourth byte is reserved. Never treat it as transparency.
    for pixel in logo.pixels_mut() {
        pixel[3] = 255;
    }
    if logo.pixels().all(|p| p.0[..3] == [0; 3]) {
        return Err(io::Error::other("empty firmware picture"));
    }
    let mut screen = RgbaImage::from_pixel(width, height, Rgba([0, 0, 0, 255]));
    screen.copy_from(&logo, x, y).map_err(io::Error::other)?;
    Ok(screen)
}

// Map the whole firmware screen, including BGRT offsets, before uploading it.
// The black bars dissolve along with the logo over the full-size wallpaper.
pub fn project(
    screen: RgbaImage,
    (width, height): (u32, u32),
    geometry: &str,
) -> io::Result<RgbaImage> {
    image::Limits::default()
        .reserve_buffer(width, height, image::ColorType::Rgba8)
        .map_err(io::Error::other)?;
    let source = DynamicImage::ImageRgba8(screen);
    let scaled = match geometry {
        "fit" => source.resize(width, height, FilterType::Triangle),
        "stretch" => source.resize_exact(width, height, FilterType::Triangle),
        "center" => source,
        _ => return Err(io::Error::other("expected fit, stretch or center")),
    }
    .into_rgba8();
    if scaled.dimensions() == (width, height) {
        return Ok(scaled);
    }
    let mut target = RgbaImage::from_pixel(width, height, Rgba([0, 0, 0, 255]));
    let x = (i64::from(width) - i64::from(scaled.width())) / 2;
    let y = (i64::from(height) - i64::from(scaled.height())) / 2;
    replace(&mut target, &scaled, x, y);
    Ok(target)
}

fn boot_picture() -> io::Result<RgbaImage> {
    // Only the diagnostic build accepts a saved capture. The installed
    // production compositor reads fixed kernel paths.
    #[cfg(feature = "frame_audit")]
    if let Some(root) = std::env::var_os("HALMASUIT_FIRMWARE_CAPTURE") {
        let root = Path::new(&root);
        return firmware(&root.join("acpi/bgrt"), &root.join("boot_params/data"));
    }
    firmware(
        Path::new("/sys/firmware/acpi/bgrt"),
        Path::new("/sys/kernel/boot_params/data"),
    )
}

pub struct Dissolve {
    texture: TextureBuffer<GlesTexture>,
    program: GlesTexProgram,
    size: Size<i32, Logical>,
    start: Option<Instant>,
}

impl Dissolve {
    pub fn from_env(
        renderer: &mut GlesRenderer,
        size: (u32, u32),
        inherited_flip: bool,
    ) -> Option<Self> {
        let geometry = std::env::var("HALMASUIT_FIRMWARE_DISSOLVE").ok()?;
        if !inherited_flip {
            tracing::info!("firmware dissolve skipped: modeset required");
            return None;
        }
        let result = boot_picture()
            .and_then(|pixels| project(pixels, size, &geometry))
            .and_then(|pixels| Self::new(renderer, &pixels));
        match result {
            Ok(overlay) => {
                tracing::info!(%geometry, ?size, "firmware dissolve ready");
                Some(overlay)
            }
            Err(error) => {
                tracing::warn!(%error, "firmware dissolve unavailable, showing wallpaper directly");
                None
            }
        }
    }

    pub fn new(renderer: &mut GlesRenderer, pixels: &RgbaImage) -> io::Result<Self> {
        let size = Size::from((
            i32::try_from(pixels.width()).map_err(io::Error::other)?,
            i32::try_from(pixels.height()).map_err(io::Error::other)?,
        ));
        let texture = TextureBuffer::from_memory(
            renderer,
            pixels,
            Fourcc::Abgr8888,
            (size.w, size.h),
            false,
            1,
            Transform::Normal,
            None,
        )
        .map_err(io::Error::other)?;
        let program = renderer
            .compile_custom_texture_shader(
                include_str!("dissolve.glsl"),
                &[UniformName::new("progress", UniformType::_1f)],
            )
            .map_err(io::Error::other)?;
        Ok(Self {
            texture,
            program,
            size,
            start: None,
        })
    }

    pub fn presented(&mut self) {
        if self.start.is_none() {
            self.start = Some(Instant::now());
            tracing::info!("firmware dissolve started");
        }
    }

    pub fn live_frame(&self) -> Option<SceneElement> {
        let elapsed = self.start.map_or(Duration::ZERO, |start| start.elapsed());
        (elapsed < DURATION).then(|| self.frame(elapsed))
    }

    pub fn frame(&self, elapsed: Duration) -> SceneElement {
        let image = TextureRenderElement::from_texture_buffer(
            (0., 0.),
            &self.texture,
            None,
            Some(Rectangle::from_size(self.size.to_f64())),
            Some(self.size),
            Kind::Unspecified,
        );
        SceneElement::Firmware(TextureShaderElement::new(
            image,
            self.program.clone(),
            vec![Uniform::new(
                "progress",
                UniformValue::_1f(elapsed.div_duration_f32(DURATION)),
            )],
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_firmware_to_widescreen() -> io::Result<()> {
        let white = Rgba([255; 4]);
        let black = Rgba([0, 0, 0, 255]);
        let screen = RgbaImage::from_pixel(2, 2, white);
        let fit = project(screen.clone(), (8, 4), "fit")?;
        assert_eq!(fit.dimensions(), (8, 4));
        assert_eq!(fit[(1, 0)], black);
        assert_eq!(fit[(2, 0)], white);
        assert_eq!(fit[(6, 3)], black);
        let stretch = project(screen.clone(), (8, 4), "stretch")?;
        assert_eq!(stretch, RgbaImage::from_pixel(8, 4, white));
        let center = project(screen, (8, 4), "center")?;
        assert_eq!(center[(3, 0)], black);
        assert_eq!(center[(3, 1)], white);
        assert_eq!(center[(5, 1)], black);
        Ok(())
    }

    #[test]
    fn places_bmp_at_firmware_offsets_without_flipping_or_clipping() -> io::Result<()> {
        let run = tempfile::tempdir()?;
        let root = run.path().join("firmware");
        let bgrt = root.join("acpi/bgrt");
        fs::create_dir_all(&bgrt)?;
        fs::create_dir(root.join("boot_params"))?;
        let mut data = [0; 0x16];
        data[0x12] = 5;
        data[0x14] = 4;
        fs::write(root.join("boot_params/data"), data)?;
        for (key, value) in [
            ("type", "0"),
            ("status", "1"),
            ("xoffset", "3"),
            ("yoffset", "1"),
        ] {
            fs::write(bgrt.join(key), value)?;
        }
        let red = Rgba([255, 0, 0, 255]);
        let blue = Rgba([0, 0, 255, 255]);
        let mut logo = RgbaImage::from_pixel(2, 2, red);
        logo.put_pixel(0, 1, blue);
        logo.save_with_format(bgrt.join("image"), ImageFormat::Bmp)
            .map_err(io::Error::other)?;
        let screen = firmware(&bgrt, &root.join("boot_params/data"))?;
        assert_eq!(screen.dimensions(), (5, 4));
        assert_eq!(screen[(2, 1)], Rgba([0, 0, 0, 255]));
        assert_eq!(screen[(3, 1)], red);
        assert_eq!(screen[(3, 2)], blue);
        fs::write(bgrt.join("status"), "0")?;
        assert!(firmware(&bgrt, &root.join("boot_params/data")).is_err());
        fs::write(bgrt.join("status"), "1")?;
        fs::write(bgrt.join("xoffset"), "4")?;
        assert!(firmware(&bgrt, &root.join("boot_params/data")).is_err());
        Ok(())
    }
}
