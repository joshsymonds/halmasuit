//! Desktop HexrainEffect. Scene rates are fixed, so SunField.advance's
//! integrated clocks equal elapsed scene time times each rate.
use std::{fs, io, path::Path};

use serde_json::Value;

use super::Uniforms;

const MARGIN: i32 = 2;
const CELL_TEXELS: i32 = 11;
const LIGHT_BLOCKS: i32 = 3;
const LIGHT_PITCH: i32 = 32;

pub(super) struct Frame {
    pub values: Uniforms,
    resolution: [f32; 2],
    pub cells: [i32; 2],
    pub light: [i32; 2],
    pub scatter: [i32; 2],
}

pub(super) struct Scene {
    values: Uniforms,
    cell_size: f64,
    scatter_pitch: i32,
    speed: f64,
    drift: f64,
    clocks: [(&'static str, f64); 4],
    suns: Vec<Category>,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

// Math.fround in SunField.js, also the conversion at the GPU boundary.
#[expect(
    clippy::cast_possible_truncation,
    reason = "round to GLES float precision"
)]
const fn fround(value: f64) -> f32 {
    value as f32
}

fn number(object: &Value, key: &str) -> io::Result<f64> {
    object[key]
        .as_f64()
        .filter(|v| fround(*v).is_finite())
        .ok_or_else(|| invalid(format!("missing or invalid Hexrain {key}")))
}

fn color(value: &Value) -> Option<Vec<f32>> {
    let hex = value.as_str()?.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
    Some(vec![
        f32::from(r) / 255.,
        f32::from(g) / 255.,
        f32::from(b) / 255.,
        1.,
    ])
}

// Only shader inputs belong in the per-frame map. The motion rates stay
// in double precision on the CPU, and barZoneScreens is DMS metadata.
const SCALARS: &str = "intensity modeAmount domeStrength seamGlow seamBase heightAmount
    matteness hexBevel heightRange tiltMax slabThickness domeHeight cameraDistance
    grainScale grainStrength rimGlow keyLight scaleShadow occlusion frontSunStrength
    flipOriginX flipOriginY flipStartTime flipPropDelay flipDuration barZoneAnchor
    barZoneEnabled barZoneThickness barZoneElevation frontSunSize frontSunHeight backSunSize
    backSunStrength backNegSunSize backNegSunStrength frontNegSunStrength
    frontNegSunSize fastBackSunStrength fastBackSunSize";

impl Scene {
    pub(super) fn load(dir: &Path) -> io::Result<Self> {
        Self::parse(&serde_json::from_slice(&fs::read(dir.join("scene.json"))?)?)
    }

    pub(super) fn parse(root: &Value) -> io::Result<Self> {
        let shader = &root["shader"];
        let speed = match root.get("harness") {
            Some(harness) if !harness.is_object() => {
                return Err(invalid("invalid Hexrain harness"));
            }
            Some(harness) if harness.get("speed").is_some() => number(harness, "speed")?,
            _ => 1.,
        };
        let cell_size = number(shader, "cellSize")?;
        if speed < 0. || fround(cell_size) <= 0. {
            return Err(invalid("invalid Hexrain speed or cellSize"));
        }
        // Unmodified DMS shaders hard-code a two-pixel block. Patched
        // bundles declare their pitch for both allocation and sampling.
        let scatter_pitch = match shader.get("scatterPitch") {
            None => 2,
            Some(value) => match value.as_u64() {
                Some(2) => 2,
                Some(4) => 4,
                _ => return Err(invalid("invalid Hexrain scatterPitch")),
            },
        };
        let mut values = Uniforms::with_capacity(128);
        for (key, value) in [
            ("gridMargin", MARGIN),
            ("gridCellTexels", CELL_TEXELS),
            ("lightTexelPx", LIGHT_PITCH),
            ("scatterPitch", scatter_pitch),
            ("turnPitch", 1),
        ] {
            values.insert(key.into(), vec![fround(f64::from(value))]);
        }
        for key in SCALARS.split_whitespace() {
            values.insert(key.into(), vec![fround(number(shader, key)?)]);
        }
        for name in ["Primary", "Secondary", "PrimaryContainer", "Tertiary"] {
            for suffix in ["", "Next"] {
                let key = format!("color{name}{suffix}");
                let rgba = color(&shader[&key])
                    .ok_or_else(|| invalid(format!("invalid Hexrain {key}")))?;
                values.insert(key, rgba);
            }
        }
        // The host has no DMS panel. Keep the underlying terrain continuous.
        values.insert("barZoneEnabled".into(), vec![0.]);
        values.insert("hsStage".into(), vec![3.]);
        values.insert("hsClose".into(), vec![0.]);
        values.insert("cellSize".into(), vec![fround(cell_size)]);
        values.insert("qt_Opacity".into(), vec![1.]);
        values.insert(
            "qt_Matrix".into(),
            vec![
                1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
            ],
        );
        let mut suns = Vec::new();
        for (prefix, base) in [
            ("backSun", 7),
            ("fastBackSun", 401),
            ("backNegSun", 101),
            ("frontSun", 211),
            ("frontNegSun", 307),
        ] {
            suns.push(Category::new(shader, prefix, base, &mut values)?);
        }
        Ok(Self {
            values,
            cell_size,
            scatter_pitch,
            speed,
            suns,
            drift: number(shader, "sunDriftSpeed")?,
            clocks: [
                ("heightClock", number(shader, "heightDriftSpeed")?),
                ("tiltClock", number(shader, "tiltDriftSpeed")?),
                ("backPaletteClock", number(shader, "backSunPaletteSpeed")?),
                ("frontPaletteClock", number(shader, "frontSunPaletteSpeed")?),
            ],
        })
    }

    pub(super) fn frame(
        &self,
        seconds: f64,
        canvas: [i32; 2],
        viewport: [i32; 4],
    ) -> io::Result<Frame> {
        let [width, height] = canvas;
        let [x, y, view_width, view_height] = viewport;
        // The canvas must fit the f32 mantissa. Check containment without
        // adding untrusted origins and sizes.
        let fits = |offset, size, extent| {
            (1..=1 << 24).contains(&extent) && size > 0 && offset >= 0 && offset <= extent - size
        };
        if !fits(x, view_width, width) || !fits(y, view_height, height) {
            return Err(invalid("invalid Hexrain viewport"));
        }
        // HexrainGrid.js uses double precision before rounding up.
        let size = self.cell_size.max(1.);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "ceil of bounded canvas / pitch"
        )]
        let grid = |pixels, pitch: f64| (f64::from(pixels) / pitch).ceil() as i32 + 2 * MARGIN + 1;
        let cols = grid(width, 2. * size);
        let rows = grid(height, 1.732_050_8 * size);
        let light_cols = (width + LIGHT_PITCH - 1) / LIGHT_PITCH + 1;
        let light_rows = (height + LIGHT_PITCH - 1) / LIGHT_PITCH + 1;
        let mut values = self.values.clone();
        for (key, value) in [
            ("gridCols", cols),
            ("gridRows", rows),
            ("lightCols", light_cols),
            ("lightRows", light_rows),
        ] {
            values.insert(key.into(), vec![fround(f64::from(value))]);
        }
        let res = canvas.map(|v| fround(f64::from(v)));
        values.insert("iResolution".into(), vec![res[0], res[1], 1.]);
        values.insert("canvasGeom".into(), vec![0., 0., res[0], res[1]]);
        values.insert(
            "windowGeom".into(),
            viewport.map(|v| fround(f64::from(v))).to_vec(),
        );
        let mut frame = Frame {
            values,
            resolution: res,
            cells: [cols * CELL_TEXELS, rows],
            light: [light_cols * LIGHT_BLOCKS, light_rows],
            scatter: canvas.map(|n| (n + self.scatter_pitch - 1) / self.scatter_pitch),
        };
        self.advance(&mut frame, seconds)?;
        Ok(frame)
    }

    // Only clocks and sun positions vary. Keep the grid and all the
    // backing allocations while the desktop geometry stays the same.
    pub(super) fn advance(&self, frame: &mut Frame, seconds: f64) -> io::Result<()> {
        let t = seconds * self.speed;
        if seconds < 0. || !fround(t).is_finite() {
            return Err(invalid("invalid Hexrain time"));
        }
        write(&mut frame.values, "iTime", &[fround(t)]);
        for (key, rate) in self.clocks {
            let clock = fround(t * rate);
            if !clock.is_finite() {
                return Err(invalid("Hexrain clock overflow"));
            }
            write(&mut frame.values, key, &[clock]);
        }
        for category in &self.suns {
            category.write(t * self.drift, frame.resolution, &mut frame.values)?;
        }
        Ok(())
    }
}

fn write(values: &mut Uniforms, key: &str, data: &[f32]) {
    if let Some(slot) = values.get_mut(key) {
        slot.copy_from_slice(data);
    } else {
        values.insert(key.into(), data.to_vec());
    }
}

struct Category {
    lifetime: f32,
    gap: f32,
    period: f64,
    speed: f64,
    slots: Vec<Slot>,
}

struct Slot {
    key: String,
    seed: f32,
    phase: f64,
    row: f32,
    weight: f64,
}

impl Category {
    fn new(shader: &Value, prefix: &str, base: u16, values: &mut Uniforms) -> io::Result<Self> {
        let get = |suffix| number(shader, &format!("{prefix}{suffix}"));
        let lifetime = get("Lifetime")?;
        let gap = get("Gap")?;
        if lifetime < 0. || gap < 0. || !(fround(lifetime) + fround(gap)).is_finite() {
            return Err(invalid(format!("invalid {prefix} lifetime or gap")));
        }
        let fast = prefix == "fastBackSun";
        // The shader uses the original count for palette spacing, even
        // though placement touches at most ten slots.
        let count = if fast {
            1.
        } else {
            let count = get("Count")?;
            if fround(count).abs() >= 2_147_483_648. {
                return Err(invalid(format!("{prefix}Count exceeds GLSL int range")));
            }
            values.insert(format!("{prefix}Count"), vec![fround(count)]);
            count
        };
        let mut slots = Vec::new();
        for index in 0..if fast { 1 } else { 10 } {
            let key = if fast {
                prefix.into()
            } else {
                format!("{prefix}{index}")
            };
            if f64::from(index) >= count - 1e-6 {
                values.insert(key, vec![0.; 4]);
                continue;
            }
            let id = base + index;
            let seed = f32::from(id * 41 + 17);
            slots.push(Slot {
                key,
                seed,
                phase: f64::from(hash(seed, 7.3)),
                row: f32::from(id * 13),
                weight: (count - f64::from(index)).min(1.),
            });
        }
        Ok(Self {
            lifetime: fround(lifetime),
            gap: fround(gap),
            period: (lifetime + gap).max(f64::from(0.05_f32)),
            speed: get("Speed")?,
            slots,
        })
    }

    fn write(&self, time: f64, res: [f32; 2], values: &mut Uniforms) -> io::Result<()> {
        // DMS advances the clock with the original (double) period,
        // then converts the fractional cycle to seconds with f32 inputs.
        let cycles = time / self.period;
        let period = f64::from((self.lifetime + self.gap).max(0.05));
        let drift = fround(time * self.speed);
        if !(fround(cycles * 31.) * 456.21).is_finite() || !(drift * 123.34).is_finite() {
            return Err(invalid("Hexrain sun motion overflow"));
        }
        for slot in &self.slots {
            let cycle = cycles - slot.phase;
            let elapsed = fround((cycle - cycle.floor()) * period);
            let x = slot.seed;
            let y = fround(cycle.floor() * 31.) + 5.;
            let delay = hash(x, y + 23.) * self.gap;
            let life = elapsed - delay;
            let fade = if life >= 0. && life <= self.lifetime {
                let fraction = life / self.lifetime.max(0.001);
                smooth(fraction / 0.08) * smooth((fraction - 1.) / (0.92 - 1.))
            } else {
                0.
            };
            let ox = hash(x + 7., y) * 100.;
            let oy = hash(x, y + 7.) * 100.;
            write(
                values,
                &slot.key,
                &[
                    res[0] * mix(-0.18, 1. + 0.18, noise(drift + ox, slot.row + 11.)),
                    res[1] * mix(-0.18, 1. + 0.18, noise(drift + oy, slot.row + 91.)),
                    fround(f64::from(fade) * slot.weight),
                    hash(x + 41., y + 17.),
                ],
            );
        }
        Ok(())
    }
}

// Keep the separate f32 roundings of Math.fround, including for negative
// cycle seeds (GLSL fract subtracts floor). Fusing operations changes paths.
fn fract(x: f32) -> f32 {
    x - x.floor()
}

fn hash(x: f32, y: f32) -> f32 {
    let px = fract(x * 123.34);
    let py = fract(y * 456.21);
    let dx = px * (px + 45.32);
    let dy = py * (py + 45.32);
    let d = dx + dy;
    fract((px + d) * (py + d))
}

fn smooth(x: f32) -> f32 {
    let t = x.clamp(0., 1.);
    let twice = 2. * t;
    t * t * (3. - twice)
}

const fn mix(a: f32, b: f32, t: f32) -> f32 {
    let left = a * (1. - t);
    let right = b * t;
    left + right
}

// The sun paths always sample an integer row. The second row in
// SunField.noise therefore has zero weight.
fn noise(x: f32, row: f32) -> f32 {
    let i = x.floor();
    mix(hash(i, row), hash(i + 1., row), smooth(fract(x)))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{SCALARS, Scene};

    fn bundle() -> Value {
        let mut shader = json!({
            "cellSize": 31, "sunDriftSpeed": 1.85, "barZoneEnabled": 1,
            "heightDriftSpeed": 1.6, "tiltDriftSpeed": 0.85,
            "backSunPaletteSpeed": 0.84, "frontSunPaletteSpeed": 0.5,
            "frontSunCount": 3, "backSunCount": 4, "frontNegSunCount": 4, "backNegSunCount": 4
        });
        for key in SCALARS.split_whitespace() {
            shader[key] = json!(1);
        }
        for name in ["Primary", "Secondary", "PrimaryContainer", "Tertiary"] {
            shader[format!("color{name}")] = json!("#5897e2");
            shader[format!("color{name}Next")] = json!("#39ff99");
        }
        for (prefix, lifetime, gap, speed) in [
            ("backSun", 50, 15, 0.015),
            ("fastBackSun", 26, 37, 0.145),
            ("backNegSun", 35, 18, 0.02),
            ("frontSun", 45, 12, 0.052),
            ("frontNegSun", 30, 15, 0.025),
        ] {
            shader[format!("{prefix}Lifetime")] = json!(lifetime);
            shader[format!("{prefix}Gap")] = json!(gap);
            shader[format!("{prefix}Speed")] = json!(speed);
        }
        json!({"shader":shader,"harness":{"speed":0.25}})
    }

    #[test]
    fn scatter_covers_the_whole_canvas_with_odd_dimensions() {
        let scene = Scene::parse(&bundle()).unwrap();
        let frame = scene
            .frame(1., [5119, 1439], [2560, 0, 2559, 1439])
            .unwrap();
        assert_eq!(frame.scatter, [2560, 720]);
    }

    #[test]
    fn quarter_scatter_covers_odd_and_split_canvases() {
        let mut data = bundle();
        data["shader"]["scatterPitch"] = json!(4);
        let scene = Scene::parse(&data).unwrap();
        for viewport in [[0, 0, 2560, 1441], [2560, 0, 2561, 1441]] {
            let frame = scene.frame(1., [5121, 1441], viewport).unwrap();
            assert_eq!(frame.scatter, [1281, 361]);
            assert_eq!(frame.values["scatterPitch"], [4.]);
        }
        let tiny = scene.frame(1., [1, 1], [0, 0, 1, 1]).unwrap();
        assert_eq!(tiny.scatter, [1, 1]);
    }

    #[test]
    fn scatter_pitch_must_match_a_supported_grid() {
        let mut data = bundle();
        for invalid in [json!(0), json!(-1), json!(2.5), json!(8), Value::Null] {
            data["shader"]["scatterPitch"] = invalid;
            assert!(Scene::parse(&data).is_err());
        }
    }

    #[test]
    fn dms_desktop_frame() {
        let scene = Scene::parse(&bundle()).unwrap();
        let frame = scene
            .frame(123.456, [5120, 1440], [2560, 0, 2560, 1440])
            .unwrap();
        assert_eq!(frame.cells, [968, 32]);
        assert_eq!(frame.light, [483, 46]);
        let u = frame.values;
        assert_eq!(u["iResolution"], [5120., 1440., 1.]);
        assert_eq!(u["windowGeom"], [2560., 0., 2560., 1440.]);
        assert_eq!(
            u["colorPrimary"],
            [88. / 255., 151. / 255., 226. / 255., 1.]
        );
        assert_eq!(u["barZoneEnabled"], [0.]);
        assert_eq!(u["canvasGeom"], [0., 0., 5120., 1440.]);
        assert_eq!(u["heightClock"], [49.3824]);
        assert_eq!(u["frontSun3"], [0.; 4]);
        // Raw f32 bits from DMS SunField.field(u, advance(null, u)).
        let bits = |key: &str| u[key].iter().map(|v| v.to_bits()).collect::<Vec<_>>();
        assert_eq!(
            bits("frontSun2"),
            [0x458c_c7a4, 0x43f9_a8d4, 0x3ea6_691b, 0x3b60_0000]
        );
        assert_eq!(
            bits("backNegSun1"),
            [0x4399_cbca, 0x43bb_5ecb, 0x3f6e_b5c3, 0x3d58_0000]
        );
        let late = scene
            .frame(86_400.125, [5120, 1440], [0, 0, 5120, 1440])
            .unwrap();
        assert_eq!(late.values["fastBackSun"][0].to_bits(), 0x44b3_c284);
    }

    #[test]
    fn advancing_and_seeking_match_fresh_frames_without_reallocating_uniforms() {
        let scene = Scene::parse(&bundle()).unwrap();
        let fresh = |t| scene.frame(t, [5120, 1440], [0, 0, 2560, 1440]).unwrap();
        let mut frame = fresh(0.);
        let buffers = frame
            .values
            .iter()
            .map(|(name, v)| (name.clone(), v.as_ptr()))
            .collect::<Vec<_>>();
        for seconds in [0.125, 12.5, 137.25, 0.] {
            scene.advance(&mut frame, seconds).unwrap();
            assert_eq!(frame.values, fresh(seconds).values);
            for (key, ptr) in &buffers {
                assert_eq!(frame.values[key].as_ptr(), *ptr);
            }
        }
    }

    #[test]
    fn fractional_count_scales_only_the_last_mask() {
        let mut data = bundle();
        data["shader"]["frontSunCount"] = json!(2.5);
        let scene = Scene::parse(&data).unwrap();
        let frame = scene
            .frame(4000., [5120, 1440], [0, 0, 5120, 1440])
            .unwrap();
        assert_eq!(frame.values["frontSun2"][2].to_bits(), 0.5_f32.to_bits());
        assert_eq!(frame.values["frontSun3"], [0.; 4]);
    }

    #[test]
    fn rejects_invalid_scene_and_geometry() {
        let mut data = bundle();
        let scene = Scene::parse(&data).unwrap();
        assert!(scene.frame(f64::NAN, [1, 1], [0, 0, 1, 1]).is_err());
        assert!(scene.frame(0., [1, 1], [i32::MAX, 0, 1, 1]).is_err());
        assert!(scene.frame(0., [0, 1], [0, 0, 1, 1]).is_err());
        data["shader"]["frontSunSpeed"] = Value::Null;
        assert!(Scene::parse(&data).is_err());
        data["shader"]["frontSunSpeed"] = json!(0.052);
        data["shader"]["colorPrimary"] = json!("#invalid");
        assert!(Scene::parse(&data).is_err());
    }
}
