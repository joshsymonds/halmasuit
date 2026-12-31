//! One synchronized offscreen draw per sample, including all heads.
//! No readback, JSON processing or shader compilation inside the timer.
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use image::RgbaImage;
use serde_json::{Value, json};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{Bind, Color32F, ExportMem, Offscreen};
use smithay::utils::{Rectangle, Transform};

use super::super::Layout;
use super::timeline::Clip;
use super::{Edits, HELP, Manifest, isolation};
use crate::studio_gl::{Timing, identity, measure, preview_renderer};
use crate::wallpaper::hexrain::Hexrain;

type Flags<'a> = BTreeMap<&'a str, &'a str>;

struct Options {
    layout: Layout,
    hz: u16,
    frames: u16,
    warmup: u16,
    samples: bool,
    progress: Option<f64>,
    ms: Option<u32>,
}

fn parse_u16(flags: &mut Flags<'_>, key: &str, default: u16, min: u16) -> io::Result<u16> {
    let n = flags.remove(key).map_or(Some(default), |s| s.parse().ok());
    n.filter(|v| *v >= min)
        .ok_or_else(|| io::Error::other(format!("invalid {key}")))
}

impl Options {
    fn parse(flags: &mut Flags<'_>, profile: bool, login: bool) -> io::Result<Self> {
        let (width, height) = flags
            .remove("--size")
            .unwrap_or("1280x720")
            .split_once('x')
            .ok_or_else(|| io::Error::other("expected --size WIDTHxHEIGHT"))?;
        let size = (
            width.parse().map_err(io::Error::other)?,
            height.parse().map_err(io::Error::other)?,
        );
        let layout = Layout::new(size, parse_u16(flags, "--heads", 1, 1)?)?;
        let hz = parse_u16(flags, "--hz", 120, 1)?;
        let progress = match flags.remove("--progress") {
            Some("auto") if profile => None,
            None if login && profile => None,
            None if login => Some(0.5),
            None => Some(1.),
            Some(s) => Some(
                s.parse::<f64>()
                    .ok()
                    .filter(|v| (0.0..=1.).contains(v))
                    .ok_or_else(|| {
                        io::Error::other("expected progress in 0..1 or auto for profiling")
                    })?,
            ),
        };
        let ms = flags
            .remove("--ms")
            .map(str::parse)
            .transpose()
            .map_err(io::Error::other)?;
        let frames = if profile {
            parse_u16(flags, "--frames", 120, 1)?
        } else {
            1
        };
        let warmup = if profile {
            parse_u16(flags, "--warmup", 8, 0)?
        } else {
            0
        };
        let samples = profile && flags.remove("--samples").is_some();
        Ok(Self {
            layout,
            hz,
            frames,
            warmup,
            samples,
            progress,
            ms,
        })
    }

    fn point(&self, clip: &Clip, index: u16) -> io::Result<Point> {
        let progress = self
            .progress
            .unwrap_or_else(|| (f64::from(index) + 0.5) / f64::from(self.frames));
        let advance = if self.progress.is_some() {
            f64::from(index) * 1000. / f64::from(self.hz)
        } else {
            0.
        };
        let (values, at) = clip.point(progress, self.ms, advance)?;
        Ok(Point {
            values,
            at,
            progress,
        })
    }
}

struct Point {
    values: Value,
    at: Duration,
    progress: f64,
}

impl Point {
    fn describe(&self) -> Value {
        json!({"progress":self.progress,"stage":self.values["stage"],"clock_ns":self.at.as_nanos()})
    }
}

struct Render {
    renderer: GlesRenderer,
    device: Value,
    bits: i32,
    scene: Hexrain,
    targets: Vec<(GlesTexture, OutputDamageTracker)>,
    layout: Layout,
    previous: Value,
}

impl Render {
    fn new(bundle: &Path, layout: Layout) -> io::Result<Self> {
        let mut renderer = preview_renderer()?;
        crate::audit_renderer()?;
        let (device, bits) = identity(&mut renderer)?;
        let scene = Hexrain::new(&mut renderer, bundle, std::collections::HashMap::new())?;
        let size = (i32::from(layout.width), i32::from(layout.height));
        let mut targets = Vec::new();
        for _ in 0..layout.heads {
            let texture = renderer
                .create_buffer(Fourcc::Abgr8888, size.into())
                .map_err(io::Error::other)?;
            targets.push((
                texture,
                OutputDamageTracker::new(size, 1., Transform::Normal),
            ));
        }
        Ok(Self {
            renderer,
            device,
            bits,
            scene,
            targets,
            layout,
            previous: Value::Null,
        })
    }

    fn draw(&mut self, manifest: &Manifest, point: &Point) -> io::Result<Timing> {
        // Retain grids, uniform storage and pipeline across stage-only changes.
        if self.previous["stage"] != point.values["stage"] {
            self.previous["stage"] = point.values["stage"].clone();
        }
        if let Some(progress) = point.values.get("shutdown_progress") {
            self.previous["shutdown_progress"] = progress.clone();
        }
        if self.previous != point.values {
            self.scene.preview_scene(&manifest.scene(&point.values)?)?;
            self.previous = point.values.clone();
        }
        // Even identical clock samples must redraw the passes, never reuse a cached image.
        self.scene.preview_motion(&point.values)?;
        let w = i32::from(self.layout.width);
        let size = (w, i32::from(self.layout.height));
        let canvas = (w * i32::from(self.layout.heads), size.1).into();
        let ((), timing) = measure(&mut self.renderer, self.bits, |renderer| {
            for (i, (texture, damage)) in (0_i32..).zip(&mut self.targets) {
                let viewport = Rectangle::new((i * w, 0).into(), size.into());
                let element = self.scene.frame(renderer, viewport, canvas, point.at)?;
                let mut fb = renderer.bind(texture).map_err(io::Error::other)?;
                let result = damage
                    .render_output(renderer, &mut fb, 0, &[element], Color32F::BLACK)
                    .map_err(io::Error::other)?;
                drop(fb);
                if result.damage.is_none() {
                    return Err(io::Error::other("profile draw skipped"));
                }
            }
            Ok(())
        })?;
        Ok(timing)
    }

    fn capture(&mut self, path: &Path) -> io::Result<()> {
        let Layout {
            width,
            height,
            heads,
        } = self.layout;
        let (w, h) = (u32::from(width), u32::from(height));
        let mut image = RgbaImage::new(w * u32::from(heads), h);
        for (i, (texture, _)) in (0_i64..).zip(&mut self.targets) {
            let fb = self.renderer.bind(texture).map_err(io::Error::other)?;
            let area = Rectangle::from_size((i32::from(width), i32::from(height)).into());
            let map = self
                .renderer
                .copy_framebuffer(&fb, area, Fourcc::Abgr8888)
                .map_err(io::Error::other)?;
            drop(fb);
            let pixels = self.renderer.map_texture(&map).map_err(io::Error::other)?;
            let head = RgbaImage::from_raw(w, h, pixels.to_vec())
                .ok_or_else(|| io::Error::other("invalid GLES readback"))?;
            image::imageops::replace(&mut image, &head, i * i64::from(w), 0);
        }
        image.save(path).map_err(io::Error::other)
    }
}

pub(super) fn stats(mut samples: Vec<(u16, u128)>, hz: u16) -> Value {
    if samples.is_empty() {
        return Value::Null;
    }
    let count = samples.len();
    let slowest = samples.iter().max_by_key(|(_, n)| *n).map(|(i, _)| *i);
    samples.sort_unstable_by_key(|(_, n)| *n);
    let at = |p: usize| samples[(count * p).div_ceil(100) - 1].1;
    let over = samples
        .iter()
        .filter(|&&(_, n)| n * u128::from(hz) > 1_000_000_000)
        .count();
    json!({"count":count,"p50_ns":at(50),"p95_ns":at(95),"p99_ns":at(99),
        "max_ns":at(100),"slowest_index":slowest,"over_budget":over})
}

// No Studio window can share a runtime when XDG_RUNTIME_DIR is unset.
// A configured runtime must pass the same checks as an attached job.
fn offline_lease(
    acquire: fn(&AtomicBool) -> io::Result<std::fs::File>,
) -> io::Result<Option<std::fs::File>> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(|_| acquire(&AtomicBool::new(false)))
        .transpose()
}

fn profile(
    render: &mut Render,
    manifest: &Manifest,
    clip: &Clip,
    opts: &Options,
    change: Option<(&str, &Value)>,
) -> io::Result<Value> {
    let mut submit = Vec::new();
    let mut wall = Vec::new();
    let mut gpu = Vec::new();
    let mut disjoint = 0;
    let mut samples = Vec::new();
    for (warmup, n) in [(true, opts.warmup), (false, opts.frames)] {
        for i in 0..n {
            let mut point = opts.point(clip, i % opts.frames)?;
            if let Some((key, value)) = change {
                point.values[key] = value.clone();
            }
            let timing = {
                let _sample = offline_lease(isolation::sample)?;
                render.draw(manifest, &point)?
            };
            if warmup {
                continue;
            }
            let elapsed = timing.gl_elapsed_ns;
            submit.push((i, timing.submit_ns));
            wall.push((i, timing.wall_ns));
            if let Some(ns) = elapsed {
                gpu.push((i, u128::from(ns)));
            }
            if timing.disjoint {
                disjoint += 1;
            }
            if opts.samples {
                samples.push(
                    json!({"index":i,"point":point.describe(),"submit_ns":timing.submit_ns,
                    "wall_ns":timing.wall_ns,"gpu_ns":elapsed,"disjoint":timing.disjoint}),
                );
            }
        }
    }
    let mut report = json!({"submit":stats(submit,opts.hz),"wall":stats(wall,opts.hz),
        "gpu":stats(gpu,opts.hz),"disjoint":disjoint});
    if let Some((_, v)) = change {
        report["value"] = v.clone();
    }
    if opts.samples {
        report["samples"] = json!(samples);
    }
    Ok(report)
}

fn sweep(
    manifest: &Manifest,
    key: &str,
    range: &str,
    flags: &mut Flags<'_>,
) -> io::Result<Vec<Value>> {
    let (start, end) = range
        .split_once("..")
        .ok_or_else(|| io::Error::other("expected MIN..MAX"))?;
    expand_sweep(manifest, key, start, end, flags.remove("--step"))
}

pub(super) fn expand_sweep(
    manifest: &Manifest,
    key: &str,
    start: &str,
    end: &str,
    step: Option<&str>,
) -> io::Result<Vec<Value>> {
    let c = manifest.control(key)?;
    let invalid = || {
        io::Error::other(
            "expected ascending numeric MIN..MAX and a positive step (at most 101 values)",
        )
    };
    let number = |raw: &str| {
        c.parse(raw)?
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(invalid)
    };
    let (lo, hi) = (number(start)?, number(end)?);
    let step = match step {
        Some(step) => number(step)?,
        None => c.step.ok_or_else(invalid)?,
    };
    if lo > hi
        || !step.is_finite()
        || step <= 0.
        || (c.kind == "integer" && step.fract() != 0.)
        || !c.valid(&json!(lo))
        || !c.valid(&json!(hi))
    {
        return Err(invalid());
    }
    let mut values = Vec::new();
    for i in 0..=101 {
        let value = f64::from(i).mul_add(step, lo);
        if value > hi && value - hi > step * 1e-9 {
            break;
        }
        if i == 101 {
            return Err(invalid());
        }
        let v = c.parse(&value.min(hi).to_string())?;
        if !c.valid(&v) {
            return Err(invalid());
        }
        values.push(v);
        if value >= hi {
            break;
        }
    }
    Ok(values)
}

use super::{
    jobs::Inputs,
    project::{PASSES, hexrain_files},
    scene::rain_overlay,
};

fn open_render<T>(
    draft: &Value,
    bundle: Option<&str>,
    result: &mut Value,
    open: impl FnOnce(&Path) -> io::Result<(T, bool)>,
) -> io::Result<T> {
    let native = super::export::native(draft)?;
    let files = hexrain_files(&draft["assets"]["hexrain"])?;
    let mut inputs = Inputs::default();
    let base = bundle.map_or_else(|| super::export::bundle(native), Into::into);
    result["bundle"] = json!(base);
    let edited;
    let root = if files.is_null() {
        &base
    } else {
        edited = rain_overlay(&base, files, &mut inputs)?;
        result["editedPasses"] = json!(
            PASSES
                .into_iter()
                .filter(|name| files.get(name).is_some())
                .collect::<Vec<_>>()
        );
        edited.path()
    };
    let (render, scaled_turns) = open(root)?;
    if native == scaled_turns {
        return Err(io::Error::other(
            "Hexrain bundle conflicts with draft nativeTurns",
        ));
    }
    result["nativeTurns"] = json!(native);
    Ok(render)
}

pub(super) fn run(
    manifest: &Manifest,
    edits: &Edits,
    words: &[&str],
    flags: Flags<'_>,
    draft: &Value,
) -> io::Result<Value> {
    run_with_renderer(manifest, edits, words, flags, draft, Render::new)
}

fn run_with_renderer(
    manifest: &Manifest,
    edits: &Edits,
    words: &[&str],
    mut flags: Flags<'_>,
    draft: &Value,
    open: impl FnOnce(&Path, Layout) -> io::Result<Render>,
) -> io::Result<Value> {
    let invalid = || io::Error::other(HELP);
    let phase = match words {
        ["seek", name] if !flags.contains_key("--phase") => *name,
        ["capture", file]
            if Path::new(file)
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("png")) =>
        {
            flags.remove("--phase").unwrap_or("desktop")
        }
        ["profile"] | ["sweep", _, _] => flags.remove("--phase").unwrap_or("desktop"),
        _ => return Err(invalid()),
    };
    let login = phase == "login";
    let clip = Clip::new(manifest, edits, if login { "desktop" } else { phase })?;
    let profiling = matches!(words[0], "profile" | "sweep");
    let selected = if profiling {
        None
    } else {
        flags
            .remove("--frame")
            .map(str::parse::<u16>)
            .transpose()
            .map_err(io::Error::other)?
    };
    if !profiling && (flags.contains_key("--warmup") || flags.contains_key("--samples")) {
        return Err(invalid());
    }
    let opts = Options::parse(&mut flags, profiling || selected.is_some(), login)?;
    if selected.is_some_and(|i| i >= opts.frames) {
        return Err(io::Error::other(
            "expected zero-based --frame below --frames",
        ));
    }
    let scan = match words {
        ["sweep", key, range] => Some((*key, sweep(manifest, key, range, &mut flags)?)),
        _ => None,
    };
    let bundle = flags.remove("--bundle");
    if !flags.is_empty() {
        return Err(invalid());
    }
    let first = opts.point(&clip, selected.unwrap_or(0))?;
    let mut result = json!({"format":"halmasuit-studio-measurement","version":1,"phase":clip.phase,"first":first.describe(),"values":first.values});
    if words[0] == "seek" {
        return Ok(result);
    }
    let _lease = if profiling {
        offline_lease(isolation::profile)?
    } else {
        offline_lease(|_| isolation::capture())?
    };
    let mut render = open_render(draft, bundle, &mut result, |root| {
        let render = open(root, opts.layout)?;
        let scaled = render.scene.scaled_turns();
        Ok((render, scaled))
    })?;
    let Layout {
        width,
        height,
        heads,
    } = opts.layout;
    result["device"] = render.device.clone();
    result["layout"] = json!({"width":width,"height":height,"heads":heads,"hz":opts.hz});
    if let ["capture", file] = words {
        render.draw(manifest, &first)?;
        render.capture(Path::new(file))?;
        result["capture"] = json!(file);
        return Ok(result);
    }
    result["measurement"] = json!({"mode":"offscreen_sync","progress":opts.progress,"fixed_ms":opts.ms,"frames":opts.frames,"warmup":opts.warmup,
        "budget_ns":1e9/f64::from(opts.hz),"last":opts.point(&clip,opts.frames-1)?.describe()});
    if let Some((key, values)) = scan {
        result["control"] = json!(key);
        result["sweep"] = Value::Array(
            values
                .iter()
                .map(|v| profile(&mut render, manifest, &clip, &opts, Some((key, v))))
                .collect::<io::Result<Vec<_>>>()?,
        );
    } else {
        result["profile"] = profile(&mut render, manifest, &clip, &opts, None)?;
    }
    Ok(result)
}

pub(super) fn compare(before: &Path, after: &Path) -> io::Result<Value> {
    let read = |path: &Path| {
        image::open(path)
            .map(image::DynamicImage::into_rgba8)
            .map_err(io::Error::other)
    };
    let (a, b) = (read(before)?, read(after)?);
    if a.dimensions() != b.dimensions() {
        return Err(io::Error::other("capture dimensions differ"));
    }
    let mut changed = 0_u64;
    let mut peak = 0;
    let mut total = 0_u64;
    for (left, right) in a.pixels().zip(b.pixels()) {
        changed += u64::from(left != right);
        for (x, y) in left.0.iter().zip(right.0) {
            let delta = x.abs_diff(y);
            peak = peak.max(delta);
            total += u64::from(delta);
        }
    }
    Ok(
        json!({"width":a.width(),"height":a.height(),"changed_pixels":changed,
        "max_channel_delta":peak,"sum_absolute_rgba":total}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backdrop::studio::MANIFEST;

    #[test]
    fn draft_passes_replace_only_selected_sources() -> io::Result<()> {
        use std::fs;
        let stock = tempfile::tempdir()?;
        for name in PASSES.into_iter().chain(["scene.json"]) {
            fs::write(stock.path().join(name), name)?;
        }
        let files = json!({"chrome_hexrain.frag":"edited", "chrome_hexrain_light.frag":"light"});
        let draft = json!({"nativeTurns":true,"assets":{"hexrain":{"files":files}}});
        let bundle = stock.path().to_str().unwrap();
        let mut report = json!({});
        open_render(&draft, Some(bundle), &mut report, |root| {
            for name in PASSES.into_iter().chain(["scene.json"]) {
                assert_eq!(
                    fs::read_to_string(root.join(name))?,
                    files[name].as_str().unwrap_or(name)
                );
                assert_eq!(fs::read_to_string(stock.path().join(name))?, name);
            }
            Ok(((), false))
        })?;
        assert_eq!(report["bundle"], bundle);
        assert_eq!(report["nativeTurns"], true);
        assert_eq!(
            report["editedPasses"],
            json!(["chrome_hexrain.frag", "chrome_hexrain_light.frag"])
        );
        let conflict = open_render(&draft, Some(bundle), &mut report, |_| Ok(((), true)));
        assert!(conflict.unwrap_err().to_string().contains("nativeTurns"));
        assert!(hexrain_files(&json!({"files":{"scene.json":"invalid"}})).is_err());
        Ok(())
    }

    #[test]
    fn nearest_rank_and_budget_count_use_valid_samples_and_original_indices() {
        assert!(stats(vec![], 120).is_null());
        let data = stats(vec![(0, 8_333_333), (2, 8_333_334), (4, 1)], 120);
        assert_eq!(data["p50_ns"], 8_333_333);
        assert_eq!(data["p99_ns"], 8_333_334);
        assert_eq!(data["slowest_index"], 2);
        assert_eq!(data["over_budget"], 1);
        let data = stats((1..=100_u16).map(|n| (n, u128::from(n))).collect(), 60);
        assert_eq!(data["p95_ns"], 95);
        assert_eq!(data["p99_ns"], 99);
    }

    #[test]
    fn sweep_checks_units_bounds_and_step_before_opening_egl() -> io::Result<()> {
        let spec: Manifest = serde_json::from_str(MANIFEST)?;
        let mut flags = Flags::new();
        assert_eq!(
            sweep(&spec, "frontSunCount", "0..3", &mut flags)?,
            vec![json!(0), json!(1), json!(2), json!(3)]
        );
        flags.insert("--step", "2deg");
        let values = sweep(&spec, "tiltMax", "4deg..8deg", &mut flags)?;
        assert_eq!(values.len(), 3);
        assert_eq!(values[2], json!(8_f64.to_radians()));
        for (key, range, step) in [
            ("stage", "0..3", "0"),
            ("stage", "0..3", "0.001"),
            ("frontSunCount", "0..10", "0.5"),
            ("frontSunCount", "0..11", "1"),
            ("colorPrimary", "0..1", "1"),
            ("speed", "1..0", "1"),
        ] {
            flags.insert("--step", step);
            assert!(sweep(&spec, key, range, &mut flags).is_err());
        }
        Ok(())
    }

    #[test]
    fn login_samples_center_each_interval_and_exact_seek_replays_targets() -> io::Result<()> {
        let spec: Manifest = serde_json::from_str(MANIFEST)?;
        let edits: Edits = serde_json::from_value(
            json!({"base":{"colorPrimary":"#000000"},"phases":{"desktop":{
                "colorPrimary":{"value":"#ff0020","duration_ms":1000,"delay_ms":1000,"easing":"linear"},
                "frontSunCount":{"value":6,"duration_ms":3000,"delay_ms":0,"easing":"smoothstep"}
            }}}),
        )?;
        let clip = Clip::new(&spec, &edits, "desktop")?;
        let mut flags = Flags::from([("--frames", "3")]);
        let opts = Options::parse(&mut flags, true, true)?;
        let middle = opts.point(&clip, 1)?;
        assert_eq!(middle.values["stage"], 2.5);
        assert_eq!(middle.values["frontSunCount"], 4.5);
        assert_eq!(middle.values["colorPrimary"], "#800010");
        assert_eq!(middle.at, Duration::from_millis(9500));
        assert_eq!(opts.point(&clip, 0)?.values["colorPrimary"], "#000000");
        assert_eq!(opts.point(&clip, 2)?.values["colorPrimary"], "#ff0020");
        let mut flags = Flags::from([("--progress", "0.5"), ("--ms", "9500")]);
        let fixed = Options::parse(&mut flags, true, false)?;
        assert_eq!(fixed.point(&clip, 102)?.describe(), middle.describe());
        assert_eq!(fixed.point(&clip, 0)?.values, middle.values);
        Ok(())
    }

    #[test]
    fn replay_index_matches_sample_and_bounds_are_checked() -> io::Result<()> {
        let manifest: Manifest = serde_json::from_str(MANIFEST)?;
        let edits = Edits::default();
        let clip = Clip::new(&manifest, &edits, "desktop")?;
        let expected = Options::parse(&mut Flags::new(), true, true)?.point(&clip, 73)?;
        let seek = |frame| {
            run(
                &manifest,
                &edits,
                &["seek", "login"],
                Flags::from([("--frame", frame)]),
                &Value::Null,
            )
        };
        assert_eq!(seek("73")?["first"], expected.describe());
        assert!(seek("120").is_err());
        Ok(())
    }

    #[test]
    fn reject_invalid_profile_arguments() {
        for (key, value) in [
            ("--heads", "5"),
            ("--size", "9999x2"),
            ("--hz", "0"),
            ("--progress", "NaN"),
            ("--progress", "1.1"),
            ("--frames", "0"),
            ("--warmup", "-1"),
        ] {
            assert!(Options::parse(&mut Flags::from([(key, value)]), true, false).is_err());
        }
    }

    #[test]
    fn offline_jobs_take_lease_before_renderer_setup() -> io::Result<()> {
        super::super::tests::in_runtime(&["private", "invalid", "absent"], |case| {
            if case == "absent" {
                assert!(offline_lease(isolation::profile)?.is_none());
                assert!(offline_lease(isolation::sample)?.is_none());
            }
            let spec = serde_json::from_str(MANIFEST)?;
            if case == "private" {
                let _held = isolation::profile(&AtomicBool::new(false))?;
                let error = run_with_renderer(
                    &spec,
                    &Edits::default(),
                    &["capture", "unused.png"],
                    Flags::from([("--bundle", ".")]),
                    &Value::Null,
                    |_, _| panic!("capture reached renderer during profile"),
                )
                .unwrap_err();
                assert_eq!(error.to_string(), "profiling in progress");
            }
            for words in [
                &["profile"][..],
                &["sweep", "frontSunCount", "0..2"],
                &["capture", "unused.png"],
            ] {
                let err = run_with_renderer(
                    &spec,
                    &Edits::default(),
                    words,
                    Flags::from([("--bundle", ".")]),
                    &Value::Null,
                    |_, _| {
                        if case == "private" {
                            assert_eq!(
                                isolation::live()?.is_some(),
                                words[0] == "capture",
                                "{words:?}"
                            );
                        }
                        Err(io::Error::other("renderer setup"))
                    },
                )
                .unwrap_err();
                if case == "invalid" {
                    assert!(
                        err.to_string()
                            .contains("expected a private Studio directory"),
                        "{err}"
                    );
                } else {
                    assert_eq!(err.to_string(), "renderer setup");
                }
                if case == "private" {
                    assert!(isolation::live()?.is_some());
                }
            }
            Ok(())
        })
    }
}
