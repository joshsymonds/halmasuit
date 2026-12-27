//! Offline firmware-to-wallpaper preview. No seat, DRM master or broker.
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use smithay::backend::egl::native::EGLSurfacelessDisplay;
use smithay::backend::renderer::Color32F;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::utils::{Logical, Rectangle, Size};

use crate::drm::{SceneElement, create_renderer};
use crate::offscreen::read_frame_rgba;
use crate::wallpaper::dissolve::{DISSOLVE_MS, Dissolve, firmware, project};
use crate::wallpaper::{ShaderBackend, WallpaperConfig, config};

const USAGE: &str = "usage: just preview RUN SHADER OUT [WIDTHxHEIGHT fit|stretch|center] [MS ...]";

fn resolution(resolution: &str) -> io::Result<(u32, u32)> {
    let (width, height) = resolution
        .split_once('x')
        .ok_or_else(|| io::Error::other(USAGE))?;
    let dimension = |s: &str| {
        s.parse::<u32>()
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| io::Error::other(USAGE))
    };
    let (width, height) = (dimension(width)?, dimension(height)?);
    Ok((width, height))
}

fn output(size: Size<i32, Logical>) -> Output {
    let output = Output::new(
        "preview".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "halmasuit".into(),
            model: "surfaceless".into(),
            serial_number: String::new(),
        },
    );
    let mode = Mode {
        size: (size.w, size.h).into(),
        refresh: 60_000,
    };
    output.change_current_state(Some(mode), None, None, None);
    output
}

fn shader(renderer: &mut GlesRenderer, path: &Path) -> io::Result<ShaderBackend> {
    let cfg = if path.extension().is_some_and(|ext| ext == "json") {
        config::from_json_file(path)?
    } else {
        config::infer_from_path(path.to_owned())
    };
    let WallpaperConfig::Shader { source, uniforms } = cfg else {
        return Err(io::Error::other(
            "expected a GLSL shader or shader wallpaper JSON",
        ));
    };
    ShaderBackend::new(renderer, &source, uniforms)
}

pub fn run() -> io::Result<()> {
    if nix::unistd::Uid::effective().is_root() {
        return Err(io::Error::other("run the preview as your desktop user"));
    }
    let mut args = std::env::args_os().skip(2);
    let mut path = || {
        args.next()
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other(USAGE))
    };
    let run = path()?;
    let wallpaper = path()?;
    let out = path()?;
    let mut args = args.peekable();
    let root = run.join("firmware");
    let mut pixels = firmware(&root.join("acpi/bgrt"), &root.join("boot_params/data"))?;
    if let Some(dims) = args.next_if(|arg| arg.to_string_lossy().contains('x')) {
        let geometry = args.next().ok_or_else(|| io::Error::other(USAGE))?;
        pixels = project(
            pixels,
            resolution(&dims.to_string_lossy())?,
            &geometry.to_string_lossy(),
        )?;
    }
    let mut times = args
        .map(|t| t.to_string_lossy().parse::<u32>().map_err(io::Error::other))
        .collect::<io::Result<Vec<_>>>()?;
    if times.is_empty() {
        times = vec![0, DISSOLVE_MS / 2, DISSOLVE_MS];
    }

    let size = Size::from((
        i32::try_from(pixels.width()).map_err(io::Error::other)?,
        i32::try_from(pixels.height()).map_err(io::Error::other)?,
    ));
    let output = output(size);
    let mut renderer = create_renderer(EGLSurfacelessDisplay)?;
    let shader = shader(&mut renderer, &wallpaper)?;
    let dissolve = Dissolve::new(&mut renderer, &pixels)?;

    fs::create_dir_all(&out)?;
    for ms in times {
        let seconds = Duration::from_millis(u64::from(ms)).as_secs_f32();
        let frame = i32::try_from((u64::from(ms) * 60 + 500) / 1000).map_err(io::Error::other)?;
        let wallpaper = shader.frame(
            Rectangle::from_size(size),
            size,
            seconds,
            if frame == 0 { 0. } else { 1. / 60. },
            frame,
        );
        let scene = [
            dissolve.frame(Duration::from_millis(u64::from(ms))),
            wallpaper,
        ];
        let read = |renderer: &mut GlesRenderer, layers: &[SceneElement]| {
            read_frame_rgba(renderer, &output, layers, Color32F::BLACK).map(|(rgba, _, _)| rgba)
        };
        let rgba = read(&mut renderer, &scene)?;
        if ms == 0 && rgba != pixels.as_raw().as_slice() {
            return Err(io::Error::other(
                "first frame differs from reconstructed firmware",
            ));
        }
        if ms == DISSOLVE_MS && rgba != read(&mut renderer, &scene[1..])? {
            return Err(io::Error::other(
                "final frame differs from unobscured wallpaper",
            ));
        }
        image::save_buffer(
            out.join(format!("{ms:06}.png")),
            &rgba,
            pixels.width(),
            pixels.height(),
            image::ColorType::Rgba8,
        )
        .map_err(io::Error::other)?;
    }
    Ok(())
}
