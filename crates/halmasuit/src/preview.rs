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

enum Scene {
    Shader(Box<ShaderBackend>),
    Hexrain(Box<crate::wallpaper::hexrain::Hexrain>),
}

impl Scene {
    fn load(renderer: &mut GlesRenderer, path: &Path) -> io::Result<Self> {
        let cfg = if path.is_dir() {
            WallpaperConfig::Hexrain {
                source: path.to_owned(),
                uniforms: std::collections::HashMap::new(),
            }
        } else if path.extension().is_some_and(|ext| ext == "json") {
            config::from_json_file(path)?
        } else {
            config::infer_from_path(path.to_owned())
        };
        match cfg {
            WallpaperConfig::Shader { source, uniforms } => {
                ShaderBackend::new(renderer, &source, uniforms)
                    .map(Box::new)
                    .map(Self::Shader)
            }
            WallpaperConfig::Hexrain { source, uniforms } => {
                crate::wallpaper::hexrain::Hexrain::new(renderer, &source, uniforms)
                    .map(Box::new)
                    .map(Self::Hexrain)
            }
            _ => Err(io::Error::other("expected a shader or Hexrain bundle")),
        }
    }

    fn frame(
        &mut self,
        renderer: &mut GlesRenderer,
        viewport: Rectangle<i32, Logical>,
        canvas: Size<i32, Logical>,
        at: Duration,
        frame: i32,
        hz: u16,
    ) -> io::Result<SceneElement> {
        match self {
            Self::Shader(shader) => Ok(shader.frame(
                viewport,
                canvas,
                at,
                if frame == 0 { 0. } else { 1. / f32::from(hz) },
                frame,
            )),
            Self::Hexrain(shader) => shader.frame(renderer, viewport, canvas, at),
        }
    }
}

// The preview never takes the seat. A named EGL device lets a headless
// benchmark use NVIDIA, whose driver lacks EGL_MESA_platform_surfaceless.
fn preview_renderer() -> io::Result<GlesRenderer> {
    let Some(node) = std::env::var_os("HALMASUIT_PREVIEW_RENDER_NODE") else {
        return create_renderer(EGLSurfacelessDisplay);
    };
    let path = fs::canonicalize(node)?;
    let device = smithay::backend::egl::EGLDevice::enumerate()
        .map_err(io::Error::other)?
        .find(|d| d.render_device_path().is_ok_and(|p| p == path))
        .ok_or_else(|| io::Error::other(format!("no EGL device for {}", path.display())))?;
    create_renderer(device)
}

// Draw a fixed instant through the same texture/composition path used by DRM.
// Keep the heads alive together so cross-output texture reuse is observable.
fn still(
    dma: bool,
    path: &Path,
    out: &Path,
    args: impl Iterator<Item = std::ffi::OsString>,
) -> io::Result<()> {
    let args = args.collect::<Vec<_>>();
    let [dims, heads, ms, extra @ ..] = args.as_slice() else {
        return Err(io::Error::other(
            "expected head size, head count and milliseconds",
        ));
    };
    let (w, h) = resolution(&dims.to_string_lossy())?;
    let count = heads
        .to_string_lossy()
        .parse::<std::num::NonZeroU16>()
        .map_err(io::Error::other)?
        .get();
    let ms = ms
        .to_string_lossy()
        .parse::<u32>()
        .map_err(io::Error::other)?;
    let width = w
        .checked_mul(u32::from(count))
        .ok_or_else(|| io::Error::other("canvas width overflow"))?;
    let dim = |n| i32::try_from(n).map_err(io::Error::other);
    let size = Size::from((dim(w)?, dim(h)?));
    let canvas = Size::from((dim(width)?, size.h));
    let output = output(size);
    let (mut renderer, mut probe) = if dma {
        let (renderer, probe) = crate::drm::feed::preview::Probe::open()?;
        (renderer, Some(probe))
    } else {
        (preview_renderer()?, None)
    };
    let mut scene = Scene::load(&mut renderer, path)?;
    match (&mut scene, extra) {
        (_, []) => {}
        (Scene::Hexrain(hexrain), [stage]) => {
            hexrain.preview_stage(stage.to_string_lossy().parse().map_err(io::Error::other)?)?;
        }
        _ => return Err(io::Error::other("expected an optional Hexrain stage")),
    }
    let at = Duration::from_millis(u64::from(ms));
    let frame = i32::try_from((u64::from(ms) * 60 + 500) / 1000).map_err(io::Error::other)?;
    let elements = (0..count)
        .map(|head| {
            let viewport = Rectangle::new((i32::from(head) * size.w, 0).into(), size);
            scene.frame(&mut renderer, viewport, canvas, at, frame, 60)
        })
        .collect::<io::Result<Vec<_>>>()?;
    let mut image = image::RgbaImage::new(width, h);
    for (head, element) in (0..count).zip(elements) {
        let clear = if dma {
            crate::drm::xrgb_le_to_color32f(crate::HALMASUIT_BRAND_CLEAR)
        } else {
            Color32F::BLACK
        };
        let (mut bytes, _, _) = read_frame_rgba(
            &mut renderer,
            &output,
            std::slice::from_ref(&element),
            clear,
        )?;
        if let Some(probe) = &mut probe {
            let pixels = probe.transfer(&mut renderer, &output, element)?;
            // The reference is a scanout image. XRGB has no alpha
            // channel, and its importer must return fully opaque pixels.
            for pixel in bytes.as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
            if let Some(idx) = bytes.iter().zip(&pixels).position(|(a, b)| a != b) {
                return Err(io::Error::other(format!(
                    "DMA mismatch on head {head} at byte {idx}: expected {}, got {}",
                    bytes[idx], pixels[idx],
                )));
            }
        }
        let tile = image::RgbaImage::from_raw(w, h, bytes)
            .ok_or_else(|| io::Error::other("invalid RGBA layout"))?;
        image::imageops::replace(&mut image, &tile, i64::from(head) * i64::from(w), 0);
    }
    image.save(out).map_err(io::Error::other)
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
    if run == Path::new("--profile") {
        return profile::run(&wallpaper, args);
    }
    let out = path()?;
    let dma = run == Path::new("--wallpaper-dma");
    if dma || run == Path::new("--wallpaper") {
        return still(dma, &wallpaper, &out, args);
    }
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
    let mut renderer = preview_renderer()?;
    let mut shader = Scene::load(&mut renderer, &wallpaper)?;
    let dissolve = Dissolve::new(&mut renderer, &pixels)?;

    fs::create_dir_all(&out)?;
    for ms in times {
        let instant = Duration::from_millis(u64::from(ms));
        let frame = i32::try_from((u64::from(ms) * 60 + 500) / 1000).map_err(io::Error::other)?;
        let wallpaper = shader.frame(
            &mut renderer,
            Rectangle::from_size(size),
            size,
            instant,
            frame,
            60,
        )?;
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

// The preview feature and this source file are excluded from both installed
// builds. Keep the timer entirely outside the compositor and its frame loop.
mod profile {
    use std::ffi::CStr;
    use std::io;
    use std::num::NonZeroU16;
    use std::path::Path;
    use std::time::Instant;

    use serde_json::{Value, json};
    use smithay::backend::allocator::Fourcc;
    use smithay::backend::egl::EGLDevice;
    use smithay::backend::renderer::damage::OutputDamageTracker;
    use smithay::backend::renderer::gles::{GlesRenderer, GlesTarget, GlesTexture, ffi};
    use smithay::backend::renderer::{Bind, Color32F, Offscreen};
    use smithay::utils::{Rectangle, Transform};

    use super::{Scene, preview_renderer};

    const WIDTH: i32 = 2560;
    const HEIGHT: i32 = 1440;
    const HZ: u16 = 120;
    const WARMUP: u16 = 4;

    struct Head<'a> {
        x: i32,
        target: GlesTarget<'a>,
        damage: OutputDamageTracker,
    }

    #[derive(Clone, Copy)]
    enum Turn {
        Boot,
        Login,
    }

    impl Turn {
        // Sample the midpoint of each interval, including for a single pair.
        // Both outputs see one stage and one instant of the shared clock.
        fn point(self, frame: u16, pairs: u16) -> (f32, std::time::Duration) {
            let (stage, start) = match self {
                Self::Boot => (1., 5.25),
                Self::Login => (2., 11.25),
            };
            let progress = (f32::from(frame) + 0.5) / f32::from(pairs);
            (
                stage + progress,
                std::time::Duration::from_secs_f64(3.0_f64.mul_add(f64::from(progress), start)),
            )
        }
    }

    #[test]
    fn turn_samples_cover_the_interval_between_resting_stages() {
        for (turn, start, ms) in [(Turn::Boot, 1., 5250_u128), (Turn::Login, 2., 11250)] {
            let (stage, at) = turn.point(0, 1);
            assert_eq!(stage, start + 0.5);
            assert_eq!(at.as_millis(), ms + 1500);
            let mut previous = start;
            for i in 0..120 {
                let (stage, _) = turn.point(i, 120);
                assert!(previous < stage && stage < start + 1.);
                previous = stage;
            }
        }
    }

    // A pair is an accounting unit. Both draws use the same scene time.
    // No frame clock, readback, target allocation or waits in this loop.
    fn draw(
        renderer: &mut GlesRenderer,
        heads: &mut [Head<'_>; 2],
        scene: &mut Option<Scene>,
        turn: Option<Turn>,
        pairs: u16,
    ) -> io::Result<u32> {
        let mut submitted = 0;
        for frame in 0..pairs {
            let at = if let Some(turn) = turn {
                let Some(Scene::Hexrain(hexrain)) = scene else {
                    return Err(io::Error::other(
                        "transition profiling requires a Hexrain bundle",
                    ));
                };
                let (stage, at) = turn.point(frame, pairs);
                hexrain.preview_stage(stage)?;
                at
            } else {
                std::time::Duration::from_secs_f64(f64::from(frame) / f64::from(HZ))
            };
            for head in &mut *heads {
                let element = scene
                    .as_mut()
                    .map(|program| {
                        program.frame(
                            renderer,
                            Rectangle::new((head.x, 0).into(), (WIDTH, HEIGHT).into()),
                            (2 * WIDTH, HEIGHT).into(),
                            at,
                            i32::from(frame),
                            HZ,
                        )
                    })
                    .transpose()?;
                // Age zero forces full damage even on repeated identical clears.
                let result = head
                    .damage
                    .render_output(
                        renderer,
                        &mut head.target,
                        0,
                        element.as_slice(),
                        Color32F::BLACK,
                    )
                    .map_err(io::Error::other)?;
                if result.damage.is_none() {
                    return Err(io::Error::other("profile render was skipped"));
                }
                submitted += 1;
            }
        }
        Ok(submitted)
    }

    #[expect(
        unsafe_code,
        reason = "GLES driver identity and timer capability via Smithay"
    )]
    fn device(gl: &ffi::Gles2) -> (Value, i32) {
        // SAFETY: Called inside with_context. Copy each GL-owned NUL-terminated
        // string before leaving the current context.
        let string = |name| unsafe {
            let ptr = gl.GetString(name);
            if ptr.is_null() {
                return String::new();
            }
            CStr::from_ptr(ptr.cast()).to_string_lossy().into_owned()
        };
        let mut bits = 0;
        if string(ffi::EXTENSIONS)
            .split_ascii_whitespace()
            .any(|ext| ext == "GL_EXT_disjoint_timer_query")
        {
            // SAFETY: Extension advertised and one GLint of writable storage.
            unsafe {
                gl.GetQueryivEXT(
                    ffi::TIME_ELAPSED_EXT,
                    ffi::QUERY_COUNTER_BITS_EXT,
                    &raw mut bits,
                );
            }
        }
        (
            json!({
                "renderer": string(ffi::RENDERER),
                "version": string(ffi::VERSION),
                "timer_bits": bits,
            }),
            bits,
        )
    }

    #[expect(
        unsafe_code,
        reason = "one GLES elapsed query and completion barrier per sample"
    )]
    fn sample(
        renderer: &mut GlesRenderer,
        heads: &mut [Head<'_>; 2],
        scene: &mut Option<Scene>,
        turn: Option<Turn>,
        pairs: u16,
        bits: i32,
    ) -> io::Result<Value> {
        draw(renderer, heads, scene, turn, WARMUP)?;
        let mut query = 0;
        let mut disjoint = 0;
        // SAFETY: All calls run in the same current Smithay context, with
        // storage for one object/result. Only use EXT when the timer has bits.
        renderer
            .with_context(|gl| unsafe {
                gl.Finish();
                if bits > 0 {
                    gl.GenQueriesEXT(1, &raw mut query);
                    gl.GetIntegerv(ffi::GPU_DISJOINT_EXT, &raw mut disjoint);
                    gl.BeginQueryEXT(ffi::TIME_ELAPSED_EXT, query);
                }
            })
            .map_err(io::Error::other)?;

        let start = Instant::now();
        let result = draw(renderer, heads, scene, turn, pairs);
        let submit_ns = start.elapsed().as_nanos();
        // SAFETY: Close and release the single query even on draw error.
        let (wall_ns, gl_ns, error) = renderer
            .with_context(|gl| unsafe {
                if bits > 0 {
                    gl.EndQueryEXT(ffi::TIME_ELAPSED_EXT);
                }
                gl.Finish();
                let wall_ns = start.elapsed().as_nanos();
                let mut elapsed = 0;
                if bits > 0 {
                    gl.GetQueryObjectui64vEXT(query, ffi::QUERY_RESULT_EXT, &raw mut elapsed);
                    gl.GetIntegerv(ffi::GPU_DISJOINT_EXT, &raw mut disjoint);
                    gl.DeleteQueriesEXT(1, &raw const query);
                }
                (wall_ns, elapsed, gl.GetError())
            })
            .map_err(io::Error::other)?;
        let submissions = result?;
        if error != ffi::NO_ERROR {
            return Err(io::Error::other(format!("profile GL error {error:#x}")));
        }
        let valid = bits > 0 && disjoint == 0 && wall_ns < (1_u128 << bits);
        Ok(json!({
            "submissions": submissions, "submit_ns": submit_ns, "wall_ns": wall_ns,
            "gl_elapsed_ns": valid.then_some(gl_ns), "disjoint": disjoint != 0,
        }))
    }

    pub(super) fn run(
        dir: &Path,
        args: impl Iterator<Item = std::ffi::OsString>,
    ) -> io::Result<()> {
        let args = args.collect::<Vec<_>>();
        let [pairs, rounds, mode @ ..] = args.as_slice() else {
            return Err(io::Error::other("expected pair and round counts"));
        };
        let count = |s: &std::ffi::OsString| {
            s.to_string_lossy()
                .parse::<NonZeroU16>()
                .map(NonZeroU16::get)
                .map_err(io::Error::other)
        };
        let (pairs, rounds) = (count(pairs)?, count(rounds)?);
        let mut renderer = preview_renderer()?;
        let (mut device, bits) = renderer.with_context(device).map_err(io::Error::other)?;
        let egl = EGLDevice::device_for_display(renderer.egl_context().display()).ok();
        device["mesa_software"] = json!(egl.as_ref().map(EGLDevice::is_software));
        let (turn, mut cases) = match mode {
            [] => {
                let cheap = Scene::load(&mut renderer, &dir.join("cheap.glsl"))?;
                let hexrain = Scene::load(&mut renderer, &dir.join("hexrain.json"))?;
                let mut cases = vec![
                    ("clear", None),
                    ("cheap", Some(cheap)),
                    ("hexrain", Some(hexrain)),
                ];

                let bundle = dir.join("multipass");
                if bundle.is_dir() {
                    cases.push(("multipass", Some(Scene::load(&mut renderer, &bundle)?)));
                }
                (None, cases)
            }
            [name] => {
                let (label, turn) = match name.to_str() {
                    Some("boot") => ("boot", Some(Turn::Boot)),
                    Some("login") => ("login", Some(Turn::Login)),
                    Some("desktop") => ("desktop", None),
                    _ => return Err(io::Error::other("expected boot, login or desktop")),
                };
                (turn, vec![(label, Some(Scene::load(&mut renderer, dir)?))])
            }
            _ => return Err(io::Error::other("expected at most one profile mode")),
        };

        let mut texture = || {
            Offscreen::<GlesTexture>::create_buffer(
                &mut renderer,
                Fourcc::Abgr8888,
                (WIDTH, HEIGHT).into(),
            )
            .map_err(io::Error::other)
        };
        let (mut left, mut right) = (texture()?, texture()?);
        let mut heads = [
            Head {
                x: 0,
                target: renderer.bind(&mut left).map_err(io::Error::other)?,
                damage: OutputDamageTracker::new((WIDTH, HEIGHT), 1.0, Transform::Normal),
            },
            Head {
                x: WIDTH,
                target: renderer.bind(&mut right).map_err(io::Error::other)?,
                damage: OutputDamageTracker::new((WIDTH, HEIGHT), 1.0, Transform::Normal),
            },
        ];
        let mut samples = Vec::new();
        for round in 1..=rounds {
            for (name, scene) in &mut cases {
                let mut timing = sample(&mut renderer, &mut heads, scene, turn, pairs, bits)?;
                timing["case"] = json!(*name);
                timing["round"] = json!(round);
                samples.push(timing);
            }
            cases.rotate_left(1);
        }
        let head_count = heads.len();
        drop(heads);
        println!(
            "{}",
            json!({
                "device": device, "head_size": [WIDTH, HEIGHT], "heads": head_count,
                "scene_hz": turn.map_or_else(|| json!(HZ), |_| json!(f64::from(pairs) / 3.)),
                "warmup_pairs": WARMUP, "pairs": pairs, "samples": samples,
            })
        );
        Ok(())
    }
}
